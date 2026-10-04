//! Remote Nostr signers (NIP-46 "bunkers") for linked identities.
//!
//! A linked identity keeps its Nostr secret key on a separate device. The node
//! holds only a per-identity client keypair, which the signer authorises when
//! the identity is linked. Requests are kind-24133 events from that client
//! key, NIP-44 encrypted and p-tagged to the signer. A new session (after a
//! restart, for example) sends `connect` from the stored client key, with the
//! bunker URI's secret if it had one, until the signer accepts it, and goes
//! ahead with each request either way: the client key is what the signer
//! authorised. See [`ConnectGate`].
//!
//! Nothing a remote signer returns is trusted: signed events are checked
//! against the request with [`verify_remote_event`] before anyone sees them.

use anyhow::{Context, Result};
use async_trait::async_trait;
use futures_util::future::{BoxFuture, Shared};
use futures_util::FutureExt;
use nostr_sdk::nips::nip46::{NostrConnectMessage, NostrConnectMethod, NostrConnectRequest};
use nostr_sdk::{
    Client, Event, EventBuilder, Filter, JsonUtil, Keys, Kind, PublicKey, RelayPoolNotification,
    RelayUrl, Timestamp, UnsignedEvent,
};
use rand::rngs::OsRng;
use rand::RngCore;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::Instant;

use crate::identity_manager::{IdentityRecord, LinkedSigner};

/// How long to wait for the signer's relays to accept a connection.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long to wait for the signer to answer one message, `connect`
/// included. Long enough for a person to read a prompt on the device and
/// press a button.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// How recently the signer must have replied for a request to skip the
/// liveness `ping`.
pub const LIVENESS_WINDOW: Duration = Duration::from_secs(30);
/// How long the liveness `ping` waits. Signers answer `ping` without asking
/// anyone, so silence this long means the signer is offline.
pub const PING_TIMEOUT: Duration = Duration::from_secs(5);
/// While a request waits on a signer that answered its `ping` (most likely a
/// person deciding), how often to `ping` again.
pub const PROBE_INTERVAL: Duration = Duration::from_secs(30);
/// The most relays a linked signer may use. Each is a connection per session.
pub const MAX_RELAYS: usize = 8;
/// How long a new session waits for the reply to its `connect` before
/// sending the request anyway. Some bunkers ignore a repeated `connect`.
const SESSION_CONNECT_WAIT: Duration = Duration::from_secs(5);
/// How far back to look for a reply missed while the notification channel
/// lagged.
const LAG_LOOKBACK: Duration = Duration::from_secs(10);

/// A parsed `bunker://` URI.
#[derive(Clone, PartialEq, Eq)]
pub struct BunkerUri {
    pub remote_signer_pubkey: PublicKey,
    pub relays: Vec<RelayUrl>,
    /// One-time connection secret. Never logged.
    pub secret: Option<String>,
}

impl std::fmt::Debug for BunkerUri {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BunkerUri")
            .field("remote_signer_pubkey", &self.remote_signer_pubkey.to_hex())
            .field("relays", &self.relays)
            .field("secret", &self.secret.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// Parse `bunker://<hex pubkey>?relay=<ws(s) url>[&relay=…][&secret=…]`.
///
/// `nostrconnect://` links are rejected: they start from a link the node
/// makes for the signer, not one pasted into the node.
pub fn parse_bunker_uri(uri: &str) -> Result<BunkerUri> {
    let uri = uri.trim();
    if uri.starts_with("nostrconnect://") {
        anyhow::bail!(
            "Invalid bunker URI: this is a nostrconnect:// link; paste the bunker:// link from your signer"
        );
    }
    if !uri.starts_with("bunker://") {
        anyhow::bail!("Invalid bunker URI: it must start with bunker://");
    }
    let url = reqwest::Url::parse(uri).map_err(|_| anyhow::anyhow!("Invalid bunker URI"))?;

    let pubkey_hex = url.host_str().unwrap_or_default();
    if pubkey_hex.len() != 64 || !pubkey_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        anyhow::bail!("Invalid bunker URI: the signer key must be 64 hex characters");
    }
    let remote_signer_pubkey = PublicKey::from_hex(pubkey_hex).map_err(|_| {
        anyhow::anyhow!("Invalid bunker URI: the signer key is not a valid public key")
    })?;
    if !matches!(url.path(), "" | "/") {
        anyhow::bail!("Invalid bunker URI: unexpected path after the signer key");
    }

    let mut relays: Vec<RelayUrl> = Vec::new();
    let mut secret = None;
    for (name, value) in url.query_pairs() {
        match name.as_ref() {
            "relay" => {
                let relay = RelayUrl::parse(&value).map_err(|_| {
                    anyhow::anyhow!(
                        "Invalid bunker URI: relay {} is not a ws:// or wss:// URL",
                        value
                    )
                })?;
                if !relays.contains(&relay) {
                    relays.push(relay);
                }
            }
            "secret" if !value.is_empty() => secret = Some(value.into_owned()),
            _ => {}
        }
    }
    if relays.is_empty() {
        anyhow::bail!("Invalid bunker URI: it names no relay");
    }
    if relays.len() > MAX_RELAYS {
        anyhow::bail!("Invalid bunker URI: too many relays (at most {MAX_RELAYS})");
    }

    Ok(BunkerUri {
        remote_signer_pubkey,
        relays,
        secret,
    })
}

/// Why a remote signer request failed. `Clone`, so one failure can be handed
/// to every caller waiting on the same request.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RemoteSignerError {
    /// None of the signer's relays could be reached. Carries the relay list
    /// for the message.
    #[error("linked signer is offline (no reply from {0})")]
    Offline(String),
    #[error("linked signer denied the request")]
    Denied,
    /// The signer does not recognise or authorise this client, as after it
    /// restarts and forgets the client. Not a person's refusal: answered
    /// without a prompt, and worth a fresh `connect`.
    #[error("linked signer denied the request")]
    Unauthorised,
    /// The signer does not implement this NIP-46 method.
    #[error("the linked signer refused {0}")]
    Unsupported(String),
    #[error("linked signer did not answer within {} s", REQUEST_TIMEOUT.as_secs())]
    Timeout,
    #[error("linked signer sent a bad response: {0}")]
    BadResponse(String),
    /// The signer answered with a NIP-46 `auth_url` challenge.
    #[error(
        "linked signer asked for browser authorisation, which Archipelago does not support yet"
    )]
    BrowserAuthorisation,
}

/// A Nostr signer that holds the key somewhere else.
#[async_trait]
pub trait RemoteSigner: Send + Sync {
    /// The user's public key, which NIP-46 allows to differ from the
    /// remote-signer key the requests are addressed to.
    async fn get_public_key(&self) -> Result<PublicKey, RemoteSignerError>;
    /// Sign `unsigned`. The result is untrusted until checked with
    /// [`verify_remote_event`].
    async fn sign_event(&self, unsigned: UnsignedEvent) -> Result<Event, RemoteSignerError>;
    async fn nip04_encrypt(
        &self,
        peer: &PublicKey,
        plaintext: &str,
    ) -> Result<String, RemoteSignerError>;
    async fn nip04_decrypt(
        &self,
        peer: &PublicKey,
        ciphertext: &str,
    ) -> Result<String, RemoteSignerError>;
    async fn nip44_encrypt(
        &self,
        peer: &PublicKey,
        plaintext: &str,
    ) -> Result<String, RemoteSignerError>;
    async fn nip44_decrypt(
        &self,
        peer: &PublicKey,
        ciphertext: &str,
    ) -> Result<String, RemoteSignerError>;
    /// NIP-46 `ping`. Any reply, even a refusal, shows the signer is there.
    async fn ping(&self) -> Result<(), RemoteSignerError>;
    /// Get the transport ready (connect the relays), so that timing a
    /// `ping` measures only its own round trip.
    async fn ready(&self) -> Result<(), RemoteSignerError> {
        Ok(())
    }
    /// When the signer last sent a verified reply, if this signer tracks it.
    fn last_reply(&self) -> Option<Instant> {
        None
    }
}

/// Check that `signed` is exactly `requested`, signed by `expected_pubkey`:
/// same pubkey, kind, tags, content and created_at, an id that recomputes and
/// a valid BIP-340 signature.
pub fn verify_remote_event(
    expected_pubkey: &PublicKey,
    requested: &UnsignedEvent,
    signed: &Event,
) -> Result<(), RemoteSignerError> {
    let mismatch = |what: &str| {
        Err(RemoteSignerError::BadResponse(format!(
            "the signed event's {what} differs from the request"
        )))
    };
    if signed.pubkey != *expected_pubkey || requested.pubkey != *expected_pubkey {
        return mismatch("pubkey");
    }
    if signed.kind != requested.kind {
        return mismatch("kind");
    }
    if signed.created_at != requested.created_at {
        return mismatch("created_at");
    }
    if signed.tags != requested.tags {
        return mismatch("tags");
    }
    if signed.content != requested.content {
        return mismatch("content");
    }
    if !signed.verify_id() {
        return Err(RemoteSignerError::BadResponse(
            "the signed event's id does not match its contents".to_string(),
        ));
    }
    if !signed.verify_signature() {
        return Err(RemoteSignerError::BadResponse(
            "the signed event's signature is invalid".to_string(),
        ));
    }
    Ok(())
}

/// The name a signer shows for this node as the requester.
pub const CLIENT_NAME: &str = "Archipelago";

/// A request's NIP-46 params. `connect` also carries the client metadata,
/// `[remote_signer_pubkey, secret, permissions, metadata]`, with empty
/// strings for an absent secret and for no requested permissions (as
/// nostr-tools sends them), so the signer can name the node on its prompts
/// instead of showing a bare client key.
fn request_params(request: &NostrConnectRequest) -> Vec<String> {
    match request {
        NostrConnectRequest::Connect {
            remote_signer_public_key,
            secret,
        } => vec![
            remote_signer_public_key.to_hex(),
            secret.clone().unwrap_or_default(),
            String::new(),
            serde_json::json!({ "name": CLIENT_NAME }).to_string(),
        ],
        other => other.params(),
    }
}

/// Map a NIP-46 error string to a typed error. Signers word these freely, so
/// match on the usual phrases and keep anything else as a bad response.
fn classify_signer_error(method: &NostrConnectMethod, error: &str) -> RemoteSignerError {
    let lower = error.to_ascii_lowercase();
    let unsupported = [
        "unknown method",
        "unsupported",
        "not supported",
        "not implemented",
        "no such method",
    ];
    // Refusals of the client itself, which signers send without asking
    // anyone. Everything else that refuses is treated as a person's choice.
    let unauthorised = [
        "not authorized",
        "not authorised",
        "unauthorized",
        "unauthorised",
        "unknown client",
        "not connected",
    ];
    let refused = ["denied", "rejected", "refused", "forbidden", "permission"];
    if unsupported.iter().any(|p| lower.contains(p)) {
        RemoteSignerError::Unsupported(method.to_string())
    } else if unauthorised.iter().any(|p| lower.contains(p)) {
        RemoteSignerError::Unauthorised
    } else if refused.iter().any(|p| lower.contains(p)) {
        RemoteSignerError::Denied
    } else {
        let mut reason: String = error.chars().take(120).collect();
        if reason.len() < error.len() {
            reason.push('…');
        }
        RemoteSignerError::BadResponse(format!("{method} failed: {reason}"))
    }
}

/// NIP-46 client for one linked identity.
///
/// Opens its relay connections on the first request and closes them when
/// dropped. Responses are accepted only from the remote-signer key and only
/// for the request id just sent.
pub struct NostrConnectSigner {
    client_keys: Keys,
    remote_signer_pubkey: PublicKey,
    relays: Vec<RelayUrl>,
    /// The bunker URI's connection secret, if it had one. Never logged.
    secret: Option<String>,
    client: tokio::sync::OnceCell<Client>,
    /// Whether the signer has accepted this session's `connect`.
    session: ConnectGate,
    /// When the signer last sent a verified reply to one of our requests.
    last_reply: std::sync::Mutex<Option<Instant>>,
}

