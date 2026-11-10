//! Protected protocol migration/activation guards; transport qualification remains separate.
use crate::federation::pending;
use std::sync::Arc;

#[path = "request_replay_tests.rs"]
mod request_replay_tests;

async fn protected_handler(dir: &std::path::Path) -> crate::api::rpc::RpcHandler {
    let mut config = crate::config::Config::default();
    config.data_dir = dir.into();
    config.nostr_relays.clear();
    config.nostr_tor_proxy = None;
    crate::api::rpc::RpcHandler::new(
        config,
        Arc::new(crate::state::StateManager::new()),
        Arc::new(crate::monitoring::MetricsStore::new()),
        crate::session::SessionStore::new_for_tests(dir.join("sessions.json")),
        None,
        None,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn protected_actions_refuse_unselected_policy_without_mutating_legacy_rows() {
    for operation in ["approve", "reject", "cancel", "retry"] {
        let dir = tempfile::tempdir().unwrap();
        let row = if operation == "cancel" {
            pending::insert_outbound(
                dir.path(),
                "22".repeat(32),
                String::new(),
                String::new(),
                None,
                None,
            )
            .await
            .unwrap()
        } else {
            pending::insert_inbound(
                dir.path(),
                "22".repeat(32),
                String::new(),
                "did:key:fixture".into(),
                None,
                None,
            )
            .await
            .unwrap()
            .unwrap()
        };
        let before = tokio::fs::read(dir.path().join("federation/pending_requests.json"))
            .await
            .unwrap();
        let handler = protected_handler(dir.path()).await;
        let params = Some(serde_json::json!({"id": row.id, "notify": true}));
        let result = match operation {
            "approve" => handler.handle_federation_approve_request(params).await,
            "reject" => handler.handle_federation_reject_request(params).await,
            "cancel" => handler.handle_federation_cancel_request(params).await,
            _ => handler
                .retry_peer_approval_replies()
                .await
                .map(|_| serde_json::json!({})),
        };
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("C01_POLICY_PENDING"));
        assert_eq!(
            tokio::fs::read(dir.path().join("federation/pending_requests.json"))
                .await
                .unwrap(),
            before
        );
        assert!(crate::federation::load_nodes(dir.path())
            .await
            .unwrap()
            .is_empty());
    }
}

#[tokio::test]
async fn federation_metrics_are_collected_values_or_unknown_never_placeholders() {
    for age in [None, Some(0), Some(181), Some(-120)] {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = crate::config::Config::default();
        config.data_dir = tmp.path().to_path_buf();
        let metrics = Arc::new(crate::monitoring::MetricsStore::new());
        if let Some(age) = age {
            metrics
                .push(
                    serde_json::from_value(serde_json::json!({
                        "timestamp": chrono::Utc::now().timestamp() - age,
                        "system": {"cpu_percent": 37.5, "mem_used_bytes": 200,
                            "mem_total_bytes": 800, "disk_used_bytes": 600,
                            "disk_total_bytes": 1000, "net_rx_bytes": 0, "net_tx_bytes": 0,
                            "load_avg_1": 0.0, "load_avg_5": 0.0, "load_avg_15": 0.0},
                        "containers": [], "rpc_latency_ms": 0.0, "ws_connections": 0
                    }))
                    .unwrap(),
                )
                .await;
        }
        let handler = crate::api::rpc::RpcHandler::new(
            config,
            Arc::new(crate::state::StateManager::new()),
            metrics,
            crate::session::SessionStore::new_for_tests(tmp.path().join("sessions.json")),
            None,
            None,
        )
        .await
        .unwrap();
        let snapshot = handler.handle_federation_get_state().await.unwrap();
        if age == Some(0) {
            assert_eq!(snapshot["cpu_usage_percent"], 37.5);
            assert_eq!(snapshot["mem_used_bytes"], 200);
            assert_eq!(snapshot["disk_total_bytes"], 1000);
        } else {
            for field in [
                "cpu_usage_percent",
                "mem_used_bytes",
                "mem_total_bytes",
                "disk_used_bytes",
                "disk_total_bytes",
            ] {
                assert!(
                    snapshot.get(field).is_none_or(|v| v.is_null()),
                    "{age:?}: {field}"
                );
            }
        }
        let peer = serde_json::from_value(serde_json::json!({
            "did": "did:key:test", "pubkey": "11".repeat(32), "onion": "test.onion",
            "trust_level": "trusted", "added_at": chrono::Utc::now().to_rfc3339(),
            "last_state": snapshot
        }))
        .unwrap();
        crate::federation::save_nodes(tmp.path(), &[peer])
            .await
            .unwrap();
        let fleet = handler.handle_telemetry_fleet_status().await.unwrap();
        let report = &fleet["nodes"][0];
        if age == Some(0) {
            assert_eq!(report["cpu_pct"], 38.0);
            assert_eq!(report["mem_pct"], 25.0);
            assert_eq!(report["disk_pct"], 60.0);
        } else {
            for field in ["cpu_pct", "mem_pct", "disk_pct"] {
                assert!(report[field].is_null(), "{age:?}: {field}");
            }
        }
    }
}

#[test]
fn protected_refusals_survive_existing_rpc_sanitizer_without_transport_retry_words() {
    // Must execute under the separately admitted backend runner. The offline
    // recovery tripwire does not count as execution of this production function.
    for message in [
        crate::nostr_handshake::MIGRATION_REQUIRED,
        crate::nostr_handshake::POLICY_PENDING,
    ] {
        assert_eq!(
            crate::api::rpc::middleware::sanitize_error_message(message),
            message
        );
        assert!(message.is_ascii() && message.len() <= 200);
        let lower = message.to_ascii_lowercase();
        for trigger in ["502", "503", "bad gateway", "fetch", "network"] {
            assert!(!lower.contains(trigger));
        }
    }
}

/// Existing identity-free send APIs cannot silently downgrade a protected node.
#[tokio::test]
async fn legacy_senders_get_explicit_migration_refusal_before_transport() {
    let dir = tempfile::tempdir().unwrap();
    let peer = "22".repeat(32);
    let relays = Vec::new();
    let results = [
        crate::nostr_handshake::send_peer_request(
            dir.path(),
            &peer,
            "did:key:fixture",
            "legacy",
            None,
            None,
            &relays,
            None,
        )
        .await,
        crate::nostr_handshake::send_peer_invite(dir.path(), &peer, "fixture", &relays, None).await,
        crate::nostr_handshake::send_peer_reject(dir.path(), &peer, None, &relays, None).await,
        crate::nostr_handshake::send_peer_cancel(dir.path(), &peer, None, &relays, None).await,
    ];
    for result in results {
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("C01_MIGRATION_REQUIRED"));
    }
    assert!(crate::federation::load_nodes(dir.path())
        .await
        .unwrap()
        .is_empty());
}

