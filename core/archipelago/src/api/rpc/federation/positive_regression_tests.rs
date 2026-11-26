//! C01 restored positive regression sources. Rust compile/runtime: UNRUN.
//! Requires admitted scripts/test-backend-isolated.sh; never run on host directly.
//! Positive RPC tests MUST fail while require_activation is unconditional. Do not
//! skip them, change success to refusal, or bypass the production activation gate.
use crate::api::rpc::RpcHandler;
use crate::federation::pending::{self, correlation as journal, PendingState};
use crate::nostr_handshake::{self as wire, HandshakeMessage, PeerDecision, RequestPayload};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use nostr_sdk::prelude::{nip44, Event, Keys};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[path = "positive_peer_fixture.rs"]
mod paired_peer;
#[path = "positive_removal_tests.rs"]
mod positive_removal_tests;

fn keys(byte: &str) -> Keys {
    Keys::parse(&byte.repeat(32)).unwrap()
}
fn remote_pubkey() -> String {
    hex::encode(
        ed25519_dalek::SigningKey::from_bytes(&[0x44; 32])
            .verifying_key()
            .as_bytes(),
    )
}
fn did() -> String {
    crate::identity::did_key_from_pubkey_hex(&remote_pubkey()).unwrap()
}
fn request_payload() -> RequestPayload {
    RequestPayload {
        from_did: did(),
        version: "c01-regression".into(),
        name: None,
        message: None,
    }
}
// Canonical UUIDv7 origin fits lane55's actual Command interface, without needing
// a new uuid crate feature. Random suffix keeps independent generations distinct.
fn operation_id() -> String {
    let mut bytes = *uuid::Uuid::new_v4().as_bytes();
    let millis = chrono::Utc::now().timestamp_millis() as u64;
    bytes[..6].copy_from_slice(&millis.to_be_bytes()[2..]);
    bytes[6] = (bytes[6] & 0x0f) | 0x70;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
}
async fn identity(dir: &Path, local: &Keys) -> crate::identity::NodeIdentity {
    let path = dir.join("identity");
    tokio::fs::create_dir_all(&path).await.unwrap();
    tokio::fs::write(
        path.join("nostr_secret"),
        local.secret_key().to_secret_hex(),
    )
    .await
    .unwrap();
    let identity = crate::identity::NodeIdentity::load_or_create(&path)
        .await
        .unwrap();
    #[cfg(target_os = "linux")]
    journal::protected_owner::fixture::install(dir).await;
    identity
}
struct HandlerFixture {
    rpc: Arc<RpcHandler>,
    lifecycle: wire::HandshakeLifecycle,
    peers: Mutex<Vec<paired_peer::Peer>>,
}
impl std::ops::Deref for HandlerFixture {
    type Target = Arc<RpcHandler>;
    fn deref(&self) -> &Self::Target {
        &self.rpc
    }
}
async fn handler(dir: &Path, relay: Option<&str>) -> (HandlerFixture, String) {
    let identity = identity(dir, &keys("11")).await;
    let mut config = crate::config::Config::default();
    config.data_dir = dir.into();
    config.dev_mode = false;
    config.nostr_relays.clear();
    config.nostr_tor_proxy = None;
    if let Some(url) = relay {
        // Historical positive control: the relay is in UI-managed storage only,
        // never config.nostr_relays. This exercises handshake_relays resolution.
        crate::nostr_relays::save_relays(
            dir,
            &crate::nostr_relays::RelayStore {
                defaults_version: 1,
                relays: vec![crate::nostr_relays::RelayConfig {
                    url: url.into(),
                    enabled: true,
                    added_at: chrono::Utc::now().to_rfc3339(),
                }],
            },
        )
        .await
        .unwrap();
    }
    tokio::fs::write(dir.join(wire::DISCOVERY_STATE_FILE), br#"{"enabled":true}"#)
        .await
        .unwrap();
    let state = Arc::new(crate::state::StateManager::new());
    state
        .mutate_data(|data| {
            data.server_info.pubkey = identity.pubkey_hex();
            data.server_info.tor_address = Some(format!("{}.onion", "a".repeat(56)));
        })
        .await;
    let sessions = crate::session::SessionStore::new_for_tests(dir.join("sessions.json"));
    let token = sessions.create().await;
    let lifecycle = wire::HandshakeLifecycle::start();
    let rpc = Arc::new(
        RpcHandler::new_with_handshake_admission(
            config,
            state,
            Arc::new(crate::monitoring::MetricsStore::new()),
            sessions,
            None,
            None,
            lifecycle.admission(),
        )
        .await
        .unwrap(),
    );
    (
        HandlerFixture {
            rpc,
            lifecycle,
            peers: Mutex::new(Vec::new()),
        },
        token,
    )
}
async fn outbound(dir: &Path, peer: &Keys) -> (pending::PendingPeerRequest, Event) {
    let mut payload = request_payload();
    payload.from_did = crate::identity::NodeIdentity::load_existing(&dir.join("identity"))
        .await
        .unwrap()
        .did_key()
        .unwrap();
    journal::prepare_outbound(
        dir,
        journal::Command {
            operation_id: operation_id(),
            recipient: peer.public_key().to_hex(),
            new_request: true,
            rpc_name: None,
            payload,
        },
    )
    .await
    .unwrap()
}
async fn inbound(dir: &Path, local: &Keys, peer: &Keys) -> (pending::PendingPeerRequest, Event) {
    let proof = wire::prepare_with_keys(
        peer,
        &local.public_key(),
        &HandshakeMessage::CorrelatedRequest {
            request: request_payload(),
            command: None,
        },
    )
    .unwrap();
    proof.verify().unwrap();
    let row = journal::receive_request(dir, &proof)
        .await
        .unwrap()
        .unwrap();
    (row, proof)
}
fn decision(sender: &Keys, recipient: &Keys, proof: &Event, decision: PeerDecision) -> Event {
    let event = wire::prepare_with_keys(
        sender,
        &recipient.public_key(),
        &HandshakeMessage::CorrelatedDecision {
            original_request: proof.clone(),
            decision,
        },
    )
    .unwrap();
    event.verify().unwrap();
    event
}
fn invite_payload(trust: Option<&str>) -> Value {
    let mut payload = json!({"did":did(), "pubkey":remote_pubkey(),
        "onion":format!("{}.onion", "b".repeat(56)), "token":"fixture-invite"});
    if let Some(trust) = trust {
        payload["trust"] = json!(trust);
    }
    payload
}
fn encode_invite(payload: &Value) -> String {
    format!(
        "fed1:{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(payload).unwrap())
    )
}
async fn row_state(dir: &Path, id: &str) -> Option<PendingState> {
    pending::find_by_id(dir, id)
        .await
        .unwrap()
        .map(|row| row.state)
}
async fn no_membership(dir: &Path) {
    assert!(crate::federation::load_nodes(dir).await.unwrap().is_empty());
}

/// Loopback-only real WebSocket fixture. Parent task owns a JoinSet: aborting it
/// on normal exit or panic also aborts every accepted connection; no detached
/// connection tasks survive the fixture. Real signed EVENT/OK and REQ/EOSE.
struct Relay {
    url: String,
    incoming: Arc<Mutex<Vec<Event>>>,
    published: Arc<Mutex<Vec<Event>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Relay {
    async fn new(accepted: bool) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let incoming = Arc::new(Mutex::new(Vec::<Event>::new()));
        let published = Arc::new(Mutex::new(Vec::<Event>::new()));
        let source = incoming.clone();
        let sink = published.clone();
        let task = tokio::spawn(async move {
            let mut clients = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    connection = listener.accept() => {
                        let (socket, _) = connection.unwrap();
                        let source = source.clone(); let sink = sink.clone();
                        clients.spawn(async move {
                            let Ok(mut ws) = tokio_tungstenite::accept_async(socket).await else { return; };
                            while let Some(Ok(message)) = ws.next().await {
                                let Ok(text) = message.to_text() else { continue; };
                                let Ok(value) = serde_json::from_str::<Value>(text) else { continue; };
                                if value[0] == "EVENT" {
                                    let event: Event = serde_json::from_value(value[1].clone()).unwrap();
                                    event.verify().unwrap();
                                    sink.lock().unwrap().push(event.clone());
                                    if ws.send(tokio_tungstenite::tungstenite::Message::Text(
                                        json!(["OK",event.id.to_hex(),accepted,"fixture"]).to_string()
                                    )).await.is_err() { return; }
                                } else if value[0] == "REQ" {
                                    let events = source.lock().unwrap().clone();
                                    for event in events {
                                        if ws.send(tokio_tungstenite::tungstenite::Message::Text(
                                            json!(["EVENT",value[1],event]).to_string()
                                        )).await.is_err() { return; }
                                    }
                                    if ws.send(tokio_tungstenite::tungstenite::Message::Text(
                                        json!(["EOSE",value[1]]).to_string()
                                    )).await.is_err() { return; }
                                }
                            }
                        });
                    }
                    done = clients.join_next(), if !clients.is_empty() => {
                        done.unwrap().unwrap();
                    }
                }
            }
        });
        Self {
            url,
            incoming,
            published,
            task,
        }
    }
    fn deliver(&self, events: Vec<Event>) {
        *self.incoming.lock().unwrap() = events;
    }
    fn events(&self) -> Vec<Event> {
        self.published.lock().unwrap().clone()
    }
}
async fn poll(handler: &RpcHandler) -> anyhow::Result<Value> {
    let _serial = wire::TEST_POLL_SERIAL.lock().await;
    tokio::time::timeout(Duration::from_secs(20), handler.handle_handshake_poll())
        .await
        .unwrap()
}