impl NostrConnectSigner {
    /// Signer for an identity that is already linked. Its first request
    /// opens the session with `connect` from the stored client key, carrying
    /// the stored secret if the bunker URI had one.
    pub fn from_linked(linked: &LinkedSigner) -> Result<Self> {
        let client_keys =
            Keys::parse(&linked.client_secret_hex).context("Invalid linked signer client key")?;
        let remote_signer_pubkey = PublicKey::from_hex(&linked.remote_signer_pubkey)
            .context("Invalid linked signer public key")?;
        let relays = linked
            .relays
            .iter()
            .map(|r| RelayUrl::parse(r).context("Invalid linked signer relay"))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self::new(
            client_keys,
            remote_signer_pubkey,
            relays,
            linked.bunker_secret.clone(),
        ))
    }

    /// Introduce `client_keys` to the bunker with `connect` (carrying the
    /// URI's one-time secret). Fails with `Offline` if no relay accepts a
    /// connection within [`CONNECT_TIMEOUT`], and with `Timeout` if the signer
    /// does not answer within [`REQUEST_TIMEOUT`]: a person may have to
    /// approve the new client on the device first.
    pub async fn connect(uri: &BunkerUri, client_keys: Keys) -> Result<Self, RemoteSignerError> {
        let mut signer = Self::new(
            client_keys,
            uri.remote_signer_pubkey,
            uri.relays.clone(),
            uri.secret.clone(),
        );
        match signer.send_connect(REQUEST_TIMEOUT).await? {
            // Bunkers answer "ack"; some echo the secret instead.
            result if result == "ack" || Some(&result) == uri.secret.as_ref() => {
                signer.session.accept();
                Ok(signer)
            }
            _ => Err(RemoteSignerError::BadResponse(
                "unexpected reply to connect".to_string(),
            )),
        }
    }

    /// Signer for a client key the signer has just paired with through a
    /// `nostrconnect://` link: its `connect` response opened the session.
    pub fn paired(
        client_keys: Keys,
        remote_signer_pubkey: PublicKey,
        relays: Vec<RelayUrl>,
    ) -> Self {
        let mut signer = Self::new(client_keys, remote_signer_pubkey, relays, None);
        signer.session.accept();
        signer
    }

    fn new(
        client_keys: Keys,
        remote_signer_pubkey: PublicKey,
        relays: Vec<RelayUrl>,
        secret: Option<String>,
    ) -> Self {
        Self {
            client_keys,
            remote_signer_pubkey,
            relays,
            secret,
            client: tokio::sync::OnceCell::new(),
            session: ConnectGate::default(),
            last_reply: std::sync::Mutex::default(),
        }
    }

    /// Send `connect` and wait up to `wait` for the reply.
    async fn send_connect(&self, wait: Duration) -> Result<String, RemoteSignerError> {
        let request = NostrConnectRequest::Connect {
            remote_signer_public_key: self.remote_signer_pubkey,
            secret: self.secret.clone(),
        };
        self.round_trip(request, wait).await
    }

    /// `connect` for a session, waiting [`SESSION_CONNECT_WAIT`]: whether
    /// the signer accepted it ("ack", or the secret echoed back).
    async fn session_connect(&self) -> Result<bool, RemoteSignerError> {
        let result = self.send_connect(SESSION_CONNECT_WAIT).await?;
        Ok(result == "ack" || Some(&result) == self.secret.as_ref())
    }

    /// One request within the session, waiting [`REQUEST_TIMEOUT`]. The
    /// session's `connect` rules are in [`ConnectGate`].
    async fn request(&self, request: NostrConnectRequest) -> Result<String, RemoteSignerError> {
        self.session
            .run(
                || self.session_connect(),
                || self.round_trip(request.clone(), REQUEST_TIMEOUT),
            )
            .await
    }

    fn offline(&self) -> RemoteSignerError {
        let relays: Vec<String> = self.relays.iter().map(|r| r.to_string()).collect();
        RemoteSignerError::Offline(relays.join(", "))
    }

    /// Connected relay client, subscribed to replies addressed to our key.
    async fn client(&self) -> Result<&Client, RemoteSignerError> {
        self.client
            .get_or_try_init(|| async {
                // Signed by the client key, so it can answer a relay's NIP-42
                // AUTH as the key the bunker already knows. Guarded until it
                // is stored, so a failed or abandoned start shuts it down.
                let guard = ShutdownGuard::new(Client::new(self.client_keys.clone()));
                let client = guard.client();
                for relay in &self.relays {
                    client
                        .add_relay(relay.clone())
                        .await
                        .map_err(|_| self.offline())?;
                }
                let connected = client.try_connect(CONNECT_TIMEOUT).await;
                // `limit(0)`: only replies that arrive from now on.
                let filter = Filter::new()
                    .kind(Kind::NostrConnect)
                    .author(self.remote_signer_pubkey)
                    .pubkey(self.client_keys.public_key())
                    .limit(0);
                let subscribed = if connected.success.is_empty() {
                    false
                } else {
                    client
                        .subscribe(filter, None)
                        .await
                        .is_ok_and(|out| !out.success.is_empty())
                };
                if !subscribed {
                    return Err(self.offline());
                }
                Ok(guard.keep())
            })
            .await
    }

    /// Send one request and wait up to `wait` for its reply. Returns the raw
    /// `result` string; an `error` reply becomes a typed error.
    async fn round_trip(
        &self,
        request: NostrConnectRequest,
        wait: Duration,
    ) -> Result<String, RemoteSignerError> {
        let client = self.client().await?;
        let method = request.method();
        // The library's own ids are 32-bit; a 128-bit id is not guessable.
        let mut id_bytes = [0u8; 16];
        OsRng.fill_bytes(&mut id_bytes);
        let request_id = hex::encode(id_bytes);
        let message = NostrConnectMessage::Request {
            id: request_id.clone(),
            method,
            params: request_params(&request),
        };
        let event =
            EventBuilder::nostr_connect(&self.client_keys, self.remote_signer_pubkey, message)
                .and_then(|builder| builder.sign_with_keys(&self.client_keys))
                .map_err(|e| {
                    RemoteSignerError::BadResponse(format!(
                        "could not build the {method} request: {e}"
                    ))
                })?;

        // Listen before sending, so a fast reply cannot slip past.
        let mut notifications = client.notifications();
        let sent_at = Timestamp::now();
        let send = async {
            client
                .send_event(&event)
                .await
                .is_ok_and(|sent| !sent.success.is_empty())
        };

        let reply = async {
            loop {
                match notifications.recv().await {
                    Ok(RelayPoolNotification::Event { event, .. }) => {
                        if let Some(reply) = self.matched_reply(&event, &request_id, &method) {
                            return reply;
                        }
                    }
                    Ok(_) => {}
                    // The channel dropped notifications, possibly our reply:
                    // ask the relays for what the signer sent since then.
                    Err(RecvError::Lagged(_)) => {
                        let since = sent_at - LAG_LOOKBACK;
                        let filter = Filter::new()
                            .kind(Kind::NostrConnect)
                            .author(self.remote_signer_pubkey)
                            .pubkey(self.client_keys.public_key())
                            .since(since);
                        if let Ok(events) = client.fetch_events(filter, CONNECT_TIMEOUT).await {
                            for event in events {
                                if let Some(reply) =
                                    self.matched_reply(&event, &request_id, &method)
                                {
                                    return reply;
                                }
                            }
                        }
                    }
                    Err(RecvError::Closed) => return Err(self.offline()),
                }
            }
        };
        tokio::time::timeout(wait, first_reply(send, reply, self.offline()))
            .await
            .map_err(|_| RemoteSignerError::Timeout)?
    }

    /// The outcome carried by `event` if it is the signer's reply to
    /// `request_id`; `None` for anything else.
    fn reply_to(
        &self,
        event: &Event,
        request_id: &str,
        method: &NostrConnectMethod,
    ) -> Option<Result<String, RemoteSignerError>> {
        if event.kind != Kind::NostrConnect || event.pubkey != self.remote_signer_pubkey {
            return None;
        }
        // Check the id and signature ourselves before any decryption: a NIP-04
        // reply carries no MAC, so the signature is its only tamper check.
        if event.verify().is_err() {
            tracing::debug!(%method, "Ignoring a signer event that does not verify");
            return None;
        }
        let Some(json) = self.decrypt(&event.content) else {
            tracing::debug!(%method, "Ignoring a signer event that does not decrypt");
            return None;
        };
        let Ok(NostrConnectMessage::Response { id, result, error }) =
            NostrConnectMessage::from_json(json)
        else {
            tracing::debug!(%method, "Ignoring a signer event that is not a NIP-46 response");
            return None;
        };
        if id != request_id {
            tracing::debug!(%method, "Ignoring a signer response to another request");
            return None;
        }
        // NIP-46 `auth_url`: the signer wants the person to approve in a
        // browser. The URL is neither shown nor logged.
        if result.as_deref() == Some("auth_url") {
            return Some(Err(RemoteSignerError::BrowserAuthorisation));
        }
        if let Some(error) = error.filter(|e| !e.is_empty()) {
            return Some(Err(classify_signer_error(method, &error)));
        }
        Some(
            result
                .ok_or_else(|| RemoteSignerError::BadResponse(format!("empty reply to {method}"))),
        )
    }

    /// [`Self::reply_to`], noting the time of any reply it accepts: every
    /// verified reply (a refusal included) shows the signer is there.
    fn matched_reply(
        &self,
        event: &Event,
        request_id: &str,
        method: &NostrConnectMethod,
    ) -> Option<Result<String, RemoteSignerError>> {
        let reply = self.reply_to(event, request_id, method)?;
        *lock(&self.last_reply) = Some(Instant::now());
        Some(reply)
    }

    /// Decrypt a reply. NIP-46 now uses NIP-44; some bunkers still send NIP-04.
    fn decrypt(&self, content: &str) -> Option<String> {
        let secret_key = self.client_keys.secret_key();
        nostr_sdk::nips::nip44::decrypt(secret_key, &self.remote_signer_pubkey, content)
            .ok()
            .or_else(|| {
                nostr_sdk::nips::nip04::decrypt(secret_key, &self.remote_signer_pubkey, content)
                    .ok()
            })
    }
}

/// Whether a session's `connect` has been accepted, and when to send it
/// again:
///
/// - Until the signer accepts `connect`, each request first sends it (from
///   the stored client key, with the stored secret if any) and goes ahead
///   whatever the outcome: a refusal, or silence within
///   [`SESSION_CONNECT_WAIT`], may still come from a signer that serves the
///   client key it authorised before, and the request itself says whether it
///   does. Only unreachable relays fail the request.
/// - Any reply to `connect` ends its wait at once. A request that succeeds
///   marks the session accepted too: the signer evidently knows the client,
///   so a signer that refuses a second use of its secret is not sent
///   `connect` before every request.
/// - Once accepted, a request answered `Unauthorised` (the signer no longer
///   knows this client, as after a restart) sends `connect` once more and,
///   if that is accepted, retries the request once. An unauthorised answer
///   comes without a prompt, so the retry raises at most the one prompt the
///   request was going to raise anyway. A person's refusal (`Denied`) is
///   never retried.
#[derive(Default)]
pub(crate) struct ConnectGate {
    accepted: tokio::sync::Mutex<bool>,
}

impl ConnectGate {
    /// Mark `connect` as accepted (it was, at link or pairing time).
    pub(crate) fn accept(&mut self) {
        *self.accepted.get_mut() = true;
    }

    /// Send `connect` unless it has been accepted; whether it now is.
    async fn ensure<C, CF>(&self, connect: &C) -> Result<bool, RemoteSignerError>
    where
        C: Fn() -> CF,
        CF: Future<Output = Result<bool, RemoteSignerError>>,
    {
        let mut accepted = self.accepted.lock().await;
        if !*accepted {
            match connect().await {
                Ok(ok) => *accepted = ok,
                Err(e @ RemoteSignerError::Offline(_)) => return Err(e),
                Err(e) => {
                    tracing::debug!(error = %e, "Linked signer did not accept connect; trying the request anyway");
                }
            }
        }
        Ok(*accepted)
    }

    /// Run `request` under the rules above.
    pub(crate) async fn run<C, CF, R, RF, T>(
        &self,
        connect: C,
        request: R,
    ) -> Result<T, RemoteSignerError>
    where
        C: Fn() -> CF,
        CF: Future<Output = Result<bool, RemoteSignerError>>,
        R: Fn() -> RF,
        RF: Future<Output = Result<T, RemoteSignerError>>,
    {
        let accepted = self.ensure(&connect).await?;
        let result = match request().await {
            Err(RemoteSignerError::Unauthorised) if accepted => {
                *self.accepted.lock().await = false;
                if self.ensure(&connect).await? {
                    request().await
                } else {
                    Err(RemoteSignerError::Unauthorised)
                }
            }
            other => other,
        };
        if result.is_ok() {
            *self.accepted.lock().await = true;
        }
        result
    }
}

/// Wait for the signer's reply while the request is still being sent.
///
/// Sending finishes only when every relay has acknowledged the event (or
/// failed to): a relay may take up to 10 s to do so, or ask for NIP-42 AUTH
/// first, while the signer has long since answered on another relay. So the
/// reply is taken as soon as it arrives. `send` reports whether any relay
/// accepted the request; if none did and no reply has come, the signer is
/// offline.
async fn first_reply<S, R>(
    send: S,
    reply: R,
    offline: RemoteSignerError,
) -> Result<String, RemoteSignerError>
where
    S: Future<Output = bool>,
    R: Future<Output = Result<String, RemoteSignerError>>,
{
    tokio::pin!(send);
    tokio::pin!(reply);
    tokio::select! {
        biased;
        answer = &mut reply => answer,
        accepted = &mut send => {
            if accepted {
                reply.await
            } else {
                Err(offline)
            }
        }
    }
}

/// Shuts a relay client down when dropped, however the code holding it ends,
/// unless [`ShutdownGuard::keep`] hands the client on.
pub(crate) struct ShutdownGuard(Option<Client>);

impl ShutdownGuard {
    pub(crate) fn new(client: Client) -> Self {
        Self(Some(client))
    }

    pub(crate) fn client(&self) -> &Client {
        self.0
            .as_ref()
            .expect("a guard holds its client until kept")
    }

    pub(crate) fn keep(mut self) -> Client {
        self.0.take().expect("a guard holds its client until kept")
    }
}

impl Drop for ShutdownGuard {
    fn drop(&mut self) {
        if let Some(client) = self.0.take() {
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move { client.shutdown().await });
            }
        }
    }
}

impl Drop for NostrConnectSigner {
    /// The relay pool keeps reconnecting until it is shut down, so never let
    /// one outlive the signer that opened it.
    fn drop(&mut self) {
        if let Some(client) = self.client.take() {
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move { client.shutdown().await });
            }
        }
    }
}

