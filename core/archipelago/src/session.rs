#[path = "session_secret.rs"]
mod secret_file;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::{OnceCell, RwLock};
use zeroize::Zeroize;

/// Cached remember secret — loaded once, never regenerated within a process.
static REMEMBER_SECRET: OnceCell<Vec<u8>> = OnceCell::const_new();

const FULL_SESSION_TTL: u64 = 86400; // 24 hours of inactivity
const PENDING_SESSION_TTL: u64 = 300; // 5 minutes
const MAX_TOTP_ATTEMPTS: u8 = 5;
const MAX_CONCURRENT_SESSIONS: usize = 50;
const LEGACY_SESSION_ROOT: &str = "/var/lib/archipelago";
struct ProtectedRoot {
    directory: std::fs::File,
    path: PathBuf,
}
impl ProtectedRoot {
    fn checked_path(&self) -> std::io::Result<PathBuf> {
        let retained = self.directory.metadata()?;
        let named = std::fs::symlink_metadata(&self.path)?;
        if !named.is_dir()
            || (retained.dev(), retained.ino(), retained.uid())
                != (named.dev(), named.ino(), named.uid())
            || named.uid() != unsafe { libc::geteuid() }
            || named.mode() & 0o077 != 0
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "session root lifetime/custody changed",
            ));
        }
        Ok(self.path.clone())
    }
}
static PROTECTED_ROOT: OnceLock<ProtectedRoot> = OnceLock::new();

/// Called only at the authenticated C01 launcher boundary, before Tokio/session
/// initialization. A request or environment variable cannot select this root.
pub(crate) fn bind_protected_root(path: &Path) -> anyhow::Result<()> {
    anyhow::ensure!(
        REMEMBER_SECRET.get().is_none(),
        "session key initialized before root appointment"
    );
    anyhow::ensure!(
        path.is_absolute() && path.canonicalize()? == path,
        "canonical private session root required"
    );
    let directory = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let metadata = directory.metadata()?;
    anyhow::ensure!(
        metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o077 == 0,
        "private session root custody"
    );
    PROTECTED_ROOT
        .set(ProtectedRoot {
            directory,
            path: path.to_path_buf(),
        })
        .map_err(|_| anyhow::anyhow!("session root already appointed"))
}

pub(crate) fn session_root() -> std::io::Result<PathBuf> {
    if let Some(root) = PROTECTED_ROOT.get() {
        return root.checked_path();
    }
    if crate::host_access::installed() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "protected session root unavailable",
        ));
    }
    Ok(PathBuf::from(LEGACY_SESSION_ROOT))
}
pub const REMEMBER_TTL: u64 = 30 * 24 * 3600; // 30 days

#[cfg(test)]
mod protected_root_tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn session_root_replacement_or_public_permissions_refuse_without_fallback() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("manager");
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let binding = ProtectedRoot {
            directory: std::fs::File::open(&root).unwrap(),
            path: root.clone(),
        };
        assert_eq!(binding.checked_path().unwrap(), root);
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(binding.checked_path().is_err());
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let retained = directory.path().join("retained");
        std::fs::rename(&root, &retained).unwrap();
        symlink(&retained, &root).unwrap();
        assert!(binding.checked_path().is_err());
        std::fs::remove_file(&root).unwrap();
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(binding.checked_path().is_err());
        assert!(retained.is_dir());
    }
}

#[derive(Clone)]
enum SessionType {
    Full,
    PendingTotp {
        totp_secret: Vec<u8>,
        attempts: u8,
        config: Option<crate::totp::TotpData>,
    },
    Remember {
        expires_at: u64,
        device: Option<crate::device_tokens::DeviceToken>,
    },
}

impl Drop for SessionType {
    fn drop(&mut self) {
        if let SessionType::PendingTotp { totp_secret, .. } = self {
            totp_secret.zeroize();
        }
    }
}

#[derive(Clone)]
struct Session {
    created_at: SystemTime,
    last_activity: SystemTime,
    session_type: SessionType,
    /// What kind of screen this login came from. A TV on the wall must not
    /// be signed out for sitting still — nobody is there to type a password
    /// back in — while a browser must be.
    device_class: crate::settings::session_policy::DeviceClass,
    remember_hash: Option<[u8; 32]>,
}

#[derive(Clone)]
pub struct SessionStore {
    sessions: Arc<RwLock<HashMap<[u8; 32], Session>>>,
    persist_path: PathBuf,
    credential_transition: Arc<tokio::sync::Mutex<()>>,
    /// Where the session policy lives. Held rather than looked up globally
    /// so tests can point at a temp dir.
    data_dir: PathBuf,
}

/// On-disk representation of a persisted session (only Full sessions, no TOTP secrets).
#[derive(serde::Serialize, serde::Deserialize)]
struct PersistedSession {
    hash_hex: String,
    created_at: u64,    // Unix timestamp
    last_activity: u64, // Unix timestamp
    #[serde(default)]
    version: u8,
    #[serde(default)]
    remember: Option<RememberRecord>,
    #[serde(default)]
    remember_hash: Option<[u8; 32]>,
    #[serde(default)]
    device_class: Option<crate::settings::session_policy::DeviceClass>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct RememberRecord {
    expires_at: u64,
    device: Option<crate::device_tokens::DeviceToken>,
}

impl SessionStore {
    pub async fn new() -> std::io::Result<Self> {
        let data_dir = session_root()?;
        let persist_path = data_dir.join("sessions.json");
        let sessions = Self::load_from_disk(&persist_path).await?;
        let count = sessions.len();
        if count > 0 {
            tracing::info!("Restored {} sessions from disk", count);
        }
        Ok(Self {
            sessions: Arc::new(RwLock::new(sessions)),
            persist_path,
            credential_transition: Arc::new(tokio::sync::Mutex::new(())),
            data_dir,
        })
    }

