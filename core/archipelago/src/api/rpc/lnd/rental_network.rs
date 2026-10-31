//! Rental-only local LND authority. Never use insecure legacy clients or learn
//! trust from a remote certificate/invoice. No public RPC is enabled here.
use super::{read_lnd_admin_macaroon, LND_REST_BASE_URL};
use crate::{
    api::rpc::RpcHandler,
    content_lightning::{BuyerRecord, Journal},
};
use anyhow::{Context, Result};
use std::{io::Read, os::unix::fs::OpenOptionsExt, path::Path, time::Duration};

const MAX_CERT: u64 = 65536;
const MAX_INFO: usize = 16384;

fn read_certificate(path: &Path) -> Result<Vec<u8>> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    anyhow::ensure!(
        metadata.is_file() && metadata.len() > 0 && metadata.len() <= MAX_CERT,
        "Installed LND certificate unavailable"
    );
    let mut pem = Vec::new();
    file.take(MAX_CERT + 1).read_to_end(&mut pem)?;
    anyhow::ensure!(
        pem.len() as u64 <= MAX_CERT,
        "Installed LND certificate too large"
    );
    Ok(pem)
}

// LND's self-signed TLS certificate has CA=true. Public-PKI end-entity
// validation rejects that profile. Use the SAME installation-owned exact-cert
// authority as the existing BTCPay thumbprint contract, not an accept-any TLS
// verifier. Rustls still verifies TLS handshake signatures/proof of key possession.
struct InstalledCertificate(Vec<u8>);
impl tokio_rustls::rustls::client::ServerCertVerifier for InstalledCertificate {
    fn verify_server_cert(
        &self,
        end_entity: &tokio_rustls::rustls::Certificate,
        _intermediates: &[tokio_rustls::rustls::Certificate],
        server_name: &tokio_rustls::rustls::ServerName,
        _scts: &mut dyn Iterator<Item = &[u8]>,
        _ocsp_response: &[u8],
        _now: std::time::SystemTime,
    ) -> std::result::Result<
        tokio_rustls::rustls::client::ServerCertVerified,
        tokio_rustls::rustls::Error,
    > {
        let expected = tokio_rustls::rustls::ServerName::IpAddress(std::net::IpAddr::V4(
            std::net::Ipv4Addr::LOCALHOST,
        ));
        if server_name == &expected && end_entity.0 == self.0 {
            Ok(tokio_rustls::rustls::client::ServerCertVerified::assertion())
        } else {
            Err(tokio_rustls::rustls::Error::General(
                "Installed local LND TLS identity changed".into(),
            ))
        }
    }
}

fn pinned_client(pem: &[u8]) -> Result<reqwest::Client> {
    let certificates = rustls_pemfile::certs(&mut std::io::Cursor::new(pem))?;
    anyhow::ensure!(
        certificates.len() == 1,
        "Expected one installed LND certificate"
    );
    // Parse before any credentials are loaded. No system roots, issuer-chain
    // substitution, TOFU or remote certificate replacement are accepted.
    webpki::EndEntityCert::try_from(certificates[0].as_slice())
        .map_err(|_| anyhow::anyhow!("Invalid installed LND certificate"))?;
    let tls = tokio_rustls::rustls::ClientConfig::builder()
        .with_safe_defaults()
        .with_custom_certificate_verifier(std::sync::Arc::new(InstalledCertificate(
            certificates[0].clone(),
        )))
        .with_no_client_auth();
    Ok(reqwest::Client::builder()
        .no_proxy()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .use_preconfigured_tls(tls)
        .build()?)
}

pub(super) async fn installed_client() -> Result<(reqwest::Client, String)> {
    let path = Path::new(crate::container::lnd::DEFAULT_DATA_DIR).join("tls.cert");
    let pem = tokio::task::spawn_blocking(move || read_certificate(&path)).await??;
    let client = pinned_client(&pem)?;
    let macaroon = hex::encode(read_lnd_admin_macaroon().await?);
    Ok((client, macaroon))
}

