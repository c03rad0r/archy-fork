//! ALL Rust tests UNRUN (source-only scope); lane145 additions authored before its implementation.

#[cfg(not(target_arch = "wasm32"))]
async fn unconnected_owner_fixture(urls: &[&str]) -> (Client, HandshakeSnapshot) {
    let strings: Vec<String> = urls.iter().map(|url| (*url).to_owned()).collect();
    let plan = HandshakeSnapshot::new(&strings).unwrap();
    let gate = IdentityTransport::default();
    let transport = gate.begin().unwrap();
    let client = build_handshake_snapshot_client(None, transport).unwrap();
    for url in &plan.relays {
        assert!(client.add_relay(url.clone()).await.unwrap());
    }
    (client, plan)
}

#[cfg(not(target_arch = "wasm32"))]
#[tokio::test]
async fn exact_complete_set_is_owned_before_any_connection() {
    let (client, plan) =
        unconnected_owner_fixture(&["wss://one.example", "wss://two.example"]).await;
    let mut owner = HandshakeRelayOwners::default();
    assert_eq!(owner.prepare(&client, &plan.relays).await, Ok(()));
    assert_eq!(owner.relays.len(), plan.relays.len());
    for relay in &owner.relays {
        assert!(plan.relays.contains(relay.url()));
    }
    // No connection was started: this is ownership/fencing, NOT a handshake pass.
    assert_eq!(owner.shutdown().await, Ok(()));
    for relay in &owner.relays {
        assert!(!relay.enable_connection_task_ownership());
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[tokio::test]
async fn incomplete_frozen_set_never_becomes_owned_success() {
    let (client, _) = unconnected_owner_fixture(&["wss://one.example"]).await;
    let plan =
        HandshakeSnapshot::new(&["wss://one.example".into(), "wss://two.example".into()]).unwrap();
    let mut owner = HandshakeRelayOwners::default();
    assert_eq!(
        owner.prepare(&client, &plan.relays).await,
        Err(Failure::NotQuiescent)
    );
    assert_eq!(owner.shutdown().await, Err(Failure::NotQuiescent));
}

#[cfg(not(target_arch = "wasm32"))]
#[tokio::test]
async fn unexpected_pool_relay_is_retained_but_refused() {
    let (client, _) =
        unconnected_owner_fixture(&["wss://one.example", "wss://extra.example"]).await;
    let plan = HandshakeSnapshot::new(&["wss://one.example".into()]).unwrap();
    let mut owner = HandshakeRelayOwners::default();
    assert_eq!(
        owner.prepare(&client, &plan.relays).await,
        Err(Failure::NotQuiescent)
    );
    assert_eq!(owner.relays.len(), 2);
    assert_eq!(owner.shutdown().await, Err(Failure::NotQuiescent));
}

#[cfg(not(target_arch = "wasm32"))]
#[tokio::test]
async fn refused_opt_in_does_not_skip_other_relays_cleanup() {
    let (client, plan) =
        unconnected_owner_fixture(&["wss://one.example", "wss://two.example"]).await;
    let first = client.relay(plan.relays[0].clone()).await.unwrap();
    // Closing unowned state permanently prevents later ownership.
    assert!(first.shutdown_connection_task().await.is_err());
    let mut owner = HandshakeRelayOwners::default();
    assert_eq!(
        owner.prepare(&client, &plan.relays).await,
        Err(Failure::NotQuiescent)
    );
    assert_eq!(owner.shutdown().await, Err(Failure::NotQuiescent));
    for relay in &owner.relays {
        assert!(!relay.enable_connection_task_ownership());
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[tokio::test]
async fn unprepared_owner_cannot_join_empty_set_as_success() {
    assert_eq!(
        HandshakeRelayOwners::default().shutdown().await,
        Err(Failure::NotQuiescent)
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[tokio::test]
async fn real_connection_owner_join_does_not_erase_external_cancellation_barrier() {
    let (client, plan) = unconnected_owner_fixture(&["wss://one.example"]).await;
    let mut owner = HandshakeRelayOwners::default();
    owner.prepare(&client, &plan.relays).await.unwrap();
    let joins = owner.shutdown().await;
    assert_eq!(joins, Ok(()));
    assert_eq!(
        release_handshake_batch(
            Ok(()),
            Ok(()),
            joins.and_then(|_| require_sdk_task_join(None)),
            vec![7]
        ),
        Err(Failure::NotQuiescent)
    );
}
use super::*;
use crate::handshake_transport::{Failure, IdentityTransport};

#[test]
fn activation_remains_unconditionally_refused() {
    assert!(require_activation()
        .unwrap_err()
        .to_string()
        .contains("C01_POLICY_PENDING"));
}

#[test]
fn empty_frozen_relay_set_is_not_empty_success() {
    assert!(HandshakeSnapshot::new(&[]).is_err());
}

#[test]
fn normalized_duplicate_relays_are_refused_not_silently_removed() {
    assert!(
        HandshakeSnapshot::new(&["wss://relay.example".into(), "wss://relay.example/".into()])
            .is_err()
    );
}

#[test]
fn frozen_pairs_use_exact_sdk_relay_and_subscription_strings() {
    let plan = HandshakeSnapshot::new(&["wss://relay.example".into()]).unwrap();
    let gate = IdentityTransport::default();
    let transport = gate.begin().unwrap();
    plan.freeze(&transport).unwrap();
    // RelayUrl preserves the input's absent trailing slash in as_str().
    assert_eq!(plan.relays[0].as_str(), "wss://relay.example");
    assert_eq!(plan.subscription.as_str(), "c01-handshake-snapshot");
    assert_eq!(plan.freeze(&transport), Err(Failure::InvalidExpectations));
}

#[test]
fn oversized_configuration_is_rejected_before_owned_relay_parse() {
    assert!(HandshakeSnapshot::new(&vec!["wss://relay.example".into(); 51]).is_err());
    assert!(HandshakeSnapshot::new(&["x".repeat(32769)]).is_err());
}

#[test]
fn setup_success_must_cover_every_frozen_relay() {
    let plan =
        HandshakeSnapshot::new(&["wss://one.example".into(), "wss://two.example".into()]).unwrap();
    let mut output = nostr_sdk::pool::Output::<()>::default();
    output.success.insert(plan.relays[0].clone());
    let gate = IdentityTransport::default();
    let transport = gate.begin().unwrap();
    plan.freeze(&transport).unwrap();
    assert_eq!(
        plan.check_setup(&transport, &output),
        Err(Failure::SubscriptionRefused)
    );
    transport.seal();
    assert_eq!(transport.finish(), Err(Failure::SubscriptionRefused));
}

#[test]
fn failed_setup_entry_cannot_be_hidden_by_success_entry() {
    let plan = HandshakeSnapshot::new(&["wss://relay.example".into()]).unwrap();
    let mut output = nostr_sdk::pool::Output::<()>::default();
    output.success.insert(plan.relays[0].clone());
    output
        .failed
        .insert(plan.relays[0].clone(), "refused".into());
    let gate = IdentityTransport::default();
    let transport = gate.begin().unwrap();
    plan.freeze(&transport).unwrap();
    assert_eq!(
        plan.check_setup(&transport, &output),
        Err(Failure::SubscriptionRefused)
    );
}

#[test]
fn deadline_is_reported_for_missing_eose_without_shrinking_set() {
    let mut plan =
        HandshakeSnapshot::new(&["wss://one.example".into(), "wss://two.example".into()]).unwrap();
    let gate = IdentityTransport::default();
    let transport = gate.begin().unwrap();
    plan.freeze(&transport).unwrap();
    plan.eose[0] = true;
    plan.deadline_failed(&transport);
    assert_eq!(plan.relays.len(), 2);
    assert_eq!(transport.finish(), Err(Failure::Timeout));
}

#[test]
fn zero_counters_do_not_supply_missing_sdk_task_join_receipt() {
    assert_eq!(require_sdk_task_join(None), Err(Failure::NotQuiescent));
}

#[test]
fn failure_is_propagated_before_any_cursor_eligible_batch() {
    let original_cursor = 123u64;
    let mut cursor = original_cursor;
    let result = release_handshake_batch::<()>(Err(Failure::BroadcastLag), Ok(()), Ok(()), vec![]);
    if result.is_ok() {
        cursor = 456;
    }
    assert_eq!(result, Err(Failure::BroadcastLag));
    assert_eq!(cursor, original_cursor);
}

#[test]
fn unjoined_sdk_blocks_otherwise_successful_batch() {
    assert_eq!(
        release_handshake_batch::<()>(Ok(()), Ok(()), require_sdk_task_join(None), vec![]),
        Err(Failure::NotQuiescent)
    );
}

#[test]
fn cleanup_error_cannot_turn_collected_events_into_success() {
    assert_eq!(
        release_handshake_batch(Ok(()), Err(Failure::Undrained), Ok(()), vec![7]),
        Err(Failure::Undrained)
    );
}