#[async_trait]
impl RemoteSigner for NostrConnectSigner {
    async fn get_public_key(&self) -> Result<PublicKey, RemoteSignerError> {
        let result = self.request(NostrConnectRequest::GetPublicKey).await?;
        PublicKey::from_hex(&result).map_err(|_| {
            RemoteSignerError::BadResponse("get_public_key returned an invalid key".to_string())
        })
    }

    /// Sent outside the session (no `connect` first), so a dead signer is
    /// found in [`PING_TIMEOUT`] rather than after `connect`'s wait as well.
    async fn ping(&self) -> Result<(), RemoteSignerError> {
        self.round_trip(NostrConnectRequest::Ping, PING_TIMEOUT)
            .await
            .map(|_| ())
    }

    async fn ready(&self) -> Result<(), RemoteSignerError> {
        self.client().await.map(|_| ())
    }

    fn last_reply(&self) -> Option<Instant> {
        *lock(&self.last_reply)
    }

    async fn sign_event(&self, unsigned: UnsignedEvent) -> Result<Event, RemoteSignerError> {
        let result = self
            .request(NostrConnectRequest::SignEvent(unsigned))
            .await?;
        Event::from_json(result).map_err(|_| {
            RemoteSignerError::BadResponse("sign_event returned an invalid event".to_string())
        })
    }

    async fn nip04_encrypt(
        &self,
        peer: &PublicKey,
        plaintext: &str,
    ) -> Result<String, RemoteSignerError> {
        let request = NostrConnectRequest::Nip04Encrypt {
            public_key: *peer,
            text: plaintext.to_string(),
        };
        self.request(request).await
    }

    async fn nip04_decrypt(
        &self,
        peer: &PublicKey,
        ciphertext: &str,
    ) -> Result<String, RemoteSignerError> {
        let request = NostrConnectRequest::Nip04Decrypt {
            public_key: *peer,
            ciphertext: ciphertext.to_string(),
        };
        self.request(request).await
    }

    async fn nip44_encrypt(
        &self,
        peer: &PublicKey,
        plaintext: &str,
    ) -> Result<String, RemoteSignerError> {
        let request = NostrConnectRequest::Nip44Encrypt {
            public_key: *peer,
            text: plaintext.to_string(),
        };
        self.request(request).await
    }

    async fn nip44_decrypt(
        &self,
        peer: &PublicKey,
        ciphertext: &str,
    ) -> Result<String, RemoteSignerError> {
        let request = NostrConnectRequest::Nip44Decrypt {
            public_key: *peer,
            ciphertext: ciphertext.to_string(),
        };
        self.request(request).await
    }
}

/// Hands out the [`RemoteSigner`] for a linked identity. A seam so tests can
/// swap the network for a fake.
pub trait RemoteSignerSource: Send + Sync {
    fn open(&self, identity_id: &str, linked: &LinkedSigner) -> Result<Arc<dyn RemoteSigner>>;
    /// The identity is gone: drop anything kept open for it.
    fn forget(&self, _identity_id: &str) {}
}

/// How long an unused signer session stays open.
pub const SESSION_IDLE: Duration = Duration::from_secs(5 * 60);
/// The most signer sessions kept open at once.
pub const MAX_SESSIONS: usize = 32;

type OpenSigner = dyn Fn(&LinkedSigner) -> Result<Arc<dyn RemoteSigner>> + Send + Sync;

struct Session {
    id: u64,
    /// Digest of the linked-signer record the session was opened for, so a
    /// re-link under the same identity id gets a fresh session.
    fingerprint: String,
    signer: Arc<dyn RemoteSigner>,
    last_used: Instant,
    /// When a request through this session last got a verified reply.
    last_reply: Arc<Mutex<Option<Instant>>>,
}

type SessionMap = Arc<Mutex<HashMap<String, Session>>>;

/// Open signer sessions, one per linked identity, so requests share a relay
/// connection and `connect` is sent once per session rather than once per
/// request. A session is closed after [`SESSION_IDLE`] unused, after a
/// transport failure (the next request reconnects), when its identity is
/// deleted or re-linked, and when [`MAX_SESSIONS`] are open and it is the
/// least recently used.
pub struct RemoteSessions {
    open: Box<OpenSigner>,
    sessions: SessionMap,
    /// Identities deleted while this process runs. A request that read the
    /// identity just before its deletion must not reopen a session for it.
    /// Identity ids are fresh UUIDs, so an id never comes back.
    forgotten: Mutex<HashSet<String>>,
    next_id: AtomicU64,
}

impl RemoteSessions {
    pub fn new<F>(open: F) -> Self
    where
        F: Fn(&LinkedSigner) -> Result<Arc<dyn RemoteSigner>> + Send + Sync + 'static,
    {
        Self {
            open: Box::new(open),
            sessions: Arc::default(),
            forgotten: Mutex::default(),
            next_id: AtomicU64::new(0),
        }
    }

    /// The process-wide NIP-46 sessions, with a sweeper that closes idle
    /// ones. The sweeper is spawned on the runtime of the first caller, which
    /// is always inside one (`IdentityManager::new` is async). Without it,
    /// an idle session would still be replaced on its next use, but not
    /// closed until then.
    pub fn global() -> Arc<Self> {
        static GLOBAL: OnceLock<Arc<RemoteSessions>> = OnceLock::new();
        Arc::clone(GLOBAL.get_or_init(|| {
            let sessions = Arc::new(Self::new(|linked| {
                Ok(Arc::new(NostrConnectSigner::from_linked(linked)?))
            }));
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                let sweeper = Arc::downgrade(&sessions);
                runtime.spawn(async move {
                    let mut tick = tokio::time::interval(Duration::from_secs(60));
                    loop {
                        tick.tick().await;
                        match sweeper.upgrade() {
                            Some(sessions) => sessions.close_idle(),
                            None => break,
                        }
                    }
                });
            }
            sessions
        }))
    }

    /// Close sessions unused for [`SESSION_IDLE`].
    pub fn close_idle(&self) {
        let now = Instant::now();
        lock(&self.sessions).retain(|_, s| now - s.last_used < SESSION_IDLE);
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        lock(&self.sessions).len()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Digest of everything a session depends on.
fn fingerprint(linked: &LinkedSigner) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for part in [
        linked.remote_signer_pubkey.as_str(),
        linked.user_pubkey.as_str(),
        linked.client_secret_hex.as_str(),
        linked.bunker_secret.as_deref().unwrap_or(""),
        linked.linked_at.as_str(),
    ]
    .into_iter()
    .chain(linked.relays.iter().map(String::as_str))
    {
        hasher.update(part.as_bytes());
        hasher.update([0]);
    }
    hex::encode(hasher.finalize())
}

impl RemoteSignerSource for RemoteSessions {
    fn open(&self, identity_id: &str, linked: &LinkedSigner) -> Result<Arc<dyn RemoteSigner>> {
        let fingerprint = fingerprint(linked);
        let now = Instant::now();
        // `sessions` first, then `forgotten`, as in `forget`: holding
        // `sessions` across the check means a concurrent `forget` either
        // runs before it (and is seen) or after the insert (and removes it).
        let mut sessions = lock(&self.sessions);
        if lock(&self.forgotten).contains(identity_id) {
            anyhow::bail!("Identity not found: {}", identity_id);
        }
        let current = sessions
            .get_mut(identity_id)
            .filter(|s| s.fingerprint == fingerprint && now - s.last_used < SESSION_IDLE);
        let (id, signer, last_reply) = match current {
            Some(session) => {
                session.last_used = now;
                (
                    session.id,
                    Arc::clone(&session.signer),
                    Arc::clone(&session.last_reply),
                )
            }
            None => {
                let signer = (self.open)(linked)?;
                let id = self.next_id.fetch_add(1, Ordering::Relaxed);
                sessions.remove(identity_id);
                if sessions.len() >= MAX_SESSIONS {
                    let oldest = sessions
                        .iter()
                        .min_by_key(|(_, s)| s.last_used)
                        .map(|(k, _)| k.clone());
                    if let Some(oldest) = oldest {
                        sessions.remove(&oldest);
                    }
                }
                let last_reply = Arc::new(Mutex::new(None));
                sessions.insert(
                    identity_id.to_string(),
                    Session {
                        id,
                        fingerprint,
                        signer: Arc::clone(&signer),
                        last_used: now,
                        last_reply: Arc::clone(&last_reply),
                    },
                );
                (id, signer, last_reply)
            }
        };
        Ok(Arc::new(SessionSigner {
            identity_id: identity_id.to_string(),
            session_id: id,
            inner: signer,
            sessions: Arc::clone(&self.sessions),
            relays: linked.relays.join(", "),
            last_reply,
        }))
    }

    fn forget(&self, identity_id: &str) {
        let mut sessions = lock(&self.sessions);
        lock(&self.forgotten).insert(identity_id.to_string());
        sessions.remove(identity_id);
    }
}

/// A session's signer as handed to one caller. Before a request it makes
/// sure the signer is there: unless it replied within [`LIVENESS_WINDOW`], a
/// `ping` must get some reply within [`PING_TIMEOUT`], or the request fails
/// as offline without being sent. While the request is out it keeps
/// checking: no reply within [`PING_TIMEOUT`] sends a `ping`, and silence to
/// that fails the request as offline; an answered `ping` (the signer is
/// there, likely waiting on a person) is repeated every [`PROBE_INTERVAL`].
/// Signers answer `ping` while an approval is pending, so a person deciding
/// is never cut off. A transport failure closes the session, so the next
/// request reconnects.
struct SessionSigner {
    identity_id: String,
    session_id: u64,
    inner: Arc<dyn RemoteSigner>,
    sessions: SessionMap,
    /// For the offline message.
    relays: String,
    last_reply: Arc<Mutex<Option<Instant>>>,
}

impl SessionSigner {
    /// Record a reply (any answer, refusals included), and close the session
    /// on a transport failure.
    fn check<T>(&self, result: Result<T, RemoteSignerError>) -> Result<T, RemoteSignerError> {
        match &result {
            Err(RemoteSignerError::Offline(_) | RemoteSignerError::Timeout) => {
                let mut sessions = lock(&self.sessions);
                if sessions
                    .get(&self.identity_id)
                    .is_some_and(|s| s.id == self.session_id)
                {
                    sessions.remove(&self.identity_id);
                }
            }
            _ => *lock(&self.last_reply) = Some(Instant::now()),
        }
        result
    }

    /// Ping the signer unless it replied within [`LIVENESS_WINDOW`].
    async fn ensure_alive(&self) -> Result<(), RemoteSignerError> {
        let seen = (*lock(&self.last_reply)).max(self.inner.last_reply());
        if seen.is_some_and(|at| Instant::now() - at < LIVENESS_WINDOW) {
            return Ok(());
        }
        self.probe().await
    }

    /// `ping` with [`PING_TIMEOUT`]: `Ok` for any answer (a refusal
    /// included), the offline error for silence.
    async fn probe(&self) -> Result<(), RemoteSignerError> {
        // Relays first, so PING_TIMEOUT times only the ping itself.
        if let Err(e) = self.inner.ready().await {
            return self.check(Err(e));
        }
        let pinged = match tokio::time::timeout(PING_TIMEOUT, self.inner.ping()).await {
            Ok(Err(RemoteSignerError::Timeout)) | Err(_) => {
                Err(RemoteSignerError::Offline(self.relays.clone()))
            }
            Ok(other) => other,
        };
        match self.check(pinged) {
            Err(e @ RemoteSignerError::Offline(_)) => Err(e),
            _ => Ok(()),
        }
    }

    /// Run a request, probing the signer while it is out (see the type's
    /// documentation), and record its outcome.
    async fn watched<T>(
        &self,
        request: impl Future<Output = Result<T, RemoteSignerError>>,
    ) -> Result<T, RemoteSignerError> {
        self.ensure_alive().await?;
        tokio::pin!(request);
        let mut next_probe = Instant::now() + PING_TIMEOUT;
        let result = loop {
            tokio::select! {
                result = &mut request => break result,
                _ = tokio::time::sleep_until(next_probe) => {
                    let probe = self.probe();
                    tokio::pin!(probe);
                    tokio::select! {
                        result = &mut request => break result,
                        alive = &mut probe => match alive {
                            Ok(()) => next_probe = Instant::now() + PROBE_INTERVAL,
                            Err(offline) => break Err(offline),
                        },
                    }
                }
            }
        };
        self.check(result)
    }
}

#[async_trait]
impl RemoteSigner for SessionSigner {
    async fn get_public_key(&self) -> Result<PublicKey, RemoteSignerError> {
        self.check(self.inner.get_public_key().await)
    }

    async fn sign_event(&self, unsigned: UnsignedEvent) -> Result<Event, RemoteSignerError> {
        self.watched(self.inner.sign_event(unsigned)).await
    }

    async fn nip04_encrypt(
        &self,
        peer: &PublicKey,
        plaintext: &str,
    ) -> Result<String, RemoteSignerError> {
        self.watched(self.inner.nip04_encrypt(peer, plaintext))
            .await
    }

    async fn nip04_decrypt(
        &self,
        peer: &PublicKey,
        ciphertext: &str,
    ) -> Result<String, RemoteSignerError> {
        self.watched(self.inner.nip04_decrypt(peer, ciphertext))
            .await
    }