    /// Construct an empty SessionStore that persists to a caller-supplied
    /// path. Used by tests so they don't pick up sessions from the dev
    /// machine's real /var/lib/archipelago/sessions.json.
    #[cfg(test)]
    pub fn new_for_tests(persist_path: PathBuf) -> Self {
        // data_dir shares the temp path's parent so a test that writes a
        // policy file is honoured, and one that doesn't gets the defaults
        // rather than the dev machine's real configuration.
        let data_dir = persist_path
            .parent()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            sessions: Arc::new(RwLock::new(HashMap::new())),
            persist_path,
            credential_transition: Arc::new(tokio::sync::Mutex::new(())),
            data_dir,
        }
    }

    /// Shared by the dashboard and app gate: verification, credential changes
    /// and cookie minting form one transition, not separate raceable checks.
    pub async fn credential_transition(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.credential_transition.clone().lock_owned().await
    }

    /// Load persisted sessions from disk (only Full sessions).
    async fn load_from_disk(path: &Path) -> std::io::Result<HashMap<[u8; 32], Session>> {
        let mut map = HashMap::new();
        let policy =
            crate::settings::session_policy::load(path.parent().unwrap_or(Path::new("."))).await;
        let path = path.to_owned();
        let bytes = tokio::task::spawn_blocking(move || {
            use std::io::Read;
            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)?;
            let metadata = file.metadata()?;
            if !metadata.is_file() || metadata.len() > 256 * 1024 {
                return Err(std::io::Error::other(
                    "Invalid session storage; existing bytes preserved",
                ));
            }
            let mut bytes = Vec::new();
            file.take(256 * 1024 + 1).read_to_end(&mut bytes)?;
            Ok(bytes)
        })
        .await
        .map_err(std::io::Error::other)?;
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(map),
            Err(error) => return Err(error),
        };
        let persisted: Vec<PersistedSession> =
            serde_json::from_slice(&bytes).map_err(std::io::Error::other)?;
        if persisted.len() > MAX_CONCURRENT_SESSIONS * 2 {
            return Err(std::io::Error::other(
                "Session storage exceeds its record limit",
            ));
        }
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        for p in persisted {
            // v1 timestamp-HMAC cookies had no revocation record. Existing
            // browsers reauthenticate once; no identity or pairing is removed.
            if p.version != 2 || p.created_at > now_unix {
                continue;
            }
            let expired = match &p.remember {
                Some(record) => {
                    record.expires_at <= now_unix
                        || policy
                            .absolute_timeout_secs
                            .is_some_and(|cap| now_unix.saturating_sub(p.created_at) >= cap)
                }
                None => policy.is_expired(
                    p.device_class
                        .unwrap_or(crate::settings::session_policy::DeviceClass::Browser),
                    now_unix.saturating_sub(p.created_at),
                    now_unix.saturating_sub(p.last_activity),
                ),
            };
            if expired {
                continue;
            }
            let hash = match hex::decode(&p.hash_hex) {
                Ok(h) if h.len() == 32 => {
                    let mut arr = [0u8; 32];
                    arr.copy_from_slice(&h);
                    arr
                }
                _ => continue,
            };
            let created_at = UNIX_EPOCH + std::time::Duration::from_secs(p.created_at);
            let last_activity = UNIX_EPOCH + std::time::Duration::from_secs(p.last_activity);
            map.insert(
                hash,
                Session {
                    created_at,
                    last_activity,
                    session_type: match p.remember {
                        Some(record) => SessionType::Remember {
                            expires_at: record.expires_at,
                            device: record.device,
                        },
                        None => SessionType::Full,
                    },
                    device_class: p
                        .device_class
                        .unwrap_or(crate::settings::session_policy::DeviceClass::Browser),
                    remember_hash: p.remember_hash,
                },
            );
        }
        Ok(map)
    }

    /// Pending TOTP secrets never reach disk. Remember records contain only
    /// hashes and are committed with their sessions in one private atomic file.
    async fn save_durable(
        sessions: &HashMap<[u8; 32], Session>,
        path: &Path,
    ) -> std::io::Result<()> {
        let persisted: Vec<PersistedSession> = sessions
            .iter()
            .filter(|(_, s)| !matches!(s.session_type, SessionType::PendingTotp { .. }))
            .map(|(hash, s)| PersistedSession {
                hash_hex: hex::encode(hash),
                created_at: s
                    .created_at
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs(),
                last_activity: s
                    .last_activity
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs(),
                version: 2,
                remember: match &s.session_type {
                    SessionType::Remember { expires_at, device } => Some(RememberRecord {
                        expires_at: *expires_at,
                        device: device.clone(),
                    }),
                    _ => None,
                },
                remember_hash: s.remember_hash,
                device_class: Some(s.device_class),
            })
            .collect();
        let bytes = serde_json::to_vec(&persisted).map_err(std::io::Error::other)?;
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let parent = path
                .parent()
                .ok_or_else(|| std::io::Error::other("Session file has no parent"))?;
            std::fs::create_dir_all(parent)?;
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if !meta.is_file() => {
                    return Err(std::io::Error::other("Session file is not a regular file"))
                }
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
            let temporary = parent.join(format!(".sessions-{}", uuid::Uuid::new_v4()));
            let result = (|| {
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&temporary)?;
                file.write_all(&bytes)?;
                file.sync_all()?;
                std::fs::rename(&temporary, &path)?;
                std::fs::File::open(parent)?.sync_all()
            })();
            let _ = std::fs::remove_file(&temporary);
            result
        })
        .await
        .map_err(std::io::Error::other)?
    }

    async fn save_to_disk(sessions: &HashMap<[u8; 32], Session>, path: &Path) {
        if let Err(error) = Self::save_durable(sessions, path).await {
            tracing::error!(%error, "Session persistence failed");
        }
    }

    /// Create a full (authenticated) session. Returns the plaintext token.
    /// Enforces max concurrent sessions by evicting the oldest if limit reached.
    pub async fn create(&self) -> String {
        let token = fresh_session_token();
        let hash = hash_token(&token);
        let now = SystemTime::now();
        let session = Session {
            created_at: now,
            last_activity: now,
            session_type: SessionType::Full,
            device_class: crate::settings::session_policy::DeviceClass::Browser,
            remember_hash: None,
        };

        let mut sessions = self.sessions.write().await;
        self.evict_if_over_limit(&mut sessions);
        sessions.insert(hash, session);
        // Sync save — must complete before returning the token to the client.
        // Async save risks losing the session if the process is killed (e.g., deploy restart).
        Self::save_to_disk(&sessions, &self.persist_path).await;
        token
    }

    /// Create a pending TOTP session (password verified, awaiting TOTP).
    /// Caches the decrypted TOTP secret in memory for verification.
    pub async fn create_pending(&self, totp_secret: Vec<u8>) -> String {
        let token = fresh_session_token();
        let hash = hash_token(&token);
        let now = SystemTime::now();
        let session = Session {
            created_at: now,
            last_activity: now,
            session_type: SessionType::PendingTotp {
                totp_secret,
                attempts: 0,
                config: None,
            },
            // A half-finished login is always treated as a browser: it lives
            // for PENDING_SESSION_TTL either way, and a kiosk exemption on a
            // session that has not passed 2FA yet would be the wrong default.
            device_class: crate::settings::session_policy::DeviceClass::Browser,
            remember_hash: None,
        };
        self.sessions.write().await.insert(hash, session);
        token
    }

    /// Keep the encrypted configuration alongside a pending login so a TOTP
    /// configuration change cannot authorize an old cached secret.
    pub async fn create_pending_login(
        &self,
        secret: Vec<u8>,
        config: crate::totp::TotpData,
    ) -> String {
        let token = self.create_pending(secret).await;
        if let Some(Session {
            session_type:
                SessionType::PendingTotp {
                    config: expected, ..
                },
            ..
        }) = self.sessions.write().await.get_mut(&hash_token(&token))
        {
            *expected = Some(config);
        }
        token
    }

    pub async fn pending_login_config(&self, token: &str) -> Option<crate::totp::TotpData> {
        let sessions = self.sessions.read().await;
        match &sessions.get(&hash_token(token))?.session_type {
            SessionType::PendingTotp { config, .. } => config.clone(),
            _ => None,
        }
    }

    /// Validate a full session token. Returns true if the session exists and hasn't expired.
    /// Updates last_activity on successful validation (inactivity-based expiry).
    pub async fn validate(&self, token: &str) -> bool {
        let policy = self.policy().await;
        let hash = hash_token(token);
        let mut sessions = self.sessions.write().await;
        let remembered = sessions.get(&hash).and_then(|s| s.remember_hash);
        if let Some(remember) = remembered {
            if !self.remember_live(&sessions, &remember, &policy).await {
                sessions.remove(&hash);
                return false;
            }
        }
        if let Some(session) = sessions.get_mut(&hash) {
            if !matches!(session.session_type, SessionType::Full) {
                return false;
            }
            let idle = session
                .last_activity
                .elapsed()
                .unwrap_or_default()
                .as_secs();
            let age = session.created_at.elapsed().unwrap_or_default().as_secs();
            // Both limits, not just idleness: the dashboard polls, so an
            // idle timeout alone would never fire on an open tab. The
            // absolute cap is what actually guarantees a login ends.
            if policy.is_expired(session.device_class, age, idle) {
                sessions.remove(&hash);
                return false;
            }
            session.last_activity = SystemTime::now();
            true
        } else {
            false
        }
    }

    /// The operator's session policy, re-read from disk rather than cached
    /// for the process lifetime so a change in Settings takes effect on the
    /// next request instead of the next restart.
    pub async fn policy(&self) -> crate::settings::session_policy::SessionPolicy {
        crate::settings::session_policy::load(&self.data_dir).await
    }

    /// Read-only proof for reserving HTTP body capacity. This never restores a
    /// session, refreshes activity, writes storage or bypasses later RPC auth.
    pub(crate) async fn valid_for_body_admission(
        &self,
        session_token: Option<&str>,
        remember_token: Option<&str>,
    ) -> bool {
        let well_formed =
            |token: &str| token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit());
        if !session_token.is_some_and(well_formed) && !remember_token.is_some_and(well_formed) {
            return false;
        }
        let policy = self.policy().await;
        let sessions = self.sessions.read().await;
        if let Some(token) = session_token.filter(|token| well_formed(token)) {
            if let Some(session) = sessions.get(&hash_token(token)) {
                let age = session.created_at.elapsed().unwrap_or_default().as_secs();
                let idle = session
                    .last_activity
                    .elapsed()
                    .unwrap_or_default()
                    .as_secs();
                if matches!(session.session_type, SessionType::Full)
                    && !policy.is_expired(session.device_class, age, idle)
                {
                    match session.remember_hash {
                        Some(hash) if self.remember_live(&sessions, &hash, &policy).await => {
                            return true
                        }
                        None => return true,
                        _ => (),
                    }
                }
            }
        }
        if let Some(token) = remember_token.filter(|token| well_formed(token)) {
            return self
                .remember_live(&sessions, &hash_token(token), &policy)
                .await;
        }
        false
    }

    /// Get the TOTP secret from a pending session. Returns None if not a valid pending session.
    /// Increments the attempt counter.
    pub async fn get_pending_secret(&self, token: &str) -> Option<Vec<u8>> {
        let hash = hash_token(token);
        let mut sessions = self.sessions.write().await;
        if let Some(session) = sessions.get_mut(&hash) {
            if session.created_at.elapsed().unwrap_or_default().as_secs() >= PENDING_SESSION_TTL {
                sessions.remove(&hash);
                return None;
            }
            if let SessionType::PendingTotp {
                ref totp_secret,
                ref mut attempts,
                ..
            } = session.session_type
            {
                *attempts += 1;
                if *attempts > MAX_TOTP_ATTEMPTS {
                    sessions.remove(&hash); // Too many attempts, force re-login
                    return None;
                }
                return Some(totp_secret.clone());
            }
        }
        None
    }

    /// Upgrade a pending session to a full session with token rotation.
    /// Deletes the old pending session and creates a new full session with a fresh token.
    /// Returns the new plaintext token so the caller can set it as the new cookie.
    /// Whether `token` is an unexpired pending 2FA session. Unlike
    /// `get_pending_secret` it does not count as a TOTP attempt, so a
    /// signer login can poll against it.
    pub async fn is_pending(&self, token: &str) -> bool {
        let hash = hash_token(token);
        let sessions = self.sessions.read().await;
        sessions.get(&hash).is_some_and(|session| {
            matches!(session.session_type, SessionType::PendingTotp { .. })
                && session.created_at.elapsed().unwrap_or_default().as_secs() < PENDING_SESSION_TTL
        })
    }

    pub async fn upgrade_to_full(&self, token: &str) -> Option<String> {
        let old_hash = hash_token(token);
        let mut sessions = self.sessions.write().await;
        // A full session or remembered credential is never a pending challenge.
        let pending = sessions.get(&old_hash).is_some_and(|s| {
            matches!(s.session_type, SessionType::PendingTotp { .. })
                && s.created_at.elapsed().unwrap_or_default().as_secs() < PENDING_SESSION_TTL
        });
        if pending {
            sessions.remove(&old_hash);
            let new_token = fresh_session_token();
            let new_hash = hash_token(&new_token);
            let now = SystemTime::now();
            self.evict_if_over_limit(&mut sessions);
            sessions.insert(
                new_hash,
                Session {
                    created_at: now,
                    last_activity: now,
                    session_type: SessionType::Full,
                    device_class: crate::settings::session_policy::DeviceClass::Browser,
                    remember_hash: None,
                },
            );
            Self::save_to_disk(&sessions, &self.persist_path).await;
            Some(new_token)
        } else {
            None
        }
    }

    /// Explicit revocation removes the whole remembered browser family. Idle
    /// expiry only removes the short-lived session and can still be restored.
    pub async fn remove(&self, token: &str) -> std::io::Result<()> {
        let hash = hash_token(token);
        let mut sessions = self.sessions.write().await;
        let mut next = sessions.clone();
        let family = next
            .get(&hash)
            .and_then(|s| s.remember_hash)
            .unwrap_or(hash);
        next.retain(|h, s| *h != hash && *h != family && s.remember_hash != Some(family));
        Self::save_durable(&next, &self.persist_path).await?;
        *sessions = next;
        Ok(())
    }

    /// Password/TOTP changes revoke every remembered credential and all other
    /// sessions. Persist before changing authentication configuration.
    pub async fn invalidate_all_except(&self, keep_token: &str) -> std::io::Result<()> {
        let keep_hash = hash_token(keep_token);
        let mut sessions = self.sessions.write().await;
        let mut next = sessions.clone();
        next.retain(|hash, s| *hash == keep_hash && matches!(s.session_type, SessionType::Full));
        if let Some(session) = next.get_mut(&keep_hash) {
            session.remember_hash = None;
        }
        Self::save_durable(&next, &self.persist_path).await?;
        *sessions = next;
        Ok(())
    }

    pub async fn revoke_device_sessions(&self, device: &str) -> std::io::Result<()> {
        let mut sessions = self.sessions.write().await;
        let revoked: Vec<_> = sessions
            .iter()
            .filter_map(|(hash, s)| match &s.session_type {
                SessionType::Remember {
                    device: Some(name), ..
                } if name.name == device => Some(*hash),
                _ => None,
            })
            .collect();
        let mut next = sessions.clone();
        next.retain(|hash, s| {
            !revoked.contains(hash) && !s.remember_hash.is_some_and(|r| revoked.contains(&r))
        });
        Self::save_durable(&next, &self.persist_path).await?;
        *sessions = next;
        Ok(())
    }

    /// Rotate only an existing full session, never revive a revoked session.
    pub async fn rotate(&self, old_token: &str) -> std::io::Result<String> {
        let old_hash = hash_token(old_token);
        let new_token = fresh_session_token();
        let mut sessions = self.sessions.write().await;
        let mut next = sessions.clone();
        let mut session = next
            .remove(&old_hash)
            .filter(|s| matches!(s.session_type, SessionType::Full))
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "Session has been revoked",
                )
            })?;
        session.created_at = SystemTime::now();
        session.last_activity = session.created_at;
        next.insert(hash_token(&new_token), session);
        Self::save_durable(&next, &self.persist_path).await?;
        *sessions = next;
        Ok(new_token)
    }

    #[cfg(test)]
    pub async fn expire_for_tests(&self, token: &str) {
        if let Some(session) = self.sessions.write().await.get_mut(&hash_token(token)) {
            session.created_at = UNIX_EPOCH;
            session.last_activity = UNIX_EPOCH;
        }
        assert!(!self.validate(token).await);
    }

    /// Remove all expired sessions (cleanup).
    #[cfg(test)]
    pub async fn cleanup_expired(&self) {
        let mut sessions = self.sessions.write().await;
        sessions.retain(|_, session| match &session.session_type {
            SessionType::Full => {
                session
                    .last_activity
                    .elapsed()
                    .unwrap_or_default()
                    .as_secs()
                    < FULL_SESSION_TTL
            }
            SessionType::PendingTotp { .. } => {
                session.created_at.elapsed().unwrap_or_default().as_secs() < PENDING_SESSION_TTL
            }
            SessionType::Remember { expires_at, .. } => {
                *expires_at
                    > SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs()
            }
        });
    }

    /// Evict the oldest full session if at or over the concurrent limit.
    fn evict_if_over_limit(&self, sessions: &mut HashMap<[u8; 32], Session>) {
        let full_count = sessions
            .values()
            .filter(|s| matches!(s.session_type, SessionType::Full))
            .count();

        if full_count >= MAX_CONCURRENT_SESSIONS {
            // Find the oldest full session by last_activity
            if let Some(oldest_hash) = sessions
                .iter()
                .filter(|(_, s)| matches!(s.session_type, SessionType::Full))
                .min_by_key(|(_, s)| s.last_activity)
                .map(|(h, _)| *h)
            {
                sessions.remove(&oldest_hash);
            }
        }
    }

    /// Get the number of active full sessions.
    #[cfg(test)]
    pub async fn active_session_count(&self) -> usize {
        let sessions = self.sessions.read().await;
        sessions
            .values()
            .filter(|s| {
                matches!(s.session_type, SessionType::Full)
                    && s.last_activity.elapsed().unwrap_or_default().as_secs() < FULL_SESSION_TTL
            })
            .count()
    }

    // Remember cookies are random opaque credentials, hashed at rest. Legacy
    // timestamp-HMAC cookies are deliberately refused: they cannot be revoked
    // per browser and mint the same credential for logins in the same second.
    async fn remember_live(
        &self,
        sessions: &HashMap<[u8; 32], Session>,
        hash: &[u8; 32],
        policy: &crate::settings::session_policy::SessionPolicy,
    ) -> bool {
        let Some(session) = sessions.get(hash) else {
            return false;
        };
        let SessionType::Remember { expires_at, device } = &session.session_type else {
            return false;
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if *expires_at <= now
            || policy.absolute_timeout_secs.is_some_and(|cap| {
                session.created_at.elapsed().unwrap_or_default().as_secs() >= cap
            })
        {
            return false;
        }
        match device {
            Some(binding) => {
                crate::device_tokens::login_binding_active(&self.data_dir, binding).await
            }
            None => true,
        }
    }

    pub async fn create_remember_token(
        &self,
        session_token: &str,
        device: Option<crate::device_tokens::DeviceToken>,
    ) -> std::io::Result<String> {
        let token = fresh_session_token();
        let hash = hash_token(&token);
        let session_hash = hash_token(session_token);
        let now = SystemTime::now();
        let mut sessions = self.sessions.write().await;
        let mut next = sessions.clone();
        let session = next
            .get_mut(&session_hash)
            .filter(|s| matches!(s.session_type, SessionType::Full))
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "No full session for remembered login",
                )
            })?;
        let authenticated_at = session.created_at;
        let device_class = session.device_class;
        let previous = session.remember_hash.replace(hash);
        if let Some(previous) = previous {
            next.retain(|h, s| {
                *h != previous && (*h == session_hash || s.remember_hash != Some(previous))
            });
        }
        let now_secs = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        next.retain(|_, s| !matches!(&s.session_type, SessionType::Remember { expires_at, .. } if *expires_at <= now_secs));
        let mut records: Vec<_> = next
            .iter()
            .filter(|(_, s)| matches!(s.session_type, SessionType::Remember { .. }))
            .map(|(h, s)| (*h, s.created_at))
            .collect();
        records.sort_by_key(|(_, created)| *created);
        while records.len() >= MAX_CONCURRENT_SESSIONS {
            let old = records.remove(0).0;
            next.retain(|h, s| *h != old && s.remember_hash != Some(old));
        }
        next.insert(
            hash,
            Session {
                created_at: authenticated_at,
                last_activity: now,
                session_type: SessionType::Remember {
                    expires_at: device
                        .as_ref()
                        .and_then(|d| d.expires_at)
                        .unwrap_or(u64::MAX)
                        .min(now_secs + REMEMBER_TTL),
                    device,
                },
                device_class,
                remember_hash: None,
            },
        );
        Self::save_durable(&next, &self.persist_path).await?;
        *sessions = next;
        Ok(token)
    }

    /// Validation and session creation share the revocation lock. A concurrent
    /// logout cannot be followed by a session minted from its revoked cookie.
    pub async fn restore_remembered_session(&self, token: &str) -> std::io::Result<Option<String>> {
        if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(None);
        }
        let hash = hash_token(token);
        let policy = self.policy().await;
        let mut sessions = self.sessions.write().await;
        if !self.remember_live(&sessions, &hash, &policy).await {
            return Ok(None);
        }
        let authenticated_at = sessions[&hash].created_at;
        let device_class = sessions[&hash].device_class;
        let fresh = fresh_session_token();
        let now = SystemTime::now();
        let mut next = sessions.clone();
        self.evict_if_over_limit(&mut next);
        next.insert(
            hash_token(&fresh),
            Session {
                created_at: authenticated_at,
                last_activity: now,
                session_type: SessionType::Full,
                device_class,
                remember_hash: Some(hash),
            },
        );
        Self::save_durable(&next, &self.persist_path).await?;
        *sessions = next;
        Ok(Some(fresh))
    }

    pub async fn load_or_create_remember_secret() -> std::io::Result<Vec<u8>> {
        let path = session_root()?.join("remember_secret");
        REMEMBER_SECRET
            .get_or_try_init(|| async move {
                tokio::task::spawn_blocking(move || secret_file::load_or_create(&path))
                    .await
                    .map_err(std::io::Error::other)?
            })
            .await
            .cloned()
    }
}

