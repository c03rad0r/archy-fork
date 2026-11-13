//! Explicit private installation binding for the metadata service. No key
//! generation, TOFU or public endpoint fallback. Unconfigured means Not offered.
use anyhow::{Context, Result};
use serde::Deserialize;
use std::{
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    time::Duration,
};

fn master_request_timeout(source: bool, fast_review: bool) -> Duration {
    if source || !fast_review {
        // A full saved master can take minutes to transfer and verify.
        Duration::from_secs(600)
    } else {
        // A completed-master revision can reuse its retained SHA only after
        // the app service verifies the exact current source binding. The hint
        // changes timeout policy only; it grants no admission authority.
        Duration::from_secs(15)
    }
}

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
        anyhow::ensure!(
            request.len() <= 48 * 1024,
            "Film admission request too large"
        );
        self.admit_path("/archipelago/native/metered-admissions/admit", request)
            .await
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
        fast_review: bool,
    ) -> Result<reqwest::Response> {
        self.master_request_with_timeout(
            source,
            fast_review,
            request,
            master_request_timeout(source, fast_review),
        )
        .await
    }

    async fn master_request_with_timeout(
        &self,
        source: bool,
        fast_review: bool,
        request: &[u8],
        timeout: Duration,
    ) -> Result<reqwest::Response> {
        anyhow::ensure!(request.len() <= 16 * 1024, "Master request too large");
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(timeout)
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
            .await
            .map_err(|error| {
                if !source && fast_review && error.is_timeout() {
                    anyhow::anyhow!("Saved master verification timed out. Retry this exact master; no registration was started.")
                } else {
                    error.into()
                }
            })?;
        anyhow::ensure!(
            response.status() == reqwest::StatusCode::CREATED,
            "Return to master review"
        );
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_timeout_does_not_shorten_source_transfer() {
        assert_eq!(master_request_timeout(false, true), Duration::from_secs(15));
        assert_eq!(
            master_request_timeout(false, false),
            Duration::from_secs(600)
        );
        assert_eq!(master_request_timeout(true, true), Duration::from_secs(600));
    }

    #[tokio::test]
    async fn stalled_read_only_resolve_fails_with_retryable_error() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let _hold_open = socket;
            tokio::time::sleep(Duration::from_millis(250)).await;
        });
        let config = AdmissionConfig {
            version: 1,
            node_did: String::new(),
            app_audience: String::new(),
            base_url: format!("http://{address}/"),
            service_public_key: String::new(),
        };
        let error = config
            .master_request_with_timeout(false, true, b"{}", Duration::from_millis(75))
            .await
            .expect_err("silent service must time out");
        assert!(error
            .to_string()
            .contains("Saved master verification timed out"));
        server.await.unwrap();
    }
}
