//! Opt-in production connector against an actual disposable Nextcloud service.
//! The installed binding is synthetic; this is not RPC/browser/native acceptance.
use super::*;
use crate::container::ContainerOrchestrator;
use archipelago_container::{manifest::AppManifest, ContainerState, ContainerStatus};
use async_trait::async_trait;
use hyper::{body::to_bytes, HeaderMap, StatusCode};

pub(crate) struct ReadOnlyFixture {
    pub(crate) runtime_id: &'static str,
    pub(crate) kind: SourceKind,
}

#[async_trait]
impl ContainerOrchestrator for ReadOnlyFixture {
    async fn install(&self, _: &str) -> Result<String> {
        anyhow::bail!("Fixture forbids lifecycle mutations")
    }
    async fn start(&self, _: &str) -> Result<()> {
        anyhow::bail!("Fixture forbids lifecycle mutations")
    }
    async fn stop(&self, _: &str) -> Result<()> {
        anyhow::bail!("Fixture forbids lifecycle mutations")
    }
    async fn restart(&self, _: &str) -> Result<()> {
        anyhow::bail!("Fixture forbids lifecycle mutations")
    }
    async fn remove(&self, _: &str, _: bool) -> Result<()> {
        anyhow::bail!("Fixture forbids lifecycle mutations")
    }
    async fn upgrade(&self, _: &str) -> Result<()> {
        anyhow::bail!("Fixture forbids lifecycle mutations")
    }
    async fn status(&self, _: &str) -> Result<ContainerStatus> {
        anyhow::bail!("Only explicit source binding is available")
    }
    async fn list(&self) -> Result<Vec<ContainerStatus>> {
        anyhow::bail!("No broad runtime inventory is available")
    }
    async fn logs(&self, _: &str, _: u32) -> Result<Vec<String>> {
        anyhow::bail!("Fixture has no logs API")
    }
    async fn health(&self, _: &str) -> Result<String> {
        anyhow::bail!("Fixture has no health API")
    }
    async fn installed_runtime_binding(
        &self,
        app_id: &str,
    ) -> Result<crate::container::traits::InstalledRuntimeBinding> {
        let (expected_app, source, port) = match self.kind {
            SourceKind::Nextcloud => (
                "nextcloud",
                include_str!("../../../../apps/nextcloud/manifest.yml"),
                80,
            ),
            SourceKind::Immich => (
                "immich",
                include_str!("../../../../apps/immich/manifest.yml"),
                2283,
            ),
        };
        anyhow::ensure!(
            app_id == expected_app,
            "Fixture has no File Browser or other app"
        );
        let mut manifest: AppManifest = serde_yaml::from_str(source)?;
        // No host mapping: services listen in the verified network-none namespace.
        manifest.app.ports[0].host = port;
        let runtime = ContainerStatus {
            id: self.runtime_id.into(),
            name: crate::container::prod_orchestrator::compute_container_name(&manifest),
            state: ContainerState::Running,
            health: None,
            exit_code: None,
            started_at: None,
            image: manifest.app.container.image.clone().expect("source image"),
            image_id: None,
            created: String::new(),
            ports: vec![format!("127.0.0.1:{port}->{port}/tcp")],
            lan_address: None,
        };
        // Explicitly synthetic image evidence; production local-engine
        // attestation is tested separately, never credited by this fixture.
        let image_id = format!("sha256:{}", "ab".repeat(32));
        manifest.app.container.image = Some(image_id.clone());
        Ok(crate::container::traits::InstalledRuntimeBinding {
            manifest,
            runtime,
            image_id,
            lease: None,
            lifecycle_lease: None,
        })
    }
}

fn browse_request(connection: &str) -> BrowseRequest {
    BrowseRequest {
        connection_id: connection.into(),
        page: Some(1),
        folder: None,
        listing_revision: None,
        album_id: None,
    }
}
fn stream_request(item: &SourceItem) -> handles::StreamRequest {
    handles::StreamRequest {
        connection_id: item.source.connection_id.clone(),
        upstream_id: item.upstream_id.clone(),
        revision: item.revision.clone(),
        locator: item.locator.clone(),
        download: true,
    }
}

