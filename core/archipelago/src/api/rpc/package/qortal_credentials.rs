//! Fixed Qortal credential source. No request/catalogue-selected secret paths.
use anyhow::{ensure, Context, Result};
use archipelago_container::{ContainerState, ContainerStatus};
use std::io::Read;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

pub(super) fn validate_runtime(status: &ContainerStatus) -> Result<()> {
    let image = &status.image;
    // Preserve legacy installs and the explicitly authorized publishing account.
    // Never accept arbitrary repositories based only on the app name.
    let expected_image = [
        "source.archipelago-foundation.org/lfg2025/qortal-core",
        "source.archipelago-foundation.org/chaum/qortal-core",
    ]
    .iter()
    .any(|repository| {
        image.strip_prefix(repository).is_some_and(|suffix| {
            suffix.strip_prefix(':').is_some_and(|tag| {
                !tag.is_empty()
                    && tag
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            }) || suffix.strip_prefix("@sha256:").is_some_and(|digest| {
                digest.len() == 64 && digest.bytes().all(|c| c.is_ascii_hexdigit())
            })
        })
    });
    ensure!(
        status.name == "qortal" && !status.id.is_empty() && expected_image,
        "Managed Qortal runtime is unavailable"
    );
    ensure!(
        matches!(
            status.state,
            ContainerState::Running
                | ContainerState::Stopped
                | ContainerState::Exited
                | ContainerState::Paused
        ),
        "Qortal installation is not available yet"
    );
    Ok(())
}

pub(super) fn read_key(data_dir: &Path) -> Result<String> {
    // The parent data directory is trusted platform configuration, not a request
    // parameter. NOFOLLOW protects the leaf; NONBLOCK avoids FIFO hangs before
    // the regular/private-file check. Read only the bounded managed key format.
    let path = data_dir.join("secrets/qortal-api-key");
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .context("Qortal credentials are unavailable")?;
    let metadata = file
        .metadata()
        .context("Qortal credentials are unavailable")?;
    ensure!(
        metadata.is_file() && metadata.permissions().mode() & 0o077 == 0,
        "Qortal credential storage requires review"
    );
    let mut bytes = Vec::new();
    file.by_ref()
        .take(67)
        .read_to_end(&mut bytes)
        .context("Qortal credentials are unavailable")?;
    ensure!(bytes.len() <= 66, "Qortal credential format is invalid");
    let key = std::str::from_utf8(&bytes).unwrap_or("").trim();
    ensure!(
        key.len() == 64 && key.bytes().all(|c| c.is_ascii_hexdigit()),
        "Qortal credential format is invalid"
    );
    Ok(key.to_owned())
}

pub(super) fn card(key: String) -> serde_json::Value {
    serde_json::json!({
        "title": "Connect Qortal Hub",
        "description": "Managed API key for Qortal Hub. Share only with Hub installations you control. A stopped node must be started before Hub can connect.",
        "prompt_before_launch": false,
        "credentials": [{ "label": "API key", "value": key, "sensitive": true }],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn status() -> ContainerStatus {
        ContainerStatus {
            id: "synthetic".into(),
            name: "qortal".into(),
            image: "source.archipelago-foundation.org/lfg2025/qortal-core:6.1.9".into(),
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

    #[test]
    fn external_client_card_does_not_require_a_launch_prompt() {
        let key = "ab".repeat(32);
        let response = card(key.clone());
        assert_eq!(response["prompt_before_launch"], false);
        assert_eq!(response["credentials"][0]["value"], key);
        assert_eq!(response["credentials"][0]["sensitive"], true);
        assert_eq!(response["credentials"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn runtime_requires_managed_name_image_and_existing_container() {
        let mut s = status();
        assert!(validate_runtime(&s).is_ok());
        s.image = format!(
            "source.archipelago-foundation.org/lfg2025/qortal-core@sha256:{}",
            "ab".repeat(32)
        );
        assert!(validate_runtime(&s).is_ok());
        for image in [
            "source.archipelago-foundation.org/chaum/qortal-core:6.1.9-archy.1".to_owned(),
            format!(
                "source.archipelago-foundation.org/chaum/qortal-core@sha256:{}",
                "ab".repeat(32)
            ),
        ] {
            s.image = image;
            assert!(validate_runtime(&s).is_ok());
        }
        for state in [
            ContainerState::Created,
            ContainerState::Stopping,
            ContainerState::Unknown("missing".into()),
        ] {
            s.state = state;
            assert!(validate_runtime(&s).is_err());
        }
        s = status();
        s.name = "another-app".into();
        assert!(validate_runtime(&s).is_err());
        s = status();
        s.id.clear();
        assert!(validate_runtime(&s).is_err());
        for image in [
            "localhost/qortal:test",
            "evil/qortal-core:6.1.9",
            "source.archipelago-foundation.org/chaum/qortal-core-evil:6.1.9",
            "source.archipelago-foundation.org/chaum/qortal-core:",
            "source.archipelago-foundation.org/other/qortal-core:6.1.9",
            "source.archipelago-foundation.org/lfg2025/qortal-core-evil:6.1.9",
            "source.archipelago-foundation.org/lfg2025/qortal-core:",
            "source.archipelago-foundation.org/lfg2025/qortal-core@sha256:invalid",
        ] {
            s = status();
            s.image = image.into();
            assert!(validate_runtime(&s).is_err());
        }
    }

    #[test]
    fn key_read_is_bounded_private_and_never_repairs_or_invents_values() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = dir.path().join("secrets");
        std::fs::create_dir(&secrets).unwrap();
        let key_path = secrets.join("qortal-api-key");
        assert!(read_key(dir.path()).is_err());
        let key = "ab".repeat(32);
        for raw in [key.clone(), format!("{key}\n"), format!("{key}\r\n")] {
            std::fs::write(&key_path, &raw).unwrap();
            std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(read_key(dir.path()).unwrap(), key);
            assert_eq!(std::fs::read_to_string(&key_path).unwrap(), raw);
        }
        for raw in ["".into(), "not-a-key".into(), "a".repeat(10000)] {
            std::fs::write(&key_path, &raw).unwrap();
            assert!(read_key(dir.path()).is_err());
            assert_eq!(std::fs::read_to_string(&key_path).unwrap(), raw);
        }
        std::fs::write(&key_path, &key).unwrap();
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_key(dir.path()).is_err());
        std::fs::remove_file(&key_path).unwrap();
        let target = secrets.join("other");
        std::fs::write(&target, key).unwrap();
        symlink(&target, &key_path).unwrap();
        assert!(read_key(dir.path()).is_err());
    }
}
