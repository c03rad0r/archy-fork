mod analytics;
mod appgate;
mod ark;
mod assistant_chat;
mod auth;
mod backup_rpc;
mod bitcoin;
pub(crate) mod bitcoin_relay;
mod cloud_source_snapshot;
mod cloud_sources;
mod container;
mod content;
mod credentials;
mod dispatcher;
mod dwn;
mod federation;
mod fedimint;
mod feedback;
mod film;
mod fips;
mod handshake;
mod identity;
mod interfaces;
mod lightning_purchase;
pub(crate) mod lnd;
mod marketplace;
mod media_registration;
mod onchain_purchase;
mod onchain_rental;
mod playback;
mod purchase;
mod reauth;
mod rental_renewal;
// pub(crate): 13-10's `assistant::backends::select_backend` reuses
// `mesh::assistant::detect_ollama()` (D-04) rather than re-probing —
// matches the existing `pub(crate) mod bitcoin_relay;`/`pub(crate) mod
// lnd;` convention already in this file for cross-module reuse.
pub(crate) mod mesh;
mod middleware;
mod monitoring;
mod music;
mod names;
mod network;
mod node;
mod nostr;
mod onboarding_gate;
mod openwrt;
mod package;
mod publishing;
pub(crate) use package::patch_indeedhub_nostr_provider;
pub(crate) use package::wyoming_satellite_keeper;
mod peers;
mod pine_status;
mod response;
mod router;
mod security;
mod seed_rpc;
mod signer_login;
mod streaming;
mod system;
pub(crate) mod tor;
mod totp;
mod transitional;
mod transport;
mod update;
mod vpn;
mod wallet;
mod webhooks;

use crate::auth::AuthManager;
use crate::config::Config;
use crate::container::{ContainerOrchestrator, DevContainerOrchestrator};
use crate::monitoring::MetricsStore;
use crate::port_allocator::PortAllocator;
use crate::rate_limit::{EndpointRateLimiter, LoginRateLimiter};
use crate::session::{self, SessionStore, REMEMBER_TTL};
use crate::state::StateManager;
use anyhow::{Context, Result};
use hyper::{Request, Response, StatusCode};
use rand::RngCore;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{debug, error};

pub use middleware::{FipsPeerListener, PeerAddr};
// Re-exported `pub(crate)` (not just imported) so `crate::assistant`'s test
// suite can assert directly against the live list that `assistant.*` is
// never added to it — the Phase-10 hard constraint this crate must hold.
// The list's *contents* are unchanged; only its read-visibility widens from
// "this module" to "this crate".
pub(crate) use middleware::{derive_csrf_token, UNAUTHENTICATED_METHODS};
use middleware::{extract_client_ip, extract_cookie, sanitize_error_message, CACHEABLE_METHODS};
use response::{cookie_header, json_response, ResponseCache, RpcError, RpcRequest, RpcResponse};

/// Browser apps run on dedicated high ports and can share the authenticated
/// node cookie. Nostr signing must therefore be callable by the dashboard
/// bridge (ports 80/443), not directly by an iframe that could bypass its
/// consent dialog. Requests without Origin remain available to authenticated
/// local CLI/integration clients. Development permits loopback origins.
fn nostr_signing_origin_allowed(headers: &hyper::HeaderMap, dev_mode: bool) -> bool {
    let Some(origin) = headers.get("origin").and_then(|value| value.to_str().ok()) else {
        return true;
    };
    let Ok(url) = reqwest::Url::parse(origin) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return false;
    }
    if dev_mode && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "::1")) {
        return true;
    }
    matches!(url.port_or_known_default(), Some(80 | 443))
}

fn privileged_admin_origin_allowed(headers: &hyper::HeaderMap, dev_mode: bool) -> bool {
    let Some(origin) = headers.get("origin") else {
        return true;
    };
    let Some(origin) = origin
        .to_str()
        .ok()
        .and_then(|s| reqwest::Url::parse(s).ok())
    else {
        return false;
    };
    if !matches!(origin.scheme(), "http" | "https")
        || origin.path() != "/"
        || origin.query().is_some()
        || origin.fragment().is_some()
        || !origin.username().is_empty()
        || origin.password().is_some()
    {
        return false;
    }
    let Some(host) = headers.get("host").and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Ok(target) = reqwest::Url::parse(&format!("{}://{host}", origin.scheme())) else {
        return false;
    };
    if target.path() != "/"
        || target.query().is_some()
        || target.fragment().is_some()
        || !target.username().is_empty()
        || target.password().is_some()
        || origin.host_str().is_none()
        || origin.host_str() != target.host_str()
    {
        return false;
    }
    if dev_mode && matches!(origin.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")) {
        return true;
    }
    matches!(origin.port_or_known_default(), Some(80 | 443))
}

/// Credential capabilities can only be minted by dashboard chrome. A missing
/// Origin is not native authority: no package-credential native IPC exists.
fn credential_dashboard_origin_allowed(headers: &hyper::HeaderMap, dev_mode: bool) -> bool {
    headers.get("origin").is_some() && privileged_admin_origin_allowed(headers, dev_mode)
}

fn native_consent_origin_allowed(method: &str, headers: &hyper::HeaderMap, dev_mode: bool) -> bool {
    if matches!(
        method,
        "package.credentials-authorize" | "identity.app-login" | "identity.app-http-auth"
    ) {
        return credential_dashboard_origin_allowed(headers, dev_mode);
    }
    if matches!(
        method,
        "lnd.connectpeer" | "identity.nostr-sign" | "node.nostr-sign"
    ) {
        return privileged_admin_origin_allowed(headers, dev_mode);
    }
    !matches!(
        method,
        "node.nostr-sign"
            | "identity.nostr-sign"
            | "media.registration.prepare"
            | "media.registration.context"
            | "media.registration.resolve"
            | "media.master.resolve"
            | "film.quote"
            | "film.approve"
            | "film.stop"
            | "film.status"
            | "media.stream.prepare"
            | "media.master.prepare"
            | "media.master.recover"
            | "content.rental-purchase"
            | "content.native-rental-checkout"
            | "content.native-rental-inspect"
            | "content.native-rental-saved-payment"
            | "content.native-rental-history"
            | "content.onchain-cancel"
            | "content.onchain-attempt"
            | "content.onchain-create"
            | "content.onchain-expose"
            | "content.onchain-prepare"
            | "content.onchain-pay"
            | "content.onchain-recover"
            | "content.onchain-download"
            | "content.invoice-pay"
            | "content.invoice-download"
            | "content.invoice-attempt"
            | "content.invoice-retry-native"
            | "content.invoice-create"
            | "content.invoice-recover"
            | "content.invoice-cancel"
            | "content.purchase"
            | "content.cancel-purchase"
            | "content.playback-handle"
            | "content.free-playback-handle"
            | "content.playback-status"
            | "content.playback-prepare"
            | "content.playback-start"
    ) || nostr_signing_origin_allowed(headers, dev_mode)
}

/// Methods that link an identity to a remote signer. They follow the signing
/// origin rule too.
fn signer_link_method(method: &str) -> bool {
    matches!(
        method,
        "identity.link-nip46"
            | "identity.link-nostrconnect-start"
            | "identity.link-nostrconnect-finish"
    )
}

/// Read-only authenticated methods may skip CSRF, but they must still exist in
/// the dispatcher. The tab signer uses `system.get-hostname` as its lightweight
/// session probe, so keeping the policy in one testable function protects that
/// cross-origin app-gate bootstrap contract.
const CREDENTIAL_CAPABILITY_TTL: Duration = Duration::from_secs(30);

struct CredentialCapability {
    session_fingerprint: blake3::Hash,
    app_id: String,
    expires_at: Instant,
}

fn csrf_exempt_method(method: &str) -> bool {
    matches!(
        method,
        "node-messages-received"
            | "server.echo"
            | "server.get-state"
            | "system.stats"
            | "system.os-info"
            | "tor.status"
            | "tor.onion-addresses"
            | "bitcoin.relay-status"
            | "federation.list-nodes"
            | "system.get-settings"
            | "system.get-node-key"
            | "system.get-metrics"
            | "system.get-hostname"
    )
}

/// Default dev password when no user is set up (matches mock-backend).
/// Dev builds only — the pre-setup login bypass that reads this is
/// cfg-gated out of release binaries.
#[cfg(debug_assertions)]
pub(crate) const DEV_DEFAULT_PASSWORD: &str = "password123";

