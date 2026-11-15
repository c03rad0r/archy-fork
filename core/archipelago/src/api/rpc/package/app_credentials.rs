//! Manifest-declared cards for an orchestrator-verified installed runtime.
//! The caller retains the installation leases while reading; registry names
//! never authorize access. No user-supplied secret paths or container commands.
use anyhow::{ensure, Context, Result};
use archipelago_container::{AppManifest, ContainerState, ContainerStatus, SecretGenKind};
use std::io::Read;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

pub(super) fn card(
    manifest: &AppManifest,
    status: &ContainerStatus,
    expected_name: &str,
    data_dir: &Path,
) -> Result<serde_json::Value> {
    manifest.validate()?;
    ensure!(
        status.name == expected_name && !status.id.is_empty(),
        "Managed application runtime is unavailable"
    );
    ensure!(
        matches!(
            status.state,
            ContainerState::Running
                | ContainerState::Stopped
                | ContainerState::Exited
                | ContainerState::Paused
        ),
        "Application installation is not available yet"
    );
    let Some(declared) = &manifest.app.credentials else {
        return Ok(serde_json::json!({ "credentials": [] }));
    };
    let mut credentials = Vec::with_capacity(declared.items.len());
    for item in &declared.items {
        let value = match (&item.value, &item.secret_file) {
            (Some(value), None) => value.clone(),
            (None, Some(file)) => {
                // validate() requires both this app's prefix and its generated
                // secret declaration. The platform chooses the parent directory.
                let value = read_secret(&data_dir.join("secrets").join(file))?;
                let generated = manifest
                    .app
                    .container
                    .generated_secrets
                    .iter()
                    .find(|g| g.target_files().contains(file))
                    .context("Credential declaration is unavailable")?;
                let hex_length = match generated.kind {
                    SecretGenKind::Hex16 => Some(32),
                    SecretGenKind::Hex32 => Some(64),
                    _ => None,
                };
                if let Some(length) = hex_length {
                    ensure!(
                        value.len() == length && value.bytes().all(|c| c.is_ascii_hexdigit()),
                        "Credential format is invalid"
                    );
                }
                value
            }
            _ => anyhow::bail!("Invalid credential declaration"),
        };
        credentials.push(serde_json::json!({
            "label": item.label, "value": value,
            "sensitive": item.sensitive || item.secret_file.is_some(),
        }));
    }
    Ok(serde_json::json!({
        "title": declared.title, "description": declared.description,
        "prompt_before_launch": declared.prompt_before_launch,
        "credentials": credentials,
    }))
}

fn read_secret(path: &Path) -> Result<String> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .context("Application credentials are unavailable")?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.permissions().mode() & 0o077 == 0,
        "Credential storage requires review"
    );
    let mut value = String::new();
    file.by_ref().take(4097).read_to_string(&mut value)?;
    ensure!(value.len() <= 4096, "Credential exceeds size limit");
    let value = value.trim().to_owned();
    ensure!(!value.is_empty(), "Credential is empty");
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn manifest() -> AppManifest {
        AppManifest::parse(include_str!("../../../../../../apps/qortal/manifest.yml")).unwrap()
    }
    fn status() -> ContainerStatus {
        ContainerStatus {
            id: "synthetic".into(),
            name: "qortal".into(),
            image: "registry.example/new-publisher/qortal:next".into(),
            state: ContainerState::Stopped,
            health: None,
            exit_code: None,
            started_at: None,
            image_id: None,
            created: String::new(),
            ports: vec![],
            lan_address: None,
        }
    }
    fn secret(dir: &Path, raw: &str) -> std::path::PathBuf {
        std::fs::create_dir_all(dir.join("secrets")).unwrap();
        let path = dir.join("secrets/qortal-api-key");
        std::fs::write(&path, raw).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        path
    }
    #[test]
    fn declared_card_survives_registry_moves_and_stopped_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let key = "ab".repeat(32);
        secret(dir.path(), &key);
        let mut manifest = manifest();
        for image in [
            "registry.example/new-publisher/qortal:next",
            "another.example/qortal:v7",
        ] {
            manifest.app.container.image = Some(image.into());
            let mut runtime = status();
            runtime.image = image.into();
            let result = card(&manifest, &runtime, "qortal", dir.path()).unwrap();
            assert_eq!(result["title"], "Connect Qortal Hub");
            assert_eq!(result["prompt_before_launch"], false);
            assert_eq!(result["credentials"][0]["value"], key);
            assert_eq!(result["credentials"][0]["sensitive"], true);
        }
    }
    #[test]
    fn missing_wrong_or_unready_runtime_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        secret(dir.path(), &"ab".repeat(32));
        let mut s = status();
        s.id.clear();
        assert!(card(&manifest(), &s, "qortal", dir.path()).is_err());
        s = status();
        s.name = "another-app".into();
        assert!(card(&manifest(), &s, "qortal", dir.path()).is_err());
        for state in [
            ContainerState::Created,
            ContainerState::Stopping,
            ContainerState::Unknown("missing".into()),
        ] {
            s = status();
            s.state = state;
            assert!(card(&manifest(), &s, "qortal", dir.path()).is_err());
        }
    }
    #[test]
    fn another_apps_secret_is_rejected_even_if_declared_as_generated() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = manifest();
        m.app.container.generated_secrets[0].name = "other-api-key".into();
        m.app.credentials.as_mut().unwrap().items[0].secret_file = Some("other-api-key".into());
        assert!(card(&m, &status(), "qortal", dir.path()).is_err());
    }
    #[test]
    fn updated_card_cannot_read_a_secret_absent_from_installed_recipe() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = manifest();
        m.app.credentials.as_mut().unwrap().items[0].secret_file =
            Some("qortal-another-key".into());
        assert!(card(&m, &status(), "qortal", dir.path()).is_err());
    }

    #[test]
    fn reads_never_create_repair_or_accept_public_symlink_oversized_or_invalid_keys() {
        let dir = tempfile::tempdir().unwrap();
        let m = manifest();
        let s = status();
        assert!(card(&m, &s, "qortal", dir.path()).is_err());
        let key = "ab".repeat(32);
        for raw in [key.clone(), format!("{key}\n"), format!("{key}\r\n")] {
            let path = secret(dir.path(), &raw);
            assert!(card(&m, &s, "qortal", dir.path()).is_ok());
            assert_eq!(std::fs::read_to_string(path).unwrap(), raw);
        }
        for raw in ["".to_owned(), "not-a-key".into(), "a".repeat(10000)] {
            let path = secret(dir.path(), &raw);
            assert!(card(&m, &s, "qortal", dir.path()).is_err());
            assert_eq!(std::fs::read_to_string(path).unwrap(), raw);
        }
        let path = secret(dir.path(), &key);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(card(&m, &s, "qortal", dir.path()).is_err());
        std::fs::remove_file(&path).unwrap();
        let other = dir.path().join("other");
        std::fs::write(&other, &key).unwrap();
        symlink(&other, &path).unwrap();
        assert!(card(&m, &s, "qortal", dir.path()).is_err());
    }
}