    async fn nip44_encrypt(
        &self,
        peer: &PublicKey,
        plaintext: &str,
    ) -> Result<String, RemoteSignerError> {
        self.watched(self.inner.nip44_encrypt(peer, plaintext))
            .await
    }

    async fn nip44_decrypt(
        &self,
        peer: &PublicKey,
        ciphertext: &str,
    ) -> Result<String, RemoteSignerError> {
        self.watched(self.inner.nip44_decrypt(peer, ciphertext))
            .await
    }

    async fn ping(&self) -> Result<(), RemoteSignerError> {
        self.check(self.inner.ping().await)
    }

    fn last_reply(&self) -> Option<Instant> {
        (*lock(&self.last_reply)).max(self.inner.last_reply())
    }
}

/// The four NIP-46 encryption methods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CipherOp {
    Nip04Encrypt,
    Nip04Decrypt,
    Nip44Encrypt,
    Nip44Decrypt,
}

impl CipherOp {
    /// The NIP-46 method name.
    pub fn method(self) -> &'static str {
        match self {
            CipherOp::Nip04Encrypt => "nip04_encrypt",
            CipherOp::Nip04Decrypt => "nip04_decrypt",
            CipherOp::Nip44Encrypt => "nip44_encrypt",
            CipherOp::Nip44Decrypt => "nip44_decrypt",
        }
    }

    pub async fn apply(
        self,
        signer: &dyn RemoteSigner,
        peer: &PublicKey,
        text: &str,
    ) -> Result<String, RemoteSignerError> {
        match self {
            CipherOp::Nip04Encrypt => signer.nip04_encrypt(peer, text).await,
            CipherOp::Nip04Decrypt => signer.nip04_decrypt(peer, text).await,
            CipherOp::Nip44Encrypt => signer.nip44_encrypt(peer, text).await,
            CipherOp::Nip44Decrypt => signer.nip44_decrypt(peer, text).await,
        }
    }
}

/// How long a completed request's result answers retries of it.
pub const RESULT_TTL: Duration = Duration::from_secs(60);
/// The most requests kept before completed ones are dropped, oldest first.
/// Pending requests are never dropped, so they can take the map past this;
/// they are bounded by the request timeouts instead.
pub const MAX_RESULTS: usize = 256;

/// Identifies one remote request for de-duplication: the identity, the
/// NIP-46 method and a digest of the request (the event id for
/// `sign_event`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RequestKey {
    pub identity_id: String,
    pub method: &'static str,
    pub digest: String,
}

/// What a remote request produced.
#[derive(Debug, Clone)]
pub enum RemoteReply {
    Event(Box<Event>),
    Text(String),
}

type SharedReply = Shared<BoxFuture<'static, Result<RemoteReply, RemoteSignerError>>>;

struct PendingRequest {
    generation: u64,
    reply: SharedReply,
    completed_at: Option<Instant>,
}

/// De-duplicates remote signer requests.
///
/// The dashboard's RPC client gives up after 15 s and retries, while a person
/// may take far longer to answer a prompt on their signer. So each request
/// runs on its own task, which a dropped HTTP request cannot cancel; a retry
/// with the same [`RequestKey`] waits on that task instead of raising a second
/// prompt; and a success keeps answering retries for [`RESULT_TTL`], then is
/// dropped. A failure is forgotten as soon as it is delivered, so the next
/// attempt starts afresh. A result is only ever handed to a request with the
/// same [`RequestKey`]: the same identity, method and request digest.
#[derive(Default)]
pub struct RemoteRequests {
    pending: Mutex<HashMap<RequestKey, PendingRequest>>,
    next_generation: AtomicU64,
}

impl RemoteRequests {
    /// The process-wide instance. `IdentityManager` is built per RPC call, so
    /// the state has to live here.
    pub fn global() -> Arc<Self> {
        static GLOBAL: OnceLock<Arc<RemoteRequests>> = OnceLock::new();
        Arc::clone(GLOBAL.get_or_init(|| Arc::new(Self::default())))
    }

    /// Run `work` for `key`, or join the run already pending (or recently
    /// completed) for it. `work` is dropped unpolled when joining.
    pub async fn run<F>(
        self: &Arc<Self>,
        key: RequestKey,
        work: F,
    ) -> Result<RemoteReply, RemoteSignerError>
    where
        F: Future<Output = Result<RemoteReply, RemoteSignerError>> + Send + 'static,
    {
        let reply = {
            let mut pending = lock(&self.pending);
            let now = Instant::now();
            pending.retain(|_, p| p.completed_at.is_none_or(|at| now - at < RESULT_TTL));
            match pending.get(&key) {
                Some(existing) => existing.reply.clone(),
                None => {
                    if pending.len() >= MAX_RESULTS {
                        let mut completed: Vec<(Instant, RequestKey)> = pending
                            .iter()
                            .filter_map(|(k, p)| p.completed_at.map(|at| (at, k.clone())))
                            .collect();
                        completed.sort_by_key(|(at, _)| *at);
                        let excess = pending.len() + 1 - MAX_RESULTS;
                        for (_, old) in completed.into_iter().take(excess) {
                            pending.remove(&old);
                        }
                    }
                    let generation = self.next_generation.fetch_add(1, Ordering::Relaxed);
                    let requests = Arc::clone(self);
                    let task_key = key.clone();
                    let task = tokio::spawn(async move {
                        // Catch a panic so the key is still released: an
                        // entry left pending would answer every later
                        // retry with this failure.
                        let result = std::panic::AssertUnwindSafe(work).catch_unwind().await;
                        requests.finish(&task_key, generation, matches!(result, Ok(Ok(_))));
                        result.unwrap_or_else(|_| {
                            Err(RemoteSignerError::BadResponse(
                                "the request task panicked".to_string(),
                            ))
                        })
                    });
                    let reply = async move {
                        task.await.unwrap_or_else(|_| {
                            Err(RemoteSignerError::BadResponse(
                                "the request task failed".to_string(),
                            ))
                        })
                    }
                    .boxed()
                    .shared();
                    pending.insert(
                        key,
                        PendingRequest {
                            generation,
                            reply: reply.clone(),
                            completed_at: None,
                        },
                    );
                    reply
                }
            }
        };
        reply.await
    }

    fn finish(self: &Arc<Self>, key: &RequestKey, generation: u64, succeeded: bool) {
        let mut pending = lock(&self.pending);
        if pending.get(key).is_none_or(|p| p.generation != generation) {
            return;
        }
        if !succeeded {
            pending.remove(key);
            return;
        }
        if let Some(p) = pending.get_mut(key) {
            p.completed_at = Some(Instant::now());
        }
        // Drop the result when it expires, even if no request comes along to
        // prune it: it may be a decrypted message.
        let requests = Arc::clone(self);
        let key = key.clone();
        tokio::spawn(async move {
            tokio::time::sleep(RESULT_TTL).await;
            let mut pending = lock(&requests.pending);
            if pending
                .get(&key)
                .is_some_and(|p| p.generation == generation)
            {
                pending.remove(&key);
            }
        });
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        lock(&self.pending).len()
    }
}

/// How long a `nostrconnect://` pairing waits for the signer.
pub const PAIRING_TTL: Duration = Duration::from_secs(5 * 60);
/// How long a proof that started before [`PAIRING_TTL`] ran out may still
/// take. Its own requests are bounded well within this; it is a backstop.
pub const PROOF_ALLOWANCE: Duration = Duration::from_secs(3 * 60);
/// How long a settled pairing keeps answering `finish` with its outcome, so a
/// poll whose response was lost can ask again.
pub const OUTCOME_GRACE: Duration = Duration::from_secs(60);
/// The most pairings waiting at once.
pub const MAX_PAIRINGS: usize = 4;
/// The longest one `finish` call waits before answering `pending`, below the
/// dashboard RPC client's 15 s timeout.
pub const FINISH_WAIT: Duration = Duration::from_secs(10);
/// Permissions requested in a `nostrconnect://` link.
const PAIRING_PERMS: &str = "sign_event,nip44_encrypt,nip44_decrypt,nip04_encrypt,nip04_decrypt";

/// Build the `nostrconnect://` link a signer scans to pair with
/// `client_pubkey`.
pub fn nostrconnect_uri(client_pubkey: &PublicKey, relays: &[RelayUrl], secret: &str) -> String {
    let mut url = reqwest::Url::parse(&format!("nostrconnect://{}", client_pubkey.to_hex()))
        .expect("a hex public key is a valid host");
    {
        let mut query = url.query_pairs_mut();
        for relay in relays {
            query.append_pair("relay", relay.as_str());
        }
        query
            .append_pair("secret", secret)
            .append_pair("name", CLIENT_NAME)
            .append_pair("perms", PAIRING_PERMS);
    }
    url.to_string()
}

/// The signer's key if `event` is its `connect` response to our
/// `nostrconnect://` link: a NIP-46 response to `client_keys` whose result
/// is `secret`. Anyone can publish to the relay, so anything else is `None`.
pub fn pairing_response(client_keys: &Keys, event: &Event, secret: &str) -> Option<PublicKey> {
    // Checked before decryption, as in `reply_to`: the author we return
    // becomes the identity's remote signer.
    if event.kind != Kind::NostrConnect || event.verify().is_err() {
        return None;
    }
    let secret_key = client_keys.secret_key();
    let json = nostr_sdk::nips::nip44::decrypt(secret_key, &event.pubkey, &event.content)
        .ok()
        .or_else(|| {
            nostr_sdk::nips::nip04::decrypt(secret_key, &event.pubkey, &event.content).ok()
        })?;
    match NostrConnectMessage::from_json(json) {
        Ok(NostrConnectMessage::Response {
            result: Some(result),
            ..
        }) if result == secret => Some(event.pubkey),
        _ => None,
    }
}

/// What a pairing listens for: NIP-46 messages to the pairing's client key
/// since shortly before it started. Stored ones count too, because a signer
/// can answer before the subscription is live, and its re-sends of the same
/// event are not delivered again. The secret is new for every pairing, so
/// nothing older than the pairing can match it.
fn pairing_filter(client_pubkey: PublicKey, started: Timestamp) -> Filter {
    Filter::new()
        .kind(Kind::NostrConnect)
        .pubkey(client_pubkey)
        .since(started - LAG_LOOKBACK)
}

/// The relay side of `nostrconnect://` pairing. A seam so tests can swap
/// the network for a fake.
#[async_trait]
pub trait PairingTransport: Send + Sync {
    /// Wait for the signer's `connect` response carrying `secret`; returns
    /// the remote-signer key (its author). Runs until it arrives.
    async fn wait_for_signer(
        &self,
        client_keys: &Keys,
        relays: &[RelayUrl],
        secret: &str,
    ) -> Result<PublicKey, RemoteSignerError>;
    /// A signer session for the client key the signer just paired with.
    fn signer(
        &self,
        client_keys: Keys,
        remote_signer_pubkey: PublicKey,
        relays: Vec<RelayUrl>,
    ) -> Arc<dyn RemoteSigner>;
}

/// The real pairing transport: NIP-46 over the given relays.
pub struct NostrConnectPairing;

/// A random 16-byte token as hex, drawn through the KEY-05 entropy guard:
/// whoever holds a pairing secret can pair a signer to this node.
pub(crate) fn random_token() -> Result<String> {
    let mut bytes = [0u8; 16];
    crate::entropy::draw_key_bytes(&mut OsRng, &mut bytes).map_err(|e| {
        anyhow::anyhow!("refusing to mint a pairing token from degenerate entropy: {e}")
    })?;
    Ok(hex::encode(bytes))
}

#[async_trait]
impl PairingTransport for NostrConnectPairing {
    async fn wait_for_signer(
        &self,
        client_keys: &Keys,
        relays: &[RelayUrl],
        secret: &str,
    ) -> Result<PublicKey, RemoteSignerError> {
        // Taken before connecting: the link is already on screen, and a
        // signer can answer before the subscription below is live.
        let started = Timestamp::now();
        let offline = || {
            let list: Vec<String> = relays.iter().map(|r| r.to_string()).collect();
            RemoteSignerError::Offline(list.join(", "))
        };
        let client = ShutdownGuard::new(Client::new(client_keys.clone()));
        for relay in relays {
            client
                .client()
                .add_relay(relay.clone())
                .await
                .map_err(|_| offline())?;
        }
        if client
            .client()
            .try_connect(CONNECT_TIMEOUT)
            .await
            .success
            .is_empty()
        {
            return Err(offline());
        }
        let filter = pairing_filter(client_keys.public_key(), started);
        let mut notifications = client.client().notifications();
        let subscribed = client.client().subscribe(filter.clone(), None).await;
        if !subscribed.is_ok_and(|out| !out.success.is_empty()) {
            return Err(offline());
        }
        loop {
            match notifications.recv().await {
                Ok(RelayPoolNotification::Event { event, .. }) => {
                    if let Some(pubkey) = pairing_response(client_keys, &event, secret) {
                        return Ok(pubkey);
                    }
                }
                Ok(_) => {}
                // Notifications were dropped: look on the relays instead.
                Err(RecvError::Lagged(_)) => {
                    if let Ok(events) = client
                        .client()
                        .fetch_events(filter.clone(), CONNECT_TIMEOUT)
                        .await
                    {
                        if let Some(pubkey) = events
                            .iter()
                            .find_map(|e| pairing_response(client_keys, e, secret))
                        {
                            return Ok(pubkey);
                        }
                    }
                }
                Err(RecvError::Closed) => return Err(offline()),
            }
        }
    }