#[tokio::test]
async fn one_shot_real_requester_rpc_defers_after_claim_then_commits_exactly_once() {
    for restart in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let relay = Relay::new(true).await;
        let (handler, _) = handler(dir.path(), Some(&relay.url)).await;
        let (row, proof) = outbound(dir.path(), &keys("22")).await;
        let accepted = paired_peer::accept(&handler, dir.path(), &proof, None).await;
        relay.deliver(vec![accepted]);
        journal::protected_owner::fixture::stop_after(
            dir.path(),
            journal::storage_bridge::PreparationFault::AfterAcceptanceClaim,
        )
        .await
        .unwrap();
        let error = poll(&handler).await.unwrap_err();
        assert!(
            error.is::<journal::storage_bridge::DeferredEffect>(),
            "{error:#}"
        );
        no_membership(dir.path()).await;
        assert!(journal::recovery_required(dir.path())
            .await
            .unwrap()
            .is_empty());
        if restart {
            journal::protected_owner::fixture::restart(dir.path())
                .await
                .unwrap();
            assert_eq!(
                journal::recovery_required(dir.path()).await.unwrap(),
                vec![row.id]
            );
            assert!(poll(&handler)
                .await
                .unwrap_err()
                .to_string()
                .contains("RECOVERY_REQUIRED"));
            no_membership(dir.path()).await;
        } else {
            assert_eq!(
                poll(&handler).await.unwrap()["applied_invites"],
                json!([did()])
            );
            paired_peer::assert_membership(&handler, &proof).await;
            let bytes = tokio::fs::read(dir.path().join("federation/nodes.json"))
                .await
                .unwrap();
            assert_eq!(
                crate::federation::load_nodes(dir.path())
                    .await
                    .unwrap()
                    .len(),
                1
            );
            assert!(poll(&handler).await.unwrap()["applied_invites"]
                .as_array()
                .unwrap()
                .is_empty());
            assert_eq!(
                tokio::fs::read(dir.path().join("federation/nodes.json"))
                    .await
                    .unwrap(),
                bytes
            );
        }
    }
}