pub struct RpcHandler {
    handshake_admission: crate::nostr_handshake::HandshakeAdmission,
    config: Config,
    auth_manager: AuthManager,
    /// Shared lifecycle orchestrator (Dev or Prod). Always `Some` in a normal
    /// build — the only reason it is `Option` is so tests that don't exercise
    /// container RPCs can skip constructing one.
    orchestrator: Option<Arc<dyn ContainerOrchestrator>>,
    /// Concrete handle to the dev orchestrator, when we're in dev mode. Used by
    /// `container-install { manifest_path }` which takes an ad-hoc manifest
    /// path and is not part of the shared trait.
    dev_orchestrator: Option<Arc<DevContainerOrchestrator>>,
    state_manager: Arc<StateManager>,
    pub(crate) metrics_store: Arc<MetricsStore>,
    port_allocator: Arc<tokio::sync::Mutex<PortAllocator>>,
    pub session_store: SessionStore,
    login_rate_limiter: LoginRateLimiter,
    /// Authentication in front of every app port. Built here rather than in
    /// `server.rs` so it shares this handler's session store and login rate
    /// limiter — an attacker must not get a fresh budget of password guesses
    /// by moving from the dashboard to an app port.
    pub(crate) app_gate: Arc<crate::appgate::AppGate>,
    endpoint_rate_limiter: EndpointRateLimiter,
    /// One-use, process-memory-only authority for secret-returning package RPC.
    credential_capabilities: tokio::sync::Mutex<HashMap<String, CredentialCapability>>,
    fresh_authorization: tokio::sync::Mutex<reauth::FreshAuthorization>,
    /// Signer login and enrolment attempts, with the node-wide login budget.
    signer_logins: Arc<crate::signer_login::LoginAttempts>,
    response_cache: ResponseCache,
    playback_handles: crate::playback_handles::PlaybackHandles,
    mesh_service: Arc<tokio::sync::RwLock<Option<crate::mesh::MeshService>>>,
    /// LoRa radio firmware-flash job state, sibling to `mesh_service` — one
    /// job at a time, since flashing needs exclusive access to the port.
    flash_job: crate::mesh::flash::FlashJobHandle,
    transport_router: Arc<tokio::sync::RwLock<Option<Arc<crate::transport::TransportRouter>>>>,
    /// Shared content-addressed blob store. Set by ApiHandler after construction
    /// so mesh.send-content / mesh.fetch-content RPCs can reach it without a
    /// second instance and duplicated cap_key.
    pub(crate) blob_store: Arc<tokio::sync::RwLock<Option<Arc<crate::blobs::BlobStore>>>>,
    /// Our own Ed25519 pubkey hex — needed by ContentRef senders for cap scoping
    /// and by ContentRef receivers to request caps scoped to themselves.
    pub(crate) self_pubkey_hex: Arc<tokio::sync::RwLock<Option<String>>>,
    /// Kick the package scanner to run immediately (bypassing the 60s interval).
    /// Used by install/update success paths so the fresh manifest (with populated
    /// `interfaces.main.ui`) lands before we flip state to Running — closes the
    /// "Launch button is missing for up to 60s after install" UX gap.
    pub(crate) scan_kick: Arc<tokio::sync::Notify>,
    /// Monotonic counter incremented by the scan loop after each completed scan.
    /// Install/update success paths subscribe to this to know when a kicked scan
    /// has actually finished before flipping to the terminal state.
    pub(crate) scan_tick: Arc<tokio::sync::watch::Sender<u64>>,
}

