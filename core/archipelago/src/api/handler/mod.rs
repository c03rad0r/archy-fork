mod blob;
mod cdp;
#[cfg(test)]
mod cloud_browser_tests;
mod cloud_purchase;
mod cloud_sources;
mod content;
mod dwn;
mod film_playback;
pub(crate) mod lightning_purchase;
mod metered_film;
mod model_proxy;
mod node_message;
pub(crate) mod onchain_purchase;
mod proxy;
mod purchase;
mod registered_media;
mod remote_input;
mod remote_relay;
mod rental_playback;
pub(crate) mod routstr_gateway;
mod routstr_proxy;
mod terminal;
#[cfg(test)]
mod terminal_transport_tests;
mod websocket;

use crate::api::rpc::RpcHandler;
use crate::blobs::BlobStore;
use crate::config::Config;
use crate::container::{ContainerOrchestrator, DevContainerOrchestrator};
use crate::monitoring::MetricsStore;
use crate::session::{self, SessionStore};
use crate::state::StateManager;
use anyhow::{Context, Result};
use hyper::{Method, Request, Response, StatusCode};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio::sync::broadcast;
use tracing::debug;

/// Build an HTTP response without unwrap. Falls back to a plain 500 if builder fails.
// Used by handler submodules after unwrap elimination
#[allow(dead_code)]
pub(super) fn build_response(
    status: StatusCode,
    content_type: &str,
    body: hyper::Body,
) -> Response<hyper::Body> {
    Response::builder()
        .status(status.as_u16())
        .header("Content-Type", content_type)
        .body(body)
        .unwrap_or_else(|_| Response::new(hyper::Body::from("Internal error")))
}

/// Health remains available without reading attacker-controlled request bodies.
fn public_health_response(method: &Method, path: &str) -> Option<Response<hyper::Body>> {
    if method != Method::GET || path != "/health" {
        return None;
    }
    let recovery_complete = crate::crash_recovery::is_recovery_complete();
    let status = serde_json::json!({
        "status": if recovery_complete { "ok" } else { "degraded" },
        "crash_recovery_complete": recovery_complete,
        "uptime_seconds": crate::crash_recovery::uptime_seconds(),
        "version": env!("CARGO_PKG_VERSION"),
        "services": { "rpc": true, "sessions": true },
    });
    Some(build_response(
        StatusCode::OK,
        "application/json",
        hyper::Body::from(status.to_string()),
    ))
}

fn zero_sats(value: Option<&serde_json::Value>) -> bool {
    match value {
        Some(serde_json::Value::Number(number)) => number.as_u64() == Some(0),
        Some(serde_json::Value::String(number)) => number.parse::<u64>() == Ok(0),
        _ => false,
    }
}

/// Public playback must be explicitly free in both the mutable project row and
/// any signed rental offer. A stale project price must never override signed
/// paid terms, and malformed offers fail closed.
fn indeehub_listing_is_publicly_free(listing: &serde_json::Value) -> bool {
    if !zero_sats(listing.get("rentalPrice")) {
        return false;
    }
    let Some(offer) = listing.get("offerEvent") else {
        return true;
    };
    if offer.is_null() {
        return true;
    }
    let Some(tags) = offer.get("tags").and_then(serde_json::Value::as_array) else {
        return false;
    };
    let Some(terms) = tags.iter().find_map(|tag| {
        let tag = tag.as_array()?;
        (tag.first()?.as_str()? == "rental")
            .then(|| tag.get(1)?.as_str())
            .flatten()
    }) else {
        return false;
    };
    serde_json::from_str::<serde_json::Value>(terms)
        .ok()
        .is_some_and(|terms| zero_sats(terms.get("priceSats")))
}

pub struct ApiHandler {
    config: Config,
    rpc_handler: Arc<RpcHandler>,
    state_manager: Arc<StateManager>,
    metrics_store: Arc<MetricsStore>,
    session_store: SessionStore,
    /// Broadcast channel for relaying companion app input to remote browsers.
    input_relay_tx: broadcast::Sender<String>,
    /// Reverse broadcast channel: the kiosk browser publishes "open this URL
    /// externally" requests here, and the companion (phone) socket forwards them
    /// to the phone's default browser. Lets "open in external browser" apps —
    /// which the kiosk can't usefully open itself — launch on the controller.
    external_open_tx: broadcast::Sender<String>,
    /// Bridge that dispatches companion input into the local kiosk Chromium
    /// as trusted CDP events (reaches inside cross-origin app iframes).
    /// Inert (never connects) on nodes without a kiosk.
    cdp_bridge: cdp::CdpBridge,
    /// Content-addressed blob store for attachments shared over mesh/federation.
    blob_store: Arc<BlobStore>,
    /// Our own node pubkey (hex) — used to self-sign debug/test capabilities.
    self_pubkey_hex: String,
}

impl ApiHandler {
    pub async fn new(
        config: Config,
        state_manager: Arc<StateManager>,
        metrics_store: Arc<MetricsStore>,
        orchestrator: Option<Arc<dyn ContainerOrchestrator>>,
        dev_orchestrator: Option<Arc<DevContainerOrchestrator>>,
    ) -> Result<Self> {
        Self::new_with_handshake_admission(
            config,
            state_manager,
            metrics_store,
            orchestrator,
            dev_orchestrator,
            crate::nostr_handshake::HandshakeAdmission::default(),
        )
        .await
    }

    pub(crate) async fn new_with_handshake_admission(
        config: Config,
        state_manager: Arc<StateManager>,
        metrics_store: Arc<MetricsStore>,
        orchestrator: Option<Arc<dyn ContainerOrchestrator>>,
        dev_orchestrator: Option<Arc<DevContainerOrchestrator>>,
        handshake_admission: crate::nostr_handshake::HandshakeAdmission,
    ) -> Result<Self> {
        let session_store = SessionStore::new().await?;
        let rpc_handler = Arc::new(
            RpcHandler::new_with_handshake_admission(
                config.clone(),
                state_manager.clone(),
                metrics_store.clone(),
                session_store.clone(),
                orchestrator,
                dev_orchestrator,
                handshake_admission,
            )
            .await?,
        );
        let (input_relay_tx, _) = broadcast::channel(64);
        let (external_open_tx, _) = broadcast::channel(16);
        let cdp_bridge = cdp::CdpBridge::spawn();

        // Derive a blob-store capability key from the node's Ed25519 signing
        // key. SHA-256 domain-separated so rotating the identity rotates
        // every outstanding capability token (intentional — prevents a
        // replaced node from honouring old caps).
        let identity_dir = config.data_dir.join("identity");
        let identity = crate::identity::NodeIdentity::load_or_create(&identity_dir).await?;
        let mut hasher = Sha256::new();
        hasher.update(identity.signing_key().to_bytes());
        hasher.update(b"|archipelago-blob-cap-v1");
        let mut cap_key = [0u8; 32];
        cap_key.copy_from_slice(&hasher.finalize());
        let blob_store = Arc::new(BlobStore::open(&config.data_dir, cap_key).await?);
        let self_pubkey_hex = hex::encode(identity.signing_key().verifying_key().as_bytes());

        // Share blob store with the RPC layer so mesh.send-content /
        // mesh.fetch-content can reach the same instance (single cap_key,
        // single on-disk root) without re-opening it.
        rpc_handler
            .set_blob_store(blob_store.clone(), self_pubkey_hex.clone())
            .await;

        Ok(Self {
            config,
            rpc_handler,
            state_manager,
            metrics_store,
            session_store,
            input_relay_tx,
            external_open_tx,
            cdp_bridge,
            blob_store,
            self_pubkey_hex,
        })
    }

    /// Access the RPC handler (for service initialization after construction).
    pub fn rpc_handler(&self) -> &Arc<RpcHandler> {
        &self.rpc_handler
    }

