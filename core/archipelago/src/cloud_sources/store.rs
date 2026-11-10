//! Strict, account-bound encrypted records. No legacy plaintext migration.
use super::{SourceIdentity, SourceKind};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncWriteExt},
};
use zeroize::Zeroizing;

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub(crate) enum SourceCredential {
    Immich { key: String },
    Nextcloud { login: String, password: String },
}
impl Drop for SourceCredential {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        match self {
            Self::Immich { key } => key.zeroize(),
            Self::Nextcloud { login, password } => {
                login.zeroize();
                password.zeroize();
            }
        }
    }
}
#[derive(Serialize, Deserialize)]
pub(super) struct ConnectionRecord {
    version: u8,
    pub identity: SourceIdentity,
    pub credential: SourceCredential,
}
impl ConnectionRecord {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1,
            "Unsupported Cloud credential record version"
        );
        ensure!(
            matches!(
                (&self.credential, self.identity.kind),
                (SourceCredential::Immich { .. }, SourceKind::Immich)
                    | (SourceCredential::Nextcloud { .. }, SourceKind::Nextcloud)
            ),
            "Cloud credential type mismatch"
        );
        Ok(())
    }

    pub fn new(identity: SourceIdentity, credential: SourceCredential) -> Self {
        Self {
            version: 1,
            identity,
            credential,
        }
    }
}
fn record_path(data_dir: &Path, connection: &str) -> Result<PathBuf> {
    let id = uuid::Uuid::parse_str(connection).context("Invalid Cloud connection ID")?;
    ensure!(
        id.to_string() == connection,
        "Noncanonical Cloud connection ID"
    );
    Ok(data_dir.join("cloud-sources").join(format!("{id}.secret")))
}
async fn private_directory(data_dir: &Path, create: bool) -> Result<fs::File> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let directory = data_dir.join("cloud-sources");
    if create {
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        match builder.create(&directory).await {
            Ok(()) => fs::File::open(data_dir).await?.sync_all().await?,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    let mut options = fs::OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY);
    let file = options
        .open(&directory)
        .await
        .context("Opening private Cloud directory")?;
    let metadata = file.metadata().await?;
    // SAFETY: geteuid has no pointers or preconditions and only reads identity.
    let owner = unsafe { libc::geteuid() };
    ensure!(
        metadata.is_dir()
            && metadata.uid() == owner
            && metadata.permissions().mode() & 0o777 == 0o700,
        "Cloud credential directory must be a private directory owned by this service"
    );
    Ok(file)
}
fn anchored_directory(directory: &fs::File) -> PathBuf {
    use std::os::fd::AsRawFd;
    // Keep the verified directory descriptor alive through every operation.
    // This Linux service never re-resolves an attacker-replaced parent path.
    PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()))
}
pub(super) async fn save(data_dir: &Path, record: &ConnectionRecord) -> Result<()> {
    record.validate()?;
    let path = record_path(data_dir, &record.identity.connection_id)?;
    let plaintext = Zeroizing::new(serde_json::to_vec(record)?);
    ensure!(
        plaintext.len() <= 64 * 1024,
        "Cloud credential record exceeds limit"
    );
    let encrypted = crate::credentials::seal_cloud_secret(data_dir, &plaintext).await?;
    let directory_handle = private_directory(data_dir, true).await?;
    let directory = anchored_directory(&directory_handle);
    let path = directory.join(path.file_name().context("Missing Cloud record name")?);
    let temporary = directory.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let result: Result<()> = async {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(&temporary).await?;
        file.write_all(&encrypted).await?;
        file.sync_all().await?;
        drop(file);
        fs::rename(&temporary, &path).await?;
        directory_handle.sync_all().await?;
        Ok(())
    }
    .await;
    if result.is_err() {
        let _ = fs::remove_file(&temporary).await;
    }
    result.context("Saving encrypted Cloud connection")
}
pub(super) async fn load_connection(data_dir: &Path, connection: &str) -> Result<ConnectionRecord> {
    let path = record_path(data_dir, connection)?;
    let directory_handle = private_directory(data_dir, false).await?;
    let path = anchored_directory(&directory_handle)
        .join(path.file_name().context("Missing Cloud record name")?);
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options
        .open(path)
        .await
        .context("Opening encrypted Cloud connection")?;
    let metadata = file.metadata().await?;
    ensure!(
        metadata.file_type().is_file() && metadata.len() <= 65 * 1024,
        "Invalid Cloud credential record"
    );
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // SAFETY: geteuid only reads process identity.
        let owner = unsafe { libc::geteuid() };
        ensure!(
            metadata.uid() == owner
                && metadata.nlink() == 1
                && metadata.permissions().mode() & 0o777 == 0o600,
            "Cloud credential file ownership, links or permissions are unsafe"
        );
    }
    let mut encrypted = Vec::new();
    file.take(65 * 1024 + 1).read_to_end(&mut encrypted).await?;
    ensure!(
        encrypted.len() <= 65 * 1024,
        "Cloud credential record exceeds limit"
    );
    let plaintext = crate::credentials::open_cloud_secret(data_dir, &encrypted).await?;
    let record: ConnectionRecord =
        serde_json::from_slice(&plaintext).context("Invalid encrypted Cloud connection")?;
    record.validate()?;
    ensure!(
        record.identity.connection_id == connection,
        "Cloud connection identity mismatch"
    );
    Ok(record)
}