/// Restores historical managed_relay_receives_approval_rejection_and_cancellation.
/// Exact historical assertions for signature/sender/encryption/Observer/state
/// remain; old handshake_delivery queue assertions map to correlated outbox.
#[tokio::test]
async fn restored_managed_relay_positive_approval_rejection_cancellation_retry() {
    for (operation, accepted) in [
        ("approve", true),
        ("reject", true),
        ("cancel", true),
        ("approve", false),
        ("retry", true),
        ("reject", false),
        ("cancel", false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let relay = Relay::new(accepted).await;
        let (handler, _) = handler(dir.path(), Some(&relay.url)).await;
        let local = keys("11");
        let remote = keys("22");
        let (row, proof) = if operation == "cancel" {
            outbound(dir.path(), &remote).await
        } else {
            inbound(dir.path(), &local, &remote).await
        };
        if operation == "retry" {
            // Real valid invite, not an invented string. Queue through production
            // local_decision, replacing the obsolete legacy decide(Approved).
            let invite = crate::federation::create_invite(
                dir.path(),
                &did(),
                &format!("{}.onion", "a".repeat(56)),
                &remote_pubkey(),
                None,
                crate::federation::TrustLevel::Observer,
            )
            .await
            .unwrap();
            journal::local_decision(
                dir.path(),
                &row.id,
                PeerDecision::Accept {
                    invite_code: invite,
                },
            )
            .await
            .unwrap();
        }
        let params = Some(json!({"id":row.id,"notify":true}));
        let outcome = tokio::time::timeout(Duration::from_secs(20), async {
            match operation {
                "approve" => handler.handle_federation_approve_request(params).await,
                "reject" => handler.handle_federation_reject_request(params).await,
                "cancel" => handler.handle_federation_cancel_request(params).await,
                _ => handler
                    .retry_peer_approval_replies()
                    .await
                    .map(|_| json!({"ok":true})),
            }
        })
        .await
        .unwrap();
        // Protected decisions commit before publish; a negative relay ACK must
        // not roll back a durable rejection/cancellation (intentional new API).
        assert!(outcome.is_ok(), "{operation}/{accepted}: {outcome:?}");
        let outcome = outcome.unwrap();
        let events = relay.events();
        assert_eq!(events.len(), 1);
        let event = &events[0];
        event.verify().unwrap();
        assert_eq!(event.pubkey, local.public_key());
        let plaintext = nip44::decrypt(remote.secret_key(), &event.pubkey, &event.content).unwrap();
        let message: HandshakeMessage = serde_json::from_str(&plaintext).unwrap();
        let HandshakeMessage::CorrelatedDecision {
            original_request,
            decision,
        } = message
        else {
            panic!("expected protected decision, not legacy fallback");
        };
        assert_eq!(original_request.id, proof.id);
        assert_eq!(
            serde_json::to_vec(&original_request).unwrap(),
            serde_json::to_vec(&proof).unwrap()
        );
        let stored = journal::prepared_reply(dir.path(), &row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::to_vec(&stored).unwrap(),
            serde_json::to_vec(event).unwrap()
        );
        match operation {
            "approve" | "retry" => {
                assert_eq!(
                    row_state(dir.path(), &row.id).await,
                    Some(PendingState::Approved)
                );
                let PeerDecision::Accept { invite_code } = decision else {
                    panic!("expected accept");
                };
                let invite = crate::federation::parse_invite(&invite_code).unwrap();
                assert_eq!(invite.trust_level, crate::federation::TrustLevel::Observer);
                assert!(!event.content.contains(".onion"));
                if operation == "approve" {
                    assert_eq!(outcome["delivery_pending"], !accepted);
                }
                // Both direct initial approval and prepared retry must schedule
                // backoff themselves. Do not claim_replies in the fixture to
                // manufacture scheduling that production failed to persist.
                handler.retry_peer_approval_replies().await.unwrap();
                let after_events = relay.events();
                assert_eq!(
                    after_events.len(),
                    1,
                    "{operation}/{accepted}: persisted backoff must suppress immediate repeat"
                );
                assert_eq!(
                    serde_json::to_vec(&after_events[0]).unwrap(),
                    serde_json::to_vec(event).unwrap()
                );
                let after_stored = journal::prepared_reply(dir.path(), &row.id)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    serde_json::to_vec(&after_stored).unwrap(),
                    serde_json::to_vec(event).unwrap()
                );
                let after_plaintext = nip44::decrypt(
                    remote.secret_key(),
                    &after_stored.pubkey,
                    &after_stored.content,
                )
                .unwrap();
                let after_message: HandshakeMessage =
                    serde_json::from_str(&after_plaintext).unwrap();
                let HandshakeMessage::CorrelatedDecision {
                    decision:
                        PeerDecision::Accept {
                            invite_code: after_invite,
                        },
                    ..
                } = after_message
                else {
                    panic!("backoff must preserve signed acceptance");
                };
                assert_eq!(after_invite, invite_code);
            }
            "reject" => {
                assert!(matches!(decision, PeerDecision::Reject { .. }));
                assert_eq!(
                    row_state(dir.path(), &row.id).await,
                    Some(PendingState::Rejected)
                );
                assert_eq!(outcome["notified"], accepted);
                assert_eq!(outcome["delivery_pending"], !accepted);
            }
            _ => {
                assert!(matches!(decision, PeerDecision::Cancel { .. }));
                assert_eq!(row_state(dir.path(), &row.id).await, None);
                assert_eq!(outcome["notified"], accepted);
                assert_eq!(outcome["delivery_pending"], !accepted);
            }
        }
        no_membership(dir.path()).await;
    }
}

