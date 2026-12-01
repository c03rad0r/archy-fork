use anyhow::{Context, Result};
use std::path::PathBuf;
use tokio::fs;

/// Resolve a RAW declarative host path exactly once. Already-resolved paths
/// must not be fed back here: a prefix cannot establish path provenance when
/// the runtime root is itself below the legacy template prefix.
pub(crate) fn resolve_declared_runtime_path(root: &std::path::Path, path: &str) -> Result<PathBuf> {
    let path = std::path::Path::new(path);
    match path.strip_prefix("/var/lib/archipelago") {
        Ok(relative) => {
            anyhow::ensure!(
                relative
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_))),
                "Invalid declarative runtime path"
            );
            Ok(root.join(relative))
        }
        Err(_) => Ok(path.to_path_buf()),
    }
}

/// Render from the retained raw manifest, leaving it unchanged for the next
/// reconcile. Runtime-observed overrides are applied after this transformation.
pub(crate) fn resolve_runtime_paths(
    raw: &archipelago_container::AppManifest,
    root: &std::path::Path,
) -> Result<archipelago_container::AppManifest> {
    let mut manifest = raw.clone();
    for volume in &mut manifest.app.volumes {
        if volume.volume_type != "tmpfs" {
            volume.source = resolve_declared_runtime_path(root, &volume.source)?
                .to_string_lossy()
                .into_owned();
        }
    }
    for file in &mut manifest.app.files {
        file.path = resolve_declared_runtime_path(root, &file.path)?
            .to_string_lossy()
            .into_owned();
    }
    for cert in &mut manifest.app.container.generated_certs {
        cert.crt = resolve_declared_runtime_path(root, &cert.crt)?
            .to_string_lossy()
            .into_owned();
        cert.key = resolve_declared_runtime_path(root, &cert.key)?
            .to_string_lossy()
            .into_owned();
    }
    Ok(manifest)
}

/// Only the fixed uninstall table may supply `template`. No resolved mount or
/// manifest path is accepted as a cleanup target. Fail before constructing rm
/// arguments if the result is a root, ancestor, or private manager path.
pub(crate) fn app_cleanup_target(
    runtime_root: &std::path::Path,
    manager_root: &std::path::Path,
    template: &str,
) -> Result<PathBuf> {
    use std::path::{Component, Path};
    for root in [runtime_root, manager_root] {
        anyhow::ensure!(
            root.is_absolute()
                && root
                    .components()
                    .all(|part| matches!(part, Component::RootDir | Component::Normal(_))),
            "Invalid cleanup root"
        );
    }
    let relative = Path::new(template)
        .strip_prefix("/var/lib/archipelago")
        .context("Cleanup path is not a legacy app template")?;
    anyhow::ensure!(
        !relative.as_os_str().is_empty()
            && relative
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
        "Cleanup requires a nonempty relative app path"
    );
    // All admitted uninstall templates name a single app directory. Refuse
    // shared node state even on older installations where both roots coincide.
    anyhow::ensure!(
        relative.components().count() == 1,
        "Cleanup requires a direct app directory"
    );
    if manager_root == runtime_root {
        anyhow::ensure!(
            !matches!(
                relative.to_str(),
                Some(
                    "identity"
                        | "identities"
                        | "wallet"
                        | "wallets"
                        | "secrets"
                        | "config"
                        | "containers"
                        | "data"
                        | "kernel-security"
                        | "security"
                        | "blobs"
                        | "tor-config"
                        | "tor-hostnames"
                        | "update-transactions"
                        | "update-staging"
                        | "app-configs"
                )
            ),
            "Refusing cleanup of shared node state"
        );
    }
    let target = runtime_root.join(relative);
    anyhow::ensure!(
        target != runtime_root
            && target.starts_with(runtime_root)
            && !runtime_root.starts_with(&target)
            && !manager_root.starts_with(&target)
            && (manager_root == runtime_root || !target.starts_with(manager_root)),
        "Refusing cleanup of a data root or private manager tree"
    );
    Ok(target)
}

