//! Explicit private installation binding for the metadata service. No key
//! generation, TOFU or public endpoint fallback. Unconfigured means Not offered.
use anyhow::{Context, Result};
use serde::Deserialize;
use std::{
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AdmissionConfig {
    version: u8,
    node_did: String,
    app_audience: String,
    base_url: String,
    pub service_public_key: String,
}
impl AdmissionConfig {
    pub(crate) fn load(
        data: &Path,
        pin: &crate::media_registration::InstallationPin,
    ) -> Result<Self> {
        Self::load_named(data, pin, "native-rental-admission.json")
    }
    pub(crate) fn load_master(
        data: &Path,
        pin: &crate::media_registration::InstallationPin,
    ) -> Result<Self> {
        Self::load_named(data, pin, "app-master-admission.json")
    }
    fn load_named(
        data: &Path,
        pin: &crate::media_registration::InstallationPin,
        name: &str,
    ) -> Result<Self> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(data.join(name))
            .context("Not offered")?;
        let metadata = file.metadata()?;
        anyhow::ensure!(
            metadata.is_file()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.mode() & 0o077 == 0
                && metadata.len() <= 4096,
            "Not offered"
        );
        let mut bytes = Vec::new();
        file.take(4097).read_to_end(&mut bytes)?;
        anyhow::ensure!(bytes.len() <= 4096, "Not offered");
        let config: Self = serde_json::from_slice(&bytes)?;
        config.validate(pin)?;
        Ok(config)
    }
    fn validate(&self, pin: &crate::media_registration::InstallationPin) -> Result<()> {
        let url = reqwest::Url::parse(&self.base_url)?;
        anyhow::ensure!(
            self.version == 1
                && self.node_did == pin.node_did
                && self.app_audience == pin.app_audience
                && self.service_public_key.len() == 64
                && self
                    .service_public_key
                    .bytes()
                    .all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
                && url.scheme() == "http"
                && url.host_str() == Some("127.0.0.1")
                && url.port().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.path() == "/",
            "Not offered"
        );
        Ok(())
    }
    pub(crate) async fn admit(&self, request: &[u8]) -> Result<Vec<u8>> {
        self.admit_path(
            crate::native_publication_admission::Action::Admit.path(),
            request,
        )
        .await
    }
    pub(crate) async fn onchain_admit(&self, request: &[u8]) -> Result<Vec<u8>> {
        self.admit_path("/archipelago/native/onchain-admissions/admit", request)
            .await
    }
    pub(crate) async fn metered_admit(&self, request: &[u8]) -> Result<Vec<u8>> {
        anyhow::ensure!(request.len() <= 48 * 1024, "Film admission request too large");
        self.admit_path("/archipelago/native/metered-admissions/admit", request).await
    }
    async fn admit_path(&self, path: &str, request: &[u8]) -> Result<Vec<u8>> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(15))
            .build()?;
        let url = reqwest::Url::parse(&self.base_url)?.join(path)?;
        let mut response = client
            .post(url)
            .header("Content-Type", "application/json")
            .body(request.to_vec())
            .send()
            .await?;
        // Nest's POST admit contract is 201, including replay. Lookup is 200;
        // neither an arbitrary 2xx nor a redirect is admission evidence.
        anyhow::ensure!(
            response.status() == reqwest::StatusCode::CREATED,
            "Not offered"
        );
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            anyhow::ensure!(
                bytes.len().saturating_add(chunk.len()) <= 64 * 1024,
                "Not offered"
            );
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
    pub(crate) async fn metered_master_request(
        &self,
        segment: bool,
        request: &[u8],
    ) -> Result<reqwest::Response> {
        anyhow::ensure!(request.len() <= 20 * 1024, "Master request too large");
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(600))
            .build()?;
        let path = if segment {
            "/archipelago/native/metered-master/segment"
        } else {
            "/archipelago/native/metered-master/descriptor"
        };
        let response = client
            .post(reqwest::Url::parse(&self.base_url)?.join(path)?)
            .header("Content-Type", "application/json")
            .body(request.to_vec())
            .send()
            .await?;
        anyhow::ensure!(
            response.status() == reqwest::StatusCode::CREATED,
            "Original metered master unavailable"
        );
        Ok(response)
    }
    pub(crate) async fn master_request(
        &self,
        source: bool,
        request: &[u8],
    ) -> Result<reqwest::Response> {
        anyhow::ensure!(request.len() <= 16 * 1024, "Master request too large");
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(600))
            .build()?;
        let path = if source {
            "/archipelago/app-master-v2/source"
        } else {
            "/archipelago/app-master-v2/resolve"
        };
        let response = client
            .post(reqwest::Url::parse(&self.base_url)?.join(path)?)
            .header("Content-Type", "application/json")
            .body(request.to_vec())
            .send()
            .await?;
        anyhow::ensure!(
            response.status() == reqwest::StatusCode::CREATED,
            "Return to master review"
        );
        Ok(response)
    }
}