/// Historical npub-only positive poll path, retaining exact DID/Observer/one-node
/// and duplicate no-op assertions. Each trust spelling is a fresh generation.
#[tokio::test]
async fn restored_npub_only_signed_reply_binds_did_caps_trust_and_is_idempotent() {
    for trust in [None, Some("trusted"), Some("observer")] {
        let dir = tempfile::tempdir().unwrap();
        let relay = Relay::new(true).await;
        let (handler, _) = handler(dir.path(), Some(&relay.url)).await;
        let local = keys("11");
        let remote = keys("22");
        let (row, proof) = outbound(dir.path(), &remote).await;
        assert!(row.from_did.is_empty());
        let event = paired_peer::accept(&handler, dir.path(), &proof, trust).await;
        relay.deliver(vec![event]);
        let accepted = poll(&handler).await.unwrap();
        assert_eq!(accepted["applied_invites"], json!([did()]));
        let nodes = crate::federation::load_nodes(dir.path()).await.unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].did, did());
        assert_eq!(
            nodes[0].trust_level,
            crate::federation::TrustLevel::Observer
        );
        let saved = pending::find_by_id(dir.path(), &row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.state, PendingState::Approved);
        assert_eq!(saved.from_did, did());
        assert_eq!(saved.source_event_id, Some(proof.id.to_hex()));
        // Handler recreation exercises disk reload, not process-death durability.
        paired_peer::assert_membership(&handler, &proof).await;
        handler.lifecycle.join().await.unwrap();
        drop(handler);
        let before_replay = journal::protected_owner::fixture::bytes(dir.path())
            .await
            .unwrap();
        let before_nodes = tokio::fs::read(dir.path().join("federation/nodes.json"))
            .await
            .unwrap();
        let (recreated, _) = self::handler(dir.path(), Some(&relay.url)).await;
        let duplicate = poll(&recreated).await.unwrap();
        assert!(duplicate["applied_invites"].as_array().unwrap().is_empty());
        assert_eq!(
            crate::federation::load_nodes(dir.path())
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            journal::protected_owner::fixture::bytes(dir.path())
                .await
                .unwrap(),
            before_replay
        );
        assert_eq!(
            tokio::fs::read(dir.path().join("federation/nodes.json"))
                .await
                .unwrap(),
            before_nodes
        );
    }
}

#[tokio::test]
async fn signed_wrong_sender_and_forged_did_do_not_grant_membership() {
    for forged_did in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let relay = Relay::new(true).await;
        let (handler, _) = handler(dir.path(), Some(&relay.url)).await;
        let local = keys("11");
        let remote = keys("22");
        let (row, proof) = outbound(dir.path(), &remote).await;
        let mut payload = invite_payload(None);
        if forged_did {
            payload["pubkey"] = json!("66".repeat(32));
        }
        let signer = if forged_did {
            remote.clone()
        } else {
            keys("55")
        };
        relay.deliver(vec![decision(
            &signer,
            &local,
            &proof,
            PeerDecision::Accept {
                invite_code: encode_invite(&payload),
            },
        )]);
        // Recovered poll fails visibly instead of silently skipping. Wrong DID
        // is quarantined as Accepting, not retried as a new grant on same A.
        let error = poll(&handler)
            .await
            .expect_err("invalid signed decision must be refused");
        assert_eq!(
            error.to_string(),
            if forged_did {
                "C01_ACCEPTANCE_RECOVERY_REQUIRED: correlated invite identity is invalid; no membership applied"
            } else {
                "Decision actor/direction mismatch"
            }
        );
        no_membership(dir.path()).await;
        assert_eq!(
            row_state(dir.path(), &row.id).await,
            Some(PendingState::Sent)
        );
        let recovery = journal::recovery_required(dir.path()).await.unwrap();
        if forged_did {
            assert_eq!(recovery, vec![row.id]);
        } else {
            assert!(recovery.is_empty());
            // Valid signed control on the SAME row prevents deny-all passing.
            relay.deliver(vec![
                paired_peer::accept(&handler, dir.path(), &proof, None).await,
            ]);
            assert_eq!(
                poll(&handler).await.unwrap()["applied_invites"],
                json!([did()])
            );
        }
    }
}

