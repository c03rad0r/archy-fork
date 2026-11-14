// Authentication module for Archipelago
// Handles user setup, onboarding, and login

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tokio::fs;

use crate::totp::TotpData;

/// User role for multi-user RBAC (Year 3 feature).
/// - Admin: full access to all operations
/// - Viewer: read-only dashboard, container status, monitoring
/// - AppUser: access specific apps, no system configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum UserRole {
    #[default]
    Admin,
    Viewer,
    AppUser,
}

impl UserRole {
    /// Check if this role allows a given RPC method.
    pub fn can_access(&self, method: &str) -> bool {
        match self {
            UserRole::Admin => true,
            UserRole::Viewer => {
                // Read-only system methods (explicit allowlist — NOT prefix "system."
                // which would grant access to system.factory-reset, system.shutdown, etc.)
                method == "system.stats"
                    || method == "system.processes"
                    || method == "system.temperature"
                    || method == "system.disk-status"
                    || method == "system.detect-usb-devices"
                    || method == "node.did"
                    || method == "node.tor-address"
                    || method == "node.nostr-pubkey"
                    || method.starts_with("federation.list")
                    || method.starts_with("dwn.status")
                    || method.starts_with("dwn.list")
                    || method.starts_with("dwn.query")
                    || method.starts_with("identity.list")
                    || method.starts_with("identity.get")
                    || method.starts_with("backup.list")
                    || method == "container-list"
                    || method == "container-status"
                    || method == "container-health"
                    || method == "health"
                    || method == "auth.logout"
            }
            UserRole::AppUser => {
                // App access + basic read
                method.starts_with("system.stats")
                    || method == "node.did"
                    || method == "container-list"
                    || method == "container-status"
                    || method == "health"
                    || method == "auth.logout"
                    || method == "auth.changePassword"
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OnboardingState {
    complete: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub password_hash: String,
    pub setup_complete: bool,
    pub onboarding_complete: bool,
    #[serde(default)]
    pub totp: Option<TotpData>,
    /// User role for RBAC (defaults to Admin for backward compatibility)
    #[serde(default)]
    pub role: UserRole,
    /// Linked signers that may log in to the dashboard. The password always
    /// works as well; these never replace it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub login_signers: Vec<LoginSigner>,
}

/// The most login signers a node takes.
pub const MAX_LOGIN_SIGNERS: usize = 5;
/// The refusal for one more. Starts with "Already exists" so it reaches the
/// dashboard.
pub(crate) const LOGIN_SIGNERS_FULL: &str =
    "Already exists: 5 signers are enrolled for login, the most a node takes; remove one first";

/// A linked identity enrolled to log in to the dashboard through its signer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginSigner {
    pub identity_id: String,
    /// The identity's Nostr key (hex), which signs the login challenge.
    pub pubkey: String,
    pub added_at: String,
}

/// Held across every read-modify-write of user.json, so two writers (say
/// two enrolments finishing together, or an enrolment and a removal) cannot
/// interleave and lose or resurrect a change. Process-wide rather than per
/// [`AuthManager`], because handles are cloned and some are made afresh for
/// the same data dir. Never held while calling another method that takes it.
static USER_WRITE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Cloneable: it holds only the data dir, and the app gate needs its own
/// handle to verify passwords on a different port from the JSON-RPC path.
#[derive(Clone)]
pub struct AuthManager {
    data_dir: PathBuf,
}

pub struct ChangePasswordOutcome {
    pub ssh_updated: bool,
    pub ssh_error: Option<String>,
}

impl AuthManager {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    /// Installer handoff: a verifier exists before the web account is claimed.
    /// It never contains the password or grants a session on its own.
    pub fn installer_password_pending(&self) -> bool {
        self.data_dir.join("installer-password.json").is_file()
    }

    pub fn stage_installer_password(&self, password: &str) -> Result<()> {
        anyhow::ensure!(
            password.len() >= 12,
            "Password must be at least 12 characters"
        );
        anyhow::ensure!(!self.data_dir.join("user.json").exists(), "Already set up");
        let path = self.data_dir.join("installer-password.json");
        let hash = argon2id_hash(password)?;
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(path)?;
        file.write_all(hash.as_bytes())?;
        file.sync_all()?;
        Ok(())
    }

    pub async fn claim_installer_password(&self, password: &str) -> Result<()> {
        anyhow::ensure!(
            self.installer_password_pending(),
            "Not supported: no installer password is pending"
        );
        let path = self.data_dir.join("installer-password.json");
        let hash = fs::read_to_string(&path).await?;
        anyhow::ensure!(argon2id_verify(password, &hash), "Password is incorrect");
        self.setup_user(password).await?;
        fs::remove_file(path).await?;
        Ok(())
    }

    pub async fn is_setup(&self) -> Result<bool> {
        let user_file = self.data_dir.join("user.json");
        Ok(user_file.exists())
    }

    pub async fn get_user(&self) -> Result<Option<User>> {
        let user_file = self.data_dir.join("user.json");
        if !user_file.exists() {
            return Ok(None);
        }

        let content = fs::read_to_string(&user_file).await?;
        let user: User = serde_json::from_str(&content)?;
        Ok(Some(user))
    }

    pub async fn setup_user(&self, password: &str) -> Result<()> {
        anyhow::ensure!(
            password != "archipelago",
            "Choose a password other than the old image default"
        );
        let password_hash = argon2id_hash(password)?;
        let _write = USER_WRITE.lock().await;
        anyhow::ensure!(
            !self.is_setup().await?,
            "Already set up. Use auth.changePassword to change."
        );

        // If onboarding was already completed (before setup), preserve that
        let onboarding_complete = self.is_onboarding_complete().await?;

        let user = User {
            password_hash,
            setup_complete: true,
            onboarding_complete,
            totp: None,
            role: UserRole::default(),
            login_signers: Vec::new(),
        };

        let user_file = self.data_dir.join("user.json");
        let content = serde_json::to_vec_pretty(&user)?;
        // A second setup or a symlink must never overwrite an owner account.
        // Readers see either no account or the complete private file.
        let mut staged = tempfile::NamedTempFile::new_in(&self.data_dir)?;
        std::io::Write::write_all(&mut staged, &content)?;
        staged.as_file().sync_all()?;
        staged.persist_noclobber(&user_file).map_err(|e| e.error)?;
        std::fs::File::open(&self.data_dir)?.sync_all()?;

        Ok(())
    }

    pub async fn complete_onboarding(&self) -> Result<()> {
        // Persist to onboarding.json (works even before user/setup exists)
        let onboarding_file = self.data_dir.join("onboarding.json");
        let state = OnboardingState { complete: true };
        fs::write(&onboarding_file, serde_json::to_string_pretty(&state)?).await?;
        // Also update user.json if it exists (keeps them in sync)
        let _write = USER_WRITE.lock().await;
        if let Some(mut user) = self.get_user().await? {
            user.onboarding_complete = true;
            self.write_user_atomically(&user).await?;
        }
        Ok(())
    }

    /// Reset onboarding state so the user can go through onboarding again (dev/testing).
    pub async fn reset_onboarding(&self) -> Result<()> {
        let onboarding_file = self.data_dir.join("onboarding.json");
        let state = OnboardingState { complete: false };
        fs::write(&onboarding_file, serde_json::to_string_pretty(&state)?).await?;
        let _write = USER_WRITE.lock().await;
        if let Some(mut user) = self.get_user().await? {
            user.onboarding_complete = false;
            self.write_user_atomically(&user).await?;
        }
        Ok(())
    }

    pub async fn is_onboarding_complete(&self) -> Result<bool> {
        // Check onboarding.json first (persisted before user setup)
        let onboarding_file = self.data_dir.join("onboarding.json");
        if onboarding_file.exists() {
            let content = fs::read_to_string(&onboarding_file).await?;
            if let Ok(state) = serde_json::from_str::<OnboardingState>(&content) {
                if state.complete {
                    return Ok(true);
                }
            }
        }
        // Fallback: user.json. A node that has a password set AND
        // setup_complete=true has been through onboarding by
        // definition — you can't reach the password-set step any
        // other way. The separate `onboarding_complete` flag can drift
        // out of sync (e.g. the completion RPC never reached disk, or
        // the node was seeded from a backup pre-dating the flag), so
        // auto-heal by inferring from setup_complete + password_hash.
        // Without this, a fully-onboarded node whose `onboarding_complete`
        // is stuck false will force its user back through the intro
        // wizard on every cleared browser cache.
        if let Some(u) = self.get_user().await? {
            if u.onboarding_complete {
                return Ok(true);
            }
            if u.setup_complete && !u.password_hash.is_empty() {
                // Persist the healed state so subsequent calls skip this
                // inference. Ignore write errors — returning true is
                // still correct even if we can't persist.
                let healed = OnboardingState { complete: true };
                if let Ok(json) = serde_json::to_string_pretty(&healed) {
                    let _ = fs::write(&onboarding_file, json).await;
                }
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Check if 2FA is enabled for the user.
    pub async fn is_totp_enabled(&self) -> Result<bool> {
        Ok(self
            .get_user()
            .await?
            .map(|u| u.totp.is_some())
            .unwrap_or(false))
    }

    /// Get the TOTP data (if 2FA is enabled).
    pub async fn get_totp_data(&self) -> Result<Option<TotpData>> {
        Ok(self.get_user().await?.and_then(|u| u.totp))
    }

    /// Save TOTP data to user.json (enable 2FA).
    pub async fn save_totp(&self, totp_data: TotpData) -> Result<()> {
        let _write = USER_WRITE.lock().await;
        let mut user = self
            .get_user()
            .await?
            .ok_or_else(|| anyhow::anyhow!("User not set up"))?;
        user.totp = Some(totp_data);
        self.write_user_atomically(&user).await
    }

    /// Remove TOTP data from user.json (disable 2FA).
    pub async fn remove_totp(&self) -> Result<()> {
        let _write = USER_WRITE.lock().await;
        let mut user = self
            .get_user()
            .await?
            .ok_or_else(|| anyhow::anyhow!("User not set up"))?;
        user.totp = None;
        self.write_user_atomically(&user).await
    }

    /// Update TOTP data in place (e.g. after consuming a backup code or recording a used step).
    pub async fn update_totp(&self, totp_data: TotpData) -> Result<()> {
        self.save_totp(totp_data).await
    }

    /// Fresh password/TOTP proof with replay consumption serialized against
    /// password and TOTP configuration changes. Never accept device tokens or
    /// ignore a persistence failure. No TOTP enrollment means password-only.
    pub async fn consume_totp_code(&self, password: &str, code: &str) -> Result<()> {
        let _write = USER_WRITE.lock().await;
        let mut user = self
            .get_user()
            .await?
            .ok_or_else(|| anyhow::anyhow!("Unauthorized: user unavailable"))?;
        let password_valid = if user.password_hash.starts_with("$2") {
            bcrypt::verify(password, &user.password_hash)?
        } else {
            argon2id_verify(password, &user.password_hash)
        };
        anyhow::ensure!(password_valid, "Incorrect password");
        let Some(data) = user.totp.as_mut() else {
            return Ok(());
        };
        anyhow::ensure!(!code.is_empty(), "A 2FA code is required");
        let secret = zeroize::Zeroizing::new(crate::totp::decrypt_secret(data, password)?);
        let step = crate::totp::verify_code(&secret, code, &data.used_steps)?
            .ok_or_else(|| anyhow::anyhow!("Invalid 2FA code"))?;
        data.used_steps.push(step);
        data.used_steps.retain(|previous| *previous >= step - 10);
        self.write_user_atomically(&user).await
    }

    /// Consume a pending-login TOTP proof against the current record. The
    /// caller's expected configuration prevents a stale verification from
    /// replacing a newly enrolled/rekeyed TOTP record.
    pub async fn consume_totp_secret(
        &self,
        secret: &[u8],
        code: &str,
        expected: &TotpData,
    ) -> Result<()> {
        let _write = USER_WRITE.lock().await;
        let mut user = self
            .get_user()
            .await?
            .ok_or_else(|| anyhow::anyhow!("Unauthorized: user unavailable"))?;
        let data = user
            .totp
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("2FA is not enabled"))?;
        ensure_same_totp_config(data, expected)?;
        let step = crate::totp::verify_code(secret, code, &data.used_steps)?
            .ok_or_else(|| anyhow::anyhow!("Invalid code. Please try again."))?;
        data.used_steps.push(step);
        data.used_steps.retain(|previous| *previous >= step - 10);
        self.write_user_atomically(&user).await
    }

    /// Atomically consume a backup code without overwriting concurrent replay
    /// counters or a newer TOTP configuration. Returns remaining code count.
    pub async fn consume_backup_code(&self, code: &str, expected: &TotpData) -> Result<usize> {
        let _write = USER_WRITE.lock().await;
        let mut user = self
            .get_user()
            .await?
            .ok_or_else(|| anyhow::anyhow!("Unauthorized: user unavailable"))?;
        let data = user
            .totp
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("2FA is not enabled"))?;
        ensure_same_totp_config(data, expected)?;
        let index = crate::totp::verify_backup_code(&data.backup_codes, code)?
            .ok_or_else(|| anyhow::anyhow!("Invalid backup code"))?;
        data.backup_codes.remove(index);
        let remaining = data.backup_codes.len();
        self.write_user_atomically(&user).await?;
        Ok(remaining)
    }

    /// Linked signers enrolled for login, first enrolled first.
    pub async fn login_signers(&self) -> Result<Vec<LoginSigner>> {
        Ok(self
            .get_user()
            .await?
            .map(|u| u.login_signers)
            .unwrap_or_default())
    }

    /// Enrol a login signer, at most [`MAX_LOGIN_SIGNERS`] of them, each
    /// identity once. Any one of them logs the owner in.
    pub async fn add_login_signer(&self, signer: LoginSigner) -> Result<()> {
        let _write = USER_WRITE.lock().await;
        let mut user = self
            .get_user()
            .await?
            .ok_or_else(|| anyhow::anyhow!("User not set up"))?;
        if user
            .login_signers
            .iter()
            .any(|s| s.identity_id == signer.identity_id)
        {
            anyhow::bail!("Already exists: this identity is already enrolled for login");
        }
        if user.login_signers.len() >= MAX_LOGIN_SIGNERS {
            anyhow::bail!(LOGIN_SIGNERS_FULL);
        }
        user.login_signers.push(signer);
        self.write_user_atomically(&user).await
    }

    /// Remove an identity's login enrolment, if it has one. Password login
    /// is untouched. Returns whether there was one.
    pub async fn remove_login_signer(&self, identity_id: &str) -> Result<bool> {
        let _write = USER_WRITE.lock().await;
        let Some(mut user) = self.get_user().await? else {
            return Ok(false);
        };
        let before = user.login_signers.len();
        user.login_signers.retain(|s| s.identity_id != identity_id);
        if user.login_signers.len() == before {
            return Ok(false);
        }
        self.write_user_atomically(&user).await?;
        Ok(true)
    }

    /// Replace user.json through a synced temporary file, so a crash
    /// mid-write cannot leave it truncated and lock the owner out. The new
    /// file keeps the old one's permissions (it holds the password hash),
    /// and is created owner-only when there was none.
    async fn write_user_atomically(&self, user: &User) -> Result<()> {
        let path = self.data_dir.join("user.json");
        let tmp = path.with_extension("json.tmp");
        let _ = fs::remove_file(&tmp).await;
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(&tmp).await?;
        tokio::io::AsyncWriteExt::write_all(
            &mut file,
            serde_json::to_string_pretty(user)?.as_bytes(),
        )
        .await?;
        if let Ok(existing) = fs::metadata(&path).await {
            fs::set_permissions(&tmp, existing.permissions()).await?;
        }
        file.sync_all().await?;
        drop(file);
        fs::rename(&tmp, &path).await?;
        fs::File::open(&self.data_dir).await?.sync_all().await?;
        Ok(())
    }

    pub async fn verify_password(&self, password: &str) -> Result<bool> {
        if let Some(user) = self.get_user().await? {
            // Detect hash format and verify accordingly
            if user.password_hash.starts_with("$2") {
                // Legacy bcrypt hash — verify then auto-upgrade to Argon2id
                let valid = bcrypt::verify(password, &user.password_hash)?;
                if valid {
                    // Transparent upgrade: re-hash with Argon2id on successful login
                    let new_hash = argon2id_hash(password)?;
                    let _write = USER_WRITE.lock().await;
                    // Re-read under the lock, keeping any change made since,
                    // and only upgrade the hash that was checked.
                    if let Some(mut upgraded) = self.get_user().await? {
                        if upgraded.password_hash == user.password_hash {
                            upgraded.password_hash = new_hash;
                            self.write_user_atomically(&upgraded).await?;
                            tracing::info!("Upgraded password hash from bcrypt to Argon2id");
                        }
                    }
                }
                Ok(valid)
            } else {
                // Argon2id hash (PHC string format: $argon2id$...)
                Ok(argon2id_verify(password, &user.password_hash))
            }
        } else {
            Ok(false)
        }
    }

    /// Change password: verify current, validate new, update user.json and optionally SSH.
    /// New password must be 12+ chars with upper, lower, digit, and special character.
    pub async fn change_password(
        &self,
        current_password: &str,
        new_password: &str,
        also_change_ssh: bool,
    ) -> Result<ChangePasswordOutcome> {
        if !self.verify_password(current_password).await? {
            anyhow::bail!("Current password is incorrect");
        }

        validate_password_strength(new_password)?;

        let password_hash = argon2id_hash(new_password)?;

        let write = USER_WRITE.lock().await;
        let mut user = self
            .get_user()
            .await?
            .ok_or_else(|| anyhow::anyhow!("User not set up"))?;

        user.password_hash = password_hash;

        // Re-encrypt TOTP MEK under new password if 2FA is enabled
        if let Some(ref totp_data) = user.totp {
            let rekeyed = crate::totp::rekey(totp_data, current_password, new_password)?;
            user.totp = Some(rekeyed);
        }

        self.write_user_atomically(&user).await?;
        // Not held across the SSH password change.
        drop(write);

        let mut outcome = ChangePasswordOutcome {
            ssh_updated: false,
            ssh_error: None,
        };
        if also_change_ssh {
            match change_ssh_password(new_password).await {
                Ok(()) => outcome.ssh_updated = true,
                Err(e) => {
                    tracing::warn!("Web password changed but SSH password update failed: {}", e);
                    outcome.ssh_error = Some(e.to_string());
                }
            }
        }

        Ok(outcome)
    }
}

/// Validate password strength: 12+ chars, upper, lower, digit, special.
pub(crate) fn ensure_same_totp_config(current: &TotpData, expected: &TotpData) -> Result<()> {
    anyhow::ensure!(
        current.kek_salt == expected.kek_salt
            && current.mek_nonce == expected.mek_nonce
            && current.encrypted_mek == expected.encrypted_mek
            && current.secret_nonce == expected.secret_nonce
            && current.encrypted_secret == expected.encrypted_secret,
        "Session security configuration changed; please sign in again"
    );
    Ok(())
}

fn validate_password_strength(password: &str) -> Result<()> {
    if password.len() < 12 {
        anyhow::bail!("Password must be at least 12 characters");
    }
    if !password.chars().any(|c| c.is_ascii_uppercase()) {
        anyhow::bail!("Password must contain at least one uppercase letter");
    }
    if !password.chars().any(|c| c.is_ascii_lowercase()) {
        anyhow::bail!("Password must contain at least one lowercase letter");
    }
    if !password.chars().any(|c| c.is_ascii_digit()) {
        anyhow::bail!("Password must contain at least one digit");
    }
    if !password.chars().any(|c| !c.is_ascii_alphanumeric()) {
        anyhow::bail!("Password must contain at least one special character (!@#$%^&* etc.)");
    }
    Ok(())
}

/// Change the archipelago user's SSH/login password.
/// Uses usermod + openssl to bypass PAM (avoids "Authentication token manipulation" errors).
/// Uses absolute paths (/usr/bin/openssl, /usr/sbin/usermod) for systemd's minimal PATH.
pub(crate) async fn change_ssh_password(new_password: &str) -> Result<()> {
    anyhow::ensure!(
        new_password != "archipelago",
        "Choose a password other than the old image default"
    );
    anyhow::ensure!(
        !new_password.bytes().any(|b| matches!(b, 0 | b'\n' | b'\r')),
        "SSH passwords cannot contain line breaks or NUL"
    );
    let ssh_user = match std::env::var("ARCHIPELAGO_SSH_USER") {
        Ok(user) => user,
        Err(_) => crate::host_access::login::selected_login_account()?,
    };

    // Generate crypt hash via openssl (SHA-512, compatible with /etc/shadow)
    // Use /usr/bin/openssl - systemd services often have minimal PATH
    let mut hash_child = tokio::process::Command::new("/usr/bin/openssl")
        .args(["passwd", "-6", "-stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| anyhow::anyhow!("Failed to run openssl: {}. Is openssl installed?", e))?;

    {
        use tokio::io::AsyncWriteExt;
        let mut stdin = hash_child
            .stdin
            .take()
            .ok_or_else(|| anyhow::anyhow!("Failed to open openssl stdin"))?;
        stdin.write_all(new_password.as_bytes()).await?;
        stdin.flush().await?;
    }

    let hash_result = hash_child.wait_with_output().await?;
    if !hash_result.status.success() {
        let stderr = String::from_utf8_lossy(&hash_result.stderr);
        anyhow::bail!("openssl passwd failed: {}", stderr);
    }
    let raw_hash = zeroize::Zeroizing::new(String::from_utf8(hash_result.stdout)?);
    let hash = zeroize::Zeroizing::new(raw_hash.trim().to_string());
    if hash.is_empty() {
        anyhow::bail!("openssl passwd produced empty hash");
    }

    if crate::host_access::installed() {
        let hash = crate::host_access::login::PasswordHash::try_from(hash.to_string())?;
        crate::host_access::set_login_password(hash).await?;
        tracing::info!("SSH password updated through host owner");
        return Ok(());
    }

    // usermod -p writes directly to /etc/shadow, bypassing PAM
    // Use /usr/sbin/usermod - not always in systemd's PATH
    let status = tokio::process::Command::new("/usr/bin/sudo")
        .args(["-n", "/usr/sbin/usermod", "-p", hash.as_str(), &ssh_user])
        .output()
        .await?;

    if !status.status.success() {
        let stderr = String::from_utf8_lossy(&status.stderr);
        anyhow::bail!("sudo usermod failed: {}", stderr);
    }

    tracing::info!("SSH password updated for user {}", ssh_user);
    Ok(())
}

/// Hash a password with Argon2id (memory-hard, GPU/ASIC resistant).
/// Uses PHC string format ($argon2id$v=19$m=65536,t=3,p=4$...) for self-describing storage.
fn argon2id_hash(password: &str) -> Result<String> {
    use argon2::password_hash::SaltString;
    use argon2::{Argon2, Params, PasswordHasher};
    use rand::rngs::OsRng;

    let salt = SaltString::generate(&mut OsRng);
    let params = Params::new(65536, 3, 4, Some(32))
        .map_err(|e| anyhow::anyhow!("Invalid Argon2 params: {}", e))?;
    let hasher = Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let hash = hasher
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("Argon2id hash failed: {}", e))?;
    Ok(hash.to_string())
}

/// Verify a password against an Argon2id PHC string hash.
fn argon2id_verify(password: &str, hash: &str) -> bool {
    use argon2::password_hash::PasswordHash;
    use argon2::{Argon2, PasswordVerifier};

    let parsed = match PasswordHash::new(hash) {
        Ok(h) => h,
        Err(_) => return false,
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn installer_password_claim_requires_the_chosen_password_once() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthManager::new(dir.path().into());
        auth.stage_installer_password("Unique-Owner-123!").unwrap();
        assert!(auth.installer_password_pending());
        assert!(!auth.is_setup().await.unwrap());
        assert!(auth
            .claim_installer_password("wrong-password")
            .await
            .is_err());
        assert!(!auth.is_setup().await.unwrap());
        auth.claim_installer_password("Unique-Owner-123!")
            .await
            .unwrap();
        assert!(!auth.installer_password_pending());
        assert!(auth.verify_password("Unique-Owner-123!").await.unwrap());
        assert!(auth
            .claim_installer_password("Unique-Owner-123!")
            .await
            .is_err());
    }

    /// An already-open descriptor must keep the complete old account after
    /// replacement. A truncate/write update would modify these same bytes,
    /// reproducing what concurrent password/TOTP readers could observe.
    fn retained_user(dir: &std::path::Path) -> (std::fs::File, Vec<u8>) {
        let path = dir.join("user.json");
        (
            std::fs::File::open(&path).unwrap(),
            std::fs::read(path).unwrap(),
        )
    }

    fn assert_user_replaced(
        dir: &std::path::Path,
        (mut retained, expected): (std::fs::File, Vec<u8>),
    ) {
        use std::io::Read;
        use std::os::unix::fs::PermissionsExt;
        let mut original = Vec::new();
        retained.read_to_end(&mut original).unwrap();
        assert_eq!(original, expected, "account was modified in place");
        let path = dir.join("user.json");
        let current = std::fs::read(&path).unwrap();
        assert_ne!(current, expected, "account change was not committed");
        serde_json::from_slice::<User>(&current).unwrap();
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o077,
            0
        );
    }

    #[tokio::test]
    async fn all_account_mutations_replace_complete_records_without_changing_open_readers() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthManager::new(dir.path().to_owned());
        let password = "Original-Password123!";
        auth.setup_user(password).await.unwrap();
        auth.add_login_signer(login_signer("preserved"))
            .await
            .unwrap();
        let totp = crate::totp::setup(password).unwrap().totp_data;
        for operation in ["complete", "reset", "enable", "disable", "password"] {
            let retained = retained_user(dir.path());
            match operation {
                "complete" => auth.complete_onboarding().await.unwrap(),
                "reset" => auth.reset_onboarding().await.unwrap(),
                "enable" => auth.save_totp(totp.clone()).await.unwrap(),
                "disable" => auth.remove_totp().await.unwrap(),
                "password" => {
                    auth.change_password(password, "Changed-Password123!", false)
                        .await
                        .unwrap();
                }
                _ => unreachable!(),
            }
            assert_user_replaced(dir.path(), retained);
            assert_eq!(
                auth.login_signers().await.unwrap(),
                vec![login_signer("preserved")]
            );
        }
        assert!(auth.verify_password("Changed-Password123!").await.unwrap());
        assert!(!auth.verify_password(password).await.unwrap());
    }

    #[tokio::test]
    async fn failed_account_staging_preserves_password_totp_and_signers() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthManager::new(dir.path().to_owned());
        let password = "Original-Password123!";
        auth.setup_user(password).await.unwrap();
        auth.add_login_signer(login_signer("preserved"))
            .await
            .unwrap();
        let totp = crate::totp::setup(password).unwrap().totp_data;
        auth.save_totp(totp.clone()).await.unwrap();
        let original = std::fs::read(dir.path().join("user.json")).unwrap();
        // A directory at the staging path deterministically refuses creation,
        // even when tests run as root. Its contents must also be preserved.
        let blocked = dir.path().join("user.json.tmp");
        std::fs::create_dir(&blocked).unwrap();
        std::fs::write(blocked.join("preserve"), b"fixture").unwrap();
        for operation in ["complete", "reset", "enable", "disable", "password"] {
            let result = match operation {
                "complete" => auth.complete_onboarding().await,
                "reset" => auth.reset_onboarding().await,
                "enable" => auth.save_totp(totp.clone()).await,
                "disable" => auth.remove_totp().await,
                "password" => auth
                    .change_password(password, "Changed-Password123!", false)
                    .await
                    .map(|_| ()),
                _ => unreachable!(),
            };
            assert!(
                result.is_err(),
                "{operation} reported success despite storage failure"
            );
            assert_eq!(
                std::fs::read(dir.path().join("user.json")).unwrap(),
                original
            );
            assert_eq!(std::fs::read(blocked.join("preserve")).unwrap(), b"fixture");
        }
        assert!(auth.verify_password(password).await.unwrap());
        assert!(!auth.verify_password("Changed-Password123!").await.unwrap());
    }

    #[tokio::test]
    async fn legacy_password_upgrade_is_atomic_and_preserves_record_on_staging_failure() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthManager::new(dir.path().to_owned());
        let password = "Original-Password123!";
        auth.setup_user(password).await.unwrap();
        let mut legacy = auth.get_user().await.unwrap().unwrap();
        legacy.password_hash = bcrypt::hash(password, 4).unwrap();
        let path = dir.path().join("user.json");
        std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let retained = retained_user(dir.path());
        let original = std::fs::read(&path).unwrap();
        let blocked = dir.path().join("user.json.tmp");
        std::fs::create_dir(&blocked).unwrap();
        assert!(auth.verify_password(password).await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        std::fs::remove_dir(blocked).unwrap();
        assert!(auth.verify_password(password).await.unwrap());
        assert_user_replaced(dir.path(), retained);
        assert!(auth
            .get_user()
            .await
            .unwrap()
            .unwrap()
            .password_hash
            .starts_with("$argon2id$"));
    }

    #[tokio::test]
    async fn fresh_totp_proof_requires_password_and_atomically_consumes_code() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthManager::new(dir.path().to_path_buf());
        let password = "fixture-password";
        auth.setup_user(password).await.unwrap();
        let setup = crate::totp::setup(password).unwrap();
        let expected = setup.totp_data.clone();
        let backup = setup.backup_codes[0].clone();
        let secret = crate::totp::decrypt_secret(&setup.totp_data, password).unwrap();
        auth.save_totp(setup.totp_data).await.unwrap();
        let verifier = totp_rs::TOTP::new(
            totp_rs::Algorithm::SHA1,
            6,
            1,
            30,
            secret.clone(),
            None,
            String::new(),
        )
        .unwrap();
        let code = verifier.generate_current().unwrap();
        assert!(auth.consume_totp_code(password, "").await.is_err());
        assert!(auth
            .consume_totp_code("wrong-password", &code)
            .await
            .is_err());
        let (one, two) = tokio::join!(
            auth.consume_totp_code(password, &code),
            auth.consume_totp_secret(&secret, &code, &expected)
        );
        assert_ne!(one.is_ok(), two.is_ok());
        assert_eq!(
            auth.get_totp_data()
                .await
                .unwrap()
                .unwrap()
                .used_steps
                .len(),
            1
        );
        let (one, two) = tokio::join!(
            auth.consume_backup_code(&backup, &expected),
            auth.consume_backup_code(&backup, &expected)
        );
        assert_ne!(one.is_ok(), two.is_ok());
        let saved = auth.get_totp_data().await.unwrap().unwrap();
        assert_eq!(saved.used_steps.len(), 1);
        assert_eq!(saved.backup_codes.len(), 7);
        let mut stale = expected;
        stale.encrypted_secret = "stale configuration".into();
        assert!(auth
            .consume_totp_secret(&secret, &code, &stale)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn test_setup_user_and_verify_password() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthManager::new(dir.path().to_path_buf());

        assert!(!auth.is_setup().await.unwrap());

        auth.setup_user("password123").await.unwrap();

        assert!(auth.is_setup().await.unwrap());
        assert!(auth.verify_password("password123").await.unwrap());
        assert!(!auth.verify_password("wrong").await.unwrap());
    }

    #[tokio::test]
    async fn setup_password_rejects_image_default_and_cannot_replace_owner() {
        let directory = tempfile::tempdir().unwrap();
        let auth = AuthManager::new(directory.path().to_owned());
        assert!(auth.setup_user("archipelago").await.is_err());
        assert!(!auth.is_setup().await.unwrap());
        let (first, second) = tokio::join!(
            auth.setup_user("first password"),
            auth.setup_user("second password")
        );
        assert_ne!(first.is_ok(), second.is_ok());
        let expected = if first.is_ok() {
            "first password"
        } else {
            "second password"
        };
        assert!(auth.verify_password(expected).await.unwrap());
        let before = std::fs::read(directory.path().join("user.json")).unwrap();
        assert!(auth.setup_user("third password").await.is_err());
        assert_eq!(
            std::fs::read(directory.path().join("user.json")).unwrap(),
            before
        );
    }

    fn login_signer(identity_id: &str) -> LoginSigner {
        LoginSigner {
            identity_id: identity_id.to_string(),
            pubkey: "ab".repeat(32),
            added_at: "2026-10-03T00:00:00Z".to_string(),
        }
    }

    #[tokio::test]
    async fn login_signers_are_kept_beside_the_password() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthManager::new(dir.path().to_path_buf());
        auth.setup_user("password123").await.unwrap();
        assert!(auth.login_signers().await.unwrap().is_empty());

        auth.add_login_signer(login_signer("a")).await.unwrap();
        assert_eq!(auth.login_signers().await.unwrap(), vec![login_signer("a")]);
        // No duplicates.
        let again = auth.add_login_signer(login_signer("a")).await.unwrap_err();
        assert!(again.to_string().starts_with("Already exists"), "{again}");
        assert!(again.to_string().contains("this identity"), "{again}");

        // Written in full, with no temporary file left behind, and with the
        // file's permissions kept.
        assert!(!dir.path().join("user.json.tmp").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode =
                |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            let user_file = dir.path().join("user.json");
            std::fs::set_permissions(&user_file, std::fs::Permissions::from_mode(0o640)).unwrap();
            auth.remove_login_signer("nobody").await.unwrap();
            auth.add_login_signer(login_signer("a")).await.unwrap_err();
            auth.remove_login_signer("a").await.unwrap();
            assert_eq!(mode(&user_file), 0o640);
            auth.add_login_signer(login_signer("a")).await.unwrap();
            assert_eq!(mode(&user_file), 0o640);
        }
        assert!(auth.verify_password("password123").await.unwrap());

        assert!(!auth.remove_login_signer("b").await.unwrap());
        assert!(auth.remove_login_signer("a").await.unwrap());
        assert!(auth.login_signers().await.unwrap().is_empty());
        assert!(auth.verify_password("password123").await.unwrap());
    }

    #[tokio::test]
    async fn up_to_five_login_signers_are_kept_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthManager::new(dir.path().to_path_buf());
        auth.setup_user("password123").await.unwrap();
        let ids = ["a", "b", "c", "d", "e"];
        for id in ids {
            auth.add_login_signer(login_signer(id)).await.unwrap();
        }
        let kept: Vec<LoginSigner> = ids.iter().map(|id| login_signer(id)).collect();
        assert_eq!(auth.login_signers().await.unwrap(), kept);
        let sixth = auth.add_login_signer(login_signer("f")).await.unwrap_err();
        assert_eq!(sixth.to_string(), LOGIN_SIGNERS_FULL);
        assert_eq!(auth.login_signers().await.unwrap(), kept);
        // Removing one makes room again; the others stay.
        assert!(auth.remove_login_signer("c").await.unwrap());
        auth.add_login_signer(login_signer("f")).await.unwrap();
        let ids: Vec<String> = auth
            .login_signers()
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.identity_id)
            .collect();
        assert_eq!(ids, ["a", "b", "d", "e", "f"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_login_signer_changes_are_not_lost() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthManager::new(dir.path().to_path_buf());
        auth.setup_user("password123").await.unwrap();
        for round in 0..20 {
            // Different handles for the same data dir, as the node has.
            let other = AuthManager::new(dir.path().to_path_buf());
            let (a, b) = (format!("a{round}"), format!("b{round}"));
            let add_a = tokio::spawn({
                let auth = auth.clone();
                let a = a.clone();
                async move { auth.add_login_signer(login_signer(&a)).await }
            });
            let add_b = tokio::spawn({
                let b = b.clone();
                async move { other.add_login_signer(login_signer(&b)).await }
            });
            add_a.await.unwrap().unwrap();
            add_b.await.unwrap().unwrap();
            let ids: Vec<String> = auth
                .login_signers()
                .await
                .unwrap()
                .into_iter()
                .map(|s| s.identity_id)
                .collect();
            assert!(
                ids.contains(&a) && ids.contains(&b),
                "round {round}: {ids:?}"
            );

            // A removal racing an add: the removed one stays gone.
            let remove_a = tokio::spawn({
                let auth = auth.clone();
                async move { auth.remove_login_signer(&a).await }
            });
            let add_c = tokio::spawn({
                let auth = auth.clone();
                let c = format!("c{round}");
                async move { auth.add_login_signer(login_signer(&c)).await }
            });
            assert!(remove_a.await.unwrap().unwrap());
            add_c.await.unwrap().unwrap();
            let ids: Vec<String> = auth
                .login_signers()
                .await
                .unwrap()
                .into_iter()
                .map(|s| s.identity_id)
                .collect();
            assert_eq!(ids, [b.clone(), format!("c{round}")], "round {round}");
            assert!(auth.remove_login_signer(&b).await.unwrap());
            assert!(auth
                .remove_login_signer(&format!("c{round}"))
                .await
                .unwrap());
        }
        assert!(auth.verify_password("password123").await.unwrap());
    }

    #[tokio::test]
    async fn user_files_without_login_signers_still_parse() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthManager::new(dir.path().to_path_buf());
        auth.setup_user("password123").await.unwrap();
        let written = std::fs::read_to_string(dir.path().join("user.json")).unwrap();
        assert!(!written.contains("login_signers"));
        assert!(auth.login_signers().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn other_user_writes_keep_the_login_signers() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthManager::new(dir.path().to_path_buf());
        auth.setup_user("password123").await.unwrap();
        auth.add_login_signer(login_signer("a")).await.unwrap();
        auth.complete_onboarding().await.unwrap();
        auth.change_password("password123", "N3w-Password!x", false)
            .await
            .unwrap();
        assert_eq!(auth.login_signers().await.unwrap(), vec![login_signer("a")]);
    }

    #[tokio::test]
    async fn test_verify_password_no_user() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthManager::new(dir.path().to_path_buf());

        assert!(!auth.verify_password("anything").await.unwrap());
    }