/// Mint a fresh 32-byte session token, hex-encoded.
///
/// KEY-05: the entropy source is named (`OsRng`) rather than inherited from a
/// dependency default, and the draw is inspected by the degenerate-entropy
/// predicate before it becomes a bearer credential.
///
/// **This aborts rather than returning on a degenerate draw, and that is
/// deliberate.** `create`, `create_pending` and `rotate` return a bare `String`,
/// and their callers live in `api/rpc/mod.rs` and `api/rpc/totp.rs` — files plan
/// 10-06 does not own; widening them to `Result` is an API change this plan is
/// explicitly not permitted to make. The only two behaviours available at this
/// seam are therefore "mint a predictable session token" and "refuse loudly",
/// and only the second is defensible: reaching this branch means the kernel
/// CSPRNG returned 32 bytes that are all-zero, all-identical or a ±1 counter,
/// i.e. the machine has no usable entropy and must not be issuing credentials at
/// all. It cannot be driven by attacker-supplied input — the predicate reads only
/// `OsRng` output — and the false-trip bound at 32 bytes is `3 · 2^−248`
/// (`docs/security/KEY-05-ENTROPY-ENFORCEMENT.md`).
fn fresh_session_token() -> String {
    let mut token_bytes = [0u8; 32];
    crate::entropy::draw_key_bytes(&mut rand::rngs::OsRng, &mut token_bytes).unwrap_or_else(|e| {
        panic!("refusing to mint a session token from degenerate entropy: {e} (KEY-05)")
    });
    hex::encode(token_bytes)
}