    /// Check if the request has a valid session cookie.
    async fn is_authenticated(&self, headers: &hyper::HeaderMap) -> bool {
        match session::extract_session_cookie(headers) {
            Some(token) => self.session_store.validate(&token).await,
            None => false,
        }
    }

    /// Serve only the release-root-authenticated catalog. A cache miss may
    /// refresh through the same verified mirror path used for installation.
    async fn handle_app_catalog_proxy(&self) -> Result<Response<hyper::Body>> {
        use crate::container::app_catalog::{refresh_catalog, verified_catalog_body};
        let cached = verified_catalog_body(&self.config.data_dir).await;
        let body = match cached {
            Ok(body) => Ok(body),
            Err(_) => match refresh_catalog(&self.config.data_dir).await {
                Ok(_) => verified_catalog_body(&self.config.data_dir).await,
                Err(error) => Err(error),
            },
        };
        match body {
            Ok(body) => Ok(Response::builder()
                .status(hyper::StatusCode::OK)
                .header("Content-Type", "application/json")
                .header("Cache-Control", "no-cache")
                .body(hyper::Body::from(body))?),
            Err(error) => {
                tracing::warn!(%error, "No authenticated app catalog is available");
                Ok(build_response(
                    hyper::StatusCode::BAD_GATEWAY,
                    "text/plain",
                    hyper::Body::from("No authenticated app catalog is available"),
                ))
            }
        }
    }