// C01 restored positive controls: UNRUN until admitted isolated backend run.
#[path = "positive_regression_tests.rs"]
mod positive_regression_tests;

#[tokio::test]
async fn local_legacy_rejection_needs_no_protected_activation_and_retains_history() {
    let dir = tempfile::tempdir().unwrap();
    let row = pending::insert_inbound(
        dir.path(),
        "22".repeat(32),
        String::new(),
        "did:key:fixture".into(),
        None,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    let handler = protected_handler(dir.path()).await;
    for _ in 0..2 {
        let result = handler
            .handle_federation_reject_request(Some(serde_json::json!({"id":row.id})))
            .await
            .unwrap();
        assert_eq!(result["rejected"], true);
        assert_eq!(result["notified"], false);
        assert_eq!(result["delivery_pending"], false);
    }
    let retained = pending::find_by_id(dir.path(), &row.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(retained.state, pending::PendingState::Rejected);
    assert_eq!(retained.from_nostr_pubkey, row.from_nostr_pubkey);
    assert!(crate::federation::load_nodes(dir.path())
        .await
        .unwrap()
        .is_empty());
    assert!(!dir.path().join("identity").exists());
}

#[tokio::test]
async fn local_legacy_rejection_cannot_change_outbound_or_approved_requests() {
    let dir = tempfile::tempdir().unwrap();
    let row = pending::insert_outbound(
        dir.path(),
        "22".repeat(32),
        String::new(),
        String::new(),
        None,
        None,
    )
    .await
    .unwrap();
    let handler = protected_handler(dir.path()).await;
    assert!(handler
        .handle_federation_reject_request(Some(serde_json::json!({"id":row.id})))
        .await
        .is_err());
    assert_eq!(
        pending::find_by_id(dir.path(), &row.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        pending::PendingState::Sent
    );
    let inbound = pending::insert_inbound(
        dir.path(),
        "33".repeat(32),
        String::new(),
        "did:key:fixture".into(),
        None,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    pending::decide(dir.path(), &inbound.id, pending::PendingState::Approved)
        .await
        .unwrap();
    assert!(handler
        .handle_federation_reject_request(Some(serde_json::json!({"id":inbound.id})))
        .await
        .is_err());
    assert_eq!(
        pending::find_by_id(dir.path(), &inbound.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        pending::PendingState::Approved
    );
}