pub(super) async fn load(data_dir: &Path, expected: &SourceIdentity) -> Result<ConnectionRecord> {
    let record = load_connection(data_dir, &expected.connection_id).await?;
    ensure!(
        record.identity == *expected,
        "Cloud connection account or installation mismatch"
    );
    Ok(record)
}

pub(super) async fn connection_ids(data_dir: &Path) -> Result<Vec<String>> {
    if let Err(error) = fs::symlink_metadata(data_dir.join("cloud-sources")).await {
        if error.kind() == std::io::ErrorKind::NotFound {
            return Ok(Vec::new());
        }
        return Err(error.into());
    }
    let directory = private_directory(data_dir, false).await?;
    let mut entries = fs::read_dir(anchored_directory(&directory)).await?;
    let mut result = Vec::new();
    let mut count = 0;
    while let Some(entry) = entries.next_entry().await? {
        count += 1;
        ensure!(count <= 1024, "Cloud connection directory exceeds limit");
        let path = entry.path();
        if path.extension().and_then(|v| v.to_str()) != Some("secret") {
            continue;
        }
        let id = path
            .file_stem()
            .and_then(|v| v.to_str())
            .context("Invalid Cloud record name")?;
        record_path(data_dir, id)?;
        ensure!(result.len() < 64, "Cloud source limit exceeded");
        result.push(id.to_string());
    }
    result.sort();
    Ok(result)
}