    fn signer(
        &self,
        client_keys: Keys,
        remote_signer_pubkey: PublicKey,
        relays: Vec<RelayUrl>,
    ) -> Arc<dyn RemoteSigner> {
        Arc::new(NostrConnectSigner::paired(
            client_keys,
            remote_signer_pubkey,
            relays,
        ))
    }
}

/// Where a pairing has got to.
#[derive(Debug, Clone)]
pub enum PairingState {
    /// Waiting for the signer to scan the link and answer.
    Waiting,
    /// The signer answered; its key is being proven.
    Proving,
    Linked(Box<IdentityRecord>),
    Failed(String),
}

struct Pairing {
    state: tokio::sync::watch::Receiver<PairingState>,
}

fn settled(state: &PairingState) -> bool {
    matches!(state, PairingState::Linked(_) | PairingState::Failed(_))
}

/// Pairings waiting on a `nostrconnect://` link, each with a task that
/// listens for the signer and then links the identity. The signer has
/// [`PAIRING_TTL`] to answer; a proof under way then runs to completion. A
/// settled pairing is kept for [`OUTCOME_GRACE`] so `finish` can report it
/// again, then removed. At most [`MAX_PAIRINGS`] unsettled pairings run at
/// once.
#[derive(Default)]
pub struct Pairings {
    pending: Mutex<HashMap<String, Pairing>>,
}

impl Pairings {
    /// The process-wide pairings.
    pub fn global() -> Arc<Self> {
        static GLOBAL: OnceLock<Arc<Pairings>> = OnceLock::new();
        Arc::clone(GLOBAL.get_or_init(|| Arc::new(Self::default())))
    }