    /// Serve IndeeHub's sanitized public project catalog on the FIPS peer
    /// listener. The app container remains on loopback; peers never receive
    /// its session-gated port directly.
    async fn handle_indeehub_public_catalog(&self) -> Result<Response<hyper::Body>> {
        let response = crate::indeehub_media_transport::local_client()?
            .get("http://127.0.0.1:7778/api/projects/public-catalog")
            .timeout(std::time::Duration::from_secs(10))
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                tracing::warn!(%error, "IndeeHub public catalog loopback fetch failed");
                return Ok(build_response(
                    StatusCode::BAD_GATEWAY,
                    "application/json",
                    hyper::Body::from(r#"{"error":"IndeeHub catalog unavailable"}"#),
                ));
            }
        };
        if !response.status().is_success() {
            return Ok(build_response(
                StatusCode::BAD_GATEWAY,
                "application/json",
                hyper::Body::from(r#"{"error":"IndeeHub catalog unavailable"}"#),
            ));
        }
        let bytes = crate::indeehub_media_transport::bounded_body(
            response,
            crate::indeehub_media_transport::MAX_CATALOG_BYTES,
        )
        .await?;
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).context("IndeeHub catalog is not valid JSON")?;
        anyhow::ensure!(value.is_array(), "IndeeHub catalog must be an array");
        Ok(build_response(
            StatusCode::OK,
            "application/json",
            hyper::Body::from(bytes),
        ))
    }

    /// Serve only the current catalog poster for a published project. The
    /// caller supplies an identity, never a storage key or remote URL.
    async fn handle_indeehub_public_poster(&self, path: &str) -> Result<Response<hyper::Body>> {
        let id = path
            .strip_prefix("/api/public-indeehub-poster/")
            .unwrap_or("");
        if crate::indeehub_media_transport::poster_id(id).is_err() {
            return Ok(build_response(
                StatusCode::BAD_REQUEST,
                "text/plain",
                hyper::Body::from("invalid poster identity"),
            ));
        }
        let client = crate::indeehub_media_transport::local_client()?;
        let lookup = async {
            // The app exposes a bounded 100-row public catalog. Search every
            // permitted page so older published films retain their posters.
            for offset in (0..=2000).step_by(100) {
                let catalog = client
                    .get(format!(
                        "http://127.0.0.1:7778/api/projects/public-catalog?offset={offset}"
                    ))
                    .timeout(std::time::Duration::from_secs(3))
                    .send()
                    .await?;
                anyhow::ensure!(catalog.status().is_success(), "catalog unavailable");
                let bytes = crate::indeehub_media_transport::bounded_body(
                    catalog,
                    crate::indeehub_media_transport::MAX_CATALOG_BYTES,
                )
                .await?;
                let listings: serde_json::Value = serde_json::from_slice(&bytes)?;
                let items = listings.as_array().context("invalid public catalog")?;
                anyhow::ensure!(items.len() <= 100, "public catalog page too large");
                if let Some(path) = items
                    .iter()
                    .find_map(|item| crate::indeehub_media_transport::poster_listing(item, id).ok())
                {
                    return Ok::<_, anyhow::Error>(Some(path));
                }
                if items.len() < 100 {
                    break;
                }
            }
            Ok::<_, anyhow::Error>(None)
        };
        let poster_path =
            match tokio::time::timeout(std::time::Duration::from_secs(12), lookup).await {
                Ok(Ok(path)) => path,
                _ => {
                    return Ok(build_response(
                        StatusCode::BAD_GATEWAY,
                        "text/plain",
                        hyper::Body::from("catalog unavailable"),
                    ))
                }
            };
        let Some(poster_path) = poster_path else {
            return Ok(build_response(
                StatusCode::NOT_FOUND,
                "text/plain",
                hyper::Body::from("poster unavailable"),
            ));
        };
        let upstream = client
            .get(format!("http://127.0.0.1:7778{poster_path}"))
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await?;
        if !upstream.status().is_success() {
            return Ok(build_response(
                StatusCode::NOT_FOUND,
                "text/plain",
                hyper::Body::from("poster unavailable"),
            ));
        }
        let mime = crate::indeehub_media_transport::poster_type(
            upstream
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or(""),
        )?;
        let bytes = crate::indeehub_media_transport::bounded_body(
            upstream,
            crate::indeehub_media_transport::MAX_POSTER_BYTES,
        )
        .await?;
        Ok(Response::builder()
            .status(StatusCode::OK)
            .header("Content-Type", mime)
            .header("X-Content-Type-Options", "nosniff")
            .header("Cache-Control", "public, max-age=300")
            .body(hyper::Body::from(bytes))?)
    }

    /// Resolve a free IndeeHub title to its local HLS manifest. IndeeHub's
    /// optional-auth guard remains the authority: paid content returns 403.
    async fn handle_indeehub_public_stream(&self, path: &str) -> Result<Response<hyper::Body>> {
        let id = path
            .strip_prefix("/api/public-indeehub-stream/")
            .unwrap_or("");
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
            return Ok(build_response(
                StatusCode::BAD_REQUEST,
                "application/json",
                hyper::Body::from(r#"{"error":"invalid content id"}"#),
            ));
        }
        let catalog = crate::indeehub_media_transport::local_client()?
            .get("http://127.0.0.1:7778/api/projects/public-catalog")
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await?;
        if !catalog.status().is_success() {
            return Ok(build_response(
                StatusCode::BAD_GATEWAY,
                "application/json",
                hyper::Body::from(r#"{"error":"IndeeHub catalog unavailable"}"#),
            ));
        }
        let listings: serde_json::Value = serde_json::from_slice(
            &crate::indeehub_media_transport::bounded_body(
                catalog,
                crate::indeehub_media_transport::MAX_CATALOG_BYTES,
            )
            .await?,
        )?;
        let listing = listings.as_array().and_then(|items| {
            items
                .iter()
                .find(|item| item.get("id").and_then(|v| v.as_str()) == Some(id))
        });
        let Some(listing) = listing else {
            return Ok(build_response(
                StatusCode::NOT_FOUND,
                "application/json",
                hyper::Body::from(r#"{"error":"film is not publicly listed"}"#),
            ));
        };
        if !indeehub_listing_is_publicly_free(listing) {
            return Ok(build_response(
                StatusCode::PAYMENT_REQUIRED,
                "application/json",
                hyper::Body::from(r#"{"error":"rental required"}"#),
            ));
        }
        let upstream = crate::indeehub_media_transport::local_client()?
            .get(format!("http://127.0.0.1:7778/api/contents/{id}/stream"))
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await?;
        let status = upstream.status();
        let bytes = crate::indeehub_media_transport::bounded_body(
            upstream,
            crate::indeehub_media_transport::MAX_MANIFEST_BYTES,
        )
        .await?;
        let value: serde_json::Value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| serde_json::json!({"error":"stream unavailable"}));
        let value = if status.is_success() {
            crate::indeehub_media_transport::public_stream_response(&value, id)?
        } else {
            serde_json::json!({"error": "stream unavailable"})
        };
        Ok(Response::builder()
            .status(status.as_u16())
            .header("Content-Type", "application/json")
            .header("Cache-Control", "no-store")
            .header("Access-Control-Allow-Origin", "*")
            .body(hyper::Body::from(serde_json::to_vec(&value)?))?)
    }

    /// Proxy encrypted HLS manifests and segments from IndeeHub's public
    /// bucket. The manifest key URI is rebound to the guarded free-key route.
    async fn handle_indeehub_public_media(&self, path: &str) -> Result<Response<hyper::Body>> {
        let tail = path
            .strip_prefix("/api/public-indeehub-media/")
            .unwrap_or("");
        let Some((content_id, object)) = tail.split_once('/') else {
            return Ok(build_response(
                StatusCode::BAD_REQUEST,
                "text/plain",
                hyper::Body::from("invalid media path"),
            ));
        };
        if crate::indeehub_media_transport::media_tail(tail).is_err() {
            return Ok(build_response(
                StatusCode::BAD_REQUEST,
                "text/plain",
                hyper::Body::from("invalid media path"),
            ));
        }
        let upstream = crate::indeehub_media_transport::local_client()?
            .get(format!("http://127.0.0.1:7778/storage/{object}"))
            .send()
            .await?;
        let status = upstream.status();
        let content_type = upstream
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned();
        let (content_type, typed_manifest) = if status.is_success() {
            crate::indeehub_media_transport::media_type(&content_type)?
        } else {
            ("text/plain".to_owned(), false)
        };
        let is_manifest = object.ends_with(".m3u8") || typed_manifest;
        let content_type = if is_manifest && status.is_success() {
            "application/vnd.apple.mpegurl".to_owned()
        } else {
            content_type
        };
        let body = if !status.is_success() {
            hyper::Body::from("media unavailable")
        } else if is_manifest {
            let bytes = crate::indeehub_media_transport::bounded_body(
                upstream,
                crate::indeehub_media_transport::MAX_MANIFEST_BYTES,
            )
            .await?;
            hyper::Body::from(crate::indeehub_media_transport::public_manifest(
                &String::from_utf8(bytes)?,
                content_id,
            )?)
        } else {
            hyper::Body::wrap_stream(upstream.bytes_stream())
        };
        Ok(Response::builder()
            .status(status.as_u16())
            .header("Content-Type", content_type)
            .header("X-Content-Type-Options", "nosniff")
            .header(
                "Cache-Control",
                if is_manifest || !status.is_success() {
                    "no-store"
                } else {
                    "public, max-age=86400"
                },
            )
            .header("Access-Control-Allow-Origin", "*")
            .body(body)?)
    }

    /// Fetch the HLS key through IndeeHub's access check. With no forwarded
    /// user credentials, only genuinely free content can succeed here.
    async fn handle_indeehub_public_key(
        &self,
        path: &str,
        query: &str,
    ) -> Result<Response<hyper::Body>> {
        let id = path.strip_prefix("/api/public-indeehub-key/").unwrap_or("");
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
            return Ok(build_response(
                StatusCode::BAD_REQUEST,
                "text/plain",
                hyper::Body::from("invalid content id"),
            ));
        }
        let suffix = crate::indeehub_media_transport::key_query(query)?;
        let upstream = crate::indeehub_media_transport::local_client()?
            .get(format!(
                "http://127.0.0.1:7778/api/contents/{id}/key{suffix}"
            ))
            .send()
            .await?;
        let status = upstream.status();
        let bytes = if status.is_success() {
            crate::indeehub_media_transport::bounded_body(
                upstream,
                crate::indeehub_media_transport::MAX_KEY_BYTES,
            )
            .await?
        } else {
            b"key unavailable".to_vec()
        };
        Ok(Response::builder()
            .status(status.as_u16())
            .header("Content-Type", "application/octet-stream")
            .header("X-Content-Type-Options", "nosniff")
            .header("Cache-Control", "no-store")
            .header("Access-Control-Allow-Origin", "*")
            .body(hyper::Body::from(bytes))?)
    }

    async fn request_indeehub_peer(&self, onion: &str, path: &str) -> Result<reqwest::Response> {
        let node =
            crate::federation::load_unique_payment_peer(&self.config.data_dir, onion).await?;
        let (response, _transport) = crate::indeehub_media_transport::peer_request(
            node.fips_npub.as_deref(),
            &node.onion,
            path,
        )?
        .send_get()
        .await?;
        Ok(response)
    }

    /// Same-origin browser bridge for a connected peer's free stream. The
    /// remote node still performs IndeeHub's free/paid authorization check.
    async fn handle_indeehub_peer_stream(&self, path: &str) -> Result<Response<hyper::Body>> {
        let tail = path
            .strip_prefix("/api/peer-indeehub-stream/")
            .unwrap_or("");
        let Some((onion, id)) = tail.split_once('/') else {
            return Ok(build_response(
                StatusCode::BAD_REQUEST,
                "application/json",
                hyper::Body::from(r#"{"error":"invalid peer stream"}"#),
            ));
        };
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
            return Ok(build_response(
                StatusCode::BAD_REQUEST,
                "application/json",
                hyper::Body::from(r#"{"error":"invalid content id"}"#),
            ));
        }
        let upstream = self
            .request_indeehub_peer(onion, &format!("/api/public-indeehub-stream/{id}"))
            .await?;
        let status = upstream.status();
        let bytes = crate::indeehub_media_transport::bounded_body(
            upstream,
            crate::indeehub_media_transport::MAX_MANIFEST_BYTES,
        )
        .await?;
        let mut value: serde_json::Value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| serde_json::json!({"error":"stream unavailable"}));
        if status.is_success() {
            value = crate::indeehub_media_transport::stream_response(&value, onion)?;
        } else {
            value = serde_json::json!({"error": "stream unavailable"});
        }
        Ok(Response::builder()
            .status(status.as_u16())
            .header("Content-Type", "application/json")
            .header("Cache-Control", "no-store")
            .body(hyper::Body::from(serde_json::to_vec(&value)?))?)
    }

    async fn handle_indeehub_peer_poster(&self, path: &str) -> Result<Response<hyper::Body>> {
        let tail = path
            .strip_prefix("/api/peer-indeehub-poster/")
            .unwrap_or("");
        let Some((onion, id)) = tail.split_once('/') else {
            return Ok(build_response(
                StatusCode::BAD_REQUEST,
                "text/plain",
                hyper::Body::from("invalid peer poster"),
            ));
        };
        if crate::indeehub_media_transport::poster_id(id).is_err() {
            return Ok(build_response(
                StatusCode::BAD_REQUEST,
                "text/plain",
                hyper::Body::from("invalid poster identity"),
            ));
        }
        let node =
            crate::federation::load_unique_payment_peer(&self.config.data_dir, onion).await?;
        let poster_route = format!("/api/public-indeehub-poster/{id}");
        // Posters are public catalog metadata. Use the same FIPS-first safe
        // fallback as discovery; protected rental media remains FIPS-only.
        let (upstream, _) = crate::fips::dial::PeerRequest::new(
            node.fips_npub.as_deref(),
            &node.onion,
            &poster_route,
        )
        .service(crate::settings::transport::PeerService::PeerFiles)
        .timeout(std::time::Duration::from_secs(12))
        .fips_timeout(std::time::Duration::from_secs(6))
        .send_get()
        .await?;
        if !upstream.status().is_success() {
            return Ok(build_response(
                StatusCode::NOT_FOUND,
                "text/plain",
                hyper::Body::from("poster unavailable"),
            ));
        }
        let mime = crate::indeehub_media_transport::poster_type(
            upstream
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or(""),
        )?;
        let bytes = crate::indeehub_media_transport::bounded_body(
            upstream,
            crate::indeehub_media_transport::MAX_POSTER_BYTES,
        )
        .await?;
        Ok(Response::builder()
            .status(StatusCode::OK)
            .header("Content-Type", mime)
            .header("X-Content-Type-Options", "nosniff")
            .header("Cache-Control", "private, max-age=300")
            .body(hyper::Body::from(bytes))?)
    }

    async fn handle_indeehub_peer_media(&self, path: &str) -> Result<Response<hyper::Body>> {
        let tail = path.strip_prefix("/api/peer-indeehub-media/").unwrap_or("");
        let Some((onion, remote_path)) = tail.split_once('/') else {
            return Ok(build_response(
                StatusCode::BAD_REQUEST,
                "text/plain",
                hyper::Body::from("invalid peer media"),
            ));
        };
        let upstream = self
            .request_indeehub_peer(onion, &format!("/api/public-indeehub-media/{remote_path}"))
            .await?;
        let status = upstream.status();
        let content_type = upstream
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned();
        let (content_type, typed_manifest) = if status.is_success() {
            crate::indeehub_media_transport::media_type(&content_type)?
        } else {
            ("text/plain".to_owned(), false)
        };
        let is_manifest = remote_path.ends_with(".m3u8") || typed_manifest;
        let content_type = if is_manifest && status.is_success() {
            "application/vnd.apple.mpegurl".to_owned()
        } else {
            content_type
        };
        let body = if !status.is_success() {
            hyper::Body::from("media unavailable")
        } else if is_manifest {
            let bytes = crate::indeehub_media_transport::bounded_body(
                upstream,
                crate::indeehub_media_transport::MAX_MANIFEST_BYTES,
            )
            .await?;
            let manifest = String::from_utf8(bytes)?;
            let (content_id, _) = crate::indeehub_media_transport::media_tail(remote_path)?;
            hyper::Body::from(crate::indeehub_media_transport::manifest(
                &manifest, onion, content_id,
            )?)
        } else {
            // Preserve streaming cancellation/backpressure rather than collecting
            // an unbounded remote segment or original into process memory.
            hyper::Body::wrap_stream(upstream.bytes_stream())
        };
        Ok(Response::builder()
            .status(status.as_u16())
            .header("Content-Type", content_type)
            .header("X-Content-Type-Options", "nosniff")
            .header(
                "Cache-Control",
                if is_manifest || !status.is_success() {
                    "no-store"
                } else {
                    "public, max-age=86400"
                },
            )
            .body(body)?)
    }

    async fn handle_indeehub_peer_key(
        &self,
        path: &str,
        query: &str,
    ) -> Result<Response<hyper::Body>> {
        let tail = path.strip_prefix("/api/peer-indeehub-key/").unwrap_or("");
        let Some((onion, id)) = tail.split_once('/') else {
            return Ok(build_response(
                StatusCode::BAD_REQUEST,
                "text/plain",
                hyper::Body::from("invalid peer key"),
            ));
        };
        let suffix = crate::indeehub_media_transport::key_query(query)?;
        let upstream = self
            .request_indeehub_peer(onion, &format!("/api/public-indeehub-key/{id}{suffix}"))
            .await?;
        let status = upstream.status();
        let bytes = if status.is_success() {
            crate::indeehub_media_transport::bounded_body(
                upstream,
                crate::indeehub_media_transport::MAX_KEY_BYTES,
            )
            .await?
        } else {
            b"key unavailable".to_vec()
        };
        Ok(Response::builder()
            .status(status.as_u16())
            .header("Content-Type", "application/octet-stream")
            .header("X-Content-Type-Options", "nosniff")
            .header("Cache-Control", "no-store")
            .body(hyper::Body::from(bytes))?)
    }

    /// Serve an encrypted backup archive (`<data_dir>/backups/<id>.bak`) as a
    /// browser download. The archive is passphrase-encrypted at rest; the
    /// session gate at the route controls who can fetch it.
    async fn handle_backup_download(&self, path: &str) -> Result<Response<hyper::Body>> {
        let id = path.strip_prefix("/api/blob/backup/").unwrap_or("");
        // Backup ids are UUIDs — reject anything that could traverse paths.
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
            return Ok(build_response(
                StatusCode::BAD_REQUEST,
                "application/json",
                hyper::Body::from(r#"{"error":"invalid backup id"}"#),
            ));
        }
        let file = self
            .config
            .data_dir
            .join("backups")
            .join(format!("{id}.bak"));
        match tokio::fs::read(&file).await {
            Ok(bytes) => Ok(Response::builder()
                .status(StatusCode::OK)
                .header("Content-Type", "application/octet-stream")
                .header(
                    "Content-Disposition",
                    format!("attachment; filename=\"archipelago-backup-{id}.bak\""),
                )
                .header("Content-Length", bytes.len())
                .body(hyper::Body::from(bytes))
                .unwrap_or_else(|_| Response::new(hyper::Body::from("Internal error")))),
            Err(_) => Ok(build_response(
                StatusCode::NOT_FOUND,
                "application/json",
                hyper::Body::from(r#"{"error":"backup not found"}"#),
            )),
        }
    }

    /// Build a 401 Unauthorized JSON response.
    fn unauthorized() -> Response<hyper::Body> {
        let body = serde_json::json!({ "error": "Unauthorized" });
        let body_bytes = serde_json::to_vec(&body).unwrap_or_default();
        Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header("Content-Type", "application/json")
            .body(hyper::Body::from(body_bytes))
            .unwrap()
    }

    /// A 401 that still carries CORS headers, for endpoints fetched
    /// cross-origin by same-node app UIs (e.g. the LND wallet UI on its own
    /// port). Without the ACAO header the browser surfaces an opaque CORS
    /// error instead of the 401, so the app can't tell it just needs auth.
    /// `origin` is the already-validated reflect value from `app_cors_origin`
    /// (empty string when the origin isn't allowed → no CORS header added).
    fn unauthorized_cors(origin: &str) -> Response<hyper::Body> {
        let body = serde_json::json!({ "error": "Unauthorized" });
        let body_bytes = serde_json::to_vec(&body).unwrap_or_default();
        let mut builder = Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header("Content-Type", "application/json")
            .header("Vary", "Origin");
        if !origin.is_empty() {
            builder = builder
                .header("Access-Control-Allow-Origin", origin)
                .header("Access-Control-Allow-Credentials", "true");
        }
        builder.body(hyper::Body::from(body_bytes)).unwrap()
    }

    /// Allowed CORS origins derived from the config host IP.
    fn allowed_origins(&self) -> Vec<String> {
        let mut origins = vec![
            format!("http://{}", self.config.host_ip),
            format!("https://{}", self.config.host_ip),
        ];
        if self.config.dev_mode {
            origins.push("http://localhost:8100".to_string()); // Vite dev server
        }
        origins
    }

    /// Validate the Origin header against allowed origins.
    /// Returns the matched origin if valid, None if cross-origin is not allowed.
    fn validate_origin(&self, headers: &hyper::HeaderMap) -> Option<String> {
        let origin = headers.get("origin").and_then(|v| v.to_str().ok())?;
        let allowed = self.allowed_origins();
        if allowed.iter().any(|a| a == origin) {
            Some(origin.to_string())
        } else {
            None
        }
    }

    // A node app on another port shares host-only owner cookies. Never grant
    // that app access to the owner shell, even though other app APIs accept
    // same-host cross-port origins. Browser terminal requests must originate
    // from the exact dashboard authority (Host includes its port).
    fn has_terminal_origin(headers: &hyper::HeaderMap) -> bool {
        let Some(origin) = headers
            .get(hyper::header::ORIGIN)
            .and_then(|v| v.to_str().ok())
        else {
            return false;
        };
        let Some(host) = headers
            .get(hyper::header::HOST)
            .and_then(|v| v.to_str().ok())
        else {
            return false;
        };
        origin == format!("http://{host}") || origin == format!("https://{host}")
    }

    // Browsers do not send Origin on a same-origin GET. Fetch Metadata is a
    // browser-controlled header and distinguishes the dashboard from an app on
    // another port, which is only same-site. Mutating requests and WebSockets
    // still require the exact Origin above.
    fn has_terminal_read_origin(headers: &hyper::HeaderMap) -> bool {
        if headers.contains_key(hyper::header::ORIGIN) {
            return Self::has_terminal_origin(headers);
        }
        headers
            .get("sec-fetch-site")
            .and_then(|value| value.to_str().ok())
            == Some("same-origin")
    }

    /// Permissive origin check for the share-to-mesh iframe intent: any scheme
    /// http(s):// followed by the configured host_ip, optionally `:port`. Apps
    /// proxied under other ports (APP_PORTS) call this from within the same
    /// node, so they share host_ip but not port. The session cookie still has
    /// to be valid — this is a sanity check, not the primary auth.
    fn validate_app_origin(&self, headers: &hyper::HeaderMap) -> Option<String> {
        let origin = headers.get("origin").and_then(|v| v.to_str().ok())?;
        // Allow localhost dev server too so the Vite frontend can exercise it.
        if self.config.dev_mode && origin == "http://localhost:8100" {
            return Some(origin.to_string());
        }
        let host_ip = &self.config.host_ip;
        let matches = |scheme: &str| -> bool {
            let prefix = format!("{}{}", scheme, host_ip);
            if origin == prefix {
                return true;
            }
            let with_port = format!("{}:", prefix);
            origin.starts_with(&with_port)
                && origin[with_port.len()..]
                    .bytes()
                    .all(|b| b.is_ascii_digit())
        };
        if matches("http://") || matches("https://") {
            Some(origin.to_string())
        } else {
            None
        }
    }

    /// CORS origin to echo for same-node app → backend calls (e.g. the LND
    /// wallet UI, served on its own APP_PORTS port). Such apps share the node's
    /// host but use a different port, so the strict allowlist (`host_ip`, no
    /// port) rejects them and the browser gets no `Access-Control-Allow-Origin`
    /// header ("blocked by CORS policy"). Reflect the Origin when its host
    /// matches the request's own `Host` header — i.e. the app lives on the same
    /// address the node is being reached by, which transparently covers the LAN
    /// IP, the Tailscale IP, localhost, and the `.onion` address without needing
    /// to enumerate them. Auth is still enforced by the session cookie; this
    /// only authorizes the browser to *read* the reply. Returns "" (no echoed
    /// origin) when there is no match.
    fn app_cors_origin(&self, headers: &hyper::HeaderMap) -> String {
        if let Some(origin) = self.validate_origin(headers) {
            return origin;
        }
        let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok()) else {
            return String::new();
        };
        // host portion (no scheme, no port) of an `scheme://host[:port]` value
        let host_of = |s: &str| -> Option<String> {
            let after_scheme = s.split_once("://").map(|(_, r)| r).unwrap_or(s);
            let host_port = after_scheme.split('/').next().unwrap_or(after_scheme);
            let host = host_port
                .rsplit_once(':')
                .map(|(h, _)| h)
                .unwrap_or(host_port);
            (!host.is_empty()).then(|| host.to_string())
        };
        let origin_host = host_of(origin);
        let req_host = headers
            .get(hyper::header::HOST)
            .and_then(|v| v.to_str().ok())
            .and_then(host_of);
        match (origin_host, req_host) {
            (Some(o), Some(r)) if o == r => origin.to_string(),
            _ => String::new(),
        }
    }

    pub async fn handle_request(&self, req: Request<hyper::Body>) -> Result<Response<hyper::Body>> {
        let path = req.uri().path().to_string();
        let method = req.method().clone();
        if let Some(response) = public_health_response(&method, &path) {
            return Ok(response);
        }

        // Legacy public DWN had no message authorization. Refuse before
        // buffering or opening the store; owner DWN RPCs remain session gated.
        if path == "/dwn" || path.starts_with("/dwn/") {
            return Ok(Self::dwn_disabled());
        }

        // Routstr seller gateway (FIPS peers only; refused in the handler
        // unless the operator opted in).
        if let Some(operation) =
            crate::assistant::routstr_transport::RoutstrOperation::from_request(&method, &path)
        {
            return self.handle_routstr_gateway(operation, req).await;
        }

        if path.starts_with("/api/rental-playback/") || path.starts_with("/api/film-playback/") {
            return self
                .handle_local_rental_request(&method, &path, req.headers())
                .await;
        }

        // Handle CORS preflight for all routes
        if method == Method::OPTIONS {
            let mut builder = Response::builder()
                .status(StatusCode::NO_CONTENT)
                .header("Vary", "Origin");
            let preflight_origin = self.app_cors_origin(req.headers());
            if !preflight_origin.is_empty() {
                builder = builder
                    .header("Access-Control-Allow-Origin", &preflight_origin)
                    .header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
                    .header("Access-Control-Allow-Headers", "Content-Type, X-CSRF-Token")
                    .header("Access-Control-Allow-Credentials", "true");
            }
            return Ok(builder.body(hyper::Body::empty()).unwrap());
        }

        // WebSocket upgrade — validate session before upgrading
        if method == Method::GET && path == "/ws/db" {
            if !self.is_authenticated(req.headers()).await {
                tracing::warn!("401 WebSocket /ws/db — session invalid or missing");
                return Ok(Self::unauthorized());
            }
            return Self::handle_websocket(
                req,
                self.state_manager.clone(),
                self.metrics_store.clone(),
            )
            .await;
        }

        // Owner terminal attachment — the browser socket is disposable; the
        // authenticated tmux session survives reconnects and browser closes.
        if method == Method::GET && path == "/ws/terminal" {
            if !self.is_authenticated(req.headers()).await {
                tracing::warn!("401 WebSocket /ws/terminal — session invalid or missing");
                return Ok(Self::unauthorized());
            }
            if !Self::has_terminal_origin(req.headers()) {
                return Ok(build_response(
                    StatusCode::FORBIDDEN,
                    "application/json",
                    hyper::Body::from(r#"{"error":"Terminal origin denied"}"#),
                ));
            }
            return Self::handle_terminal_websocket(req).await;
        }

        // Remote input WebSocket — companion app sends keyboard/mouse events
        if method == Method::GET && path == "/ws/remote-input" {
            if !self.is_authenticated(req.headers()).await {
                tracing::warn!("401 WebSocket /ws/remote-input — session invalid or missing");
                return Ok(Self::unauthorized());
            }
            return Self::handle_remote_input(
                req,
                self.input_relay_tx.clone(),
                self.external_open_tx.subscribe(),
                self.cdp_bridge.clone(),
            )
            .await;
        }

        // Remote relay WebSocket — browser receives companion input events
        if method == Method::GET && path == "/ws/remote-relay" {
            if !self.is_authenticated(req.headers()).await {
                tracing::warn!("401 WebSocket /ws/remote-relay — session invalid or missing");
                return Ok(Self::unauthorized());
            }
            return Self::handle_remote_relay(
                req,
                self.input_relay_tx.subscribe(),
                self.external_open_tx.clone(),
                self.cdp_bridge.clone(),
            )
            .await;
        }

        if method == Method::POST && crate::lightning_rental_protocol::is_recovery_path(&path) {
            let seller = crate::identity::did_key_from_pubkey_hex(&self.self_pubkey_hex)?;
            return crate::lightning_rental_protocol::recover_http_with_refresh(
                &seller,
                req,
                chrono::Utc::now().timestamp(),
                |binding| async move {
                    self.rpc_handler
                        .refresh_registered_rental_invoice(&binding, &binding.buyer_did)
                        .await
                },
            )
            .await;
        }

        if method == Method::POST && crate::native_rental_peer::is_path(&path) {
            return match self.rpc_handler.native_rental_peer_request(req).await {
                Ok(response) => Ok(response),
                Err(_) => Ok(build_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "application/json",
                    hyper::Body::from("{\"error\":\"Not offered.\"}"),
                )),
            };
        }

        if method == Method::POST && path == onchain_purchase::ROUTE {
            return self.handle_onchain_purchase(req).await;
        }
        if method == Method::POST && path == lightning_purchase::ROUTE {
            return self.handle_lightning_purchase(req).await;
        }
        if metered_film::is_path(&path) {
            return match self.handle_metered_film(req).await {
                Ok(response) => Ok(response),
                Err(_) => Ok(build_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "application/json",
                    hyper::Body::from("{\"error\":\"Film delivery unavailable.\"}"),
                )),
            };
        }
        // Purchase routes bound the original body before the generic buffer.
        if method == Method::POST
            && matches!(
                path.as_str(),
                crate::content_purchase_protocol::PREPARE_OFFER_ROUTE
                    | crate::content_purchase_protocol::OFFER_ROUTE
                    | crate::content_purchase_protocol::ACCEPT_ROUTE
                    | crate::content_purchase_protocol::SETTLE_ROUTE
                    | crate::content_purchase_protocol::STATUS_ROUTE
                    | crate::content_purchase_protocol::CANCEL_ROUTE
            )
        {
            return self.handle_purchase_request(req).await;
        }

        if method == Method::POST
            && path.starts_with("/content/registered_")
            && path.contains("/rental/")
            && (path.ends_with("/inspect")
                || path.ends_with("/prepare")
                || path.ends_with("/start"))
        {
            return self.handle_rental_control(req).await;
        }

        if method == Method::POST && path == "/rpc/v1" {
            let origin = self.app_cors_origin(req.headers());
            let mut response = self.rpc_handler.clone().handle(req).await?;
            if !origin.is_empty() {
                response.headers_mut().insert(
                    "access-control-allow-origin",
                    hyper::header::HeaderValue::from_str(&origin)?,
                );
                response.headers_mut().insert(
                    "access-control-allow-credentials",
                    hyper::header::HeaderValue::from_static("true"),
                );
                response.headers_mut().insert(
                    hyper::header::VARY,
                    hyper::header::HeaderValue::from_static("Origin"),
                );
            }
            return Ok(response);
        }

        if method == Method::PUT && path == "/api/blob/cloud-source-upload" {
            return self.handle_cloud_source_upload(req).await;
        }

        // Convert body to bytes for non-WS routes
        let headers = req.headers().clone();
        let query_string = req.uri().query().map(|s| s.to_string()).unwrap_or_default();
        let upload =
            method == Method::POST && matches!(path.as_str(), "/api/blob" | "/api/share-to-mesh");
        if upload && !self.is_authenticated(&headers).await {
            return Ok(Self::unauthorized());
        }
        let limit = if upload {
            crate::blobs::MAX_BLOB_SIZE as usize
        } else {
            crate::api::body_limits::PEER_LIMIT
        };
        let (parts, body) = req.into_parts();
        let bounded_body = match crate::api::body_limits::read_with_session(
            body,
            &headers,
            limit,
            &self.session_store,
        )
        .await
        {
            Ok(body) => body,
            Err(status) => {
                return Ok(build_response(
                    status,
                    "application/json",
                    hyper::Body::from(r#"{"error":"Request body rejected"}"#),
                ))
            }
        };
        let body_bytes = bounded_body.bytes.clone();
        let req_with_bytes = Request::from_parts(parts, hyper::Body::from(body_bytes.clone()));

        debug!("{} {}", method, path);

        match (method, path.as_str()) {
            // AIUI model proxy — session-gated forwarder to Claude/Ollama,
            // replacing the unauthenticated claude-api-proxy.py sidecar and
            // the /aiui/api/openrouter/ open relay (13-02-PLAN.md,
            // T-13-08/T-13-09/T-13-10/T-13-11). The daemon re-derives auth
            // from the cookie inside handle_model_proxy — it does not trust
            // nginx to have gated the request already, the same "don't trust
            // the front door" discipline as /lnd-connect-info below.
            (_, p)
                if p.starts_with("/aiui/api/claude/")
                    || p.starts_with("/aiui/api/ollama/")
                    || p.starts_with("/aiui/api/web-search") =>
            {
                self.handle_model_proxy(req_with_bytes, p).await
            }

            // AIUI Routstr proxy — the explicit, user-selected Routstr
            // provider (model catalog + Cashu-paid completions), same
            // session-gate discipline as the model proxy above. D-05: paid
            // requests are refused unless the operator has armed a budget.
            (_, p) if p.starts_with("/aiui/api/routstr/") => {
                self.handle_routstr_proxy(req_with_bytes, p).await
            }

            (Method::GET, "/api/terminal/sessions") => {
                if !self.is_authenticated(&headers).await {
                    return Ok(Self::unauthorized());
                }
                if !Self::has_terminal_read_origin(&headers) {
                    return Ok(build_response(
                        StatusCode::FORBIDDEN,
                        "application/json",
                        hyper::Body::from(r#"{"error":"Terminal origin denied"}"#),
                    ));
                }
                terminal::list_response().await
            }
            (Method::POST, "/api/terminal/sessions") => {
                if !self.is_authenticated(&headers).await {
                    return Ok(Self::unauthorized());
                }
                if !Self::has_terminal_origin(&headers) {
                    return Ok(build_response(
                        StatusCode::FORBIDDEN,
                        "application/json",
                        hyper::Body::from(r#"{"error":"Terminal origin denied"}"#),
                    ));
                }
                terminal::create(&body_bytes).await
            }

            // Node message — P2P endpoint (authenticated by source validation, not cookie)
            (Method::POST, "/archipelago/node-message") => {
                self.handle_node_message(body_bytes).await
            }

            // Mesh typed envelope relay over federation — peers POST
            // pre-encoded TypedEnvelope wire bytes here when the envelope is
            // too large for a single LoRa frame (primarily ContentRef). No
            // session auth: the body carries a pubkey + ed25519 signature
            // over the wire bytes which we verify before dispatching.
            (Method::POST, "/archipelago/mesh-typed") => {
                Self::handle_mesh_typed_relay(self.rpc_handler.clone(), body_bytes).await
            }

            // Backup archive download — session-gated. Lives under /api/blob/
            // so the existing nginx `location /api/blob` prefix proxies it on
            // every fleet node without a config change.
            (Method::GET, p) if p.starts_with("/api/blob/cloud-source/") => {
                self.handle_cloud_source_stream(p, &headers, req_with_bytes.extensions())
                    .await
            }
            (Method::GET, p) if p.starts_with("/api/blob/backup/") => {
                if !self.is_authenticated(&headers).await {
                    return Ok(Self::unauthorized());
                }
                self.handle_backup_download(p).await
            }

            // Blob upload — local/session use only. Session-authenticated so
            // only the node owner can push attachments into the blob store.
            (Method::POST, "/api/blob") => {
                if !self.is_authenticated(&headers).await {
                    return Ok(Self::unauthorized());
                }
                Self::handle_blob_upload(
                    &self.blob_store,
                    &self.self_pubkey_hex,
                    &self.config.data_dir,
                    &headers,
                    body_bytes,
                )
                .await
            }

            // Share-to-mesh intent — marketplace app iframes POST a file here
            // to stage it as a mesh attachment. Same body format as /api/blob
            // (raw bytes + X-Blob-Mime/X-Blob-Filename headers). The app is
            // expected to postMessage `{type:'share-to-mesh', cid, ...}` to
            // its parent window afterwards so the Mesh view can pick it up.
            // Authenticated by session cookie + a relaxed Origin check (any
            // port on the archipelago host is allowed, so proxied apps on
            // their own ports can reach it with credentials:'include').
            (Method::POST, "/api/share-to-mesh") => {
                if !self.is_authenticated(&headers).await {
                    return Ok(Self::unauthorized());
                }
                let origin = match self.validate_app_origin(&headers) {
                    Some(o) => o,
                    None => {
                        return Ok(build_response(
                            StatusCode::FORBIDDEN,
                            "text/plain",
                            hyper::Body::from("origin not allowed"),
                        ))
                    }
                };
                Self::handle_share_to_mesh(
                    &self.blob_store,
                    &self.self_pubkey_hex,
                    &headers,
                    body_bytes,
                    &origin,
                )
                .await
            }

            // Blob download — peer-facing. No session required; authenticated
            // by HMAC capability token signed when the blob ref was shared.
            (Method::GET, p) if p.starts_with("/blob/") => {
                Self::handle_blob_download(&self.blob_store, p, &query_string).await
            }

            // Immutable registered rentals use durable seller receipts and their
            // first-open window, never legacy mutable filename shares.
            (Method::GET, p) if p.starts_with("/content/") && p.contains("/purchase/") => {
                self.handle_cloud_purchase(p, &headers).await
            }
            (Method::GET, p) if p.starts_with("/content/registered_") && p.contains("/rental/") => {
                self.handle_registered_rental(p, &headers).await
            }
            (Method::GET, p) if p.starts_with("/content/registered_") && p.ends_with("/free") => {
                self.handle_registered_free(p, &headers).await
            }

            // Content preview — degraded previews for paid content (no auth, no payment)
            (Method::GET, p) if p.starts_with("/content/") && p.ends_with("/preview") => {
                Self::handle_content_preview(p, &self.config).await
            }

            // Lightning-invoice peer-file sale (#46): mint invoice / poll settlement
            (Method::GET, p) if p.starts_with("/content/") && p.ends_with("/invoice") => {
                self.handle_content_invoice(p, &headers).await
            }
            (Method::GET, p) if p.starts_with("/content/") && p.contains("/invoice-status/") => {
                self.handle_content_invoice_status(p).await
            }

            // On-chain peer-file sale (#46): issue address / poll for payment
            (Method::GET, p) if p.starts_with("/content/") && p.contains("/onchain-status/") => {
                self.handle_content_onchain_status(p).await
            }
            (Method::GET, p) if p.starts_with("/content/") && p.ends_with("/onchain") => {
                self.handle_content_onchain(p, &headers).await
            }

            // Content serving — peers access shared content over Tor (no session auth);
            // a valid operator session cookie unlocks the owner path inside.
            (Method::GET, p) if p.starts_with("/content/") => {
                self.handle_content_request(p, &headers, &self.config).await
            }

            // Content catalog — list available content (no session auth, for peers)
            (Method::GET, "/content") => self.handle_content_catalog(&headers).await,

            // Electrs status — unauthenticated (read-only sync status)
            (Method::GET, "/electrs-status") => Self::handle_electrs_status().await,
            (Method::GET, "/bitcoin-status") => Self::handle_bitcoin_status().await,

            // App-catalog proxy — fetches catalog.json from the configured
            // upstream URLs server-side so the browser doesn't hit CORS
            // (upstream Gitea has no ACAO header) or CSP (IP-port upstream
            // falls outside `connect-src`). Session-authenticated so only
            // the logged-in node owner can spin up fetches.
            (Method::GET, "/api/node-app-catalog") => {
                if !self.is_authenticated(&headers).await {
                    return Ok(Self::unauthorized());
                }
                let data_dir = self.config.data_dir.clone();
                let result = tokio::task::spawn_blocking(move || {
                    crate::container::node_catalog::verified_body(&data_dir)
                })
                .await
                .unwrap_or_else(|error| Err(anyhow::anyhow!(error)));
                let (status, body) = match result {
                    Ok(Some(body)) => (StatusCode::OK, body),
                    Ok(None) => (StatusCode::NOT_FOUND, "{}".to_owned()),
                    Err(error) => {
                        tracing::warn!("Node demo catalog rejected: {error}");
                        (
                            StatusCode::CONFLICT,
                            "{\"error\":\"Node demo catalog is unavailable\"}".to_owned(),
                        )
                    }
                };
                Ok(Response::builder()
                    .status(status.as_u16())
                    .header("Content-Type", "application/json")
                    .header("Cache-Control", "private, no-store")
                    .body(hyper::Body::from(body))?)
            }

            // Public IndeeHub metadata is also exposed on the FIPS peer
            // listener, whose path filter is the only ingress gate here.
            (Method::GET, "/api/public-catalog/indeedhub") => {
                self.handle_indeehub_public_catalog().await
            }
            (Method::GET, p) if p.starts_with("/api/public-indeehub-poster/") => {
                self.handle_indeehub_public_poster(p).await
            }
            (Method::GET, p) if p.starts_with("/api/public-indeehub-stream/") => {
                self.handle_indeehub_public_stream(p).await
            }
            (Method::GET, p) if p.starts_with("/api/public-indeehub-media/") => {
                self.handle_indeehub_public_media(p).await
            }
            (Method::GET, p) if p.starts_with("/api/public-indeehub-key/") => {
                self.handle_indeehub_public_key(p, &query_string).await
            }
            (Method::GET, p) if p.starts_with("/api/peer-indeehub-stream/") => {
                if !self.is_authenticated(&headers).await {
                    return Ok(Self::unauthorized());
                }
                self.handle_indeehub_peer_stream(p).await
            }
            (Method::GET, p) if p.starts_with("/api/peer-indeehub-poster/") => {
                if !self.is_authenticated(&headers).await {
                    return Ok(Self::unauthorized());
                }
                self.handle_indeehub_peer_poster(p).await
            }
            (Method::GET, p) if p.starts_with("/api/peer-indeehub-media/") => {
                if !self.is_authenticated(&headers).await {
                    return Ok(Self::unauthorized());
                }
                self.handle_indeehub_peer_media(p).await
            }
            (Method::GET, p) if p.starts_with("/api/peer-indeehub-key/") => {
                if !self.is_authenticated(&headers).await {
                    return Ok(Self::unauthorized());
                }
                self.handle_indeehub_peer_key(p, &query_string).await
            }

            (Method::GET, "/api/app-catalog") => {
                if !self.is_authenticated(&headers).await {
                    return Ok(Self::unauthorized());
                }
                self.handle_app_catalog_proxy().await
            }

            // Pine node status — public tier (version/uptime/height/sync/peer
            // counts) is unauthenticated like /bitcoin-status; Lightning
            // balances + latest mesh message additionally require the bearer
            // token the pine/HA seeder minted (or a valid session).
            (Method::GET, "/api/pine/status") => {
                let bearer = headers
                    .get(hyper::header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.strip_prefix("Bearer "))
                    .unwrap_or("");
                let authorized = self.rpc_handler.pine_status_token_ok(bearer).await
                    || self.is_authenticated(&headers).await;
                let body = self.rpc_handler.pine_status_json(authorized).await;
                Ok(build_response(
                    StatusCode::OK,
                    "application/json",
                    hyper::Body::from(serde_json::to_vec(&body).unwrap_or_default()),
                ))
            }

            // Session probe for app-container nginx `auth_request` gates.
            //
            // App UIs run their own nginx and proxy selected paths into this
            // backend. Some of those paths inject credentials the caller never
            // supplied (bitcoin-ui's /bitcoin-rpc/ adds Bitcoin Core's Basic
            // auth), which makes the proxy itself the authorization boundary —
            // and nginx has no way to validate a session cookie on its own. This
            // endpoint gives it one: 204 when the request carries a valid
            // session, 401 otherwise. Body is deliberately empty; `auth_request`
            // discards it and it must never become an oracle.
            (Method::GET, "/auth/session-check") => {
                if !self.is_authenticated(&headers).await {
                    return Ok(Self::unauthorized());
                }
                Ok(Response::builder()
                    .status(StatusCode::NO_CONTENT)
                    .header("Cache-Control", "no-store")
                    .body(hyper::Body::empty())
                    .unwrap())
            }

            // LND connect info — REQUIRES A SESSION. This response is a complete
            // remote-control package for the node's Lightning wallet: the admin
            // macaroon, the TLS cert, the gRPC/REST ports and the onion address.
            // Anyone who receives it can drain the wallet from anywhere, and the
            // onion means they keep that ability after losing network access.
            //
            // It used to carry no backend check, on two premises that were both
            // false in production:
            //
            //   "nginx validates the session cookie" — the MAIN nginx does. But
            //   the lnd-ui app container runs its OWN nginx on :18083 that
            //   proxies /lnd-connect-info straight here, forwarding whatever
            //   cookies arrived, including none. That second front door never
            //   performed the presence check the premise depended on.
            //
            //   "the backend is bound to 127.0.0.1 so only nginx can reach it" —
            //   true of the backend socket, but irrelevant: :18083 is a reachable
            //   proxy INTO it, it binds 0.0.0.0, and it is explicitly on the
            //   fips0 mesh allowlist (fips/app_ports.rs). So an unauthenticated
            //   GET from any mesh peer, LAN host or Tailscale peer returned the
            //   admin macaroon. Verified live on a test node 2026-08-02.
            //
            // The lesson generalises: an auth check performed by one reverse
            // proxy is not an auth check, because it only holds for traffic that
            // arrived through that proxy. Authorisation belongs at the resource.
            // Do not remove this in favour of a front-door check again.
            //
            // 401s carry CORS headers for the same reason /proxy/lnd/ does: the
            // wallet UI fetches this cross-origin, so a bare 401 without them
            // surfaces in the browser as an unreadable CORS failure.
            (Method::GET, "/lnd-connect-info") => {
                let origin = self.app_cors_origin(&headers);
                if !self.is_authenticated(&headers).await {
                    return Ok(Self::unauthorized_cors(&origin));
                }
                Self::handle_lnd_connect_info(self.rpc_handler.clone(), &origin).await
            }

            // Container logs — requires session
            (Method::GET, path) if path.starts_with("/api/container/logs") => {
                if !self.is_authenticated(&headers).await {
                    return Ok(Self::unauthorized());
                }
                let origin = self.validate_origin(&headers).unwrap_or_default();
                Self::handle_container_logs_http(self.rpc_handler.clone(), path, &origin).await
            }

            // Peer content streaming proxy — Range-streams a peer's media file
            // so <video>/<audio> can seek/play (B3). Same-origin, session-gated.
            (Method::GET, p) if p.starts_with("/api/peer-content/") => {
                if !self.is_authenticated(&headers).await {
                    return Ok(Self::unauthorized());
                }
                self.handle_peer_content_stream(p, &headers).await
            }

            // LND proxy — requires session. The LND wallet UI calls this
            // cross-origin from its own app port, so even the 401 must carry
            // CORS headers; otherwise the browser reports a bare CORS failure
            // ("No 'Access-Control-Allow-Origin' header") instead of a
            // readable 401 the UI can act on.
            (Method::GET, path) if path.starts_with("/proxy/lnd/") => {
                let origin = self.app_cors_origin(&headers);
                if !self.is_authenticated(&headers).await {
                    return Ok(Self::unauthorized_cors(&origin));
                }
                Self::handle_lnd_proxy(self.rpc_handler.clone(), path, &origin).await
            }

            _ => Ok(Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(hyper::Body::from("Not Found"))
                .unwrap()),
        }
    }
}

/// Validate that an app ID matches the safe pattern: lowercase alphanumeric + hyphens.
fn is_valid_app_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && id.as_bytes()[0] != b'-'
}

/// Validate that a pubkey is a 64-char hex string.
fn is_valid_pubkey_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Strip newlines and ANSI escape sequences from strings before logging.
fn sanitize_log_string(s: &str) -> String {
    s.replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\x1b', "")
}

/// Strip HTML-sensitive characters to prevent XSS when stored/rendered.
fn sanitize_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

#[cfg(test)]
mod terminal_origin_tests {
    use super::ApiHandler;
    use hyper::header::{HeaderMap, HeaderValue, HOST, ORIGIN};

    fn allowed(host: &str, origin: Option<&str>) -> bool {
        let mut headers = HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_str(host).unwrap());
        if let Some(origin) = origin {
            headers.insert(ORIGIN, HeaderValue::from_str(origin).unwrap());
        }
        ApiHandler::has_terminal_origin(&headers)
    }

    fn read_allowed(host: &str, origin: Option<&str>, fetch_site: Option<&str>) -> bool {
        let mut headers = HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_str(host).unwrap());
        if let Some(origin) = origin {
            headers.insert(ORIGIN, HeaderValue::from_str(origin).unwrap());
        }
        if let Some(fetch_site) = fetch_site {
            headers.insert("sec-fetch-site", HeaderValue::from_str(fetch_site).unwrap());
        }
        ApiHandler::has_terminal_read_origin(&headers)
    }

    #[test]
    fn terminal_accepts_only_the_exact_dashboard_authority() {
        assert!(allowed("node.local", Some("https://node.local")));
        assert!(allowed("192.168.1.2:7778", Some("http://192.168.1.2:7778")));
        assert!(!allowed("node.local", Some("https://node.local:7778")));
        assert!(!allowed("node.local:7778", Some("https://node.local")));
        assert!(!allowed("node.local", Some("https://evil.example")));
        assert!(!allowed("node.local", Some("null")));
        assert!(!allowed("node.local", None));
    }

    #[test]
    fn terminal_read_accepts_same_origin_fetch_but_not_same_site_apps() {
        assert!(read_allowed("node.local", None, Some("same-origin")));
        assert!(!read_allowed("node.local", None, Some("same-site")));
        assert!(!read_allowed("node.local", None, Some("cross-site")));
        assert!(!read_allowed("node.local", None, None));
        assert!(!read_allowed(
            "node.local",
            Some("https://evil.example"),
            Some("same-site")
        ));
        assert!(!read_allowed(
            "node.local",
            Some("https://evil.example"),
            Some("same-origin")
        ));
    }
}

