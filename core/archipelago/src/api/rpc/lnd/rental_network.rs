//! Rental-only local LND authority. Never use insecure legacy clients or learn
//! trust from a remote certificate/invoice. No public RPC is enabled here.
use super::{read_lnd_admin_macaroon, LND_REST_BASE_URL};
use crate::{
    api::rpc::RpcHandler,
    content_lightning::{BuyerRecord, Journal},
};
use anyhow::{Context, Result};
use rustls_pki_types::{pem::PemObject, CertificateDer, ServerName, UnixTime};
use std::{io::Read, os::unix::fs::OpenOptionsExt, path::Path, time::Duration};
use tokio_rustls::rustls::{
    self,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider},
    DigitallySignedStruct, SignatureScheme,
};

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
#[derive(Debug)]
struct InstalledCertificate {
    certificate: CertificateDer<'static>,
    provider: std::sync::Arc<CryptoProvider>,
}
impl ServerCertVerifier for InstalledCertificate {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let expected = ServerName::from(std::net::Ipv4Addr::LOCALHOST);
        if server_name == &expected && end_entity == &self.certificate {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "Installed local LND TLS identity changed".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            signature,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            signature,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn pinned_client(pem: &[u8]) -> Result<reqwest::Client> {
    let mut certificates =
        CertificateDer::pem_slice_iter(pem).collect::<std::result::Result<Vec<_>, _>>()?;
    anyhow::ensure!(
        certificates.len() == 1,
        "Expected one installed LND certificate"
    );
    // Parse before any credentials are loaded. No system roots, issuer-chain
    // substitution, TOFU or remote certificate replacement are accepted.
    rustls::server::ParsedCertificate::try_from(&certificates[0])
        .map_err(|_| anyhow::anyhow!("Invalid installed LND certificate"))?;
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let verifier = InstalledCertificate {
        certificate: certificates.remove(0),
        provider: provider.clone(),
    };
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(std::sync::Arc::new(verifier))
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
        server_with_versions(cert, response, rustls::DEFAULT_VERSIONS).await
    }
    async fn server_with_versions(
        cert: &CertificateFixture,
        response: String,
        versions: &[&'static rustls::SupportedProtocolVersion],
    ) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let certificates = CertificateDer::pem_slice_iter(&cert.pem)
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        let key = rustls_pki_types::PrivateKeyDer::from_pem_slice(&cert.key).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        // Test-only resolver deliberately permits the mismatched-key adversary.
        // with_single_cert now rejects mismatches at construction, which would
        // bypass the client's handshake-signature regression this fixture tests.
        let certified = rustls::sign::CertifiedKey::new(
            certificates,
            provider.key_provider.load_private_key(key).unwrap(),
        );
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(versions)
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(certified)));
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
            for version in [&rustls::version::TLS12, &rustls::version::TLS13] {
                let (url, count, task) =
                    server_with_versions(&cert, ok_response(body), &[version]).await;
                let info = get_info(&pinned_client(&cert.pem).unwrap(), &url, "fixture-only")
                    .await
                    .unwrap();
                assert_eq!(info["chains"][0]["network"], "mainnet");
                task.await.unwrap();
                assert_eq!(count.load(Ordering::SeqCst), 1);
            }
            let (url, count, task) = server(&cert, ok_response(body)).await;
            assert!(
                get_info(&pinned_client(&other.pem).unwrap(), &url, "fixture-only")
                    .await
                    .is_err()
            );
            task.await.unwrap();
            assert_eq!(count.load(Ordering::SeqCst), 0);
            // Knowing/copying the public installed certificate is insufficient:
            // the provider-backed TLS 1.2 and 1.3 signature checks must remain effective.
            let mismatch = CertificateFixture {
                _root: tempfile::tempdir().unwrap(),
                pem: cert.pem.clone(),
                key: other.key.clone(),
            };
            for version in [&rustls::version::TLS12, &rustls::version::TLS13] {
                let (url, count, task) =
                    server_with_versions(&mismatch, ok_response(body), &[version]).await;
                assert!(
                    get_info(&pinned_client(&cert.pem).unwrap(), &url, "fixture-only")
                        .await
                        .is_err()
                );
                task.await.unwrap();
                assert_eq!(count.load(Ordering::SeqCst), 0);
            }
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

/// Read-only availability for a publisher's receiving choices.
impl crate::api::rpc::RpcHandler {
    pub(in crate::api::rpc) async fn native_lightning_receiving_available(&self) -> bool {
        let check = async {
            let (client, macaroon) = installed_client().await?;
            let info = get_info(
                &client,
                &format!("{}/v1/getinfo", super::LND_REST_BASE_URL),
                &macaroon,
            )
            .await?;
            crate::content_lightning::native_rental_network(&info)?;
            crate::content_lightning::checkout::native_payee(&info)?;
            anyhow::ensure!(
                info["synced_to_chain"].as_bool() == Some(true),
                "Wallet is syncing"
            );
            Ok::<_, anyhow::Error>(())
        };
        matches!(
            tokio::time::timeout(std::time::Duration::from_secs(3), check).await,
            Ok(Ok(()))
        )
    }
}