    /// Start a pairing that runs `work` until it settles. `work` is given
    /// the sender to report progress through and the deadline for the signer
    /// to answer ([`PAIRING_TTL`] from now); a proof already running at that
    /// deadline is left to finish. Returns the pairing id.
    pub fn start<F, Fut>(self: &Arc<Self>, work: F) -> Result<String>
    where
        F: FnOnce(tokio::sync::watch::Sender<PairingState>, Instant) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let mut pending = lock(&self.pending);
        let unsettled = pending
            .values()
            .filter(|p| !settled(&p.state.borrow()))
            .count();
        if unsettled >= MAX_PAIRINGS {
            anyhow::bail!(
                "linked signer pairings are at their limit of {MAX_PAIRINGS}; finish one or wait for it to expire"
            );
        }
        let id = random_token()?;
        let (state_tx, state_rx) = tokio::sync::watch::channel(PairingState::Waiting);
        let listen_until = Instant::now() + PAIRING_TTL;
        let work = work(state_tx, listen_until);
        let pairings = Arc::clone(self);
        let task_id = id.clone();
        tokio::spawn(async move {
            let _ = tokio::time::timeout_at(listen_until + PROOF_ALLOWANCE, work).await;
            tokio::time::sleep(OUTCOME_GRACE).await;
            lock(&pairings.pending).remove(&task_id);
        });
        pending.insert(id.clone(), Pairing { state: state_rx });
        Ok(id)
    }

    /// Wait up to [`FINISH_WAIT`] for the pairing to settle: `Ok(None)` while
    /// it is still waiting or proving, the new identity once linked, and an
    /// error if it failed, expired or never existed. A settled pairing gives
    /// the same answer to every poll for [`OUTCOME_GRACE`].
    pub async fn finish(&self, id: &str) -> Result<Option<IdentityRecord>> {
        let gone = || anyhow::anyhow!("linked signer pairing is unknown or has expired");
        let mut state = lock(&self.pending)
            .get(id)
            .map(|p| p.state.clone())
            .ok_or_else(gone)?;
        let outcome = match tokio::time::timeout(FINISH_WAIT, state.wait_for(settled)).await {
            Err(_) => return Ok(None),
            // The pairing's task ended without an outcome.
            Ok(Err(_)) => return Err(gone()),
            Ok(Ok(outcome)) => outcome.clone(),
        };
        match outcome {
            PairingState::Linked(record) => Ok(Some(*record)),
            PairingState::Failed(message) => Err(anyhow::anyhow!(message)),
            PairingState::Waiting | PairingState::Proving => Ok(None),
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        lock(&self.pending).len()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use nostr_sdk::Tag;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    const SIGNER_HEX: &str = "79dff8f82963424e0bb02708a22e44b4980893e3a4be0fa3cb60a43b946764e3";

    #[test]
    fn parses_a_bunker_uri_with_one_relay_and_no_secret() {
        let uri = parse_bunker_uri(&format!(
            "bunker://{SIGNER_HEX}?relay=wss://relay.example.com"
        ))
        .unwrap();
        assert_eq!(uri.remote_signer_pubkey.to_hex(), SIGNER_HEX);
        assert_eq!(
            uri.relays,
            vec![RelayUrl::parse("wss://relay.example.com").unwrap()]
        );
        assert_eq!(uri.secret, None);
    }

    #[test]
    fn parses_a_bunker_uri_with_several_relays_and_a_secret() {
        let uri = parse_bunker_uri(&format!(
            "bunker://{SIGNER_HEX}?relay=wss%3A%2F%2Fone.example.com&relay=ws://192.168.1.5:7777&secret=s3cret&relay=wss://one.example.com"
        ))
        .unwrap();
        assert_eq!(
            uri.relays,
            vec![
                RelayUrl::parse("wss://one.example.com").unwrap(),
                RelayUrl::parse("ws://192.168.1.5:7777").unwrap(),
            ]
        );
        assert_eq!(uri.secret.as_deref(), Some("s3cret"));
        // Debug output never shows the secret.
        assert!(!format!("{uri:?}").contains("s3cret"));
    }

    #[test]
    fn rejects_bad_bunker_uris() {
        let bad = [
            format!("nostrconnect://{SIGNER_HEX}?relay=wss://relay.example.com"),
            format!("https://{SIGNER_HEX}?relay=wss://relay.example.com"),
            format!("bunker://{SIGNER_HEX}"),
            format!("bunker://{SIGNER_HEX}?secret=abc"),
            "bunker://not-hex?relay=wss://relay.example.com".to_string(),
            format!(
                "bunker://{}?relay=wss://relay.example.com",
                &SIGNER_HEX[..62]
            ),
            format!(
                "bunker://{}zz?relay=wss://relay.example.com",
                &SIGNER_HEX[..62]
            ),
            format!("bunker://{SIGNER_HEX}?relay=https://relay.example.com"),
            format!("bunker://{SIGNER_HEX}?relay=not%20a%20url"),
        ];
        for uri in bad {
            let err = parse_bunker_uri(&uri).expect_err(&uri).to_string();
            assert!(err.starts_with("Invalid bunker URI"), "{uri}: {err}");
        }
        let err = parse_bunker_uri(&format!(
            "nostrconnect://{SIGNER_HEX}?relay=wss://relay.example.com"
        ))
        .unwrap_err();
        assert!(err.to_string().contains("this is a nostrconnect:// link"));

        // At most MAX_RELAYS relays.
        let relays = |n: usize| -> String {
            (0..n)
                .map(|i| format!("relay=wss://relay{i}.example.com"))
                .collect::<Vec<_>>()
                .join("&")
        };
        let ok =
            parse_bunker_uri(&format!("bunker://{SIGNER_HEX}?{}", relays(MAX_RELAYS))).unwrap();
        assert_eq!(ok.relays.len(), MAX_RELAYS);
        let err = parse_bunker_uri(&format!("bunker://{SIGNER_HEX}?{}", relays(MAX_RELAYS + 1)))
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "Invalid bunker URI: too many relays (at most 8)"
        );
    }

    fn sample_request(keys: &Keys) -> UnsignedEvent {
        UnsignedEvent::new(
            keys.public_key(),
            Timestamp::from(1_700_000_000),
            Kind::TextNote,
            [Tag::parse(["t", "archipelago"]).unwrap()],
            "hello",
        )
    }

    #[test]
    fn verify_remote_event_accepts_an_exact_signature() {
        let keys = Keys::generate();
        let requested = sample_request(&keys);
        let signed = requested.clone().sign_with_keys(&keys).unwrap();
        assert_eq!(
            verify_remote_event(&keys.public_key(), &requested, &signed),
            Ok(())
        );
    }

    #[test]
    fn verify_remote_event_rejects_every_kind_of_tampering() {
        let keys = Keys::generate();
        let requested = sample_request(&keys);
        let pk = keys.public_key();
        let sign = |mut e: UnsignedEvent, k: &Keys| {
            e.id = None;
            e.sign_with_keys(k).unwrap()
        };

        // Signed properly, but by another key.
        let other = Keys::generate();
        let mut by_other = requested.clone();
        by_other.pubkey = other.public_key();
        let by_other = sign(by_other, &other);

        let mut changed_content = requested.clone();
        changed_content.content = "goodbye".to_string();
        let mut changed_tags = requested.clone();
        changed_tags.tags = nostr_sdk::Tags::from_list(vec![Tag::parse(["t", "other"]).unwrap()]);
        let mut changed_kind = requested.clone();
        changed_kind.kind = Kind::Metadata;
        let mut changed_time = requested.clone();
        changed_time.created_at = Timestamp::from(1_700_000_001);

        // Right fields, but the id is not theirs.
        let mut bad_id = sign(requested.clone(), &keys);
        bad_id.id = sign(changed_content.clone(), &keys).id;
        // Right fields and id, but a signature over something else.
        let mut bad_sig = sign(requested.clone(), &keys);
        bad_sig.sig = sign(changed_content.clone(), &keys).sig;

        let cases = [
            ("wrong pubkey", by_other),
            ("changed content", sign(changed_content, &keys)),
            ("changed tags", sign(changed_tags, &keys)),
            ("changed kind", sign(changed_kind, &keys)),
            ("changed created_at", sign(changed_time, &keys)),
            ("bad id", bad_id),
            ("bad signature", bad_sig),
        ];
        for (name, signed) in cases {
            assert!(
                matches!(
                    verify_remote_event(&pk, &requested, &signed),
                    Err(RemoteSignerError::BadResponse(_))
                ),
                "{name} was accepted"
            );
        }
    }

    #[test]
    fn replies_are_verified_before_they_are_read() {
        let client = Keys::generate();
        let remote = Keys::generate();
        let signer = NostrConnectSigner::new(
            client.clone(),
            remote.public_key(),
            vec![RelayUrl::parse("wss://relay.example.com").unwrap()],
            None,
        );
        let reply = |result: &str| {
            let message = NostrConnectMessage::Response {
                id: "req-1".to_string(),
                result: Some(result.to_string()),
                error: None,
            };
            EventBuilder::nostr_connect(&remote, client.public_key(), message)
                .unwrap()
                .sign_with_keys(&remote)
                .unwrap()
        };
        let method = NostrConnectMethod::Nip44Decrypt;
        let genuine = reply("the real plaintext");
        assert_eq!(
            signer.reply_to(&genuine, "req-1", &method),
            Some(Ok("the real plaintext".to_string()))
        );

        // Content altered after signing (here even validly encrypted by the
        // signer's key).
        let mut replayed = genuine.clone();
        replayed.content = reply("forged plaintext").content;
        assert_eq!(signer.reply_to(&replayed, "req-1", &method), None);

        // The genuine content under a signature from another event.
        let mut resigned = genuine.clone();
        resigned.sig = reply("other").sig;
        assert_eq!(signer.reply_to(&resigned, "req-1", &method), None);
    }

    #[test]
    fn signer_errors_map_to_typed_errors() {
        let m = NostrConnectMethod::Nip44Encrypt;
        assert_eq!(
            classify_signer_error(&m, "not authorized"),
            RemoteSignerError::Unauthorised
        );
        assert_eq!(
            RemoteSignerError::Unauthorised.to_string(),
            "linked signer denied the request"
        );
        assert_eq!(
            classify_signer_error(&m, "User denied"),
            RemoteSignerError::Denied
        );
        assert_eq!(
            classify_signer_error(&m, "unknown method"),
            RemoteSignerError::Unsupported("nip44_encrypt".to_string())
        );
        assert_eq!(
            RemoteSignerError::Unsupported("nip44_encrypt".to_string()).to_string(),
            "the linked signer refused nip44_encrypt"
        );
        assert_eq!(
            RemoteSignerError::Denied.to_string(),
            "linked signer denied the request"
        );
        assert_eq!(
            RemoteSignerError::BrowserAuthorisation.to_string(),
            "linked signer asked for browser authorisation, which Archipelago does not support yet"
        );
        assert_eq!(
            RemoteSignerError::Timeout.to_string(),
            "linked signer did not answer within 60 s"
        );
        assert_eq!(
            RemoteSignerError::Offline("wss://a, wss://b".to_string()).to_string(),
            "linked signer is offline (no reply from wss://a, wss://b)"
        );
        assert!(matches!(
            classify_signer_error(&m, "invalid params"),
            RemoteSignerError::BadResponse(_)
        ));
    }

    /// What a [`FakeSigner`] does when asked to sign.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub(crate) enum FakeMode {
        Honest,
        /// Signs a different event from the one requested.
        Tamper,
        /// Claims one key in `get_public_key` but signs with another.
        WrongKey,
        Deny,
        Unsupported,
        /// Panics mid-request.
        Panic,
        /// Fails as if the relays were unreachable.
        Offline,
        /// Fails as if the signer never answered.
        Timeout,
    }

    /// How a [`FakeSigner`] answers `ping`.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub(crate) enum FakePing {
        Pong,
        /// Answers with an error reply.
        Refuse,
        /// Never answers.
        Silent,
    }

    /// In-memory [`RemoteSigner`] that counts the requests it serves. A
    /// gated one holds each request until [`FakeSigner::release`].
    pub(crate) struct FakeSigner {
        pub keys: Keys,
        pub calls: AtomicUsize,
        pub mode: Mutex<FakeMode>,
        pub gate: Option<tokio::sync::Semaphore>,
        /// Pings are counted apart from `calls` and never held by the gate:
        /// signers answer them without asking anyone.
        pub pings: AtomicUsize,
        pub ping: Mutex<FakePing>,
        /// How long `ready` (connecting the relays) and the `pong` take.
        pub ready_delay: Mutex<Duration>,
        pub pong_delay: Mutex<Duration>,
    }

    impl FakeSigner {
        pub fn new(keys: Keys, mode: FakeMode) -> Self {
            Self {
                keys,
                calls: AtomicUsize::new(0),
                mode: Mutex::new(mode),
                gate: None,
                pings: AtomicUsize::new(0),
                ping: Mutex::new(FakePing::Pong),
                ready_delay: Mutex::new(Duration::ZERO),
                pong_delay: Mutex::new(Duration::ZERO),
            }
        }

        pub fn gated(keys: Keys, mode: FakeMode) -> Self {
            Self {
                gate: Some(tokio::sync::Semaphore::new(0)),
                ..Self::new(keys, mode)
            }
        }

        pub fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        pub fn set_mode(&self, mode: FakeMode) {
            *self.mode.lock().unwrap() = mode;
        }

        /// Let one held request answer.
        pub fn release(&self) {
            if let Some(gate) = &self.gate {
                gate.add_permits(1);
            }
        }

        async fn enter(&self, method: &str) -> Result<FakeMode, RemoteSignerError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(gate) = &self.gate {
                gate.acquire().await.unwrap().forget();
            }
            let mode = *self.mode.lock().unwrap();
            match mode {
                FakeMode::Deny => Err(RemoteSignerError::Denied),
                FakeMode::Unsupported => Err(RemoteSignerError::Unsupported(method.to_string())),
                FakeMode::Panic => panic!("fake signer panicked"),
                FakeMode::Offline => Err(RemoteSignerError::Offline("wss://fake".to_string())),
                FakeMode::Timeout => Err(RemoteSignerError::Timeout),
                mode => Ok(mode),
            }
        }
    }

    #[async_trait]
    impl RemoteSigner for FakeSigner {
        async fn get_public_key(&self) -> Result<PublicKey, RemoteSignerError> {
            Ok(self.keys.public_key())
        }

        async fn ready(&self) -> Result<(), RemoteSignerError> {
            let delay = *self.ready_delay.lock().unwrap();
            tokio::time::sleep(delay).await;
            Ok(())
        }

        async fn ping(&self) -> Result<(), RemoteSignerError> {
            self.pings.fetch_add(1, Ordering::SeqCst);
            let ping = *self.ping.lock().unwrap();
            match ping {
                FakePing::Pong => {
                    let delay = *self.pong_delay.lock().unwrap();
                    tokio::time::sleep(delay).await;
                    Ok(())
                }
                FakePing::Refuse => Err(RemoteSignerError::Denied),
                FakePing::Silent => std::future::pending().await,
            }
        }

        async fn sign_event(
            &self,
            mut unsigned: UnsignedEvent,
        ) -> Result<Event, RemoteSignerError> {
            let mode = self.enter("sign_event").await?;
            unsigned.id = None;
            let keys = match mode {
                FakeMode::Tamper => {
                    unsigned.content.push_str(" (edited)");
                    self.keys.clone()
                }
                FakeMode::WrongKey => {
                    let other = Keys::generate();
                    unsigned.pubkey = other.public_key();
                    other
                }
                _ => self.keys.clone(),
            };
            Ok(unsigned.sign_with_keys(&keys).unwrap())
        }

        async fn nip04_encrypt(
            &self,
            peer: &PublicKey,
            plaintext: &str,
        ) -> Result<String, RemoteSignerError> {
            self.enter("nip04_encrypt").await?;
            Ok(nostr_sdk::nips::nip04::encrypt(self.keys.secret_key(), peer, plaintext).unwrap())
        }

        async fn nip04_decrypt(
            &self,
            peer: &PublicKey,
            ciphertext: &str,
        ) -> Result<String, RemoteSignerError> {
            self.enter("nip04_decrypt").await?;
            nostr_sdk::nips::nip04::decrypt(self.keys.secret_key(), peer, ciphertext)
                .map_err(|e| RemoteSignerError::BadResponse(e.to_string()))
        }

        async fn nip44_encrypt(
            &self,
            peer: &PublicKey,
            plaintext: &str,
        ) -> Result<String, RemoteSignerError> {
            self.enter("nip44_encrypt").await?;
            Ok(nostr_sdk::nips::nip44::encrypt(
                self.keys.secret_key(),
                peer,
                plaintext,
                nostr_sdk::nips::nip44::Version::V2,
            )
            .unwrap())
        }

        async fn nip44_decrypt(
            &self,
            peer: &PublicKey,
            ciphertext: &str,
        ) -> Result<String, RemoteSignerError> {
            self.enter("nip44_decrypt").await?;
            nostr_sdk::nips::nip44::decrypt(self.keys.secret_key(), peer, ciphertext)
                .map_err(|e| RemoteSignerError::BadResponse(e.to_string()))
        }
    }
    /// A [`RemoteSignerSource`] that always hands out the same fake.
    pub(crate) struct FakeSource(pub Arc<FakeSigner>);

    impl RemoteSignerSource for FakeSource {
        fn open(
            &self,
            _identity_id: &str,
            _linked: &LinkedSigner,
        ) -> Result<Arc<dyn RemoteSigner>> {
            Ok(self.0.clone())
        }
    }

    fn key(digest: &str) -> RequestKey {
        RequestKey {
            identity_id: "id-1".to_string(),
            method: "nip44_encrypt",
            digest: digest.to_string(),
        }
    }

    /// One encrypt through `requests`, the way `IdentityManager` runs it.
    async fn encrypt(
        requests: &Arc<RemoteRequests>,
        signer: &Arc<FakeSigner>,
        digest: &str,
    ) -> Result<RemoteReply, RemoteSignerError> {
        let signer = Arc::clone(signer);
        let peer = Keys::generate().public_key();
        requests
            .run(key(digest), async move {
                let text = CipherOp::Nip44Encrypt
                    .apply(signer.as_ref(), &peer, "hello")
                    .await?;
                Ok(RemoteReply::Text(text))
            })
            .await
    }

    fn text(reply: RemoteReply) -> String {
        match reply {
            RemoteReply::Text(t) => t,
            other => panic!("expected text, got {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_identical_requests_reach_the_signer_once() {
        let requests = Arc::new(RemoteRequests::default());
        let signer = Arc::new(FakeSigner::gated(Keys::generate(), FakeMode::Honest));

        let first = tokio::spawn({
            let (r, s) = (requests.clone(), signer.clone());
            async move { encrypt(&r, &s, "same").await }
        });
        let second = tokio::spawn({
            let (r, s) = (requests.clone(), signer.clone());
            async move { encrypt(&r, &s, "same").await }
        });
        tokio::task::yield_now().await;
        signer.release();
        let (first, second) = (first.await.unwrap(), second.await.unwrap());
        assert_eq!(text(first.unwrap()), text(second.unwrap()));
        assert_eq!(signer.calls(), 1);

        // Within the TTL a retry gets the cached answer.
        tokio::time::advance(RESULT_TTL - Duration::from_secs(1)).await;
        encrypt(&requests, &signer, "same").await.unwrap();
        assert_eq!(signer.calls(), 1);

        // A different request is not merged with it.
        signer.release();
        encrypt(&requests, &signer, "other").await.unwrap();
        assert_eq!(signer.calls(), 2);

        // After the TTL the request goes to the signer again.
        tokio::time::advance(Duration::from_secs(2)).await;
        signer.release();
        encrypt(&requests, &signer, "same").await.unwrap();
        assert_eq!(signer.calls(), 3);
    }

    #[tokio::test]
    async fn a_failed_request_is_not_cached() {
        let requests = Arc::new(RemoteRequests::default());
        let signer = Arc::new(FakeSigner::new(Keys::generate(), FakeMode::Deny));
        assert_eq!(
            encrypt(&requests, &signer, "same").await.unwrap_err(),
            RemoteSignerError::Denied
        );
        signer.set_mode(FakeMode::Honest);
        encrypt(&requests, &signer, "same").await.unwrap();
        assert_eq!(signer.calls(), 2);
    }

    #[tokio::test]
    async fn a_panicking_request_does_not_poison_its_key() {
        let requests = Arc::new(RemoteRequests::default());
        let signer = Arc::new(FakeSigner::new(Keys::generate(), FakeMode::Panic));
        assert!(matches!(
            encrypt(&requests, &signer, "same").await,
            Err(RemoteSignerError::BadResponse(_))
        ));
        signer.set_mode(FakeMode::Honest);
        encrypt(&requests, &signer, "same").await.unwrap();
        assert_eq!(signer.calls(), 2);
    }

    pub(crate) fn linked(linked_at: &str) -> LinkedSigner {
        LinkedSigner {
            remote_signer_pubkey: Keys::generate().public_key().to_hex(),
            user_pubkey: Keys::generate().public_key().to_hex(),
            relays: vec!["wss://relay.example.com".to_string()],
            client_secret_hex: Keys::generate().secret_key().to_secret_hex(),
            bunker_secret: None,
            linked_at: linked_at.to_string(),
        }
    }

    /// Sessions over one shared fake, counting how often a session is opened.
    pub(crate) fn fake_sessions(
        signer: Arc<FakeSigner>,
    ) -> (Arc<RemoteSessions>, Arc<AtomicUsize>) {
        let opened = Arc::new(AtomicUsize::new(0));
        let counter = opened.clone();
        let sessions = RemoteSessions::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(signer.clone() as Arc<dyn RemoteSigner>)
        });
        (Arc::new(sessions), opened)
    }

    async fn sign_through(sessions: &RemoteSessions, id: &str, linked: &LinkedSigner) -> bool {
        let signer = sessions.open(id, linked).unwrap();
        let keys = Keys::generate();
        signer.sign_event(sample_request(&keys)).await.is_ok()
    }

    #[tokio::test(start_paused = true)]
    async fn sessions_are_reused_until_they_fail_or_are_dropped() {
        let fake = Arc::new(FakeSigner::new(Keys::generate(), FakeMode::Honest));
        let (sessions, opened) = fake_sessions(fake.clone());
        let record = linked("2026-10-03T00:00:00Z");

        // Sequential requests share one session.
        for _ in 0..5 {
            assert!(sign_through(&sessions, "id-1", &record).await);
        }
        assert_eq!(opened.load(Ordering::SeqCst), 1);

        // A refusal is an answer: the session stays.
        fake.set_mode(FakeMode::Deny);
        assert!(!sign_through(&sessions, "id-1", &record).await);
        assert_eq!(sessions.len(), 1);

        // A transport failure closes it, and the next request reconnects.
        fake.set_mode(FakeMode::Offline);
        assert!(!sign_through(&sessions, "id-1", &record).await);
        assert_eq!(sessions.len(), 0);
        fake.set_mode(FakeMode::Honest);
        assert!(sign_through(&sessions, "id-1", &record).await);
        assert_eq!(opened.load(Ordering::SeqCst), 2);

        // Re-linking under the same id opens a fresh session.
        let relinked = linked("2026-10-04T00:00:00Z");
        assert!(sign_through(&sessions, "id-1", &relinked).await);
        assert_eq!(opened.load(Ordering::SeqCst), 3);
        assert_eq!(sessions.len(), 1);

        // Idle sessions are closed.
        tokio::time::advance(SESSION_IDLE).await;
        sessions.close_idle();
        assert_eq!(sessions.len(), 0);
        assert!(sign_through(&sessions, "id-1", &relinked).await);
        assert_eq!(opened.load(Ordering::SeqCst), 4);

        // Deleting the identity drops its session, and a request that read
        // the identity before the delete cannot open a new one.
        sessions.forget("id-1");
        assert_eq!(sessions.len(), 0);
        let err = sessions.open("id-1", &relinked).err().unwrap();
        assert_eq!(err.to_string(), "Identity not found: id-1");
        assert_eq!(sessions.len(), 0);
        assert_eq!(opened.load(Ordering::SeqCst), 4);
        // Other identities are unaffected.
        assert!(sign_through(&sessions, "id-2", &relinked).await);
    }

    /// A [`ConnectGate`] driven by scripted answers, counting what it sends.
    struct GateScript {
        connects: AtomicUsize,
        requests: AtomicUsize,
        connect_answers: Mutex<Vec<Result<bool, RemoteSignerError>>>,
        request_answers: Mutex<Vec<Result<&'static str, RemoteSignerError>>>,
    }

    impl GateScript {
        fn new(
            connect_answers: Vec<Result<bool, RemoteSignerError>>,
            request_answers: Vec<Result<&'static str, RemoteSignerError>>,
        ) -> Arc<Self> {
            Arc::new(Self {
                connects: AtomicUsize::new(0),
                requests: AtomicUsize::new(0),
                connect_answers: Mutex::new(connect_answers),
                request_answers: Mutex::new(request_answers),
            })
        }

        async fn run(
            self: &Arc<Self>,
            gate: &ConnectGate,
        ) -> Result<&'static str, RemoteSignerError> {
            gate.run(
                || async {
                    self.connects.fetch_add(1, Ordering::SeqCst);
                    self.connect_answers.lock().unwrap().remove(0)
                },
                || async {
                    self.requests.fetch_add(1, Ordering::SeqCst);
                    self.request_answers.lock().unwrap().remove(0)
                },
            )
            .await
        }

        fn counts(&self) -> (usize, usize) {
            (
                self.connects.load(Ordering::SeqCst),
                self.requests.load(Ordering::SeqCst),
            )
        }
    }

    #[tokio::test]
    async fn connect_is_sent_again_until_it_is_accepted() {
        // Refused at session open (a signer restarted with another secret),
        // then accepted once it is back as before.
        let script = GateScript::new(
            vec![Err(RemoteSignerError::Unauthorised), Ok(true)],
            vec![Err(RemoteSignerError::Unauthorised), Ok("signed")],
        );
        let gate = ConnectGate::default();
        assert_eq!(
            script.run(&gate).await,
            Err(RemoteSignerError::Unauthorised)
        );
        assert_eq!(script.counts(), (1, 1));
        assert_eq!(script.run(&gate).await, Ok("signed"));
        assert_eq!(script.counts(), (2, 2));
        // Accepted now: no more connects.
        script.request_answers.lock().unwrap().push(Ok("again"));
        assert_eq!(script.run(&gate).await, Ok("again"));
        assert_eq!(script.counts(), (2, 3));
    }

    #[tokio::test]
    async fn a_signer_that_forgot_the_client_gets_one_reconnect_and_one_retry() {
        let script = GateScript::new(
            vec![Ok(true)],
            vec![Err(RemoteSignerError::Unauthorised), Ok("signed")],
        );
        let mut gate = ConnectGate::default();
        gate.accept();
        assert_eq!(script.run(&gate).await, Ok("signed"));
        assert_eq!(script.counts(), (1, 2));

        // Still unauthorised after the re-connect: one retry, no loop.
        let script = GateScript::new(
            vec![Ok(true)],
            vec![
                Err(RemoteSignerError::Unauthorised),
                Err(RemoteSignerError::Unauthorised),
            ],
        );
        let mut gate = ConnectGate::default();
        gate.accept();
        assert_eq!(
            script.run(&gate).await,
            Err(RemoteSignerError::Unauthorised)
        );
        assert_eq!(script.counts(), (1, 2));

        // A re-connect that is not accepted: no retry.
        let script = GateScript::new(
            vec![Err(RemoteSignerError::Timeout)],
            vec![Err(RemoteSignerError::Unauthorised)],
        );
        let mut gate = ConnectGate::default();
        gate.accept();
        assert_eq!(
            script.run(&gate).await,
            Err(RemoteSignerError::Unauthorised)
        );
        assert_eq!(script.counts(), (1, 1));
    }

    #[tokio::test]
    async fn a_persons_denial_is_never_retried() {
        let script = GateScript::new(vec![], vec![Err(RemoteSignerError::Denied)]);
        let mut gate = ConnectGate::default();
        gate.accept();
        assert_eq!(script.run(&gate).await, Err(RemoteSignerError::Denied));
        // One request (one prompt), and no connect.
        assert_eq!(script.counts(), (0, 1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_connect_error_ends_the_wait_and_a_served_request_settles_the_session() {
        // A signer that refuses a second use of its secret but serves the
        // client it knows.
        let script = GateScript::new(
            vec![Err(RemoteSignerError::Unauthorised)],
            vec![Ok("signed"), Ok("again")],
        );
        let gate = ConnectGate::default();
        let started = Instant::now();
        assert_eq!(script.run(&gate).await, Ok("signed"));
        // No wait beyond the reply itself.
        assert_eq!(started.elapsed(), Duration::ZERO);
        assert_eq!(script.counts(), (1, 1));
        // Served once, so the session counts as accepted: no more connects.
        assert_eq!(script.run(&gate).await, Ok("again"));
        assert_eq!(script.counts(), (1, 2));
    }

    #[tokio::test]
    async fn any_verified_reply_counts_as_liveness() {
        let client = Keys::generate();
        let remote = Keys::generate();
        let signer = Arc::new(NostrConnectSigner::new(
            client.clone(),
            remote.public_key(),
            vec![RelayUrl::parse("wss://relay.example.com").unwrap()],
            None,
        ));
        assert_eq!(signer.last_reply(), None);
        // An error reply to `connect`, as a signer gives for a used secret.
        let message = NostrConnectMessage::Response {
            id: "req-1".to_string(),
            result: None,
            error: Some("unauthorised".to_string()),
        };
        let event = EventBuilder::nostr_connect(&remote, client.public_key(), message)
            .unwrap()
            .sign_with_keys(&remote)
            .unwrap();
        assert_eq!(
            signer.matched_reply(&event, "req-1", &NostrConnectMethod::Connect),
            Some(Err(RemoteSignerError::Unauthorised))
        );
        assert!(signer.last_reply().is_some());
        // So a session over it needs no ping before its next request.
        let session = SessionSigner {
            identity_id: "id-1".to_string(),
            session_id: 0,
            inner: signer,
            sessions: Arc::default(),
            relays: "wss://relay.example.com".to_string(),
            last_reply: Arc::default(),
        };
        // `ensure_alive` would reach the network to ping; it must not.
        tokio::time::timeout(Duration::from_millis(10), session.ensure_alive())
            .await
            .expect("no ping, so no wait")
            .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn the_ping_is_timed_without_relay_setup() {
        // Relays take 3 s to connect and the pong 4 s: 7 s in all, but the
        // ping itself is within PING_TIMEOUT, so the signer is alive.
        let fake = Arc::new(FakeSigner::new(Keys::generate(), FakeMode::Honest));
        *fake.ready_delay.lock().unwrap() = Duration::from_secs(3);
        *fake.pong_delay.lock().unwrap() = Duration::from_secs(4);
        let (sessions, _) = fake_sessions(fake.clone());
        let signer = sessions
            .open("id-1", &linked("2026-10-03T00:00:00Z"))
            .unwrap();
        let started = Instant::now();
        signer
            .sign_event(sample_request(&Keys::generate()))
            .await
            .unwrap();
        assert_eq!(started.elapsed(), Duration::from_secs(7));
        assert_eq!(fake.pings.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_reply_is_taken_before_every_relay_has_acknowledged_the_request() {
        // The signer answers on one relay in half a second; another relay
        // keeps the send waiting for its acknowledgement for 10 s.
        let started = Instant::now();
        let send = async {
            tokio::time::sleep(Duration::from_secs(10)).await;
            true
        };
        let reply = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            Ok("pong".to_string())
        };
        let offline = RemoteSignerError::Offline("wss://a".to_string());
        assert_eq!(
            first_reply(send, reply, offline).await,
            Ok("pong".to_string())
        );
        assert_eq!(started.elapsed(), Duration::from_millis(500));
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_no_relay_accepted_is_offline_at_once() {
        let started = Instant::now();
        let offline = RemoteSignerError::Offline("wss://a".to_string());
        let result = first_reply(
            async { false },
            std::future::pending::<Result<String, RemoteSignerError>>(),
            offline.clone(),
        )
        .await;
        assert_eq!(result, Err(offline));
        assert_eq!(started.elapsed(), Duration::ZERO);

        // Accepted, but slowly: the reply is still awaited afterwards.
        let send = async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            true
        };
        let reply = async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            Ok("signed".to_string())
        };
        assert_eq!(
            first_reply(send, reply, RemoteSignerError::Timeout).await,
            Ok("signed".to_string())
        );
    }

    #[tokio::test]
    async fn concurrent_duplicates_send_one_connect_and_one_request() {
        let requests = Arc::new(RemoteRequests::default());
        let gate = Arc::new(ConnectGate::default());
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let script = GateScript::new(vec![Ok(true)], vec![Ok("signed")]);
        let run = || {
            let (requests, gate, release, script) = (
                requests.clone(),
                gate.clone(),
                release.clone(),
                script.clone(),
            );
            tokio::spawn(async move {
                let key = RequestKey {
                    identity_id: "id-1".to_string(),
                    method: "sign_event",
                    digest: "same".to_string(),
                };
                requests
                    .run(key, async move {
                        release.acquire().await.unwrap().forget();
                        let out = script.run(&gate).await?;
                        Ok(RemoteReply::Text(out.to_string()))
                    })
                    .await
            })
        };
        let (first, second) = (run(), run());
        tokio::task::yield_now().await;
        release.add_permits(1);
        assert!(first.await.unwrap().is_ok());
        assert!(second.await.unwrap().is_ok());
        assert_eq!(script.counts(), (1, 1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_signer_is_offline_after_the_ping() {
        let fake = Arc::new(FakeSigner::new(Keys::generate(), FakeMode::Honest));
        *fake.ping.lock().unwrap() = FakePing::Silent;
        let (sessions, _) = fake_sessions(fake.clone());
        let signer = sessions
            .open("id-1", &linked("2026-10-03T00:00:00Z"))
            .unwrap();

        let started = Instant::now();
        let err = signer
            .sign_event(sample_request(&Keys::generate()))
            .await
            .unwrap_err();
        assert_eq!(started.elapsed(), PING_TIMEOUT);
        assert_eq!(
            err.to_string(),
            "linked signer is offline (no reply from wss://relay.example.com)"
        );
        // The real request was never sent, and the session was closed.
        assert_eq!(fake.pings.load(Ordering::SeqCst), 1);
        assert_eq!(fake.calls(), 0);
        assert_eq!(sessions.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn any_reply_to_the_ping_lets_the_request_through() {
        let fake = Arc::new(FakeSigner::new(Keys::generate(), FakeMode::Honest));
        *fake.ping.lock().unwrap() = FakePing::Refuse;
        let (sessions, _) = fake_sessions(fake.clone());
        assert!(sign_through(&sessions, "id-1", &linked("2026-10-03T00:00:00Z")).await);
        assert_eq!(fake.pings.load(Ordering::SeqCst), 1);
        assert_eq!(fake.calls(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_recent_reply_skips_the_ping() {
        let fake = Arc::new(FakeSigner::new(Keys::generate(), FakeMode::Honest));
        let (sessions, _) = fake_sessions(fake.clone());
        let record = linked("2026-10-03T00:00:00Z");

        assert!(sign_through(&sessions, "id-1", &record).await);
        assert_eq!(fake.pings.load(Ordering::SeqCst), 1);

        // Within the window: no ping.
        tokio::time::advance(LIVENESS_WINDOW - Duration::from_secs(1)).await;
        assert!(sign_through(&sessions, "id-1", &record).await);
        assert_eq!(fake.pings.load(Ordering::SeqCst), 1);

        // That reply restarted the window; once it has passed, ping again.
        tokio::time::advance(LIVENESS_WINDOW).await;
        assert!(sign_through(&sessions, "id-1", &record).await);
        assert_eq!(fake.pings.load(Ordering::SeqCst), 2);
        assert_eq!(fake.calls(), 3);
    }

    /// A gated fake behind a session that has just had a reply, so the
    /// pre-request ping is skipped. Returns the fake and the session's signer.
    async fn recently_answered() -> (Arc<FakeSigner>, Arc<dyn RemoteSigner>) {
        let fake = Arc::new(FakeSigner::gated(Keys::generate(), FakeMode::Honest));
        let (sessions, _) = fake_sessions(fake.clone());
        let signer = sessions
            .open("id-1", &linked("2026-10-03T00:00:00Z"))
            .unwrap();
        fake.release();
        signer
            .sign_event(sample_request(&Keys::generate()))
            .await
            .unwrap();
        fake.pings.store(0, Ordering::SeqCst);
        fake.calls.store(0, Ordering::SeqCst);
        (fake, signer)
    }

    #[tokio::test(start_paused = true)]
    async fn a_signer_gone_mid_request_is_offline_after_one_probe() {
        let (fake, signer) = recently_answered().await;
        *fake.ping.lock().unwrap() = FakePing::Silent;
        let started = Instant::now();
        let err = signer
            .sign_event(sample_request(&Keys::generate()))
            .await
            .unwrap_err();
        assert_eq!(started.elapsed(), PING_TIMEOUT * 2);
        assert!(matches!(err, RemoteSignerError::Offline(_)), "{err}");
        assert_eq!(fake.pings.load(Ordering::SeqCst), 1);
        assert_eq!(fake.calls(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_signer_waiting_on_a_person_is_probed_and_not_cut_off() {
        let (fake, signer) = recently_answered().await;
        let started = Instant::now();
        let request = tokio::spawn({
            let signer = signer.clone();
            async move { signer.sign_event(sample_request(&Keys::generate())).await }
        });
        // Approved after 40 s.
        tokio::time::sleep(Duration::from_secs(40)).await;
        fake.release();
        assert!(request.await.unwrap().is_ok());
        assert_eq!(started.elapsed(), Duration::from_secs(40));
        // Probes at 5 s and 35 s.
        assert_eq!(fake.pings.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_signer_that_dies_mid_approval_is_caught_at_the_next_probe() {
        let (fake, signer) = recently_answered().await;
        let started = Instant::now();
        let request = tokio::spawn({
            let signer = signer.clone();
            async move { signer.sign_event(sample_request(&Keys::generate())).await }
        });
        // Answers the probe at 5 s, then dies at 20 s.
        tokio::time::sleep(Duration::from_secs(20)).await;
        *fake.ping.lock().unwrap() = FakePing::Silent;
        let err = request.await.unwrap().unwrap_err();
        assert!(matches!(err, RemoteSignerError::Offline(_)), "{err}");
        // The next probe at 35 s, plus its 5 s.
        assert_eq!(started.elapsed(), Duration::from_secs(40));
        assert_eq!(fake.pings.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_fast_reply_sends_no_probe() {
        let (fake, signer) = recently_answered().await;
        fake.release();
        signer
            .sign_event(sample_request(&Keys::generate()))
            .await
            .unwrap();
        assert_eq!(fake.pings.load(Ordering::SeqCst), 0);
        assert_eq!(fake.calls(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn sessions_are_capped_least_recently_used_first() {
        let fake = Arc::new(FakeSigner::new(Keys::generate(), FakeMode::Honest));
        let (sessions, opened) = fake_sessions(fake);
        let record = linked("2026-10-03T00:00:00Z");
        for i in 0..MAX_SESSIONS {
            sessions.open(&format!("id-{i}"), &record).unwrap();
            tokio::time::advance(Duration::from_millis(1)).await;
        }
        // Touch the oldest so the second oldest is the one to go.
        sessions.open("id-0", &record).unwrap();
        sessions.open("id-new", &record).unwrap();
        assert_eq!(sessions.len(), MAX_SESSIONS);
        assert_eq!(opened.load(Ordering::SeqCst), MAX_SESSIONS + 1);
        sessions.open("id-0", &record).unwrap();
        assert_eq!(opened.load(Ordering::SeqCst), MAX_SESSIONS + 1);
        sessions.open("id-1", &record).unwrap();
        assert_eq!(opened.load(Ordering::SeqCst), MAX_SESSIONS + 2);
    }

    #[tokio::test(start_paused = true)]
    async fn results_are_capped_and_expire_on_their_own() {
        let requests = Arc::new(RemoteRequests::default());
        let signer = Arc::new(FakeSigner::new(Keys::generate(), FakeMode::Honest));
        for i in 0..MAX_RESULTS + 40 {
            encrypt(&requests, &signer, &format!("digest-{i}"))
                .await
                .unwrap();
        }
        assert!(requests.len() <= MAX_RESULTS);

        // With no further requests, expired results still go.
        tokio::time::sleep(RESULT_TTL + Duration::from_secs(1)).await;
        assert_eq!(requests.len(), 0);
    }

    #[tokio::test]
    async fn a_dropped_caller_does_not_cancel_the_request() {
        let requests = Arc::new(RemoteRequests::default());
        let signer = Arc::new(FakeSigner::gated(Keys::generate(), FakeMode::Honest));

        let caller = tokio::spawn({
            let (r, s) = (requests.clone(), signer.clone());
            async move { encrypt(&r, &s, "same").await }
        });
        while signer.calls() == 0 {
            tokio::task::yield_now().await;
        }
        // The HTTP request goes away mid-prompt.
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());

        // The person answers on the device; the retry joins that answer.
        let retry = tokio::spawn({
            let (r, s) = (requests.clone(), signer.clone());
            async move { encrypt(&r, &s, "same").await }
        });
        signer.release();
        retry.await.unwrap().unwrap();
        assert_eq!(signer.calls(), 1);
    }

    #[test]
    fn pairing_filter_includes_replies_stored_before_the_subscription() {
        let client = Keys::generate().public_key();
        let started = Timestamp::from(1_800_000_000);
        let filter = pairing_filter(client, started);
        assert_eq!(filter.since, Some(started - LAG_LOOKBACK));
        assert_eq!(
            filter.limit, None,
            "limit 0 would drop a reply sent before we subscribed"
        );
        assert!(filter.match_event(
            &nostr_sdk::EventBuilder::new(Kind::NostrConnect, "x")
                .tag(Tag::public_key(client))
                .custom_created_at(started)
                .sign_with_keys(&Keys::generate())
                .unwrap(),
            nostr_sdk::filter::MatchEventOptions::default()
        ));
    }

    #[test]
    fn connect_names_the_node_to_the_signer() {
        let remote = Keys::generate().public_key();
        let params = request_params(&NostrConnectRequest::Connect {
            remote_signer_public_key: remote,
            secret: Some("one-time".to_string()),
        });
        assert_eq!(params[0], remote.to_hex());
        assert_eq!(params[1], "one-time");
        assert_eq!(params[2], "");
        let metadata: serde_json::Value = serde_json::from_str(&params[3]).unwrap();
        assert_eq!(metadata["name"], "Archipelago");

        let params = request_params(&NostrConnectRequest::Connect {
            remote_signer_public_key: remote,
            secret: None,
        });
        assert_eq!(params.len(), 4);
        assert_eq!(params[1], "");

        // Other requests keep the library's params.
        let ping = NostrConnectRequest::Ping;
        assert_eq!(request_params(&ping), ping.params());
    }

    #[test]
    fn nostrconnect_uri_carries_the_pairing_fields() {
        let client = Keys::generate().public_key();
        let relays = vec![
            RelayUrl::parse("wss://relay.example.com").unwrap(),
            RelayUrl::parse("ws://192.168.1.5:7777").unwrap(),
        ];
        let uri = nostrconnect_uri(&client, &relays, "s3cret");
        assert!(uri.starts_with(&format!("nostrconnect://{}?", client.to_hex())));
        assert!(uri.contains("relay=wss%3A%2F%2Frelay.example.com"), "{uri}");

        let url = reqwest::Url::parse(&uri).unwrap();
        assert_eq!(url.scheme(), "nostrconnect");
        assert_eq!(url.host_str(), Some(client.to_hex().as_str()));
        let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        let get = |k: &str| -> Vec<&str> {
            pairs
                .iter()
                .filter(|(n, _)| n == k)
                .map(|(_, v)| v.as_str())
                .collect()
        };
        assert_eq!(
            get("relay"),
            vec!["wss://relay.example.com", "ws://192.168.1.5:7777"]
        );
        assert_eq!(get("secret"), vec!["s3cret"]);
        assert_eq!(get("name"), vec!["Archipelago"]);
        assert_eq!(
            get("perms"),
            vec!["sign_event,nip44_encrypt,nip44_decrypt,nip04_encrypt,nip04_decrypt"]
        );
    }

    /// A kind-24133 event from `from` to `to` carrying `message`.
    fn nip46_event(from: &Keys, to: &PublicKey, message: NostrConnectMessage) -> Event {
        EventBuilder::nostr_connect(from, *to, message)
            .unwrap()
            .sign_with_keys(from)
            .unwrap()
    }

    fn response(result: &str) -> NostrConnectMessage {
        NostrConnectMessage::Response {
            id: "abc".to_string(),
            result: Some(result.to_string()),
            error: None,
        }
    }

    #[test]
    fn pairing_accepts_only_a_connect_response_with_the_secret() {
        let client = Keys::generate();
        let signer = Keys::generate();
        let right = nip46_event(&signer, &client.public_key(), response("s3cret"));
        assert_eq!(
            pairing_response(&client, &right, "s3cret"),
            Some(signer.public_key())
        );

        // Anyone can publish to the relay: none of these pairs.
        let wrong_secret = nip46_event(&signer, &client.public_key(), response("guess"));
        let ack_only = nip46_event(&signer, &client.public_key(), response("ack"));
        let request = nip46_event(
            &signer,
            &client.public_key(),
            NostrConnectMessage::Request {
                id: "abc".to_string(),
                method: NostrConnectMethod::Connect,
                params: vec![client.public_key().to_hex(), "s3cret".to_string()],
            },
        );
        let for_someone_else =
            nip46_event(&signer, &Keys::generate().public_key(), response("s3cret"));
        // The right answer with its signed fields altered: it still decrypts,
        // but no longer verifies.
        let mut altered = right.clone();
        altered.created_at = Timestamp::from(altered.created_at.as_secs() + 1);
        for (name, event) in [
            ("wrong secret", wrong_secret),
            ("ack without the secret", ack_only),
            ("a request", request),
            ("encrypted to another key", for_someone_else),
            ("altered after signing", altered),
        ] {
            assert_eq!(pairing_response(&client, &event, "s3cret"), None, "{name}");
        }
    }

    /// Pairing work that never settles.
    async fn forever(state: tokio::sync::watch::Sender<PairingState>, _listen_until: Instant) {
        let _state = state;
        std::future::pending::<()>().await
    }

    /// Pairing work that settles at once with `state`.
    fn settles(
        state: PairingState,
    ) -> impl FnOnce(tokio::sync::watch::Sender<PairingState>, Instant) -> std::future::Ready<()>
    {
        move |tx, _| {
            tx.send_replace(state);
            std::future::ready(())
        }
    }

    fn linked_record() -> IdentityRecord {
        IdentityRecord {
            id: "linked-1".to_string(),
            name: "Phone".to_string(),
            purpose: crate::identity_manager::IdentityPurpose::Personal,
            pubkey_hex: String::new(),
            did: String::new(),
            dht_did: None,
            created_at: String::new(),
            nostr_pubkey: None,
            nostr_npub: None,
            profile: None,
            origin: crate::identity_manager::IdentityOrigin::Linked,
            signer: None,
        }
    }

    #[tokio::test]
    async fn pairings_are_capped() {
        let pairings = Arc::new(Pairings::default());
        for _ in 0..MAX_PAIRINGS {
            pairings.start(forever).unwrap();
        }
        let err = pairings.start(forever).unwrap_err();
        assert!(err.to_string().contains("limit of 4"), "{err}");
        assert_eq!(pairings.len(), MAX_PAIRINGS);

        // Settled pairings kept only to repeat their outcome do not count.
        let pairings = Arc::new(Pairings::default());
        for _ in 0..MAX_PAIRINGS {
            let id = pairings
                .start(settles(PairingState::Failed(
                    "linked signer denied the request".into(),
                )))
                .unwrap();
            assert!(pairings.finish(&id).await.is_err());
        }
        pairings.start(forever).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn finish_answers_pending_within_its_bound() {
        let pairings = Arc::new(Pairings::default());
        let id = pairings.start(forever).unwrap();
        let started = Instant::now();
        assert!(pairings.finish(&id).await.unwrap().is_none());
        assert_eq!(started.elapsed(), FINISH_WAIT);
        assert_eq!(pairings.len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn an_expired_or_unknown_pairing_is_an_error() {
        let pairings = Arc::new(Pairings::default());
        let err = pairings.finish("nope").await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "linked signer pairing is unknown or has expired"
        );

        // Work that never settles is dropped after the deadline, the proof
        // allowance and the grace period.
        let id = pairings.start(forever).unwrap();
        tokio::time::sleep(PAIRING_TTL + PROOF_ALLOWANCE + OUTCOME_GRACE + Duration::from_secs(1))
            .await;
        assert_eq!(pairings.len(), 0);
        let err = pairings.finish(&id).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "linked signer pairing is unknown or has expired"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn finish_repeats_the_outcome_until_it_is_dropped() {
        let pairings = Arc::new(Pairings::default());
        let id = pairings
            .start(settles(PairingState::Failed(
                "linked signer denied the request".into(),
            )))
            .unwrap();
        // A poll whose answer was lost can ask again.
        for _ in 0..2 {
            let err = pairings.finish(&id).await.unwrap_err();
            assert_eq!(err.to_string(), "linked signer denied the request");
        }
        tokio::time::sleep(OUTCOME_GRACE + Duration::from_secs(1)).await;
        assert_eq!(pairings.len(), 0);
        assert!(pairings.finish(&id).await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_proof_running_at_the_deadline_is_left_to_finish() {
        let pairings = Arc::new(Pairings::default());
        let id = pairings
            .start(|tx, listen_until| async move {
                // The signer answers just in time; the proof outlasts the
                // deadline by half a minute.
                tokio::time::sleep_until(listen_until - Duration::from_secs(1)).await;
                tx.send_replace(PairingState::Proving);
                tokio::time::sleep(Duration::from_secs(31)).await;
                tx.send_replace(PairingState::Linked(Box::new(linked_record())));
            })
            .unwrap();
        tokio::time::sleep(PAIRING_TTL + Duration::from_secs(5)).await;
        assert!(pairings.finish(&id).await.unwrap().is_none());
        tokio::time::sleep(Duration::from_secs(30)).await;
        let record = pairings.finish(&id).await.unwrap().expect("linked");
        assert_eq!(record.id, "linked-1");
        // And again, for a poll whose answer was lost.
        assert!(pairings.finish(&id).await.unwrap().is_some());
    }

    /// A [`PairingTransport`] whose signer answers when `answer` is notified,
    /// as `remote`, and whose sessions are `signer`.
    pub(crate) struct FakePairing {
        pub remote: PublicKey,
        pub answer: tokio::sync::Notify,
        pub signer: Arc<FakeSigner>,
    }

    #[async_trait]
    impl PairingTransport for FakePairing {
        async fn wait_for_signer(
            &self,
            _client_keys: &Keys,
            _relays: &[RelayUrl],
            _secret: &str,
        ) -> Result<PublicKey, RemoteSignerError> {
            self.answer.notified().await;
            Ok(self.remote)
        }

        fn signer(
            &self,
            _client_keys: Keys,
            _remote_signer_pubkey: PublicKey,
            _relays: Vec<RelayUrl>,
        ) -> Arc<dyn RemoteSigner> {
            self.signer.clone()
        }
    }
}