#[cfg(test)]
mod security_health_tests {
    use super::*;
    #[tokio::test]
    async fn security_health_response_never_needs_a_body_or_credentials() {
        let response = public_health_response(&Method::GET, "/health").unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(value["crash_recovery_complete"].is_boolean());
        assert!(public_health_response(&Method::POST, "/health").is_none());
        assert!(public_health_response(&Method::GET, "/api/terminal/sessions").is_none());
    }
}

#[cfg(test)]
mod indeehub_public_stream_tests {
    use super::indeehub_listing_is_publicly_free;
    use serde_json::json;

    #[test]
    fn public_stream_requires_explicitly_free_project_and_signed_terms() {
        assert!(indeehub_listing_is_publicly_free(&json!({
            "rentalPrice": 0,
            "offerEvent": null
        })));
        assert!(indeehub_listing_is_publicly_free(&json!({
            "rentalPrice": "0",
            "offerEvent": {"tags": [["rental", "{\"priceSats\":0}"]]}
        })));
        assert!(!indeehub_listing_is_publicly_free(&json!({
            "rentalPrice": 15,
            "offerEvent": null
        })));
        assert!(!indeehub_listing_is_publicly_free(&json!({
            "rentalPrice": 0,
            "offerEvent": {"tags": [["rental", "{\"priceSats\":15}"]]}
        })));
        assert!(!indeehub_listing_is_publicly_free(&json!({
            "rentalPrice": 0,
            "offerEvent": {"tags": [["rental", "invalid"]]}
        })));
    }
}