/// Ungated real primitive control: paired signed proof authentication and DID
/// validation are exercised even while the RPC positive gate is unfinished.
#[tokio::test]
async fn signed_store_control_authenticates_then_scopes_legacy_and_trusted_invites() {
    for trust in [None, Some("trusted"), Some("observer")] {
        let dir = tempfile::tempdir().unwrap();
        let local = keys("11");
        let remote = keys("22");
        identity(dir.path(), &local).await;
        let (row, proof) = outbound(dir.path(), &remote).await;
        let good = encode_invite(&invite_payload(trust));
        let event = decision(
            &remote,
            &local,
            &proof,
            PeerDecision::Accept {
                invite_code: good.clone(),
            },
        );
        let wrong = decision(
            &keys("55"),
            &local,
            &proof,
            PeerDecision::Accept { invite_code: good },
        );
        assert!(journal::receive_decision(dir.path(), &wrong).await.is_err());
        assert_eq!(
            row_state(dir.path(), &row.id).await,
            Some(PendingState::Sent)
        );
        let journal::DecisionEffect::Apply {
            row: applied,
            invite_code,
        } = journal::receive_decision(dir.path(), &event).await.unwrap()
        else {
            panic!("valid signed accept must claim its exact generation");
        };
        assert_eq!(applied.id, row.id);
        let scoped =
            crate::federation::restrict_discovery_invite(&invite_code, &applied.from_did).unwrap();
        let parsed = crate::federation::parse_invite(&scoped).unwrap();
        assert_eq!(parsed.did, did());
        assert_eq!(parsed.trust_level, crate::federation::TrustLevel::Observer);
        let mut forged = invite_payload(trust);
        forged["pubkey"] = json!("66".repeat(32));
        assert!(crate::federation::restrict_discovery_invite(&encode_invite(&forged), "").is_err());
        let other_did = crate::identity::did_key_from_pubkey_hex(&"77".repeat(32)).unwrap();
        assert!(crate::federation::restrict_discovery_invite(&invite_code, &other_did).is_err());
        no_membership(dir.path()).await; // Claim/scoping is NOT membership acceptance.
    }
}

#[tokio::test]
async fn notify_false_rpc_reject_cancel_and_unchanged_defaults_never_publish_or_retry() {
    for (cancel, explicit) in [(false, Some(false)), (true, Some(false)), (false, None)] {
        let dir = tempfile::tempdir().unwrap();
        let relay = Relay::new(true).await;
        let (handler, token) = handler(dir.path(), Some(&relay.url)).await;
        write_role(dir.path(), crate::auth::UserRole::Admin).await;
        let csrf = crate::api::rpc::derive_csrf_token(&token).await.unwrap();
        let (row, _) = if cancel {
            outbound(dir.path(), &keys("22")).await
        } else {
            inbound(dir.path(), &keys("11"), &keys("22")).await
        };
        let mut params = json!({"id":row.id});
        if let Some(notify) = explicit {
            params["notify"] = json!(notify);
        }
        let method = if cancel {
            "federation.cancel-request"
        } else {
            "federation.reject-request"
        };
        let (status, body) = http_rpc(&handler, Some(&token), Some(&csrf), method, params).await;
        assert_eq!(status, hyper::StatusCode::OK);
        assert!(
            body["error"].is_null(),
            "authorized positive mutation must succeed: {body}"
        );
        let result = &body["result"];
        assert_eq!(result["notified"], false);
        assert_eq!(result["delivery_pending"], false);
        assert_eq!(
            row_state(dir.path(), &row.id).await,
            if cancel {
                None
            } else {
                Some(PendingState::Rejected)
            }
        );
        assert!(journal::claim_replies(dir.path()).await.unwrap().is_empty());
        handler.retry_peer_approval_replies().await.unwrap();
        assert!(relay.events().is_empty());
        no_membership(dir.path()).await;
    }
}

#[tokio::test]
async fn notify_false_store_persists_exact_outbox_and_cannot_flip_notification_on_retry() {
    for cancel in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        identity(dir.path(), &keys("11")).await;
        let (row, _) = if cancel {
            outbound(dir.path(), &keys("22")).await
        } else {
            inbound(dir.path(), &keys("11"), &keys("22")).await
        };
        let action = if cancel {
            PeerDecision::Cancel { reason: None }
        } else {
            PeerDecision::Reject { reason: None }
        };
        let first =
            journal::local_decision_with_notification(dir.path(), &row.id, action.clone(), false)
                .await
                .unwrap();
        first.verify().unwrap();
        let retry =
            journal::local_decision_with_notification(dir.path(), &row.id, action.clone(), false)
                .await
                .unwrap();
        assert_eq!(
            serde_json::to_vec(&first).unwrap(),
            serde_json::to_vec(&retry).unwrap()
        );
        assert!(
            journal::local_decision_with_notification(dir.path(), &row.id, action, true)
                .await
                .is_err()
        );
        assert!(journal::claim_replies(dir.path()).await.unwrap().is_empty());
        assert_eq!(
            row_state(dir.path(), &row.id).await,
            if cancel {
                None
            } else {
                Some(PendingState::Rejected)
            }
        );
        no_membership(dir.path()).await;
    }
}