impl RpcHandler {
    async fn mint_credential_capability(
        &self,
        session_token: &Option<String>,
        params: &Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let session = session_token
            .as_deref()
            .context("Authenticated session unavailable")?;
        let app_id = params
            .as_ref()
            .and_then(|p| p.get("app_id"))
            .and_then(|v| v.as_str())
            .context("Missing app_id")?;
        package::validate_app_id(app_id)?;
        let mut bytes = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut bytes);
        let capability = hex::encode(bytes);
        let mut entries = self.credential_capabilities.lock().await;
        let now = Instant::now();
        entries.retain(|_, entry| entry.expires_at > now);
        entries.insert(
            capability.clone(),
            CredentialCapability {
                session_fingerprint: blake3::hash(session.as_bytes()),
                app_id: app_id.to_owned(),
                expires_at: now + CREDENTIAL_CAPABILITY_TTL,
            },
        );
        Ok(serde_json::json!({ "capability": capability, "expires_in_ms": 30_000 }))
    }

    async fn consume_credential_capability(
        &self,
        session_token: &Option<String>,
        params: &Option<serde_json::Value>,
    ) -> Result<()> {
        let session = session_token
            .as_deref()
            .context("Authenticated session unavailable")?;
        let params = params.as_ref().context("Missing credential parameters")?;
        let app_id = params
            .get("app_id")
            .and_then(|v| v.as_str())
            .context("Missing app_id")?;
        let capability = params
            .get("capability")
            .and_then(|v| v.as_str())
            .context("Credential capability required")?;
        let mut entries = self.credential_capabilities.lock().await;
        let entry = entries
            .remove(capability)
            .context("Credential capability invalid or already used")?;
        anyhow::ensure!(
            entry.expires_at > Instant::now(),
            "Credential capability expired"
        );
        anyhow::ensure!(entry.app_id == app_id, "Credential capability app mismatch");
        anyhow::ensure!(
            entry.session_fingerprint == blake3::hash(session.as_bytes()),
            "Credential capability session mismatch"
        );
        Ok(())
    }

    pub(crate) fn playback_handles(&self) -> &crate::playback_handles::PlaybackHandles {
        &self.playback_handles
    }

    pub async fn new(
        config: Config,
        state_manager: Arc<StateManager>,
        metrics_store: Arc<MetricsStore>,
        session_store: SessionStore,
        orchestrator: Option<Arc<dyn ContainerOrchestrator>>,
        dev_orchestrator: Option<Arc<DevContainerOrchestrator>>,
    ) -> Result<Self> {
        Self::new_with_handshake_admission(
            config,
            state_manager,
            metrics_store,
            session_store,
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
        session_store: SessionStore,
        orchestrator: Option<Arc<dyn ContainerOrchestrator>>,
        dev_orchestrator: Option<Arc<DevContainerOrchestrator>>,
        handshake_admission: crate::nostr_handshake::HandshakeAdmission,
    ) -> Result<Self> {
        let auth_manager = AuthManager::new(config.data_dir.clone());
        let port_allocator = Arc::new(tokio::sync::Mutex::new(
            PortAllocator::new(&config.data_dir).await?,
        ));

        let login_rate_limiter = LoginRateLimiter::new();
        let endpoint_rate_limiter = EndpointRateLimiter::new();

        // Spawn periodic rate limiter cleanup (every 5 minutes)
        {
            let limiter = endpoint_rate_limiter.clone();
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(300));
                loop {
                    interval.tick().await;
                    limiter.cleanup().await;
                    limiter.cleanup_sessions().await;
                }
            });
        }
        {
            let limiter = login_rate_limiter.clone();
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(300));
                loop {
                    interval.tick().await;
                    limiter.cleanup().await;
                }
            });
        }

        let app_gate = Arc::new(crate::appgate::AppGate::new(
            session_store.clone(),
            auth_manager.clone(),
            login_rate_limiter.clone(),
            config.data_dir.clone(),
        ));

        Ok(Self {
            handshake_admission,
            config,
            auth_manager,
            orchestrator,
            dev_orchestrator,
            state_manager,
            metrics_store,
            port_allocator,
            session_store,
            login_rate_limiter,
            app_gate,
            endpoint_rate_limiter,
            credential_capabilities: tokio::sync::Mutex::new(HashMap::new()),
            fresh_authorization: tokio::sync::Mutex::new(reauth::FreshAuthorization::default()),
            signer_logins: Arc::new(crate::signer_login::LoginAttempts::default()),
            response_cache: ResponseCache::new(5),
            playback_handles: Default::default(),
            mesh_service: Arc::new(tokio::sync::RwLock::new(None)),
            flash_job: crate::mesh::flash::new_job_handle(),
            transport_router: Arc::new(tokio::sync::RwLock::new(None)),
            blob_store: Arc::new(tokio::sync::RwLock::new(None)),
            self_pubkey_hex: Arc::new(tokio::sync::RwLock::new(None)),
            scan_kick: Arc::new(tokio::sync::Notify::new()),
            scan_tick: Arc::new(tokio::sync::watch::channel(0u64).0),
        })
    }

    /// Set the mesh service (called after identity is loaded).
    pub async fn set_mesh_service(self: &Arc<Self>, service: crate::mesh::MeshService) {
        // If the blob store is already initialised, propagate it into the
        // freshly-started mesh state so the listener can persist inline
        // attachments. Mirrors `set_blob_store`'s forward-propagation.
        if let Some(store) = self.blob_store.read().await.as_ref().cloned() {
            *service.shared_state().blob_store.write().await = Some(store);
        }
        // Wire the mesh `!ai` path into the assistant's shared tool loop: a
        // trusted mesh peer's question runs the same tool registry with the
        // operator's persisted grants, and writes still suspend on this
        // node's confirm gate. Same forward-propagation pattern as above.
        *service.shared_state().assistant_handler.write().await = Some(Arc::clone(self));
        *self.mesh_service.write().await = Some(service);
    }

    /// Set the transport router (called after all transports are initialized).
    pub async fn set_transport_router(&self, router: Arc<crate::transport::TransportRouter>) {
        *self.transport_router.write().await = Some(router);
    }

    /// Share the blob store + our pubkey so mesh.send-content / fetch-content
    /// can reach them. Called once from ApiHandler::new.
    pub async fn set_blob_store(
        &self,
        store: Arc<crate::blobs::BlobStore>,
        self_pubkey_hex: String,
    ) {
        *self.blob_store.write().await = Some(store.clone());
        *self.self_pubkey_hex.write().await = Some(self_pubkey_hex);
        // Propagate into a running mesh service if one is already up — keeps
        // `set_blob_store` and `set_mesh_service` order-independent.
        if let Some(svc) = self.mesh_service.read().await.as_ref() {
            *svc.shared_state().blob_store.write().await = Some(store);
        }
    }

    /// Get reference to the mesh service Arc (for MeshTransport wrapper).
    pub fn mesh_service_arc(&self) -> Arc<tokio::sync::RwLock<Option<crate::mesh::MeshService>>> {
        Arc::clone(&self.mesh_service)
    }

    /// Shared Notify handle the package-scanner loop waits on (in addition to
    /// its periodic tick). Install/update success paths call `notify_one()` to
    /// trigger an immediate scan so the fresh manifest lands before we flip to
    /// the terminal Running state.
    pub fn scan_kick(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.scan_kick)
    }

    /// Sender half of the scan-completion watch channel. The scanner bumps this
    /// counter after every finished scan; install/update wait for an advance
    /// after kicking so they know the fresh manifest has landed.
    pub fn scan_tick(&self) -> Arc<tokio::sync::watch::Sender<u64>> {
        Arc::clone(&self.scan_tick)
    }

    fn cookie_suffix_for_request(&self, headers: &hyper::header::HeaderMap) -> &'static str {
        // Only set Secure flag when the original request was over HTTPS.
        // Nginx sends X-Forwarded-Proto: https for HTTPS connections.
        // On LAN HTTP, Secure flag prevents browsers from sending cookies back.
        if self.config.dev_mode {
            return "";
        }
        if let Some(proto) = headers.get("x-forwarded-proto") {
            if proto.as_bytes() == b"https" {
                tracing::debug!("[onboarding] cookie: Secure (X-Forwarded-Proto: https)");
                return "; Secure";
            }
        }
        tracing::debug!("[onboarding] cookie: no Secure flag (HTTP or no X-Forwarded-Proto)");
        ""
    }

    pub async fn handle(
        self: Arc<Self>,
        req: Request<hyper::Body>,
    ) -> Result<Response<hyper::Body>> {
        // Extract session cookie before consuming the request
        let (parts, body) = req.into_parts();
        let mut session_token = session::extract_session_cookie(&parts.headers);
        let secure_suffix = self.cookie_suffix_for_request(&parts.headers);

        let bounded_body = match crate::api::body_limits::read_with_session(
            body,
            &parts.headers,
            crate::api::body_limits::RPC_LIMIT,
            &self.session_store,
        )
        .await
        {
            Ok(body) => body,
            Err(status) => {
                return Ok(self.error_response(
                    status.as_u16() as i32,
                    "RPC request body rejected",
                    status,
                ))
            }
        };
        let body_bytes = &bounded_body.bytes;

        let rpc_req: RpcRequest =
            serde_json::from_slice(&body_bytes).context("Invalid RPC request")?;

        // Serialize complete credential transitions, including dispatch and
        // cookie minting. Revocation cannot race a login authenticated using
        // the previous password, TOTP policy or paired-device credential.
        let _credential_transition = if onboarding_gate::IDENTITY_MUTATING_ONBOARDING_METHODS
            .contains(&rpc_req.method.as_str())
            || matches!(
                rpc_req.method.as_str(),
                "auth.login"
                    | "auth.login.totp"
                    | "auth.login.backup"
                    | "auth.logout"
                    | "auth.setup"
                    | "auth.changePassword"
                    | "auth.totp.setup.confirm"
                    | "auth.totp.disable"
                    | "auth.revokeDeviceToken"
                    | "auth.createDeviceToken"
                    | "auth.signer.remove"
                    | "identity.delete"
            ) {
            Some(self.session_store.credential_transition().await)
        } else {
            None
        };

        debug!("RPC method: {}", rpc_req.method);

        if !native_consent_origin_allowed(&rpc_req.method, &parts.headers, self.config.dev_mode) {
            return Ok(self.error_response(
                403,
                "Native signing and Cloud registration from app origins require the dashboard consent bridge",
                StatusCode::FORBIDDEN,
            ));
        }

        if rpc_req.method.starts_with("cloud.sources.")
            && !crate::cloud_sources::origin::allowed(
                &parts.headers,
                &parts.extensions,
                self.config.dev_mode,
            )
        {
            return Ok(self.error_response(
                403,
                "Private Cloud sources require the dashboard origin",
                StatusCode::FORBIDDEN,
            ));
        }

        // Linking a remote signer adds a key apps may then sign with, so only
        // the dashboard (or an authenticated non-browser client) may do it.
        if signer_link_method(&rpc_req.method)
            && !nostr_signing_origin_allowed(&parts.headers, self.config.dev_mode)
        {
            return Ok(self.error_response(
                403,
                "Linking a remote signer is only allowed from the dashboard",
                StatusCode::FORBIDDEN,
            ));
        }

        // Login signers decide who can log in, so they are managed from the
        // dashboard (or an authenticated non-browser client) only.
        if signer_login::login_signer_method(&rpc_req.method)
            && !nostr_signing_origin_allowed(&parts.headers, self.config.dev_mode)
        {
            return Ok(self.error_response(
                403,
                "Managing login signers is only allowed from the dashboard",
                StatusCode::FORBIDDEN,
            ));
        }

        // Requests that put a prompt on the owner's signer, or collect its
        // answer, come from the dashboard on this host or from a non-browser
        // client only: never from an app port, which could show the owner
        // the matching code, nor from another site.
        if signer_login::signer_prompt_method(&rpc_req.method)
            && !signer_login::signer_prompt_origin_allowed(&parts.headers, self.config.dev_mode)
        {
            return Ok(self.error_response(
                403,
                "Signer login is only allowed from the dashboard",
                StatusCode::FORBIDDEN,
            ));
        }

        // Enforce authentication for non-allowlisted methods
        // Identity creation is public only during the existing fail-closed
        // onboarding window. Provisioned requests take full session/RBAC/CSRF.
        let onboarding_identity_create = rpc_req.method == "identity.create"
            && session_token.is_none()
            && onboarding_gate::ensure_onboarding_open(&self.config.data_dir, &self.auth_manager)
                .await
                .is_ok();
        let is_unauthenticated = UNAUTHENTICATED_METHODS.contains(&rpc_req.method.as_str())
            || onboarding_identity_create;
        if rpc_req.method == "identity.create"
            && !privileged_admin_origin_allowed(&parts.headers, self.config.dev_mode)
        {
            return Ok(self.error_response(
                403,
                "Identity creation requires the dashboard origin",
                StatusCode::FORBIDDEN,
            ));
        }
        if !is_unauthenticated || rpc_req.method.starts_with("auth.") {
            if let Err(error) = SessionStore::load_or_create_remember_secret().await {
                tracing::error!(%error, "Persistent session signing key unavailable");
                return Ok(self.error_response(
                    503,
                    "Sign-in temporarily unavailable. Check server session storage.",
                    StatusCode::SERVICE_UNAVAILABLE,
                ));
            }
        }
        let mut new_session_cookies: Option<(String, String)> = None;
        if !is_unauthenticated {
            let mut authenticated = match &session_token {
                Some(token) => self.session_store.validate(token).await,
                None => false,
            };

            // If session invalid, try remember-me token to auto-restore session
            if !authenticated {
                if let Some(remember) = extract_cookie(&parts.headers, "remember") {
                    if let Some(new_token) = self
                        .session_store
                        .restore_remembered_session(&remember)
                        .await?
                    {
                        let new_csrf = derive_csrf_token(&new_token).await?;
                        tracing::info!("Auto-restored session from remember-me token");
                        new_session_cookies = Some((new_token.clone(), new_csrf));
                        session_token = Some(new_token);
                        authenticated = true;
                    }
                }
            }

            if !authenticated {
                let reason = if session_token.is_none() {
                    "no session cookie"
                } else {
                    "invalid/expired token"
                };
                tracing::warn!(method = %rpc_req.method, reason, "401 Unauthorized — rejecting RPC call");
                return Ok(self.error_response(401, "Unauthorized", StatusCode::UNAUTHORIZED));
            }
        }

        // Secret-returning cards and persistent peer writes fail closed when
        // a still-valid session outlives a missing/unreadable user record.
        if !is_unauthenticated {
            let user = self.auth_manager.get_user().await;
            if (rpc_req.method.starts_with("feedback.")
                || matches!(
                    rpc_req.method.as_str(),
                    "identity.create"
                        | "package.credentials"
                        | "package.credentials-authorize"
                        | "lnd.connectpeer"
                        | "handshake.discover"
                        | "handshake.connect"
                        | "handshake.poll"
                ))
                && !matches!(&user, Ok(Some(user)) if user.role == crate::auth::UserRole::Admin)
            {
                return Ok(self.error_response(
                    403,
                    "Forbidden: administrator credentials unavailable",
                    StatusCode::FORBIDDEN,
                ));
            }
            // Retain existing policy for unrelated RPCs.
            if let Ok(Some(user)) = user {
                if !user.role.can_access(&rpc_req.method) {
                    return Ok(self.error_response(
                        403,
                        "Forbidden: insufficient permissions",
                        StatusCode::FORBIDDEN,
                    ));
                }
            }
        }

        // CSRF protection: validate X-CSRF-Token header via HMAC derivation from session token.
        // Skip CSRF for read-only methods (polling, status) — CSRF prevents state-changing forgery.
        // Remember-me recovery skips unrelated methods; sensitive methods below validate
        // and use the existing cookie refresh-and-retry rejection path.
        let csrf_exempt = csrf_exempt_method(&rpc_req.method);
        if !is_unauthenticated
            && (new_session_cookies.is_none()
                || rpc_req.method.starts_with("cloud.sources.")
                || matches!(
                    rpc_req.method.as_str(),
                    "identity.create"
                        | "package.credentials"
                        | "package.credentials-authorize"
                        | "lnd.connectpeer"
                        | "handshake.discover"
                        | "handshake.connect"
                        | "handshake.poll"
                ))
            && !csrf_exempt
        {
            let csrf_header = parts
                .headers
                .get("x-csrf-token")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());

            let csrf_valid = match (&session_token, &csrf_header) {
                (Some(token), Some(header)) => {
                    use hmac::{Hmac, Mac};
                    use sha2::Sha256;
                    type HmacSha256 = Hmac<Sha256>;
                    let secret = SessionStore::load_or_create_remember_secret().await?;
                    let mut mac = match HmacSha256::new_from_slice(&secret) {
                        Ok(m) => m,
                        Err(_) => {
                            return Ok(json_response(StatusCode::INTERNAL_SERVER_ERROR, b"{}"));
                        }
                    };
                    mac.update(format!("csrf:{}", token).as_bytes());
                    match hex::decode(header) {
                        Ok(header_bytes) => mac.verify_slice(&header_bytes).is_ok(),
                        Err(_) => false,
                    }
                }
                _ => false,
            };

            if !csrf_valid {
                tracing::warn!(method = %rpc_req.method, "CSRF mismatch; rejecting action and refreshing authenticated session token");
                let mut response = self.error_response(
                    403,
                    "CSRF token missing or invalid",
                    StatusCode::FORBIDDEN,
                );
                // Authentication and RBAC have already passed. Reject this
                // request without dispatch, but refresh the deterministic CSRF
                // cookie so the browser can retry normally after a key rotation
                // or a stale companion cookie. Never return a token to an
                // unauthenticated client or relax CSRF validation on retry.
                if let Some((new_session, new_csrf)) = &new_session_cookies {
                    self.set_session_cookie(&mut response, new_session, secure_suffix);
                    self.set_csrf_cookie(&mut response, new_csrf, secure_suffix);
                } else if let Some(token) = &session_token {
                    self.set_csrf_cookie(
                        &mut response,
                        &derive_csrf_token(token).await?,
                        secure_suffix,
                    );
                }
                response
                    .headers_mut()
                    .insert("Cache-Control", cookie_header("private, no-store"));
                return Ok(response);
            }
        }

        // Rate limit login attempts. A signer login start shares the budget:
        // each one puts a prompt on the owner's signer.
        if matches!(
            rpc_req.method.as_str(),
            "auth.login" | "auth.login.signer.start"
        ) {
            let client_ip = extract_client_ip(&parts);
            if !self.login_rate_limiter.check(client_ip).await {
                return Ok(self.rate_limit_response());
            }
        }

        // Rate limit sensitive endpoints
        {
            let client_ip = extract_client_ip(&parts);
            if rpc_req.method == "lnd.connectpeer" {
                if !self
                    .endpoint_rate_limiter
                    .admit(&rpc_req.method, client_ip)
                    .await
                {
                    return Ok(self.rate_limit_response());
                }
            } else {
                if !self
                    .endpoint_rate_limiter
                    .check(&rpc_req.method, client_ip)
                    .await
                {
                    return Ok(self.rate_limit_response());
                }
                self.endpoint_rate_limiter
                    .record(&rpc_req.method, client_ip)
                    .await;
            }
        }

        // Extract params; clone for post-routing use (login 2FA check needs password)
        let mut params = rpc_req.params;
        let login_params: Option<serde_json::Value> = if matches!(
            rpc_req.method.as_str(),
            "auth.login" | "auth.login.signer.finish"
        ) {
            params.clone()
        } else {
            None
        };

        // Check cache for cacheable methods
        let fresh_peer_list = rpc_req.method == "federation.list-nodes"
            && params
                .as_ref()
                .and_then(|p| p.get("fresh"))
                .and_then(|v| v.as_bool())
                == Some(true);
        let is_cacheable = CACHEABLE_METHODS.contains(&rpc_req.method.as_str()) && !fresh_peer_list;
        if is_cacheable {
            if let Some(cached) = self.response_cache.get(&rpc_req.method).await {
                let rpc_resp = RpcResponse {
                    result: Some(cached),
                    error: None,
                };
                let body = serde_json::to_vec(&rpc_resp)?;
                return Ok(json_response(StatusCode::OK, &body));
            }
        }

        // Route to handler (track latency for metrics)
        let rpc_start = std::time::Instant::now();
        // This is the only boundary allowed to ask the browser to obtain a
        // grant and retry: no handler or one-use capability has run yet.
        let fresh_authorization = self
            .enforce_fresh_authorization(&rpc_req.method, &mut params, &session_token)
            .await;
        let fresh_authorization_refused = fresh_authorization.is_err();
        let result = if let Err(error) = fresh_authorization {
            Err(error)
        } else if rpc_req.method == "identity.app-http-auth" {
            // HTTP-only: the origin and installed app endpoint are not caller params.
            self.handle_identity_app_http_auth(params, &parts.headers)
                .await
        } else if rpc_req.method == "package.credentials-authorize" {
            self.mint_credential_capability(&session_token, &params)
                .await
        } else if rpc_req.method == "package.credentials" {
            match self
                .consume_credential_capability(&session_token, &params)
                .await
            {
                Ok(()) => {
                    Self::dispatch_authorized(&self, &rpc_req.method, params, &session_token).await
                }
                Err(error) => Err(error),
            }
        } else if signer_login::signer_prompt_method(&rpc_req.method) {
            // The session as it stands after any remember-me restore.
            let session = new_session_cookies
                .as_ref()
                .map(|(token, _)| token.as_str())
                .or(session_token.as_deref());
            let client_ip = extract_client_ip(&parts);
            self.dispatch_signer_login(&rpc_req.method, params, &parts.headers, session, client_ip)
                .await
        } else {
            Self::dispatch_authorized(&self, &rpc_req.method, params, &session_token).await
        };

        // Record RPC latency for monitoring
        let elapsed_ms = rpc_start.elapsed().as_secs_f64() * 1000.0;
        self.metrics_store.record_rpc_latency(elapsed_ms).await;

        // Build response (cache successful results for cacheable methods)
        let mut rpc_resp = match result {
            Ok(data) => {
                if is_cacheable {
                    self.response_cache
                        .set(rpc_req.method.clone(), data.clone())
                        .await;
                }
                RpcResponse {
                    result: Some(data),
                    error: None,
                }
            }
            Err(e) => {
                // `{:#}` renders the whole anyhow context chain. Logging only the
                // outermost context threw away the actual cause: a peer-files
                // failure logged just "Failed to connect to peer", with the real
                // error (Tor SOCKS failure, FIPS resolve, timeout) discarded — so
                // the logs couldn't distinguish a dead peer from a slow circuit.
                // The client-facing message below stays `{}` so internals aren't leaked.
                if rpc_req.method.starts_with("cloud.sources.") {
                    error!(method = %rpc_req.method, "Private Cloud source request failed");
                } else {
                    error!("RPC error on {}: {:#}", rpc_req.method, e);
                }
                let user_message = sanitize_error_message(&e.to_string());
                RpcResponse {
                    result: None,
                    error: Some(RpcError {
                        code: if fresh_authorization_refused {
                            -32041
                        } else {
                            -1
                        },
                        message: user_message,
                        data: None,
                    }),
                }
            }
        };

        let resp_body = serde_json::to_vec(&rpc_resp).context("Failed to serialize response")?;

        let mut response = json_response(StatusCode::OK, &resp_body);
        if matches!(
            rpc_req.method.as_str(),
            "package.credentials" | "package.credentials-authorize"
        ) {
            response
                .headers_mut()
                .insert("Cache-Control", cookie_header("private, no-store"));
        }

        // Post-dispatch: set cookies for auth-related methods
        let client_ip = extract_client_ip(&parts);
        self.apply_auth_cookies(
            &rpc_req.method,
            &mut rpc_resp,
            &mut response,
            &session_token,
            &login_params,
            &new_session_cookies,
            client_ip,
            secure_suffix,
        )
        .await?;

        Ok(response)
    }

    /// Build a JSON error response with the given RPC error code and HTTP status.
    fn error_response(
        &self,
        code: i32,
        message: &str,
        status: StatusCode,
    ) -> Response<hyper::Body> {
        let rpc_resp = RpcResponse {
            result: None,
            error: Some(RpcError {
                code,
                message: message.to_string(),
                data: None,
            }),
        };
        let resp_body = serde_json::to_vec(&rpc_resp).unwrap_or_default();
        json_response(status, &resp_body)
    }

    /// Build a 429 Too Many Requests response.
    fn rate_limit_response(&self) -> Response<hyper::Body> {
        let rpc_resp = RpcResponse {
            result: None,
            error: Some(RpcError {
                code: 429,
                message: "Rate limit exceeded. Try again later.".to_string(),
                data: None,
            }),
        };
        let resp_body = serde_json::to_vec(&rpc_resp).unwrap_or_default();
        let mut resp = json_response(StatusCode::TOO_MANY_REQUESTS, &resp_body);
        resp.headers_mut()
            .insert("Retry-After", cookie_header("60"));
        resp
    }

    /// Apply session/CSRF/remember-me cookies after dispatch for auth-related methods.
    async fn apply_auth_cookies(
        &self,
        method: &str,
        rpc_resp: &mut RpcResponse,
        response: &mut Response<hyper::Body>,
        session_token: &Option<String>,
        login_params: &Option<serde_json::Value>,
        new_session_cookies: &Option<(String, String)>,
        client_ip: std::net::IpAddr,
        secure_suffix: &str,
    ) -> Result<()> {
        // Track failed login attempts for rate limiting
        if method == "auth.login" && rpc_resp.error.is_some() {
            self.login_rate_limiter.record_failure(client_ip).await;
        }

        // On successful login, check if 2FA is required. Device-token logins
        // (companion pairing QR) skip the TOTP challenge like remember-me does:
        // the token was minted from an already-authenticated session, and there
        // is no password with which to decrypt the TOTP secret anyway.
        if method == "auth.login" && rpc_resp.error.is_none() {
            // The owner is here: clear a signer login pause others tripped.
            self.signer_logins.password_login();
            let password = login_params
                .as_ref()
                .and_then(|p| p.get("password"))
                .and_then(|v| v.as_str());
            // Preserve the verifier's outcome. Re-reading a device token here
            // could turn a failed/missing second read into a password login.
            let device = rpc_resp
                .result
                .as_ref()
                .and_then(|r| r.get("__verified_device"))
                .map(|value| {
                    serde_json::from_value::<crate::device_tokens::DeviceToken>(value.clone())
                })
                .transpose()?;
            if device.is_some() {
                rpc_resp.result = Some(serde_json::Value::Null);
                *response.body_mut() = hyper::Body::from(serde_json::to_vec(rpc_resp)?);
            }
            let is_token_login = device.is_some();
            let totp_enabled = !is_token_login && self.auth_manager.is_totp_enabled().await?;
            if totp_enabled {
                let password = login_params
                    .as_ref()
                    .and_then(|p| p.get("password"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let totp_data = self
                    .auth_manager
                    .get_totp_data()
                    .await?
                    .context("Two-factor data unavailable")?;
                let secret = crate::totp::decrypt_secret(&totp_data, password)?;
                let token = self
                    .session_store
                    .create_pending_login(secret, totp_data)
                    .await;
                let csrf_token = derive_csrf_token(&token).await?;
                self.set_session_cookie(response, &token, secure_suffix);
                self.set_csrf_cookie(response, &csrf_token, secure_suffix);
                // The password is right, so the page may now learn
                // that a signer can stand in for the TOTP code.
                let signer = !self
                    .auth_manager
                    .login_signers()
                    .await
                    .unwrap_or_default()
                    .is_empty();
                let totp_body = serde_json::json!({
                    "result": { "requires_totp": true, "signer": signer },
                    "error": null
                });
                *response.body_mut() =
                    hyper::Body::from(serde_json::to_vec(&totp_body).unwrap_or_default());
            } else {
                let token = self.session_store.create().await;
                let csrf_token = derive_csrf_token(&token).await?;
                let remember_token = self
                    .session_store
                    .create_remember_token(&token, device)
                    .await?;
                self.set_session_cookie(response, &token, secure_suffix);
                self.set_csrf_cookie(response, &csrf_token, secure_suffix);
                self.set_remember_cookie(response, &remember_token, secure_suffix);
            }
        }

        // Signer login. Every start counts against the login rate limit, as
        // does a finish that fails. A binding token goes into a cookie named
        // for its attempt rather than the response body.
        if method == "auth.login.signer.start" {
            self.login_rate_limiter.record_failure(client_ip).await;
            let result = rpc_resp.result.as_mut().and_then(|r| r.as_object_mut());
            if let Some(obj) = result {
                let binding = obj.remove("binding");
                let cookie = obj
                    .get("attempt_id")
                    .and_then(|v| v.as_str())
                    .and_then(crate::signer_login::binding_cookie_name);
                if let (Some(binding), Some(cookie)) =
                    (binding.as_ref().and_then(|v| v.as_str()), cookie)
                {
                    self.set_signer_binding_cookie(response, &cookie, binding, secure_suffix);
                }
                let body_bytes = serde_json::to_vec(&rpc_resp).unwrap_or_default();
                *response.body_mut() = hyper::Body::from(body_bytes);
            }
        }
        if method == "auth.login.signer.finish" {
            let approved = rpc_resp
                .result
                .as_ref()
                .and_then(|r| r.get("status"))
                .and_then(|v| v.as_str())
                == Some("approved");
            let pending = rpc_resp.error.is_none() && !approved;
            if rpc_resp.error.is_some() {
                self.login_rate_limiter.record_failure(client_ip).await;
            }
            let cookie = login_params
                .as_ref()
                .and_then(|p| p.get("attempt_id"))
                .and_then(|v| v.as_str())
                .and_then(crate::signer_login::binding_cookie_name);
            if let (false, Some(cookie)) = (pending, cookie) {
                // This attempt is used up or gone either way. Other
                // attempts' cookies have other names and are left alone.
                self.set_signer_binding_cookie(response, &cookie, "", secure_suffix);
            }
            if approved {
                let _transition = self.session_store.credential_transition().await;
                let token = rpc_resp
                    .result
                    .as_mut()
                    .and_then(|r| r.as_object_mut())
                    .and_then(|obj| obj.remove("new_session_token"))
                    .and_then(|v| v.as_str().map(str::to_string))
                    .context("Signer login did not produce an authenticated session")?;
                // Final dispatch minted this token under the same transition.
                // Password/logout/device changes may have revoked it while we
                // built the response; never replace a missing token with a new one.
                anyhow::ensure!(
                    self.session_store.validate(&token).await,
                    "Session security configuration changed; please sign in again"
                );
                let csrf_token = derive_csrf_token(&token).await?;
                let remember_token = self
                    .session_store
                    .create_remember_token(&token, None)
                    .await?;
                self.set_session_cookie(response, &token, secure_suffix);
                self.set_csrf_cookie(response, &csrf_token, secure_suffix);
                self.set_remember_cookie(response, &remember_token, secure_suffix);
                let body_bytes = serde_json::to_vec(&rpc_resp).unwrap_or_default();
                *response.body_mut() = hyper::Body::from(body_bytes);
            }
        }

        // On successful TOTP verification, set the rotated session cookie
        if (method == "auth.login.totp" || method == "auth.login.backup")
            && rpc_resp.error.is_none()
        {
            let new_token_opt = rpc_resp
                .result
                .as_ref()
                .and_then(|r| r.get("new_session_token"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());

            if let Some(new_token) = new_token_opt {
                let csrf_token = derive_csrf_token(&new_token).await?;
                let remember_token = self
                    .session_store
                    .create_remember_token(&new_token, None)
                    .await?;
                self.set_session_cookie(response, &new_token, secure_suffix);
                self.set_csrf_cookie(response, &csrf_token, secure_suffix);
                self.set_remember_cookie(response, &remember_token, secure_suffix);
                // Strip the token from the response body
                if let Some(result) = rpc_resp.result.as_mut() {
                    if let Some(obj) = result.as_object_mut() {
                        obj.remove("new_session_token");
                    }
                }
                let body_bytes = serde_json::to_vec(&rpc_resp).unwrap_or_default();
                *response.body_mut() = hyper::Body::from(body_bytes);
            }
        }

        // Credential-policy changes revoke old browser credentials in their
        // handlers, then issue only the freshly verified caller a replacement.
        if matches!(
            method,
            "auth.changePassword" | "auth.totp.setup.confirm" | "auth.totp.disable"
        ) && rpc_resp.error.is_none()
        {
            if let Some(token) = session_token {
                let new_token = self.session_store.rotate(token).await?;
                let csrf_token = derive_csrf_token(&new_token).await?;
                self.set_session_cookie(response, &new_token, secure_suffix);
                self.set_csrf_cookie(response, &csrf_token, secure_suffix);
                let remember = self
                    .session_store
                    .create_remember_token(&new_token, None)
                    .await?;
                self.set_remember_cookie(response, &remember, secure_suffix);
            }
            // A restore queued before dispatch refers to the now-revoked token.
            return Ok(());
        }

        // On logout, invalidate session and expire cookies
        if method == "auth.logout" && rpc_resp.error.is_none() {
            if let Some(token) = session_token {
                self.session_store.remove(token).await?;
            }
            response.headers_mut().append(
                "Set-Cookie",
                cookie_header(&format!(
                    "session=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0{}",
                    secure_suffix
                )),
            );
            response.headers_mut().append(
                "Set-Cookie",
                cookie_header(&format!(
                    "csrf_token=; SameSite=Lax; Path=/; Max-Age=0{}",
                    secure_suffix
                )),
            );
            response.headers_mut().append(
                "Set-Cookie",
                cookie_header(&format!(
                    "remember=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0{}",
                    secure_suffix
                )),
            );
            // Logout wins over any remember-me recovery earlier in this request.
            return Ok(());
        }

        // If session was auto-restored from remember-me, set new cookies
        if let Some((new_session, new_csrf)) = new_session_cookies {
            self.set_session_cookie(response, new_session, secure_suffix);
            self.set_csrf_cookie(response, new_csrf, secure_suffix);
        }
        Ok(())
    }

    fn set_session_cookie(
        &self,
        response: &mut Response<hyper::Body>,
        token: &str,
        secure_suffix: &str,
    ) {
        response.headers_mut().append(
            "Set-Cookie",
            cookie_header(&format!(
                "session={}; HttpOnly; SameSite=Lax; Path=/{}",
                token, secure_suffix
            )),
        );
    }

    fn set_csrf_cookie(
        &self,
        response: &mut Response<hyper::Body>,
        csrf_token: &str,
        secure_suffix: &str,
    ) {
        response.headers_mut().append(
            "Set-Cookie",
            cookie_header(&format!(
                "csrf_token={}; SameSite=Lax; Path=/{}",
                csrf_token, secure_suffix
            )),
        );
    }

    /// The cookie `name` binding a signer login attempt to this browser; an
    /// empty `binding` clears it. Scoped to the RPC path and never sent
    /// cross-site.
    fn set_signer_binding_cookie(
        &self,
        response: &mut Response<hyper::Body>,
        name: &str,
        binding: &str,
        secure_suffix: &str,
    ) {
        let max_age = if binding.is_empty() {
            0
        } else {
            crate::signer_login::ATTEMPT_TTL.as_secs()
        };
        response.headers_mut().append(
            "Set-Cookie",
            cookie_header(&format!(
                "{}={}; HttpOnly; SameSite=Strict; Path=/rpc/; Max-Age={}{}",
                name, binding, max_age, secure_suffix
            )),
        );
    }

    fn set_remember_cookie(
        &self,
        response: &mut Response<hyper::Body>,
        remember_token: &str,
        secure_suffix: &str,
    ) {
        response.headers_mut().append(
            "Set-Cookie",
            cookie_header(&format!(
                "remember={}; HttpOnly; SameSite=Lax; Path=/; Max-Age={}{}",
                remember_token, REMEMBER_TTL, secure_suffix
            )),
        );
    }
}

#[cfg(test)]
mod nostr_signing_origin_tests {
    use super::*;
    use hyper::header::{HeaderMap, HeaderValue, ORIGIN};

    fn headers(origin: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(origin) = origin {
            headers.insert(ORIGIN, HeaderValue::from_str(origin).unwrap());
        }
        headers
    }

    #[test]
    fn native_registration_and_purchase_use_dashboard_origin_and_keep_authentication_and_csrf() {
        for method in [
            "media.registration.prepare",
            "media.registration.context",
            "media.registration.resolve",
            "media.master.resolve",
            "film.quote",
            "film.approve",
            "film.stop",
            "film.status",
            "media.stream.prepare",
            "media.master.prepare",
            "media.master.recover",
            "content.rental-purchase",
            "content.native-rental-checkout",
            "content.native-rental-inspect",
            "content.native-rental-saved-payment",
            "content.native-rental-history",
            "content.onchain-cancel",
            "content.onchain-attempt",
            "content.onchain-create",
            "content.onchain-expose",
            "content.onchain-prepare",
            "content.onchain-pay",
            "content.onchain-recover",
            "content.onchain-download",
            "content.purchase",
            "content.cancel-purchase",
            "content.playback-handle",
            "content.playback-status",
            "content.playback-prepare",
            "content.playback-start",
        ] {
            assert!(!native_consent_origin_allowed(
                method,
                &headers(Some("http://node.local:7778")),
                false
            ));
            assert!(native_consent_origin_allowed(
                method,
                &headers(Some("https://node.local")),
                false
            ));
            assert!(!UNAUTHENTICATED_METHODS.contains(&method));
            assert!(!csrf_exempt_method(method));
        }
    }

    #[test]
    fn signing_accepts_dashboard_and_authenticated_non_browser_clients() {
        assert!(nostr_signing_origin_allowed(&headers(None), false));
        assert!(nostr_signing_origin_allowed(
            &headers(Some("https://node.local")),
            false
        ));
        assert!(nostr_signing_origin_allowed(
            &headers(Some("http://192.0.2.10")),
            false
        ));
    }

    #[test]
    fn signing_rejects_app_ports_but_allows_loopback_dev_server() {
        assert!(!nostr_signing_origin_allowed(
            &headers(Some("https://node.local:8337")),
            false
        ));
        assert!(!nostr_signing_origin_allowed(
            &headers(Some("https://node.local:7778")),
            false
        ));
        assert!(nostr_signing_origin_allowed(
            &headers(Some("http://localhost:5173")),
            true
        ));
    }

    #[test]
    fn link_nip46_is_gated_like_signing() {
        // `handle` applies the signing origin rule to the link methods too:
        // dashboard and Origin-less (CLI) clients only.
        const HANDLER: &str = include_str!("mod.rs");
        assert!(HANDLER.contains(
            "if signer_link_method(&rpc_req.method)\n            && !nostr_signing_origin_allowed("
        ));
        for method in [
            "identity.link-nip46",
            "identity.link-nostrconnect-start",
            "identity.link-nostrconnect-finish",
        ] {
            assert!(signer_link_method(method), "{method}");
        }
        assert!(!signer_link_method("identity.list"));
        assert!(nostr_signing_origin_allowed(&headers(None), false));
        assert!(!nostr_signing_origin_allowed(
            &headers(Some("https://node.local:8337")),
            false
        ));
    }
}

#[cfg(test)]
mod credential_boundary_tests;
#[cfg(test)]
mod peer_boundary_tests;

#[cfg(test)]
mod session_probe_contract_tests {
    use super::*;

    #[test]
    fn signer_session_probe_is_implemented_authenticated_and_read_only() {
        const PROBE: &str = "system.get-hostname";
        const DISPATCHER: &str = include_str!("dispatcher.rs");

        assert!(csrf_exempt_method(PROBE));
        assert!(!UNAUTHENTICATED_METHODS.contains(&PROBE));
        assert!(DISPATCHER.contains("\"system.get-hostname\" =>"));
        assert!(!DISPATCHER.contains("\"system.get-version\" =>"));
    }
}

#[cfg(test)]
mod csrf_recovery_tests {
    use super::*;

    #[tokio::test]
    async fn stale_csrf_is_refreshed_without_executing_action_or_authenticating_strangers() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = crate::config::Config::default();
        config.data_dir = dir.path().to_path_buf();
        config.dev_mode = false;
        let sessions =
            crate::session::SessionStore::new_for_tests(dir.path().join("sessions.json"));
        let token = sessions.create().await;
        let handler = Arc::new(
            RpcHandler::new(
                config,
                Arc::new(crate::state::StateManager::new()),
                Arc::new(crate::monitoring::MetricsStore::new()),
                sessions,
                None,
                None,
            )
            .await
            .unwrap(),
        );
        let request = |session: &str, csrf: Option<&str>, secure: bool| {
            let mut builder = Request::builder()
                .method("POST")
                .uri("/rpc/v1")
                .header("Cookie", format!("session={session}"));
            if let Some(csrf) = csrf {
                builder = builder.header("X-CSRF-Token", csrf);
            }
            if secure {
                builder = builder.header("X-Forwarded-Proto", "https");
            }
            builder.body(hyper::Body::from(serde_json::json!({
                "jsonrpc":"2.0", "id":1, "method":"system.settings.set",
                "params":{"key":"ai_provider", "value":"{\"provider\":\"local\",\"openai_model\":\"\"}"}
            }).to_string())).unwrap()
        };
        let settings = dir.path().join("settings/model-provider.json");
        for stale in [None, Some("stale-token"), Some("00")] {
            let response = handler
                .clone()
                .handle(request(&token, stale, true))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert!(!settings.exists(), "rejected action must not have run");
            let cookies: Vec<_> = response
                .headers()
                .get_all("set-cookie")
                .iter()
                .map(|v| v.to_str().unwrap())
                .collect();
            assert_eq!(cookies.len(), 1);
            let expected = derive_csrf_token(&token).await.unwrap();
            assert_eq!(
                cookies[0],
                format!("csrf_token={expected}; SameSite=Lax; Path=/; Secure")
            );
            assert_eq!(response.headers()["cache-control"], "private, no-store");
        }
        let stranger = handler
            .clone()
            .handle(request("not-a-session", None, true))
            .await
            .unwrap();
        assert_eq!(stranger.status(), StatusCode::UNAUTHORIZED);
        assert!(!stranger.headers().contains_key("set-cookie"));
        assert!(!settings.exists());
        let valid = derive_csrf_token(&token).await.unwrap();
        let response = handler
            .handle(request(&token, Some(&valid), false))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value =
            serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
                .unwrap();
        assert!(
            body["error"].is_null(),
            "valid retry must reach the handler"
        );
        assert!(settings.exists());
    }
}

#[cfg(test)]
mod handshake_authorization_regression_tests;

#[cfg(test)]
mod auth_cookie_regression_tests;

#[cfg(test)]
pub(crate) mod tests_support {
    use super::RpcHandler;
    use std::sync::Arc;

    /// A handler over a fresh temporary data dir, with no orchestrator.
    pub(crate) async fn test_rpc_handler() -> (Arc<RpcHandler>, tempfile::TempDir) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let config = crate::config::Config {
            data_dir: tmp.path().to_path_buf(),
            ..Default::default()
        };
        let session_store =
            crate::session::SessionStore::new_for_tests(tmp.path().join("sessions.json"));
        let handler = RpcHandler::new(
            config,
            Arc::new(crate::state::StateManager::new()),
            Arc::new(crate::monitoring::MetricsStore::new()),
            session_store,
            None,
            None,
        )
        .await
        .expect("RpcHandler::new");
        (Arc::new(handler), tmp)
    }
}

