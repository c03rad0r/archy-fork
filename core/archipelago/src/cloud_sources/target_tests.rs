//! Synthetic binding fixtures, not installed image/engine acceptance.
use super::*;
use crate::container::traits::InstalledRuntimeBinding;

fn shipped(kind: SourceKind) -> (AppManifest, ContainerStatus) {
    let text = match kind {
        SourceKind::Nextcloud => include_str!("../../../../apps/nextcloud/manifest.yml"),
        SourceKind::Immich => include_str!("../../../../apps/immich/manifest.yml"),
    };
    let manifest: AppManifest = serde_yaml::from_str(text).unwrap();
    let runtime = ContainerStatus {
        id: "synthetic-container-id".into(),
        name: crate::container::prod_orchestrator::compute_container_name(&manifest),
        state: ContainerState::Running,
        health: None,
        exit_code: None,
        started_at: None,
        image: manifest
            .app
            .container
            .image
            .clone()
            .expect("shipped source image"),
        image_id: None,
        created: String::new(),
        ports: manifest
            .app
            .ports
            .iter()
            .map(|p| format!("{}:{}->{}/tcp", p.bind, p.host, p.container))
            .collect(),
        lan_address: None,
    };
    (manifest, runtime)
}

// Test-only attestor. Production obtains actual immutable IDs from the local
// engine and effective installed recipe; it does not hash image-name claims.
fn proof(manifest: &AppManifest, runtime: &ContainerStatus) -> Result<InstalledRuntimeBinding> {
    ensure!(
        manifest.app.container.image.as_deref() == Some(runtime.image.as_str()),
        "Synthetic runtime drift"
    );
    let image_id = format!(
        "sha256:{}",
        hex::encode(Sha256::digest(runtime.image.as_bytes()))
    );
    let mut manifest = manifest.clone();
    manifest.app.container.image = Some(image_id.clone());
    Ok(InstalledRuntimeBinding {
        manifest,
        runtime: runtime.clone(),
        image_id,
        lease: None,
        lifecycle_lease: None,
    })
}
fn target(
    kind: SourceKind,
    manifest: &AppManifest,
    runtime: &ContainerStatus,
) -> Result<InstalledTarget> {
    InstalledTarget::from_binding(kind, &proof(manifest, runtime)?)
}

#[tokio::test]
async fn cloud_target_retains_lifecycle_lease_until_adapter_drops() {
    let lock = std::sync::Arc::new(tokio::sync::Mutex::new(()));
    let (manifest, runtime) = shipped(SourceKind::Nextcloud);
    let mut binding = proof(&manifest, &runtime).unwrap();
    binding.lease = Some(std::sync::Arc::new(lock.clone().lock_owned().await));
    let target = InstalledTarget::from_binding(SourceKind::Nextcloud, &binding).unwrap();
    drop(binding);
    assert!(lock.try_lock().is_err());
    drop(target);
    assert!(lock.try_lock().is_ok());
}

#[test]
fn cloud_shipped_sources_bind_only_their_own_loopback_runtime_without_filebrowser() {
    for kind in [SourceKind::Nextcloud, SourceKind::Immich] {
        let (manifest, runtime) = shipped(kind);
        let target = target(kind, &manifest, &runtime).unwrap();
        assert_eq!(target.kind, kind);
        assert_eq!(target.base.host_str(), Some("127.0.0.1"));
        assert_eq!(target.base.port(), Some(manifest.app.ports[0].host));
        assert!(!runtime.name.contains("filebrowser"));
        assert_eq!(target.installation.len(), 64);
    }
}

#[test]
fn cloud_binding_refuses_wrong_app_runtime_stop_and_unverified_ports() {
    for kind in [SourceKind::Nextcloud, SourceKind::Immich] {
        let (manifest, runtime) = shipped(kind);
        let mut changed = runtime.clone();
        changed.name = "filebrowser".into();
        assert!(target(kind, &manifest, &changed).is_err());
        for state in [
            ContainerState::Stopped,
            ContainerState::Stopping,
            ContainerState::Created,
            ContainerState::Paused,
        ] {
            changed = runtime.clone();
            changed.state = state;
            assert!(target(kind, &manifest, &changed).is_err());
        }
        changed = runtime.clone();
        changed.id.clear();
        assert!(target(kind, &manifest, &changed).is_err());
        changed = runtime.clone();
        changed.ports.clear();
        assert!(target(kind, &manifest, &changed).is_err());
        changed = runtime.clone();
        changed.ports[0] = changed.ports[0].replace("127.0.0.1", "0.0.0.0");
        assert!(target(kind, &manifest, &changed).is_err());
        let mut wrong = manifest.clone();
        wrong.app.id = "filebrowser".into();
        assert!(target(kind, &wrong, &runtime).is_err());
        let mut ambiguous = manifest.clone();
        ambiguous.app.ports.push(ambiguous.app.ports[0].clone());
        assert!(target(kind, &ambiguous, &runtime).is_err());
    }
}

#[test]
fn cloud_binding_requires_immutable_evidence_and_rejects_unaccepted_replacements() {
    for kind in [SourceKind::Nextcloud, SourceKind::Immich] {
        let (manifest, runtime) = shipped(kind);
        let mut changed = runtime.clone();
        changed.image = "synthetic-replacement-image".into();
        assert!(target(kind, &manifest, &changed).is_err());
        let mut binding = proof(&manifest, &runtime).unwrap();
        binding.image_id.clear();
        assert!(InstalledTarget::from_binding(kind, &binding).is_err());
        let mut binding = proof(&manifest, &runtime).unwrap();
        binding.manifest.app.container.image = Some("unverified".into());
        assert!(InstalledTarget::from_binding(kind, &binding).is_err());
    }
}

#[test]
fn cloud_installation_identity_changes_on_recreation_accepted_image_or_endpoint_change() {
    for kind in [SourceKind::Nextcloud, SourceKind::Immich] {
        let (manifest, runtime) = shipped(kind);
        let original = target(kind, &manifest, &runtime).unwrap();
        let mut changed = runtime.clone();
        changed.id = "replacement-runtime".into();
        assert_ne!(
            original.installation,
            target(kind, &manifest, &changed).unwrap().installation
        );
        let mut accepted = manifest.clone();
        accepted.app.container.image = Some("synthetic-accepted-upgrade".into());
        changed = runtime.clone();
        changed.image = "synthetic-accepted-upgrade".into();
        assert_ne!(
            original.installation,
            target(kind, &accepted, &changed).unwrap().installation
        );
        let mut moved = manifest.clone();
        moved.app.ports[0].host += 1;
        changed = runtime.clone();
        let p = &moved.app.ports[0];
        changed.ports = vec![format!("127.0.0.1:{}->{}/tcp", p.host, p.container)];
        assert_ne!(
            original.installation,
            target(kind, &moved, &changed).unwrap().installation
        );
        assert!(target(kind, &manifest, &changed).is_err());
    }
}