/// STALE-LIVE-A / STALE-REJECT / STALE-APPROVAL supplemental first-terminal
/// permutations: valid signed decisions, exact duplicate and newly signed replay.
#[tokio::test]
async fn first_remote_terminal_wins_both_orders_and_preserves_independent_b() {
    for accept_first in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let local = keys("11");
        let remote = keys("22");
        identity(dir.path(), &local).await;
        let (a, proof) = outbound(dir.path(), &remote).await;
        let (b, _) = outbound(dir.path(), &remote).await;
        let accept_action = PeerDecision::Accept {
            invite_code: encode_invite(&invite_payload(None)),
        };
        let reject_action = PeerDecision::Reject { reason: None };
        let accept = decision(&remote, &local, &proof, accept_action.clone());
        let reject = decision(&remote, &local, &proof, reject_action.clone());
        let (first, second) = if accept_first {
            (&accept, &reject)
        } else {
            (&reject, &accept)
        };
        let effect = journal::receive_decision(dir.path(), first).await.unwrap();
        if accept_first {
            assert!(matches!(effect, journal::DecisionEffect::Apply { .. }));
            assert!(journal::receive_decision(dir.path(), first)
                .await
                .unwrap_err()
                .to_string()
                .contains("RECOVERY_REQUIRED"));
            assert!(journal::receive_decision(dir.path(), second).await.is_err());
            journal::complete_acceptance(dir.path(), &a.id, &first.id.to_hex(), &did())
                .await
                .unwrap();
        } else {
            assert!(matches!(effect, journal::DecisionEffect::Recorded));
        }
        assert!(matches!(
            journal::receive_decision(dir.path(), first).await.unwrap(),
            journal::DecisionEffect::Recorded
        ));
        assert!(journal::receive_decision(dir.path(), second).await.is_err());
        let resigned = decision(
            &remote,
            &local,
            &proof,
            if accept_first {
                accept_action
            } else {
                reject_action
            },
        );
        assert_ne!(resigned.id, first.id); // fresh NIP44 nonce, same semantic action
        assert!(journal::receive_decision(dir.path(), &resigned)
            .await
            .is_err());
        assert_eq!(
            row_state(dir.path(), &a.id).await,
            Some(if accept_first {
                PendingState::Approved
            } else {
                PendingState::Rejected
            })
        );
        assert_eq!(row_state(dir.path(), &b.id).await, Some(PendingState::Sent));
        no_membership(dir.path()).await; // Completion API test, not effect execution.
    }
}

#[tokio::test]
async fn local_terminal_and_remote_cancel_first_wins_both_orders() {
    for local_first in [false, true] {
        for approve in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let local = keys("11");
            let remote = keys("22");
            identity(dir.path(), &local).await;
            let (a, proof) = inbound(dir.path(), &local, &remote).await;
            let (b, _) = inbound(dir.path(), &local, &remote).await;
            let action = if approve {
                PeerDecision::Accept {
                    invite_code: encode_invite(&invite_payload(None)),
                }
            } else {
                PeerDecision::Reject { reason: None }
            };
            let cancel = decision(
                &remote,
                &local,
                &proof,
                PeerDecision::Cancel { reason: None },
            );
            if local_first {
                let first = journal::local_decision(dir.path(), &a.id, action.clone())
                    .await
                    .unwrap();
                assert!(journal::receive_decision(dir.path(), &cancel)
                    .await
                    .is_err());
                let retry = journal::local_decision(dir.path(), &a.id, action)
                    .await
                    .unwrap();
                assert_eq!(
                    serde_json::to_vec(&first).unwrap(),
                    serde_json::to_vec(&retry).unwrap()
                );
                assert_eq!(
                    row_state(dir.path(), &a.id).await,
                    Some(if approve {
                        PendingState::Approved
                    } else {
                        PendingState::Rejected
                    })
                );
            } else {
                journal::receive_decision(dir.path(), &cancel)
                    .await
                    .unwrap();
                assert!(journal::local_decision(dir.path(), &a.id, action)
                    .await
                    .is_err());
                assert!(matches!(
                    journal::receive_decision(dir.path(), &cancel)
                        .await
                        .unwrap(),
                    journal::DecisionEffect::Recorded
                ));
                assert_eq!(row_state(dir.path(), &a.id).await, None);
            }
            assert_eq!(
                row_state(dir.path(), &b.id).await,
                Some(PendingState::Pending)
            );
            no_membership(dir.path()).await;
        }
    }
}