/// Remove one previously validated app data path after its containers stop.
pub(crate) async fn remove_app_data(path: &std::path::Path) -> Result<()> {
    use tokio::process::Command;
    let flags = ["-rf", "--one-file-system", "--preserve-root=all", "--"];
    // Most rootless app data belongs to the service user. Other apps use
    // subordinate IDs that the service can administer in its Podman namespace.
    let output = Command::new("rm").args(flags).arg(path).output().await?;
    if output.status.success() {
        return Ok(());
    }
    let rootless = Command::new("podman")
        .args(["unshare", "rm"])
        .args(flags)
        .arg(path)
        .output()
        .await?;
    if rootless.status.success() {
        return Ok(());
    }
    anyhow::ensure!(
        !crate::host_access::installed(),
        "Rootless app data cleanup failed: {}",
        String::from_utf8_lossy(&rootless.stderr).trim()
    );
    // Retain the existing legacy cleanup path for old host-owned directories.
    let legacy = Command::new("sudo")
        .args(["-n", "rm"])
        .args(flags)
        .arg(path)
        .output()
        .await?;
    anyhow::ensure!(
        legacy.status.success(),
        "App data cleanup failed: {}",
        String::from_utf8_lossy(&legacy.stderr).trim()
    );
    Ok(())
}

pub struct DevDataManager {
    dev_data_dir: PathBuf,
}

impl DevDataManager {
    pub fn new(dev_data_dir: PathBuf) -> Self {
        Self { dev_data_dir }
    }

    /// Get the dev data directory for an app
    pub fn get_app_data_dir(&self, app_id: &str) -> PathBuf {
        self.dev_data_dir.join(app_id)
    }

    /// Create data directory for an app
    pub async fn create_app_data_dir(&self, app_id: &str) -> Result<PathBuf> {
        let app_dir = self.get_app_data_dir(app_id);
        fs::create_dir_all(&app_dir)
            .await
            .with_context(|| format!("Failed to create app data directory: {:?}", app_dir))?;
        Ok(app_dir)
    }

    /// Map a volume source path to dev path
    pub fn map_volume_path(&self, app_id: &str, volume_source: &str) -> PathBuf {
        // If volume source is already in dev_data_dir, use it as-is
        if volume_source.starts_with(self.dev_data_dir.to_str().unwrap_or("")) {
            PathBuf::from(volume_source)
        } else {
            // Map production path to dev path
            // e.g., /var/lib/archipelago/bitcoin -> /tmp/archipelago-dev/bitcoin
            let app_dir = self.get_app_data_dir(app_id);

            // Extract the relative path from the production path
            if let Some(relative) = volume_source.strip_prefix("/var/lib/archipelago/") {
                app_dir.join(relative)
            } else if let Some(relative) = volume_source.strip_prefix("/var/lib/archipelago") {
                app_dir.join(relative)
            } else {
                // If it doesn't match expected pattern, use app_id as base
                app_dir.join(volume_source.trim_start_matches('/'))
            }
        }
    }

    /// Clean up app data directory
    pub async fn cleanup_app_data(&self, app_id: &str) -> Result<()> {
        let app_dir = self.get_app_data_dir(app_id);
        if app_dir.exists() {
            fs::remove_dir_all(&app_dir)
                .await
                .with_context(|| format!("Failed to remove app data directory: {:?}", app_dir))?;
        }
        Ok(())
    }