pub(super) async fn remove(data_dir: &Path, connection: &str) -> Result<()> {
    let path = record_path(data_dir, connection)?;
    let directory = private_directory(data_dir, false).await?;
    fs::remove_file(
        anchored_directory(&directory).join(path.file_name().context("Invalid Cloud record name")?),
    )
    .await?;
    directory.sync_all().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud_sources::SourceKind;
    fn identity() -> SourceIdentity {
        SourceIdentity {
            connection_id: "dddddddd-dddd-4ddd-8ddd-dddddddddddd".into(),
            kind: SourceKind::Immich,
            installation: "synthetic-installation".into(),
            account_id: "synthetic-account".into(),
        }
    }
    #[tokio::test]
    async fn automatic_opt_out_persists_per_app_and_reconnect_clears_only_that_app() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!automatic_disabled(dir.path(), SourceKind::Nextcloud)
            .await
            .unwrap());
        set_automatic_disabled(dir.path(), SourceKind::Nextcloud, true)
            .await
            .unwrap();
        assert!(automatic_disabled(dir.path(), SourceKind::Nextcloud)
            .await
            .unwrap());
        assert!(!automatic_disabled(dir.path(), SourceKind::Immich)
            .await
            .unwrap());
        set_automatic_disabled(dir.path(), SourceKind::Immich, true)
            .await
            .unwrap();
        set_automatic_disabled(dir.path(), SourceKind::Nextcloud, false)
            .await
            .unwrap();
        assert!(!automatic_disabled(dir.path(), SourceKind::Nextcloud)
            .await
            .unwrap());
        assert!(automatic_disabled(dir.path(), SourceKind::Immich)
            .await
            .unwrap());
        let broken = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(
            broken.path().join("missing"),
            broken.path().join("cloud-sources"),
        )
        .unwrap();
        assert!(automatic_disabled(broken.path(), SourceKind::Nextcloud)
            .await
            .is_err());
    }
    #[tokio::test]
    async fn refuses_symlink_or_public_parent_and_hardlinked_records_without_chmod() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("identity")).await.unwrap();
        fs::write(dir.path().join("identity/node_key"), [0xAB; 32])
            .await
            .unwrap();
        let id = identity();
        let record = ConnectionRecord::new(
            id.clone(),
            SourceCredential::Immich {
                key: "synthetic".into(),
            },
        );
        let parent = dir.path().join("cloud-sources");
        let old_mode = fs::metadata(elsewhere.path())
            .await
            .unwrap()
            .permissions()
            .mode();
        symlink(elsewhere.path(), &parent).unwrap();
        assert!(save(dir.path(), &record).await.is_err());
        assert!(load(dir.path(), &id).await.is_err());
        assert_eq!(
            fs::metadata(elsewhere.path())
                .await
                .unwrap()
                .permissions()
                .mode(),
            old_mode
        );
        fs::remove_file(&parent).await.unwrap();
        fs::create_dir(&parent).await.unwrap();
        fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755))
            .await
            .unwrap();
        assert!(save(dir.path(), &record).await.is_err());
        assert_eq!(
            fs::metadata(&parent).await.unwrap().permissions().mode() & 0o777,
            0o755
        );
        fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700))
            .await
            .unwrap();
        save(dir.path(), &record).await.unwrap();
        let path = record_path(dir.path(), &id.connection_id).unwrap();
        let other_link = dir.path().join("second-link");
        fs::hard_link(&path, &other_link).await.unwrap();
        assert!(load(dir.path(), &id).await.is_err());
        fs::remove_file(other_link).await.unwrap();
        fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
            .await
            .unwrap();
        assert!(load(dir.path(), &id).await.is_err());
    }
    #[tokio::test]
    async fn encrypted_record_roundtrip_binds_account_and_rejects_plaintext_corruption_or_wrong_key(
    ) {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("identity")).await.unwrap();
        fs::write(dir.path().join("identity/node_key"), [0xAB; 32])
            .await
            .unwrap();
        let id = identity();
        let record = ConnectionRecord::new(
            id.clone(),
            SourceCredential::Immich {
                key: "synthetic-private-api-key".into(),
            },
        );
        save(dir.path(), &record).await.unwrap();
        let path = record_path(dir.path(), &id.connection_id).unwrap();
        let encrypted = fs::read(&path).await.unwrap();
        assert!(!encrypted
            .windows(b"synthetic-private-api-key".len())
            .any(|v| v == b"synthetic-private-api-key"));
        assert_eq!(load(dir.path(), &id).await.unwrap().identity, id);
        let mut other = id.clone();
        other.account_id = "other-account".into();
        assert!(load(dir.path(), &other).await.is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).await.unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        fs::write(&path, serde_json::to_vec(&record).unwrap())
            .await
            .unwrap();
        assert!(load(dir.path(), &id).await.is_err());
        let mut corrupted = encrypted.clone();
        *corrupted.last_mut().unwrap() ^= 1;
        fs::write(&path, corrupted).await.unwrap();
        assert!(load(dir.path(), &id).await.is_err());
        fs::write(&path, encrypted).await.unwrap();
        fs::write(dir.path().join("identity/node_key"), [0xCD; 32])
            .await
            .unwrap();
        assert!(load(dir.path(), &id).await.is_err());
    }
}

// Durable opt-out: refreshing Cloud must never undo an explicit Disconnect.
pub(super) async fn automatic_disabled(data_dir: &Path, kind: SourceKind) -> Result<bool> {
    match private_directory(data_dir, false).await {
        Ok(directory) => Ok(fs::try_exists(
            anchored_directory(&directory).join(format!("{}.disabled", kind.app_id())),
        )
        .await?),
        Err(error) => match fs::symlink_metadata(data_dir.join("cloud-sources")).await {
            Err(missing) if missing.kind() == std::io::ErrorKind::NotFound => Ok(false),
            _ => Err(error),
        },
    }
}
pub(super) async fn set_automatic_disabled(
    data_dir: &Path,
    kind: SourceKind,
    disabled: bool,
) -> Result<()> {
    let directory = private_directory(data_dir, true).await?;
    let path = anchored_directory(&directory).join(format!("{}.disabled", kind.app_id()));
    if disabled {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true).mode(0o600);
        match options.open(path).await {
            Ok(file) => file.sync_all().await?,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    } else {
        match fs::remove_file(path).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    directory.sync_all().await?;
    Ok(())
}