#[tokio::test]
async fn outbound_local_cancel_and_remote_reply_first_wins_both_orders() {
    for local_first in [false, true] {
        for approve in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let local = keys("11");
            let remote = keys("22");
            identity(dir.path(), &local).await;
            let (a, proof) = outbound(dir.path(), &remote).await;
            let (b, _) = outbound(dir.path(), &remote).await;
            let action = if approve {
                PeerDecision::Accept {
                    invite_code: encode_invite(&invite_payload(None)),
                }
            } else {
                PeerDecision::Reject { reason: None }
            };
            let reply = decision(&remote, &local, &proof, action);
            let cancel = PeerDecision::Cancel { reason: None };
            if local_first {
                let first = journal::local_decision(dir.path(), &a.id, cancel.clone())
                    .await
                    .unwrap();
                assert!(journal::receive_decision(dir.path(), &reply).await.is_err());
                let retry = journal::local_decision(dir.path(), &a.id, cancel)
                    .await
                    .unwrap();
                assert_eq!(
                    serde_json::to_vec(&first).unwrap(),
                    serde_json::to_vec(&retry).unwrap()
                );
                assert_eq!(row_state(dir.path(), &a.id).await, None);
            } else {
                let effect = journal::receive_decision(dir.path(), &reply).await.unwrap();
                assert!(journal::local_decision(dir.path(), &a.id, cancel)
                    .await
                    .is_err());
                if approve {
                    assert!(matches!(effect, journal::DecisionEffect::Apply { .. }));
                    journal::complete_acceptance(dir.path(), &a.id, &reply.id.to_hex(), &did())
                        .await
                        .unwrap();
                } else {
                    assert!(matches!(effect, journal::DecisionEffect::Recorded));
                }
                assert!(matches!(
                    journal::receive_decision(dir.path(), &reply).await.unwrap(),
                    journal::DecisionEffect::Recorded
                ));
                assert_eq!(
                    row_state(dir.path(), &a.id).await,
                    Some(if approve {
                        PendingState::Approved
                    } else {
                        PendingState::Rejected
                    })
                );
            }
            assert_eq!(row_state(dir.path(), &b.id).await, Some(PendingState::Sent));
            no_membership(dir.path()).await;
        }
    }
}

#[tokio::test]
async fn signed_decision_roles_reject_wrong_actor_without_consuming_valid_control() {
    for inbound_case in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let local = keys("11");
        let remote = keys("22");
        identity(dir.path(), &local).await;
        let (row, proof) = if inbound_case {
            inbound(dir.path(), &local, &remote).await
        } else {
            outbound(dir.path(), &remote).await
        };
        let expected = if inbound_case {
            PendingState::Pending
        } else {
            PendingState::Sent
        };
        let correct = if inbound_case {
            PeerDecision::Cancel { reason: None }
        } else {
            PeerDecision::Reject { reason: None }
        };
        let wrong_direction = if inbound_case {
            PeerDecision::Reject { reason: None }
        } else {
            PeerDecision::Cancel { reason: None }
        };
        for bad in [
            decision(&remote, &local, &proof, wrong_direction),
            decision(&keys("55"), &local, &proof, correct.clone()),
            decision(&remote, &keys("66"), &proof, correct.clone()),
        ] {
            bad.verify().unwrap(); // valid signatures; rejection is authority, not broken signing
            assert!(journal::receive_decision(dir.path(), &bad).await.is_err());
            assert_eq!(row_state(dir.path(), &row.id).await, Some(expected.clone()));
            no_membership(dir.path()).await;
        }
        let good = decision(&remote, &local, &proof, correct);
        assert!(matches!(
            journal::receive_decision(dir.path(), &good).await.unwrap(),
            journal::DecisionEffect::Recorded
        ));
        assert_eq!(
            row_state(dir.path(), &row.id).await,
            if inbound_case {
                None
            } else {
                Some(PendingState::Rejected)
            }
        );
    }
}