#[cfg(test)]
mod signer_login_tests {
    use super::tests_support::test_rpc_handler;
    use super::*;

    const LOOPBACK: std::net::IpAddr = std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

    fn rpc(handler_result: serde_json::Value) -> RpcResponse {
        RpcResponse {
            result: Some(handler_result),
            error: None,
        }
    }

    fn failed(message: &str) -> RpcResponse {
        RpcResponse {
            result: None,
            error: Some(RpcError {
                code: -1,
                message: message.to_string(),
                data: None,
            }),
        }
    }

    async fn apply(
        handler: &RpcHandler,
        method: &str,
        rpc_resp: &mut RpcResponse,
        login_params: Option<serde_json::Value>,
    ) -> Response<hyper::Body> {
        let mut response = json_response(StatusCode::OK, &serde_json::to_vec(&rpc_resp).unwrap());
        handler
            .apply_auth_cookies(
                method,
                rpc_resp,
                &mut response,
                &None,
                &login_params,
                &None,
                LOOPBACK,
                "",
            )
            .await;
        response
    }

    fn cookies(response: &Response<hyper::Body>) -> Vec<String> {
        response
            .headers()
            .get_all("set-cookie")
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect()
    }

    fn cookie_value(cookies: &[String], name: &str) -> Option<String> {
        cookies.iter().find_map(|c| {
            c.strip_prefix(&format!("{name}="))
                .map(|rest| rest.split(';').next().unwrap_or("").to_string())
        })
    }