    #[tokio::test]
    async fn test_onboarding_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthManager::new(dir.path().to_path_buf());

        assert!(!auth.is_onboarding_complete().await.unwrap());

        auth.complete_onboarding().await.unwrap();
        assert!(auth.is_onboarding_complete().await.unwrap());

        auth.reset_onboarding().await.unwrap();
        assert!(!auth.is_onboarding_complete().await.unwrap());
    }

    #[tokio::test]
    async fn test_onboarding_persists_to_user() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthManager::new(dir.path().to_path_buf());

        auth.setup_user("password123").await.unwrap();
        let user = auth.get_user().await.unwrap().unwrap();
        assert!(!user.onboarding_complete);

        auth.complete_onboarding().await.unwrap();
        let user = auth.get_user().await.unwrap().unwrap();
        assert!(user.onboarding_complete);
    }

    #[test]
    fn test_validate_password_strength_valid() {
        assert!(validate_password_strength("MyP@ssw0rd!123").is_ok());
    }

    #[tokio::test]
    async fn test_change_password_updates_web_password_without_ssh() {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthManager::new(dir.path().to_path_buf());
        auth.setup_user("password123").await.unwrap();

        let outcome = auth
            .change_password("password123", "MyP@ssw0rd!123", false)
            .await
            .unwrap();

        assert!(!outcome.ssh_updated);
        assert!(outcome.ssh_error.is_none());
        assert!(auth.verify_password("MyP@ssw0rd!123").await.unwrap());
        assert!(!auth.verify_password("password123").await.unwrap());
    }

    #[test]
    fn test_validate_password_strength_too_short() {
        assert!(validate_password_strength("Ab1!").is_err());
    }

    #[test]
    fn test_validate_password_strength_no_uppercase() {
        assert!(validate_password_strength("mypassword1!xx").is_err());
    }

    #[test]
    fn test_validate_password_strength_no_digit() {
        assert!(validate_password_strength("MyPassword!!xx").is_err());
    }

    #[test]
    fn test_validate_password_strength_no_special() {
        assert!(validate_password_strength("MyPassword1234").is_err());
    }
}