#[tokio::test]
#[ignore = "requires validated disposable Nextcloud29 namespace through test-backend-isolated.sh"]
async fn nextcloud_actual_upstream_connector_without_filebrowser() -> Result<()> {
    anyhow::ensure!(
        std::env::var("ARCHY_TEST_ISOLATED").as_deref() == Ok("1"),
        "Isolated runner required"
    );
    anyhow::ensure!(
        std::env::var("ARCHY_TEST_CLOUD_UPSTREAM").as_deref() == Ok("nextcloud29"),
        "Validated actual-upstream fixture required"
    );
    // Podman supplies the immutable image's /etc (not the host's /etc).
    // The older bwrap assertion that /etc/passwd must be absent is invalid
    // here. Prove the runner's host-only synthetic canary is hidden instead,
    // and that service/container state starts empty in private tmpfs mounts.
    let canary = std::env::var("ARCHY_TEST_HOST_CANARY")
        .context("Podman runner host-only canary required")?;
    anyhow::ensure!(
        canary.starts_with("/tmp/archy-cloud-test.")
            && canary.ends_with("/host-only-canary")
            && !canary.contains(".."),
        "Invalid host-only canary path"
    );
    assert!(!Path::new(&canary).exists());
    assert!(!Path::new("/workspace/.git").exists());
    assert!(!Path::new("/run/podman/podman.sock").exists());
    assert!(!Path::new("/run/dbus/system_bus_socket").exists());
    for directory in ["/var/lib/containers", "/var/lib/archipelago", "/root"] {
        assert!(std::fs::read_dir(directory)?.next().is_none());
    }
    let root = tempfile::tempdir()?;
    tokio::fs::create_dir(root.path().join("identity")).await?;
    tokio::fs::write(root.path().join("identity/node_key"), [0xAB; 32]).await?;
    let runtime = ReadOnlyFixture {
        runtime_id: "disposable-nextcloud-runtime",
        kind: SourceKind::Nextcloud,
    };
    let alice = connect(
        root.path(),
        &runtime,
        SourceCredential::Nextcloud {
            login: "alice".into(),
            password: "Synthetic-Cloud-A-Only-2026!".into(),
        },
    )
    .await?;
    let bob = connect(
        root.path(),
        &runtime,
        SourceCredential::Nextcloud {
            login: "bob".into(),
            password: "Synthetic-Cloud-B-Only-2026!".into(),
        },
    )
    .await?;
    assert_eq!(alice.account_id, "alice");
    assert_eq!(bob.account_id, "bob");
    assert_ne!(alice.connection_id, bob.connection_id);
    assert_eq!(configured(root.path()).await?.len(), 2);
    let encrypted = tokio::fs::read(
        root.path()
            .join("cloud-sources")
            .join(format!("{}.secret", alice.connection_id)),
    )
    .await?;
    let password = b"Synthetic-Cloud-A-Only-2026!";
    assert!(!encrypted.windows(password.len()).any(|w| w == password));
    let page = browse(root.path(), &runtime, browse_request(&alice.connection_id)).await?;
    let item = page
        .items
        .iter()
        .find(|item| item.name == "contract.txt")
        .context("Actual DAV file absent")?;
    assert_eq!(item.source, alice);
    assert_eq!(item.size, Some(8));
    assert!(item.download && !item.directory);
    assert!(
        browse(root.path(), &runtime, browse_request(&bob.connection_id))
            .await?
            .items
            .iter()
            .all(|item| item.name != "contract.txt")
    );
    let handle = prepare_stream(root.path(), "fixture-owner-session", stream_request(item)).await?;
    assert!(open_stream(
        root.path(),
        &runtime,
        "different-session",
        &handle,
        &HeaderMap::new()
    )
    .await
    .is_err());
    let full = open_stream(
        root.path(),
        &runtime,
        "fixture-owner-session",
        &handle,
        &HeaderMap::new(),
    )
    .await?;
    assert_eq!(full.status(), StatusCode::OK);
    assert!(full.headers()["cache-control"]
        .to_str()?
        .contains("no-store"));
    assert_eq!(&to_bytes(full.into_body()).await?[..], b"abcdefgh");
    let mut range = HeaderMap::new();
    range.insert("range", "bytes=2-5".parse()?);
    let partial = open_stream(
        root.path(),
        &runtime,
        "fixture-owner-session",
        &handle,
        &range,
    )
    .await?;
    assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(partial.headers()["content-range"], "bytes 2-5/8");
    assert_eq!(&to_bytes(partial.into_body()).await?[..], b"cdef");
    let mut forged = stream_request(item);
    forged.connection_id = bob.connection_id.clone();
    let foreign = prepare_stream(root.path(), "fixture-owner-session", forged).await?;
    assert!(open_stream(
        root.path(),
        &runtime,
        "fixture-owner-session",
        &foreign,
        &HeaderMap::new()
    )
    .await
    .is_err());
    let mut stale = stream_request(item);
    stale.revision = "changed-revision".into();
    let stale_handle = prepare_stream(root.path(), "fixture-owner-session", stale).await?;
    assert!(open_stream(
        root.path(),
        &runtime,
        "fixture-owner-session",
        &stale_handle,
        &HeaderMap::new()
    )
    .await
    .is_err());
    let replacement = ReadOnlyFixture {
        runtime_id: "recreated-runtime",
        kind: SourceKind::Nextcloud,
    };
    assert!(open_stream(
        root.path(),
        &replacement,
        "fixture-owner-session",
        &handle,
        &HeaderMap::new()
    )
    .await
    .is_err());
    disconnect(root.path(), &alice.connection_id).await?;
    assert!(open_stream(
        root.path(),
        &runtime,
        "fixture-owner-session",
        &handle,
        &HeaderMap::new()
    )
    .await
    .is_err());
    assert_eq!(configured(root.path()).await?.len(), 1);
    assert!(
        browse(root.path(), &runtime, browse_request(&bob.connection_id))
            .await
            .is_ok()
    );
    Ok(())
}