    async fn body(response: Response<hyper::Body>) -> serde_json::Value {
        let bytes = hyper::body::to_bytes(response.into_body()).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn call_with(
        handler: &Arc<RpcHandler>,
        method: &str,
        params: serde_json::Value,
        headers: &[(&str, &str)],
    ) -> Response<hyper::Body> {
        let mut request = Request::builder().method("POST").uri("/rpc/v1");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let request = request
            .body(hyper::Body::from(
                serde_json::json!({ "method": method, "params": params }).to_string(),
            ))
            .unwrap();
        Arc::clone(handler).handle(request).await.unwrap()
    }

    async fn call(
        handler: &Arc<RpcHandler>,
        method: &str,
        headers: &[(&str, &str)],
    ) -> Response<hyper::Body> {
        call_with(handler, method, serde_json::json!({}), headers).await
    }

    const ATTEMPT: &str = "0123456789abcdef0123456789abcdef";
    const ATTEMPT_COOKIE: &str = "signer_login_01234567";

    #[tokio::test]
    async fn start_moves_the_binding_into_a_strict_http_only_cookie() {
        let (handler, _dir) = test_rpc_handler().await;
        let mut resp = rpc(serde_json::json!({
            "attempt_id": ATTEMPT,
            "code": "0421",
            "binding": "secret-binding",
        }));
        let response = apply(&handler, "auth.login.signer.start", &mut resp, None).await;
        let set = cookies(&response);
        let binding = set
            .iter()
            .find(|c| c.starts_with(&format!("{ATTEMPT_COOKIE}=")))
            .expect("binding cookie");
        assert!(binding.starts_with(&format!("{ATTEMPT_COOKIE}=secret-binding;")));
        for attribute in ["HttpOnly", "SameSite=Strict", "Path=/rpc/", "Max-Age=120"] {
            assert!(binding.contains(attribute), "{binding}");
        }
        // No session yet, and the token is not in the body.
        assert!(cookie_value(&set, "session").is_none());
        let body = body(response).await;
        assert_eq!(body["result"]["code"], "0421");
        assert_eq!(body["result"]["attempt_id"], ATTEMPT);
        assert!(body["result"].get("binding").is_none());
    }

    #[tokio::test]
    async fn a_2fa_start_sets_no_binding_cookie() {
        let (handler, _dir) = test_rpc_handler().await;
        let mut resp = rpc(serde_json::json!({
            "attempt_id": ATTEMPT,
            "code": "0421",
            "binding": null,
        }));
        let response = apply(&handler, "auth.login.signer.start", &mut resp, None).await;
        assert!(cookies(&response).is_empty());
    }

    #[tokio::test]
    async fn an_approved_login_without_2fa_mints_a_session_and_clears_its_binding() {
        let (handler, _dir) = test_rpc_handler().await;
        let authenticated = handler.session_store.create().await;
        let mut resp =
            rpc(serde_json::json!({ "status": "approved", "new_session_token": authenticated }));
        let response = apply(
            &handler,
            "auth.login.signer.finish",
            &mut resp,
            Some(serde_json::json!({ "attempt_id": ATTEMPT })),
        )
        .await;
        let set = cookies(&response);
        let session = cookie_value(&set, "session").expect("session cookie");
        assert!(handler.session_store.validate(&session).await);
        assert!(cookie_value(&set, "csrf_token").is_some());
        assert!(cookie_value(&set, "remember").is_some());
        let cleared = set
            .iter()
            .find(|c| c.starts_with(&format!("{ATTEMPT_COOKIE}=")))
            .expect("binding cleared");
        assert!(cleared.starts_with(&format!("{ATTEMPT_COOKIE}=;")));
        assert!(cleared.contains("Max-Age=0") && cleared.contains("Path=/rpc/"));
    }

    #[tokio::test]
    async fn an_approved_2fa_login_sets_the_upgraded_session() {
        let (handler, _dir) = test_rpc_handler().await;
        let pending = handler.session_store.create_pending(vec![1, 2, 3]).await;
        let upgraded = handler
            .session_store
            .upgrade_to_full(&pending)
            .await
            .unwrap();
        let mut resp = rpc(serde_json::json!({
            "status": "approved",
            "new_session_token": upgraded,
        }));
        let response = apply(
            &handler,
            "auth.login.signer.finish",
            &mut resp,
            Some(serde_json::json!({ "attempt_id": ATTEMPT })),
        )
        .await;
        let set = cookies(&response);
        assert_eq!(
            cookie_value(&set, "session").as_deref(),
            Some(upgraded.as_str())
        );
        assert!(cookie_value(&set, "remember").is_some());
        // The token is not left in the body.
        let body = body(response).await;
        assert_eq!(body["result"]["status"], "approved");
        assert!(body["result"].get("new_session_token").is_none());
    }

    #[tokio::test]
    async fn password_login_on_a_2fa_node_offers_the_signer_at_the_totp_step() {
        let (handler, dir) = test_rpc_handler().await;
        let auth = crate::auth::AuthManager::new(dir.path().to_path_buf());
        auth.setup_user("password123").await.unwrap();
        let setup = crate::totp::setup("password123").unwrap();
        auth.save_totp(setup.totp_data).await.unwrap();
        let login = Some(serde_json::json!({ "password": "password123" }));

        let mut resp = rpc(serde_json::Value::Null);
        let response = apply(&handler, "auth.login", &mut resp, login.clone()).await;
        let first = body(response).await;
        assert_eq!(first["result"]["requires_totp"], true);
        assert_eq!(first["result"]["signer"], false);

        auth.add_login_signer(crate::auth::LoginSigner {
            identity_id: "signer-identity".to_string(),
            pubkey: "ab".repeat(32),
            added_at: "2026-10-03T00:00:00Z".to_string(),
        })
        .await
        .unwrap();
        let mut resp = rpc(serde_json::Value::Null);
        let response = apply(&handler, "auth.login", &mut resp, login).await;
        let set = cookies(&response);
        let pending = cookie_value(&set, "session").expect("pending session");
        // Still a pending session: the TOTP code or the signer must follow.
        assert!(!handler.session_store.validate(&pending).await);
        assert!(handler.session_store.is_pending(&pending).await);
        let body = body(response).await;
        assert_eq!(body["result"]["requires_totp"], true);
        assert_eq!(body["result"]["signer"], true);
    }

    #[tokio::test]
    async fn a_2fa_login_whose_pending_session_was_used_meanwhile_mints_nothing() {
        use crate::signer_login::{Approval, Purpose};
        let (handler, _dir, _manager, signer) = signer_login::tests::linked_fixture(true).await;
        let pending = handler.session_store.create_pending(vec![1, 2, 3]).await;
        let started = handler
            .signer_logins
            .start(
                Purpose::Login,
                "pending-used-test",
                Some(&pending),
                async move {
                    Ok(Approval {
                        signer,
                        enrolment: None,
                        approval: std::time::Duration::ZERO,
                    })
                },
            )
            .unwrap();
        // The TOTP code was entered in another tab while the signer asked.
        handler
            .session_store
            .upgrade_to_full(&pending)
            .await
            .unwrap();
        let session_cookie = format!("session={pending}");
        let response = call_with(
            &handler,
            "auth.login.signer.finish",
            serde_json::json!({ "attempt_id": started.attempt_id }),
            &[("cookie", session_cookie.as_str())],
        )
        .await;
        let set = cookies(&response);
        assert!(cookie_value(&set, "session").is_none(), "{set:?}");
        assert!(cookie_value(&set, "remember").is_none(), "{set:?}");
        assert_eq!(
            body(response).await["error"]["message"],
            "Session expired. Please log in with your password again."
        );
    }

    #[tokio::test]
    async fn a_pending_finish_sets_no_cookies() {
        let (handler, _dir) = test_rpc_handler().await;
        let mut resp = rpc(serde_json::json!({ "status": "pending" }));
        let response = apply(
            &handler,
            "auth.login.signer.finish",
            &mut resp,
            Some(serde_json::json!({ "attempt_id": ATTEMPT })),
        )
        .await;
        assert!(cookies(&response).is_empty());
    }

    #[tokio::test]
    async fn a_failed_finish_clears_only_its_own_binding_and_mints_nothing() {
        let (handler, _dir) = test_rpc_handler().await;
        let mut resp = failed(crate::signer_login::PUBLIC_DENIED);
        let response = apply(
            &handler,
            "auth.login.signer.finish",
            &mut resp,
            Some(serde_json::json!({ "attempt_id": ATTEMPT })),
        )
        .await;
        let set = cookies(&response);
        assert_eq!(set.len(), 1, "{set:?}");
        assert!(set[0].starts_with(&format!("{ATTEMPT_COOKIE}=;")));

        // A malformed attempt id names no cookie, so nothing is set.
        let mut resp = failed(crate::signer_login::GONE);
        let response = apply(
            &handler,
            "auth.login.signer.finish",
            &mut resp,
            Some(serde_json::json!({ "attempt_id": "x; Path=/" })),
        )
        .await;
        assert!(cookies(&response).is_empty());
    }

    #[tokio::test]
    async fn signer_login_shares_the_password_login_rate_limit() {
        let (handler, _dir) = test_rpc_handler().await;
        // No signer is enrolled, so each start fails, and each counts.
        for _ in 0..5 {
            let response = call(
                &handler,
                "auth.login.signer.start",
                &[("host", "node.local")],
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let body = body(response).await;
            assert_eq!(body["error"]["message"], crate::signer_login::NOT_ENABLED);
        }
        let response = call(
            &handler,
            "auth.login.signer.start",
            &[("host", "node.local")],
        )
        .await;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        // Password guesses get no fresh budget either.
        let response = call(&handler, "auth.login", &[("host", "node.local")]).await;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn available_is_public_and_false_on_a_2fa_node() {
        let (handler, dir) = test_rpc_handler().await;
        let response = call(&handler, "auth.login.signer.available", &[]).await;
        assert_eq!(body(response).await["result"], false);

        let auth = crate::auth::AuthManager::new(dir.path().to_path_buf());
        auth.setup_user("password123").await.unwrap();
        auth.add_login_signer(crate::auth::LoginSigner {
            identity_id: "signer-identity".to_string(),
            pubkey: "ab".repeat(32),
            added_at: "2026-10-03T00:00:00Z".to_string(),
        })
        .await
        .unwrap();
        let response = call(&handler, "auth.login.signer.available", &[]).await;
        assert_eq!(body(response).await["result"], true);

        let setup = crate::totp::setup("password123").unwrap();
        auth.save_totp(setup.totp_data).await.unwrap();
        let response = call(&handler, "auth.login.signer.available", &[]).await;
        assert_eq!(body(response).await["result"], false);
        // And start, without the password's pending session, gives the same
        // answer as a node with no signer.
        let response = call(
            &handler,
            "auth.login.signer.start",
            &[("host", "node.local")],
        )
        .await;
        assert_eq!(
            body(response).await["error"]["message"],
            crate::signer_login::NOT_ENABLED
        );
    }

    #[tokio::test]
    async fn an_unknown_attempt_is_refused_with_a_fixed_text() {
        let (handler, _dir) = test_rpc_handler().await;
        let response = call_with(
            &handler,
            "auth.login.signer.finish",
            serde_json::json!({ "attempt_id": ATTEMPT }),
            &[],
        )
        .await;
        assert!(cookies(&response)[0].starts_with(&format!("{ATTEMPT_COOKIE}=;")));
        assert_eq!(
            body(response).await["error"]["message"],
            crate::signer_login::GONE
        );
    }

    #[tokio::test]
    async fn signer_prompts_are_refused_from_app_ports_and_other_sites() {
        let (handler, _dir) = test_rpc_handler().await;
        for method in [
            "auth.login.signer.start",
            "auth.login.signer.finish",
            "auth.signer.enrol.start",
            "auth.signer.enrol.finish",
        ] {
            for origin in ["https://node.local:8337", "https://evil.example"] {
                let response = call(
                    &handler,
                    method,
                    &[("origin", origin), ("host", "node.local")],
                )
                .await;
                assert_eq!(
                    response.status(),
                    StatusCode::FORBIDDEN,
                    "{method} {origin}"
                );
            }
        }
        // The dashboard reaches the method itself.
        let response = call(
            &handler,
            "auth.login.signer.start",
            &[("origin", "https://node.local"), ("host", "node.local")],
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        const HANDLER: &str = include_str!("mod.rs");
        assert!(HANDLER.contains(
            "if signer_login::signer_prompt_method(&rpc_req.method)\n            && !signer_login::signer_prompt_origin_allowed("
        ));
    }

    fn approved_login(signer: crate::auth::LoginSigner) -> crate::signer_login::Approval {
        crate::signer_login::Approval {
            signer,
            enrolment: None,
            approval: std::time::Duration::ZERO,
        }
    }

    #[tokio::test]
    async fn a_password_less_login_mints_nothing_if_2fa_was_switched_on_meanwhile() {
        use crate::signer_login::Purpose;
        let (handler, dir, _manager, signer) = signer_login::tests::linked_fixture(true).await;
        let started = handler
            .signer_logins
            .start(Purpose::Login, "totp-switch-test", None, async move {
                Ok(approved_login(signer))
            })
            .unwrap();
        // The owner turns 2FA on while the signer is asking.
        let auth = crate::auth::AuthManager::new(dir.path().to_path_buf());
        let setup = crate::totp::setup("Signer-Fixture123!").unwrap();
        auth.save_totp(setup.totp_data).await.unwrap();

        let name = crate::signer_login::binding_cookie_name(&started.attempt_id).unwrap();
        let cookie = format!("{name}={}", started.binding.unwrap());
        let response = call_with(
            &handler,
            "auth.login.signer.finish",
            serde_json::json!({ "attempt_id": started.attempt_id }),
            &[("cookie", cookie.as_str())],
        )
        .await;
        let set = cookies(&response);
        assert!(cookie_value(&set, "session").is_none(), "{set:?}");
        assert!(cookie_value(&set, "remember").is_none(), "{set:?}");
        assert_eq!(
            body(response).await["error"]["message"],
            "Session expired. Please log in with your password again."
        );
    }

    #[tokio::test]
    async fn a_password_less_login_still_works_without_2fa() {
        use crate::signer_login::Purpose;
        let (handler, _dir, _manager, signer) = signer_login::tests::linked_fixture(true).await;
        let started = handler
            .signer_logins
            .start(Purpose::Login, "no-totp-test", None, async move {
                Ok(approved_login(signer))
            })
            .unwrap();
        let name = crate::signer_login::binding_cookie_name(&started.attempt_id).unwrap();
        let cookie = format!("{name}={}", started.binding.unwrap());
        let response = call_with(
            &handler,
            "auth.login.signer.finish",
            serde_json::json!({ "attempt_id": started.attempt_id }),
            &[("cookie", cookie.as_str())],
        )
        .await;
        let set = cookies(&response);
        let session = cookie_value(&set, "session").expect("session cookie");
        assert!(handler.session_store.validate(&session).await);
    }

    #[tokio::test]
    async fn a_password_login_clears_a_signer_login_pause() {
        use crate::signer_login::Purpose;
        let (handler, dir) = test_rpc_handler().await;
        handler
            .signer_logins
            .start(Purpose::Login, "pause-test", None, async {
                Err(anyhow::anyhow!(crate::signer_login::PUBLIC_DENIED))
            })
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(handler.signer_logins.status().paused_until.is_some());

        // A wrong password clears nothing.
        let mut resp = failed("Password Incorrect");
        apply(&handler, "auth.login", &mut resp, None).await;
        assert!(handler.signer_logins.status().paused_until.is_some());

        let auth = crate::auth::AuthManager::new(dir.path().to_path_buf());
        auth.setup_user("password123").await.unwrap();
        let mut resp = rpc(serde_json::Value::Null);
        apply(
            &handler,
            "auth.login",
            &mut resp,
            Some(serde_json::json!({ "password": "password123" })),
        )
        .await;
        assert!(handler.signer_logins.status().paused_until.is_none());
    }

    #[tokio::test]
    async fn signer_status_is_for_the_owner_on_the_dashboard() {
        use crate::signer_login::Purpose;
        let (handler, _dir) = test_rpc_handler().await;
        let response = call(
            &handler,
            "auth.signer.status",
            &[("origin", "https://node.local:8337")],
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let response = call(
            &handler,
            "auth.signer.status",
            &[("origin", "https://node.local"), ("host", "node.local")],
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(!UNAUTHENTICATED_METHODS.contains(&"auth.signer.status"));

        handler
            .signer_logins
            .start(Purpose::Login, "status-test", None, async {
                Err(anyhow::anyhow!(crate::signer_login::PUBLIC_OFFLINE))
            })
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let status = handler.handle_signer_status().await.unwrap();
        assert!(status["paused_until"].as_i64().is_some());
        assert_eq!(status["recent"][0]["outcome"], "offline");
    }

    #[tokio::test]
    async fn managing_login_signers_needs_a_session_and_the_dashboard() {
        let (handler, _dir) = test_rpc_handler().await;
        for method in [
            "auth.signer.enrol.start",
            "auth.signer.enrol.finish",
            "auth.signer.list",
            "auth.signer.remove",
            "auth.signer.status",
        ] {
            let response = call(&handler, method, &[("origin", "https://node.local:8337")]).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{method}");
            let response = call(
                &handler,
                method,
                &[("origin", "https://node.local"), ("host", "node.local")],
            )
            .await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{method}");
            assert!(!UNAUTHENTICATED_METHODS.contains(&method));
        }
        const HANDLER: &str = include_str!("mod.rs");
        assert!(HANDLER.contains(
            "if signer_login::login_signer_method(&rpc_req.method)\n            && !nostr_signing_origin_allowed("
        ));
    }
}

#[cfg(test)]
mod security_identity_tests;