fn hash_token(token: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hasher.finalize().into()
}

#[cfg(test)]
mod remember_security_tests {
    use super::*;

    async fn reload(store: &SessionStore) -> SessionStore {
        SessionStore {
            sessions: Arc::new(RwLock::new(
                SessionStore::load_from_disk(&store.persist_path)
                    .await
                    .unwrap(),
            )),
            persist_path: store.persist_path.clone(),
            credential_transition: Arc::new(tokio::sync::Mutex::new(())),
            data_dir: store.data_dir.clone(),
        }
    }

    #[tokio::test]
    async fn remember_revocation_survives_restart_and_keeps_other_devices() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new_for_tests(dir.path().join("sessions.json"));
        let owner = store.create().await;
        let device_token = crate::device_tokens::create(dir.path(), "phone")
            .await
            .unwrap();
        let device = crate::device_tokens::verified_login_token(dir.path(), &device_token)
            .await
            .unwrap();
        let remember = store
            .create_remember_token(&owner, Some(device))
            .await
            .unwrap();
        let other = store.create().await;
        let other_remember = store.create_remember_token(&other, None).await.unwrap();
        assert_ne!(
            remember, other_remember,
            "same-second logins must have distinct credentials"
        );
        let persisted = std::fs::read_to_string(&store.persist_path).unwrap();
        assert!(!persisted.contains(&owner) && !persisted.contains(&remember));
        assert_eq!(
            std::fs::metadata(&store.persist_path).unwrap().mode() & 0o777,
            0o600
        );
        let store = reload(&store).await;
        let restored = store
            .restore_remembered_session(&remember)
            .await
            .unwrap()
            .unwrap();
        assert!(store.validate(&restored).await);
        store.revoke_device_sessions("phone").await.unwrap();
        assert!(!store.validate(&owner).await && !store.validate(&restored).await);
        let store = reload(&store).await;
        assert!(store
            .restore_remembered_session(&remember)
            .await
            .unwrap()
            .is_none());
        assert!(store
            .restore_remembered_session(&other_remember)
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn remembered_family_absolute_lifetime_survives_restore_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new_for_tests(dir.path().join("sessions.json"));
        crate::settings::session_policy::save(
            dir.path(),
            crate::settings::session_policy::SessionPolicy {
                idle_timeout_secs: 60,
                absolute_timeout_secs: Some(300),
                reauth_for_funds: true,
            },
        )
        .await
        .unwrap();
        let session = store.create().await;
        let remember = store.create_remember_token(&session, None).await.unwrap();
        let authenticated = SystemTime::now() - std::time::Duration::from_secs(240);
        {
            let mut entries = store.sessions.write().await;
            entries.get_mut(&hash_token(&remember)).unwrap().created_at = authenticated;
            entries.get_mut(&hash_token(&session)).unwrap().created_at = authenticated;
        }
        let restored = store
            .restore_remembered_session(&remember)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            store.sessions.read().await[&hash_token(&restored)].created_at,
            authenticated
        );
        assert!(reload(&store).await.validate(&restored).await);
        {
            let mut entries = store.sessions.write().await;
            entries.get_mut(&hash_token(&remember)).unwrap().created_at =
                SystemTime::now() - std::time::Duration::from_secs(301);
            SessionStore::save_durable(&entries, &store.persist_path)
                .await
                .unwrap();
        }
        assert!(!store.validate(&restored).await);
        assert!(store
            .restore_remembered_session(&remember)
            .await
            .unwrap()
            .is_none());
        let restarted = reload(&store).await;
        assert!(!restarted.validate(&restored).await);
        assert!(restarted
            .restore_remembered_session(&remember)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn replacement_and_expiry_of_device_token_revoke_session_family() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new_for_tests(dir.path().join("sessions.json"));
        let token = crate::device_tokens::create(dir.path(), "phone")
            .await
            .unwrap();
        let binding = crate::device_tokens::verified_login_token(dir.path(), &token)
            .await
            .unwrap();
        let session = store.create().await;
        let remember = store
            .create_remember_token(&session, Some(binding))
            .await
            .unwrap();
        assert!(store.validate(&session).await);
        crate::device_tokens::create(dir.path(), "phone")
            .await
            .unwrap();
        assert!(!store.validate(&session).await);
        assert!(reload(&store)
            .await
            .restore_remembered_session(&remember)
            .await
            .unwrap()
            .is_none());
        let token = crate::device_tokens::create(dir.path(), "phone")
            .await
            .unwrap();
        let binding = crate::device_tokens::verified_login_token(dir.path(), &token)
            .await
            .unwrap();
        let session = store.create().await;
        let remember = store
            .create_remember_token(&session, Some(binding))
            .await
            .unwrap();
        let path = dir.path().join("device-tokens.json");
        let mut devices: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        devices[0]["expires_at"] = serde_json::json!(1);
        std::fs::write(path, serde_json::to_vec(&devices).unwrap()).unwrap();
        assert!(!store.validate(&session).await);
        assert!(reload(&store)
            .await
            .restore_remembered_session(&remember)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn restart_honours_configured_idle_lifetime_and_kiosk_class() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new_for_tests(dir.path().join("sessions.json"));
        crate::settings::session_policy::save(
            dir.path(),
            crate::settings::session_policy::SessionPolicy {
                idle_timeout_secs: 3 * 86400,
                absolute_timeout_secs: Some(30 * 86400),
                reauth_for_funds: true,
            },
        )
        .await
        .unwrap();
        let browser = store.create().await;
        let kiosk = store.create().await;
        {
            let mut entries = store.sessions.write().await;
            entries
                .get_mut(&hash_token(&browser))
                .unwrap()
                .last_activity = SystemTime::now() - std::time::Duration::from_secs(2 * 86400);
            let kiosk = entries.get_mut(&hash_token(&kiosk)).unwrap();
            kiosk.device_class = crate::settings::session_policy::DeviceClass::Kiosk;
            kiosk.last_activity = SystemTime::now() - std::time::Duration::from_secs(4 * 86400);
            SessionStore::save_durable(&entries, &store.persist_path)
                .await
                .unwrap();
        }
        let restarted = reload(&store).await;
        assert!(restarted.validate(&browser).await);
        assert!(restarted.validate(&kiosk).await);
    }

    #[tokio::test]
    async fn expired_and_legacy_remember_credentials_are_not_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new_for_tests(dir.path().join("sessions.json"));
        let session = store.create().await;
        let remember = store.create_remember_token(&session, None).await.unwrap();
        let before = std::fs::read(&store.persist_path).unwrap();
        for bad in ["legacy-timestamp:legacy-signature", "", &"f".repeat(64)] {
            assert!(store
                .restore_remembered_session(bad)
                .await
                .unwrap()
                .is_none());
        }
        assert_eq!(before, std::fs::read(&store.persist_path).unwrap());
        if let SessionType::Remember { expires_at, .. } = &mut store
            .sessions
            .write()
            .await
            .get_mut(&hash_token(&remember))
            .unwrap()
            .session_type
        {
            *expires_at = 0;
        }
        assert!(store
            .restore_remembered_session(&remember)
            .await
            .unwrap()
            .is_none());
        assert!(!store.validate(&session).await);
    }