    /// Preserve app data (no-op for cleanup, used when removing container)
    pub async fn preserve_app_data(&self, _app_id: &str) -> Result<()> {
        // In dev mode, we might want to preserve data between container removals
        // This is a no-op by default, but can be extended
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn remove_app_data_stays_within_the_app_directory() {
        let root = tempfile::tempdir().unwrap();
        let app = root.path().join("example");
        let identity = root.path().join("identity");
        std::fs::create_dir(&app).unwrap();
        std::fs::write(&identity, b"retained").unwrap();
        std::fs::write(app.join("settings"), b"remove").unwrap();
        std::os::unix::fs::symlink(&identity, app.join("link")).unwrap();
        let target =
            app_cleanup_target(root.path(), root.path(), "/var/lib/archipelago/example").unwrap();
        remove_app_data(&target).await.unwrap();
        remove_app_data(&target).await.unwrap();
        assert!(!app.exists());
        assert_eq!(std::fs::read(identity).unwrap(), b"retained");
    }

    #[test]
    fn runtime_root_maps_only_host_app_paths() {
        let raw: archipelago_container::AppManifest = serde_yaml::from_str(r#"
app:
  id: example
  name: Example
  version: '1'
  container:
    image: docker.io/library/alpine:3
    generated_certs:
      - { crt: /var/lib/archipelago/example/tls.crt, key: /var/lib/archipelago/example/tls.key }
  volumes:
    - { type: bind, source: /var/lib/archipelago/example, target: /data }
    - { type: bind, source: /opt/external, target: /external }
  files:
    - { path: /var/lib/archipelago/example/config, content: 'keep /var/lib/archipelago inside content' }
"#).unwrap();
        let root = std::path::Path::new("/var/lib/archipelago/runtime-view");
        let manifest = resolve_runtime_paths(&raw, root).unwrap();
        let repeated = resolve_runtime_paths(&raw, root).unwrap();
        assert_eq!(
            manifest.app.volumes[0].source,
            repeated.app.volumes[0].source
        );
        assert_eq!(raw.app.volumes[0].source, "/var/lib/archipelago/example");
        assert_eq!(
            manifest.app.volumes[0].source,
            root.join("example").to_str().unwrap()
        );
        assert_eq!(manifest.app.volumes[0].target, "/data");
        assert_eq!(manifest.app.volumes[1].source, "/opt/external");
        assert_eq!(
            manifest.app.files[0].path,
            root.join("example/config").to_str().unwrap()
        );
        assert!(manifest.app.files[0]
            .content
            .contains("/var/lib/archipelago inside content"));
        assert_eq!(
            manifest.app.container.generated_certs[0].key,
            root.join("example/tls.key").to_str().unwrap()
        );
        assert_eq!(
            resolve_declared_runtime_path(root, "/var/lib/archipelago-other/data").unwrap(),
            PathBuf::from("/var/lib/archipelago-other/data")
        );
    }

    #[test]
    fn nested_runtime_root_never_becomes_an_app_cleanup_target() {
        use std::path::Path;
        let manager = Path::new("/srv/private-manager");
        for root in ["/var/lib/archipelago", "/var/lib/archipelago/runtime-view"] {
            let root = Path::new(root);
            let target =
                app_cleanup_target(root, manager, "/var/lib/archipelago/runtime-view").unwrap();
            assert_eq!(target, root.join("runtime-view"));
            assert_ne!(target, root);
            assert_ne!(target, root.join("lnd"));
            assert_eq!(
                resolve_declared_runtime_path(root, "/var/lib/archipelago/runtime-view").unwrap(),
                target
            );
            for invalid in [
                "/var/lib/archipelago",
                "/var/lib/archipelago/../lnd",
                "/var/lib/archipelago/x/../../lnd",
                "/srv/private-manager",
            ] {
                assert!(app_cleanup_target(root, manager, invalid).is_err());
            }
        }
        let root = Path::new("/srv/runtime");
        assert_eq!(
            app_cleanup_target(root, root, "/var/lib/archipelago/example").unwrap(),
            root.join("example")
        );
        for directory in [
            "wallet",
            "identity",
            "secrets",
            "update-transactions",
            "tor-config",
        ] {
            assert!(
                app_cleanup_target(root, root, &format!("/var/lib/archipelago/{directory}"))
                    .is_err()
            );
        }
        // Refuse both the manager directory itself and its ancestors/children.
        for template in [
            "/var/lib/archipelago/private",
            "/var/lib/archipelago/private/identity",
        ] {
            assert!(app_cleanup_target(root, &root.join("private"), template).is_err());
        }
        assert!(app_cleanup_target(
            root,
            &root.join("private/manager"),
            "/var/lib/archipelago/private"
        )
        .is_err());
    }

    #[tokio::test]
    async fn test_map_volume_path() {
        let temp_dir = std::env::temp_dir().join("test-archipelago");
        let manager = DevDataManager::new(temp_dir.clone());

        let dev_path = manager.map_volume_path("bitcoin-core", "/var/lib/archipelago/bitcoin");
        assert!(dev_path.to_string_lossy().contains("bitcoin-core"));

        // Cleanup
        let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    }

    #[tokio::test]
    async fn test_create_app_data_dir() {
        let temp_dir = std::env::temp_dir().join("test-archipelago-2");
        let manager = DevDataManager::new(temp_dir.clone());

        let app_dir = manager.create_app_data_dir("test-app").await.unwrap();
        assert!(app_dir.exists());

        // Cleanup
        let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    }
}