async fn http_rpc(
    handler: &Arc<RpcHandler>,
    token: Option<&str>,
    csrf: Option<&str>,
    method: &str,
    params: Value,
) -> (hyper::StatusCode, Value) {
    let mut request = hyper::Request::builder().method("POST").uri("/rpc/v1");
    if let Some(token) = token {
        request = request.header("Cookie", format!("session={token}"));
    }
    if let Some(csrf) = csrf {
        request = request.header("X-CSRF-Token", csrf);
    }
    let response = handler
        .clone()
        .handle(
            request
                .body(hyper::Body::from(
                    json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
        .unwrap();
    (status, body)
}
async fn write_role(dir: &Path, role: crate::auth::UserRole) {
    // Valid session is generated by real SessionStore; no login/password bypass
    // is claimed. Synthetic on-disk role fixture matches actual AuthManager.
    let user = crate::auth::User {
        password_hash: "unused-session-fixture".into(),
        setup_complete: true,
        onboarding_complete: true,
        totp: None,
        role,
        login_signers: Vec::new(),
    };
    tokio::fs::write(dir.join("user.json"), serde_json::to_vec(&user).unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn rpc_auth_csrf_roles_precede_protected_mutations_with_valid_admin_read_control() {
    let dir = tempfile::tempdir().unwrap();
    let (handler, token) = handler(dir.path(), None).await;
    let (row, _) = inbound(dir.path(), &keys("11"), &keys("22")).await;
    let baseline = serde_json::to_value(pending::load_pending(dir.path()).await.unwrap()).unwrap();
    let csrf = crate::api::rpc::derive_csrf_token(&token).await.unwrap();
    for method in [
        "federation.approve-request",
        "federation.reject-request",
        "federation.cancel-request",
        "federation.remove-node",
        "federation.set-trust",
        "handshake.connect",
    ] {
        let params = json!({"id":row.id,"did":did(),"trust_level":"trusted","notify":true});
        write_role(dir.path(), crate::auth::UserRole::Admin).await;
        for session in [None, Some("not-a-session")] {
            let (status, _) =
                http_rpc(&handler, session, Some(&csrf), method, params.clone()).await;
            assert_eq!(status, hyper::StatusCode::UNAUTHORIZED, "{method}");
        }
        for bad_csrf in [None, Some("00"), Some("stale-token")] {
            let (status, body) =
                http_rpc(&handler, Some(&token), bad_csrf, method, params.clone()).await;
            assert_eq!(status, hyper::StatusCode::FORBIDDEN, "{method}");
            assert!(body.to_string().contains("CSRF"));
        }
        for role in [
            crate::auth::UserRole::Viewer,
            crate::auth::UserRole::AppUser,
        ] {
            write_role(dir.path(), role).await;
            let (status, body) =
                http_rpc(&handler, Some(&token), Some(&csrf), method, params.clone()).await;
            assert_eq!(status, hyper::StatusCode::FORBIDDEN, "{method}");
            // Handshake ingress requires a loaded administrator before the
            // general role matrix. Preserve the exact denial from that guard.
            let denial = if method == "handshake.connect" {
                "Forbidden: administrator credentials unavailable"
            } else {
                "Forbidden: insufficient permissions"
            };
            assert_eq!(body["error"]["message"], denial, "{method}: {body}");
        }
        assert_eq!(
            serde_json::to_value(pending::load_pending(dir.path()).await.unwrap()).unwrap(),
            baseline
        );
        assert!(journal::prepared_reply(dir.path(), &row.id)
            .await
            .unwrap()
            .is_none());
        no_membership(dir.path()).await;
        assert!(crate::federation::load_removed_dids(dir.path())
            .await
            .unwrap()
            .is_empty());
    }
    // Real HTTP/middleware positive controls, not dispatch() bypasses.
    for role in [crate::auth::UserRole::Admin, crate::auth::UserRole::Viewer] {
        write_role(dir.path(), role).await;
        let (status, body) = http_rpc(
            &handler,
            Some(&token),
            Some(&csrf),
            "federation.list-pending-requests",
            json!({}),
        )
        .await;
        assert_eq!(status, hyper::StatusCode::OK);
        assert!(body["error"].is_null());
        assert_eq!(body["result"]["requests"][0]["id"], row.id);
    }
}

#[tokio::test]
async fn explicit_removal_blocks_initial_manual_and_background_approval_without_erasing_history() {
    for prepared in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let relay = Relay::new(true).await;
        let (handler, token) = handler(dir.path(), Some(&relay.url)).await;
        let (row, _) = inbound(dir.path(), &keys("11"), &keys("22")).await;
        let saved_event = if prepared {
            Some(
                journal::local_decision(
                    dir.path(),
                    &row.id,
                    PeerDecision::Accept {
                        invite_code: encode_invite(&invite_payload(Some("observer"))),
                    },
                )
                .await
                .unwrap(),
            )
        } else {
            None
        };
        let peer = serde_json::from_value(json!({"did":did(),"pubkey":remote_pubkey(),
            "onion":format!("{}.onion","b".repeat(56)),"trust_level":"observer",
            "added_at":chrono::Utc::now().to_rfc3339()}))
        .unwrap();
        crate::federation::save_nodes(dir.path(), &[peer])
            .await
            .unwrap();
        write_role(dir.path(), crate::auth::UserRole::Admin).await;
        let csrf = crate::api::rpc::derive_csrf_token(&token).await.unwrap();
        let (status, body) = http_rpc(
            &handler,
            Some(&token),
            Some(&csrf),
            "federation.remove-node",
            json!({"did":did()}),
        )
        .await;
        assert_eq!(status, hyper::StatusCode::OK);
        assert!(body["error"].is_null());
        assert_eq!(body["result"]["removed"], true);
        assert!(crate::federation::load_removed_dids(dir.path())
            .await
            .unwrap()
            .contains(&did()));
        let before =
            serde_json::to_value(pending::load_pending(dir.path()).await.unwrap()).unwrap();
        let error = handler
            .handle_federation_approve_request(Some(json!({"id":row.id})))
            .await
            .expect_err("removed peer must refuse initial and prepared manual approval");
        assert_eq!(
            error.to_string(),
            "C01_APPROVAL_INELIGIBLE: generation, membership or removal changed"
        );
        handler.retry_peer_approval_replies().await.unwrap();
        assert!(relay.events().is_empty());
        assert_eq!(
            serde_json::to_value(pending::load_pending(dir.path()).await.unwrap()).unwrap(),
            before
        );
        let after = journal::prepared_reply(dir.path(), &row.id).await.unwrap();
        assert_eq!(
            serde_json::to_value(after).unwrap(),
            serde_json::to_value(saved_event).unwrap()
        );
        no_membership(dir.path()).await;
    }
}