    #[tokio::test]
    async fn logout_racing_restoration_never_leaves_a_valid_session() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new_for_tests(dir.path().join("sessions.json"));
        let owner = store.create().await;
        let remember = store.create_remember_token(&owner, None).await.unwrap();
        let (revoked, restored) = tokio::join!(
            store.remove(&owner),
            store.restore_remembered_session(&remember)
        );
        revoked.unwrap();
        if let Some(restored) = restored.unwrap() {
            assert!(!store.validate(&restored).await);
        }
        assert!(store
            .restore_remembered_session(&remember)
            .await
            .unwrap()
            .is_none());
        assert!(reload(&store)
            .await
            .restore_remembered_session(&remember)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn corrupt_or_symlinked_session_storage_is_preserved_and_rejected() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.json");
        std::fs::write(&path, b"partial session file").unwrap();
        assert!(SessionStore::load_from_disk(&path).await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"partial session file");
        let link = dir.path().join("link");
        symlink(&path, &link).unwrap();
        assert!(SessionStore::load_from_disk(&link).await.is_err());
        assert!(SessionStore::save_durable(&HashMap::new(), &link)
            .await
            .is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"partial session file");
    }
}

/// Extract the session token from a Cookie header value.
pub fn extract_session_cookie(headers: &hyper::HeaderMap) -> Option<String> {
    headers
        .get("cookie")
        .and_then(|v| v.to_str().ok())
        .and_then(|cookies| {
            cookies.split(';').find_map(|c| {
                let c = c.trim();
                c.strip_prefix("session=").map(|v| v.to_string())
            })
        })
        .filter(|v| !v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unique suffix for a per-test temp file path.
    ///
    /// KEY-05 migrates test fixtures for the same reason it migrates production
    /// code: CI runs clippy with `--all-targets`, so a `rand::random()` left in a
    /// test is a build failure once the ban is live. This is not key material —
    /// it is a filename component — so it is drawn unguarded, and it names its
    /// source like everything else.
    fn uniq() -> u64 {
        rand::RngCore::next_u64(&mut rand::rngs::OsRng)
    }

    #[tokio::test]
    async fn test_session_create_and_validate() {
        let store = SessionStore::new_for_tests(
            std::env::temp_dir().join(format!("archipelago-sessions-test-{}.json", uniq())),
        );
        let token = store.create().await;

        assert!(store.validate(&token).await);
    }

    #[tokio::test]
    async fn test_session_invalid_token() {
        let store = SessionStore::new_for_tests(
            std::env::temp_dir().join(format!("archipelago-sessions-test-{}.json", uniq())),
        );
        assert!(!store.validate("nonexistent_token").await);
    }

    #[tokio::test]
    async fn test_session_remove() {
        let store = SessionStore::new_for_tests(
            std::env::temp_dir().join(format!("archipelago-sessions-test-{}.json", uniq())),
        );
        let token = store.create().await;

        assert!(store.validate(&token).await);
        store.remove(&token).await.unwrap();
        assert!(!store.validate(&token).await);
    }

    #[tokio::test]
    async fn is_pending_does_not_use_up_totp_attempts() {
        let store = SessionStore::new_for_tests(
            std::env::temp_dir().join(format!("archipelago-sessions-test-{}.json", uniq())),
        );
        let pending = store.create_pending(vec![1, 2, 3]).await;
        let full = store.create().await;
        for _ in 0..(MAX_TOTP_ATTEMPTS as usize * 3) {
            assert!(store.is_pending(&pending).await);
        }
        assert!(store.get_pending_secret(&pending).await.is_some());
        assert!(!store.is_pending(&full).await);
        assert!(!store.is_pending("not-a-session").await);
        let upgraded = store.upgrade_to_full(&pending).await.unwrap();
        assert!(!store.is_pending(&pending).await);
        assert!(!store.is_pending(&upgraded).await);
    }

    #[tokio::test]
    async fn test_pending_session_upgrade() {
        let store = SessionStore::new_for_tests(
            std::env::temp_dir().join(format!("archipelago-sessions-test-{}.json", uniq())),
        );
        let secret = vec![1, 2, 3, 4];
        let token = store.create_pending(secret.clone()).await;

        // Pending session should not validate as full
        assert!(!store.validate(&token).await);

        // Can get the TOTP secret
        let got = store.get_pending_secret(&token).await;
        assert_eq!(got, Some(secret));

        // Upgrade to full — returns a new rotated token
        let new_token = store.upgrade_to_full(&token).await;
        assert!(new_token.is_some());
        let new_token = new_token.unwrap();

        // Old token should be invalid (rotated)
        assert!(!store.validate(&token).await);
        // New token should be valid
        assert!(store.validate(&new_token).await);
    }

    #[tokio::test]
    async fn test_pending_session_max_attempts() {
        let store = SessionStore::new_for_tests(
            std::env::temp_dir().join(format!("archipelago-sessions-test-{}.json", uniq())),
        );
        let secret = vec![1, 2, 3];
        let token = store.create_pending(secret).await;

        // Exhaust MAX_TOTP_ATTEMPTS (5) + 1 to trigger removal
        for _ in 0..MAX_TOTP_ATTEMPTS {
            assert!(store.get_pending_secret(&token).await.is_some());
        }
        // 6th attempt should fail (session removed)
        assert!(store.get_pending_secret(&token).await.is_none());
    }

    #[tokio::test]
    async fn test_extract_session_cookie() {
        let mut headers = hyper::HeaderMap::new();
        headers.insert("cookie", "session=abc123; other=xyz".parse().unwrap());

        assert_eq!(extract_session_cookie(&headers), Some("abc123".to_string()));
    }

    #[tokio::test]
    async fn test_extract_session_cookie_missing() {
        let headers = hyper::HeaderMap::new();
        assert_eq!(extract_session_cookie(&headers), None);
    }

    #[tokio::test]
    async fn test_session_activity_updates_on_validate() {
        let store = SessionStore::new_for_tests(
            std::env::temp_dir().join(format!("archipelago-sessions-test-{}.json", uniq())),
        );
        let token = store.create().await;

        // First validation should succeed and touch last_activity
        assert!(store.validate(&token).await);

        // Still valid after another validation
        assert!(store.validate(&token).await);
    }

    #[tokio::test]
    async fn test_invalidate_all_except() {
        let store = SessionStore::new_for_tests(
            std::env::temp_dir().join(format!("archipelago-sessions-test-{}.json", uniq())),
        );
        let token1 = store.create().await;
        let token2 = store.create().await;
        let token3 = store.create().await;

        // Invalidate all except token2
        store.invalidate_all_except(&token2).await.unwrap();

        assert!(!store.validate(&token1).await);
        assert!(store.validate(&token2).await);
        assert!(!store.validate(&token3).await);
    }

    #[tokio::test]
    async fn test_session_rotate() {
        let store = SessionStore::new_for_tests(
            std::env::temp_dir().join(format!("archipelago-sessions-test-{}.json", uniq())),
        );
        let old_token = store.create().await;

        assert!(store.validate(&old_token).await);

        let new_token = store.rotate(&old_token).await.unwrap();

        // Old token should be invalid
        assert!(!store.validate(&old_token).await);
        // New token should be valid
        assert!(store.validate(&new_token).await);
    }

    #[tokio::test]
    async fn test_max_concurrent_sessions() {
        let store = SessionStore::new_for_tests(
            std::env::temp_dir().join(format!("archipelago-sessions-test-{}.json", uniq())),
        );
        let mut tokens = Vec::new();

        // Create MAX_CONCURRENT_SESSIONS sessions
        for _ in 0..MAX_CONCURRENT_SESSIONS {
            tokens.push(store.create().await);
        }

        // All should be valid
        for token in &tokens {
            assert!(store.validate(token).await);
        }

        // Creating one more should evict the oldest
        let new_token = store.create().await;
        assert!(store.validate(&new_token).await);

        // The first token (oldest) should have been evicted
        assert!(!store.validate(&tokens[0]).await);

        // The rest should still be valid
        for token in &tokens[1..] {
            assert!(store.validate(token).await);
        }
    }

    #[tokio::test]
    async fn test_active_session_count() {
        let store = SessionStore::new_for_tests(
            std::env::temp_dir().join(format!("archipelago-sessions-test-{}.json", uniq())),
        );
        assert_eq!(store.active_session_count().await, 0);

        let token1 = store.create().await;
        assert_eq!(store.active_session_count().await, 1);

        let _token2 = store.create().await;
        assert_eq!(store.active_session_count().await, 2);

        store.remove(&token1).await.unwrap();
        assert_eq!(store.active_session_count().await, 1);
    }

    #[tokio::test]
    async fn test_cleanup_expired_removes_stale() {
        let store = SessionStore::new_for_tests(
            std::env::temp_dir().join(format!("archipelago-sessions-test-{}.json", uniq())),
        );
        let token = store.create().await;

        assert!(store.validate(&token).await);
        assert_eq!(store.active_session_count().await, 1);

        // Cleanup shouldn't remove active sessions
        store.cleanup_expired().await;
        assert_eq!(store.active_session_count().await, 1);
    }

    #[tokio::test]
    async fn test_rotate_preserves_session_count() {
        let store = SessionStore::new_for_tests(
            std::env::temp_dir().join(format!("archipelago-sessions-test-{}.json", uniq())),
        );
        let token = store.create().await;
        assert_eq!(store.active_session_count().await, 1);

        let new_token = store.rotate(&token).await.unwrap();
        assert_eq!(store.active_session_count().await, 1);
        assert!(store.validate(&new_token).await);
    }
}
