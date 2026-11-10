//! Durable random-key custody. The key and ciphertext remain on the same host;
//! this protects a ciphertext-only disclosure, not a complete disk compromise.
use super::*;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

fn private_file(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    anyhow::ensure!(
        meta.is_file()
            && meta.uid() == unsafe { libc::geteuid() }
            && meta.permissions().mode() & 0o077 == 0,
        "Secret key custody requires a private, service-owned regular file"
    );
    Ok(file)
}

fn read_regular(path: &Path) -> Result<Vec<u8>> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    anyhow::ensure!(file.metadata()?.is_file(), "Secret is not a regular file");
    let mut bytes = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() <= 1024 * 1024, "Secret exceeds migration limit");
    Ok(bytes)
}

fn atomic_private_write(path: &Path, bytes: &[u8], create_only: bool) -> Result<()> {
    let parent = path.parent().context("Missing secret parent")?;
    let temp = parent.join(format!(".secret-{}.tmp", Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        if create_only {
            fs::hard_link(&temp, path)?;
            fs::remove_file(&temp)?;
        } else {
            fs::rename(&temp, path)?;
        }
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if temp.exists() {
        let _ = fs::remove_file(&temp);
    }
    result
}

impl SecretsManager {
    /// Open the v2 random-key store. `legacy_key` must be the exact key derived
    /// by the old installation, never a guessed fallback. Authenticate every
    /// legacy ciphertext before writing anything. A corrupt record leaves all
    /// records untouched. Once the random key is durable, each envelope is
    /// atomically replaced; a crash can leave a readable, resumable v1/v2 mix.
    /// Plaintext legacy records require matching metadata and valid UTF-8.
    /// Keep `.manager/key-v2` with the encrypted records in protected backups.
    pub fn open_protected(secrets_dir: PathBuf, legacy_key: Vec<u8>) -> Result<Self> {
        let custody = secrets_dir.join(".manager");
        fs::create_dir_all(&secrets_dir)?;
        match fs::create_dir(&custody) {
            Ok(()) => fs::set_permissions(&custody, fs::Permissions::from_mode(0o700))?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let meta = fs::symlink_metadata(&custody)?;
        anyhow::ensure!(
            meta.is_dir()
                && !meta.file_type().is_symlink()
                && meta.uid() == unsafe { libc::geteuid() }
                && meta.permissions().mode() & 0o077 == 0,
            "Secret key directory custody requires review"
        );
        let lock_path = custody.join("lock");
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&lock_path)
        {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let lock = private_file(&lock_path)?;
        lock.lock()?;

        let key_path = custody.join("key-v2");
        let existing_key = match private_file(&key_path) {
            Ok(mut file) => {
                let mut key = zeroize::Zeroizing::new(Vec::new());
                std::io::Read::by_ref(&mut file)
                    .take(33)
                    .read_to_end(&mut key)?;
                anyhow::ensure!(
                    key.len() == 32,
                    "Invalid stored secrets key; restore its protected backup"
                );
                Some(key)
            }
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                None
            }
            Err(e) => return Err(e),
        };
        let legacy = Self::new(secrets_dir.clone(), legacy_key)?;
        let mut key = existing_key.unwrap_or_else(|| zeroize::Zeroizing::new(Vec::new()));
        let new_key = key.is_empty();
        if new_key {
            key.resize(32, 0);
            rand::rngs::OsRng
                .try_fill_bytes(&mut key)
                .map_err(|e| anyhow::anyhow!("Secrets key entropy unavailable: {e}"))?;
            anyhow::ensure!(
                key.iter().any(|b| *b != key[0]),
                "Invalid secrets key entropy"
            );
        }
        let mut manager = Self::new(secrets_dir.clone(), key.to_vec())?;
        let mut replacements = Vec::new();
        for app in fs::read_dir(&secrets_dir)? {
            let app = app?;
            if app.file_name() == ".manager" {
                continue;
            }
            anyhow::ensure!(!app.file_type()?.is_symlink(), "Symlink in secrets store");
            if !app.file_type()?.is_dir() {
                continue;
            }
            for entry in fs::read_dir(app.path())? {
                let path = entry?.path();
                if path.extension().and_then(|s| s.to_str()) != Some("secret") {
                    continue;
                }
                let data = read_regular(&path)?;
                if data.starts_with(ENCRYPTED_MAGIC) {
                    anyhow::ensure!(
                        !new_key,
                        "Secrets key missing; restore its protected backup"
                    );
                    manager.decrypt(&data)?;
                    continue;
                }
                let plaintext = if data.starts_with(LEGACY_MAGIC) {
                    anyhow::ensure!(
                        data.len() > LEGACY_MAGIC.len() + 12,
                        "Invalid legacy envelope"
                    );
                    let nonce =
                        Nonce::from_slice(&data[LEGACY_MAGIC.len()..LEGACY_MAGIC.len() + 12]);
                    legacy
                        .cipher
                        .decrypt(nonce, &data[LEGACY_MAGIC.len() + 12..])
                        .map_err(|_| {
                            anyhow::anyhow!(
                                "Legacy secrets key does not authenticate; originals preserved"
                            )
                        })?
                } else {
                    anyhow::ensure!(
                        !data.starts_with(b"ARCHI_ENC"),
                        "Unsupported secret envelope version"
                    );
                    let metadata: SecretMetadata =
                        serde_json::from_slice(&read_regular(&path.with_extension("meta.json"))?)?;
                    anyhow::ensure!(
                        Some(metadata.secret_id.as_str())
                            == path.file_stem().and_then(|s| s.to_str())
                            && metadata.app_id == app.file_name().to_string_lossy(),
                        "Legacy plaintext metadata mismatch"
                    );
                    std::str::from_utf8(&data).context("Invalid legacy plaintext secret")?;
                    data
                };
                let plaintext = zeroize::Zeroizing::new(plaintext);
                replacements.push((path, manager.encrypt(&plaintext)?));
            }
        }
        if new_key {
            atomic_private_write(&key_path, &key, true)?;
        }
        for (path, encrypted) in replacements {
            atomic_private_write(&path, &encrypted, false)?;
        }
        // Serialize concurrent open/migration and mutations until this manager
        // is dropped. Production constructs it on a blocking worker.
        manager._lock = Some(lock);
        Ok(manager)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy_record(dir: &Path, key: Vec<u8>, name: &str) -> PathBuf {
        let legacy = SecretsManager::new(dir.to_path_buf(), key).unwrap();
        let path = dir.join("app").join(format!("{name}.secret"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let nonce = [9u8; 12];
        let mut data = LEGACY_MAGIC.to_vec();
        data.extend_from_slice(&nonce);
        data.extend_from_slice(
            &legacy
                .cipher
                .encrypt(Nonce::from_slice(&nonce), b"existing password".as_slice())
                .unwrap(),
        );
        fs::write(&path, data).unwrap();
        path
    }

    #[tokio::test]
    async fn protected_migration_preserves_values_and_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let path = legacy_record(dir.path(), vec![7; 32], "one");
        let before = fs::read(&path).unwrap();
        let manager = SecretsManager::open_protected(dir.path().into(), vec![7; 32]).unwrap();
        assert_eq!(
            manager.read_secret("app", "one").await.unwrap(),
            "existing password"
        );
        assert_ne!(before, fs::read(path).unwrap());
        let id = manager
            .store_secret("app", "test", "new value")
            .await
            .unwrap();
        drop(manager);
        let manager = SecretsManager::open_protected(dir.path().into(), vec![0; 32]).unwrap();
        assert_eq!(manager.read_secret("app", &id).await.unwrap(), "new value");
    }

    #[test]
    fn wrong_key_and_corruption_preserve_all_originals() {
        let dir = tempfile::tempdir().unwrap();
        let good = legacy_record(dir.path(), vec![7; 32], "one");
        let bad = legacy_record(dir.path(), vec![8; 32], "two");
        let originals = [fs::read(&good).unwrap(), fs::read(&bad).unwrap()];
        assert!(SecretsManager::open_protected(dir.path().into(), vec![7; 32]).is_err());
        assert_eq!(originals, [fs::read(good).unwrap(), fs::read(bad).unwrap()]);
        assert!(!dir.path().join(".manager/key-v2").exists());
    }

    #[test]
    fn missing_or_public_key_never_regenerates_or_overwrites_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = legacy_record(dir.path(), vec![7; 32], "one");
        drop(SecretsManager::open_protected(dir.path().into(), vec![7; 32]).unwrap());
        let original = fs::read(&path).unwrap();
        let key_path = dir.path().join(".manager/key-v2");
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(SecretsManager::open_protected(dir.path().into(), vec![7; 32]).is_err());
        fs::remove_file(&key_path).unwrap();
        assert!(SecretsManager::open_protected(dir.path().into(), vec![7; 32]).is_err());
        assert_eq!(original, fs::read(path).unwrap());
        assert!(!key_path.exists());
    }

    #[test]
    fn interrupted_migration_resumes_and_rejects_symlink_custody() {
        let dir = tempfile::tempdir().unwrap();
        legacy_record(dir.path(), vec![7; 32], "one");
        drop(SecretsManager::open_protected(dir.path().into(), vec![7; 32]).unwrap());
        legacy_record(dir.path(), vec![7; 32], "two");
        drop(SecretsManager::open_protected(dir.path().into(), vec![7; 32]).unwrap());
        let other = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(dir.path().join(".manager"), other.path().join(".manager"))
            .unwrap();
        assert!(SecretsManager::open_protected(other.path().into(), vec![7; 32]).is_err());
    }
    #[test]
    fn random_keys_are_independent_and_unknown_envelopes_preserve_originals() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        drop(SecretsManager::open_protected(first.path().into(), vec![7; 32]).unwrap());
        drop(SecretsManager::open_protected(second.path().into(), vec![7; 32]).unwrap());
        assert_ne!(
            fs::read(first.path().join(".manager/key-v2")).unwrap(),
            fs::read(second.path().join(".manager/key-v2")).unwrap()
        );
        let path = legacy_record(first.path(), vec![7; 32], "unknown");
        let original = b"ARCHI_ENC9unsupported envelope";
        fs::write(&path, original).unwrap();
        assert!(SecretsManager::open_protected(first.path().into(), vec![7; 32]).is_err());
        assert_eq!(fs::read(path).unwrap(), original);
    }
}
