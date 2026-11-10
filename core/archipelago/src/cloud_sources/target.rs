use super::SourceKind;
use anyhow::{ensure, Result};
use archipelago_container::ContainerState;
#[cfg(test)]
use archipelago_container::{manifest::AppManifest, ContainerStatus};
use reqwest::{Client, Url};
use sha2::{Digest, Sha256};
use std::time::Duration;

#[cfg(test)]
#[path = "target_tests.rs"]
mod tests;

/// Private URL: application code cannot substitute a caller-controlled host.
#[derive(Clone)]
pub(crate) struct InstalledTarget {
    pub kind: SourceKind,
    pub installation: String,
    base: Url,
    pub(super) runtime_id: String,
    _lease: Option<std::sync::Arc<tokio::sync::OwnedMutexGuard<()>>>,
    _lifecycle_lease: Option<std::sync::Arc<std::fs::File>>,
}
impl InstalledTarget {
    pub async fn resolve(
        kind: SourceKind,
        orchestrator: &dyn crate::container::ContainerOrchestrator,
    ) -> Result<Self> {
        let binding = orchestrator
            .installed_runtime_binding(kind.app_id())
            .await?;
        Self::from_binding(kind, &binding)
    }
    fn from_binding(
        kind: SourceKind,
        binding: &crate::container::traits::InstalledRuntimeBinding,
    ) -> Result<Self> {
        let manifest = &binding.manifest;
        let runtime = &binding.runtime;
        let digest = binding.image_id.strip_prefix("sha256:").unwrap_or("");
        ensure!(
            digest.len() == 64
                && digest.bytes().all(|b| b.is_ascii_hexdigit())
                && manifest.app.container.image.as_deref() == Some(binding.image_id.as_str()),
            "Cloud source requires verified immutable image evidence"
        );
        ensure!(
            manifest.app.id == kind.app_id(),
            "Cloud source application mismatch"
        );
        ensure!(
            runtime.name.trim_start_matches('/')
                == crate::container::prod_orchestrator::compute_container_name(manifest),
            "Cloud source runtime does not match its installed application"
        );
        ensure!(
            runtime.state == ContainerState::Running,
            "Cloud source application is not running"
        );
        ensure!(
            !runtime.id.is_empty(),
            "Cloud source installation identity is unavailable"
        );
        let mappings: Vec<_> = manifest
            .app
            .ports
            .iter()
            .filter(|port| {
                port.bind == "127.0.0.1"
                    && (port.protocol.is_empty() || port.protocol == "tcp")
                    && runtime.ports.iter().any(|live| {
                        live == &format!("127.0.0.1:{}->{}/tcp", port.host, port.container)
                    })
            })
            .collect();
        ensure!(
            mappings.len() == 1,
            "Cloud source requires one verified loopback service endpoint"
        );
        let scope = serde_json::to_vec(&(
            kind,
            &manifest.app.id,
            &runtime.id,
            &runtime.image,
            &binding.image_id,
            mappings[0].host,
            mappings[0].container,
        ))?;
        Ok(Self {
            kind,
            runtime_id: runtime.id.clone(),
            installation: hex::encode(Sha256::digest(scope)),
            base: Url::parse(&format!("http://127.0.0.1:{}/", mappings[0].host))?,
            _lease: binding.lease.clone(),
            _lifecycle_lease: binding.lifecycle_lease.clone(),
        })
    }
    pub(super) fn url(&self, path: &[&str]) -> Result<Url> {
        let mut url = self.base.clone();
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| anyhow::anyhow!("Invalid installed source endpoint"))?;
        segments.clear();
        for segment in path {
            ensure!(
                !segment.is_empty()
                    && *segment != "."
                    && *segment != ".."
                    && !segment.chars().any(|c| c.is_control()),
                "Invalid Cloud source path component"
            );
            segments.push(segment);
        }
        drop(segments);
        Ok(url)
    }
    pub(super) fn client() -> Result<Client> {
        Ok(Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build()?)
    }
    pub(super) fn stream_client() -> Result<Client> {
        Ok(Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .build()?)
    }
    #[cfg(test)]
    pub(super) fn fixture(kind: SourceKind, port: u16) -> Self {
        Self {
            kind,
            installation: "synthetic-installation".into(),
            runtime_id: "fixture".into(),
            _lease: None,
            _lifecycle_lease: None,
            base: Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap(),
        }
    }
}