pub(super) async fn get_info(
    client: &reqwest::Client,
    url: &str,
    macaroon: &str,
) -> Result<serde_json::Value> {
    let mut response = client
        .get(url)
        .header("Grpc-Metadata-macaroon", macaroon)
        .send()
        .await?;
    anyhow::ensure!(
        response.status() == reqwest::StatusCode::OK,
        "Native LND info unavailable"
    );
    anyhow::ensure!(
        response
            .content_length()
            .is_none_or(|size| size <= MAX_INFO as u64),
        "Native LND info too large"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(
            bytes.len().saturating_add(chunk.len()) <= MAX_INFO,
            "Native LND info too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&bytes)?)
}

impl RpcHandler {
    /// Caller still needs original consent, registration and rail admission.
    /// This prepares only private provenance/intent, never an instrument/payment.
    pub(crate) async fn prepare_native_rental_buyer(&self, prepared: &BuyerRecord) -> Result<()> {
        crate::lightning_rental_protocol::recovery_path(&prepared.binding)?;
        let identity =
            crate::identity::NodeIdentity::load_existing(&self.config.data_dir.join("identity"))
                .await?;
        let peer = crate::federation::load_unique_payment_peer(
            &self.config.data_dir,
            &prepared.seller_onion,
        )
        .await?;
        anyhow::ensure!(
            identity.did_key()? == prepared.binding.buyer_did
                && peer.did == prepared.binding.seller_did
                && peer.did != prepared.binding.buyer_did,
            "Original native rental principals changed"
        );
        // Same installation-owned certificate authority used by the existing
        // BTCPay connection thumbprint builder. No credential read in fixtures.
        let (client, macaroon) = installed_client().await?;
        let info = get_info(
            &client,
            &format!("{LND_REST_BASE_URL}/v1/getinfo"),
            &macaroon,
        )
        .await
        .context("Trusted native network unavailable; no invoice requested")?;
        // Never hold the journal while awaiting the local wallet, either.
        let journal = Journal::open(&self.config.data_dir).await?;
        journal.prepare_buyer_rental_native_network(prepared, &info)
    }
}

#[cfg(test)]
#[path = "rental_invoice_http_tests.rs"]
mod invoice_http_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    pub(super) struct CertificateFixture {
        _root: tempfile::TempDir,
        pub(super) pem: Vec<u8>,
        pub(super) key: Vec<u8>,
    }
    pub(super) fn certificate() -> CertificateFixture {
        let root = tempfile::tempdir().unwrap();
        let cert = root.path().join("cert.pem");
        let key = root.path().join("key.pem");
        let result = std::process::Command::new("timeout")
            .args([
                "5",
                "openssl",
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-days",
                "1",
                "-subj",
                "/CN=isolated-rental-fixture",
                "-addext",
                "subjectAltName=IP:127.0.0.1",
                "-addext",
                "basicConstraints=critical,CA:TRUE",
                "-addext",
                "extendedKeyUsage=serverAuth",
                "-keyout",
                key.to_str().unwrap(),
                "-out",
                cert.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "fixture certificate generation failed"
        );
        CertificateFixture {
            pem: read_certificate(&cert).unwrap(),
            key: std::fs::read(key).unwrap(),
            _root: root,
        }
    }
    async fn server(
        cert: &CertificateFixture,
        response: String,
    ) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let certificates = rustls_pemfile::certs(&mut std::io::Cursor::new(&cert.pem))
            .unwrap()
            .into_iter()
            .map(tokio_rustls::rustls::Certificate)
            .collect();
        let key = rustls_pemfile::pkcs8_private_keys(&mut std::io::Cursor::new(&cert.key))
            .unwrap()
            .remove(0);
        let config = tokio_rustls::rustls::ServerConfig::builder()
            .with_safe_defaults()
            .with_no_client_auth()
            .with_single_cert(certificates, tokio_rustls::rustls::PrivateKey(key))
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://{}/v1/getinfo", listener.local_addr().unwrap());
        let count = Arc::new(AtomicUsize::new(0));
        let captured = count.clone();
        let task = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
            if let Ok(mut stream) = acceptor.accept(socket).await {
                let mut buffer = [0; 4096];
                if stream.read(&mut buffer).await.is_ok_and(|size| size > 0) {
                    captured.fetch_add(1, Ordering::SeqCst);
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                }
            }
        });
        (url, count, task)
    }
    fn ok_response(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }
    #[tokio::test]
    async fn pinned_local_tls_accepts_only_installed_authority_and_bounded_info() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let cert = certificate();
            let other = certificate();
            let body = r#"{"chains":[{"chain":"bitcoin","network":"mainnet"}]}"#;
            let (url, count, task) = server(&cert, ok_response(body)).await;
            let info = get_info(&pinned_client(&cert.pem).unwrap(), &url, "fixture-only")
                .await
                .unwrap();
            assert_eq!(info["chains"][0]["network"], "mainnet");
            task.await.unwrap();
            assert_eq!(count.load(Ordering::SeqCst), 1);
            let (url, count, task) = server(&cert, ok_response(body)).await;
            assert!(
                get_info(&pinned_client(&other.pem).unwrap(), &url, "fixture-only")
                    .await
                    .is_err()
            );
            task.await.unwrap();
            assert_eq!(count.load(Ordering::SeqCst), 0);
            // Knowing/copying the public installed certificate is insufficient:
            // default rustls handshake signature checks must remain effective.
            let mismatch = CertificateFixture {
                _root: tempfile::tempdir().unwrap(),
                pem: cert.pem.clone(),
                key: other.key.clone(),
            };
            let (url, count, task) = server(&mismatch, ok_response(body)).await;
            assert!(
                get_info(&pinned_client(&cert.pem).unwrap(), &url, "fixture-only")
                    .await
                    .is_err()
            );
            task.await.unwrap();
            assert_eq!(count.load(Ordering::SeqCst), 0);
            let (url, _, task) = server(&cert, ok_response(&"x".repeat(MAX_INFO + 1))).await;
            assert!(
                get_info(&pinned_client(&cert.pem).unwrap(), &url, "fixture-only")
                    .await
                    .is_err()
            );
            task.await.unwrap();
        })
        .await
        .expect("bounded isolated TLS fixture");
    }
    #[tokio::test]
    async fn redirect_does_not_forward_native_auth_to_another_tls_origin() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let cert = certificate();
            let (target, count, target_task) = server(&cert, ok_response("{}")).await;
            let (url, _, task) = server(&cert, format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")).await;
            assert!(get_info(&pinned_client(&cert.pem).unwrap(), &url, "fixture-only").await.is_err());
            task.await.unwrap();
            assert_eq!(count.load(Ordering::SeqCst), 0);
            target_task.abort(); let _ = target_task.await;
        }).await.expect("bounded redirect refusal");
    }
    #[test]
    fn certificate_inputs_fail_closed_without_remote_trust_fallback() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("cert");
        assert!(read_certificate(&file).is_err());
        std::fs::write(&file, b"not a certificate").unwrap();
        assert!(pinned_client(&read_certificate(&file).unwrap()).is_err());
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(read_certificate(&link).is_err());
        std::fs::write(&file, vec![0; MAX_CERT as usize + 1]).unwrap();
        assert!(read_certificate(&file).is_err());
    }
}
