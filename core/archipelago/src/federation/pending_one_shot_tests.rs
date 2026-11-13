//! Real journal/independent-process fixtures. Clock injection only REFUSES an
//! otherwise qualified sample; it never supplies time or positive authority.
use super::*;
use anyhow::Result;
use nostr_sdk::prelude::*;
use protected_owner::fixture as service;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use storage_bridge::{DeferredEffect, PreparationFault};

#[tokio::test]
async fn one_shot_requester_deferral_resumes_exact_decision_but_failure_or_restart_does_not() {
    for point in [
        PreparationFault::MembershipBeforeEffect,
        PreparationFault::MembershipAfterFloor,
    ] {
        for ending in ["success", "failure", "restart"] {
            let (dir, local, peer) = tests::fixture().await;
            let (row, proof) = prepare_outbound(dir.path(), tests::command("deferred", &peer))
                .await
                .unwrap();
            let decision = tests::decision(
                &peer,
                &local,
                proof.clone(),
                PeerDecision::Accept {
                    invite_code: "fixture".into(),
                },
            );
            assert!(matches!(
                receive_decision(dir.path(), &decision).await.unwrap(),
                DecisionEffect::Apply { .. }
            ));
            let calls = Arc::new(AtomicUsize::new(0));
            service::stop_after(dir.path(), point).await.unwrap();
            let count = calls.clone();
            let error = protected_owner::at_final_membership(
                dir.path(),
                proof.id.to_hex(),
                decision.id.to_hex(),
                move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await
            .unwrap_err();
            assert!(error.is::<DeferredEffect>(), "{error:#}");
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            assert!(recovery_required(dir.path()).await.unwrap().is_empty());
            if ending == "restart" {
                service::restart(dir.path()).await.unwrap();
                assert_eq!(recovery_required(dir.path()).await.unwrap(), vec![row.id]);
                assert!(receive_decision(dir.path(), &decision)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("RECOVERY_REQUIRED"));
                continue;
            }
            let DecisionEffect::Apply {
                row: resumed,
                invite_code,
            } = receive_decision(dir.path(), &decision).await.unwrap()
            else {
                panic!("same live owner must resume the deferred acceptance")
            };
            assert_eq!(resumed.id, row.id);
            assert_eq!(invite_code, "fixture");
            let count = calls.clone();
            let result = protected_owner::at_final_membership(
                dir.path(),
                proof.id.to_hex(),
                decision.id.to_hex(),
                move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    anyhow::ensure!(ending != "failure", "effect outcome uncertain");
                    Ok(())
                },
            )
            .await;
            assert_eq!(result.is_ok(), ending == "success");
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert_eq!(recovery_required(dir.path()).await.unwrap(), vec![row.id]);
            assert!(receive_decision(dir.path(), &decision).await.is_err());
            let count = calls.clone();
            assert!(protected_owner::at_final_membership(
                dir.path(),
                proof.id.to_hex(),
                decision.id.to_hex(),
                move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            )
            .await
            .is_err());
            assert_eq!(calls.load(Ordering::SeqCst), 1);
        }
    }
}

async fn inbound_fixture() -> (
    tempfile::TempDir,
    PendingPeerRequest,
    Event,
    crate::identity::NodeIdentity,
    MintInput,
) {
    let (dir, local, peer) = tests::fixture().await;
    let native =
        crate::identity::NodeIdentity::load_or_create(&dir.path().join("fixture-peer-identity"))
            .await
            .unwrap();
    let mut request = tests::command("inbound-one-shot", &local).payload;
    request.from_did = native.did_key().unwrap();
    let proof = nostr_handshake::prepare_with_keys(
        &peer,
        &local.public_key(),
        &HandshakeMessage::CorrelatedRequest {
            request,
            command: None,
        },
    )
    .unwrap();
    let row = receive_request(dir.path(), &proof).await.unwrap().unwrap();
    let pubkey = "44".repeat(32);
    let input = MintInput {
        did: crate::identity::did_key_from_pubkey_hex(&pubkey).unwrap(),
        pubkey,
        onion: format!("{}.onion", "b".repeat(56)),
        fips_npub: None,
    };
    (dir, row, proof, native, input)
}
async fn mint(dir: &Path, row: &str, input: MintInput) -> anyhow::Result<String> {
    let guard = Arc::new(outbound_decision_guard().await);
    protected_owner::mint_invitation(dir, row.to_owned(), input, guard).await
}

#[tokio::test]
async fn one_shot_mint_deferral_preserves_claim_only_in_same_live_owner() {
    for point in [
        PreparationFault::MintBeforeEffect,
        PreparationFault::MintAfterFloor,
    ] {
        for restart in [false, true] {
            let (dir, row, _, _, input) = inbound_fixture().await;
            service::stop_after(dir.path(), point).await.unwrap();
            let error = mint(dir.path(), &row.id, input.clone()).await.unwrap_err();
            assert!(error.is::<DeferredEffect>(), "{error:#}");
            let file = load_pending_file(dir.path()).await.unwrap();
            let claim = file.protected[0].mint.as_ref().unwrap();
            assert!(claim.attempted);
            assert!(claim.code.is_none());
            if restart {
                service::restart(dir.path()).await.unwrap();
                assert!(mint(dir.path(), &row.id, input)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("MINT_RECOVERY_REQUIRED"));
            } else {
                let code = mint(dir.path(), &row.id, input.clone()).await.unwrap();
                assert_eq!(mint(dir.path(), &row.id, input).await.unwrap(), code);
                assert_eq!(
                    load_pending_file(dir.path()).await.unwrap().protected[0]
                        .mint
                        .as_ref()
                        .unwrap()
                        .code
                        .as_ref(),
                    Some(&code)
                );
            }
        }
    }
}

#[tokio::test]
async fn one_shot_approver_deferral_resumes_endpoint_but_not_after_effect_or_restart() {
    for point in [
        PreparationFault::ApproverBeforeEffect,
        PreparationFault::ApproverAfterFloor,
    ] {
        for ending in ["success", "failure", "restart"] {
            let (dir, row, proof, native, input) = inbound_fixture().await;
            let code = mint(dir.path(), &row.id, input).await.unwrap();
            let decision = local_decision(
                dir.path(),
                &row.id,
                PeerDecision::Accept {
                    invite_code: code.clone(),
                },
            )
            .await
            .unwrap();
            let mut endpoint = crate::federation::correlated_membership::Endpoint {
                request_id: proof.id.to_hex(),
                decision_id: decision.id.to_hex(),
                did: native.did_key().unwrap(),
                pubkey: native.pubkey_hex(),
                onion: format!("{}.onion", "a".repeat(56)),
                token: crate::federation::parse_invite(&code).unwrap().token,
                signature: String::new(),
            };
            endpoint.signature = native.sign(&endpoint.signing_bytes().unwrap());
            let calls = Arc::new(AtomicUsize::new(0));
            service::stop_after(dir.path(), point).await.unwrap();
            let count = calls.clone();
            let error = protected_owner::effects::approver_membership(
                dir.path(),
                endpoint.clone(),
                move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await
            .unwrap_err();
            assert!(error.is::<DeferredEffect>(), "{error:#}");
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            if ending == "restart" {
                service::restart(dir.path()).await.unwrap();
            }
            let count = calls.clone();
            let result = protected_owner::effects::approver_membership(
                dir.path(),
                endpoint.clone(),
                move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    anyhow::ensure!(ending != "failure", "effect outcome uncertain");
                    Ok(())
                },
            )
            .await;
            assert_eq!(result.is_ok(), ending == "success");
            let expected = usize::from(ending != "restart");
            assert_eq!(calls.load(Ordering::SeqCst), expected);
            let count = calls.clone();
            assert!(protected_owner::effects::approver_membership(
                dir.path(),
                endpoint,
                move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            )
            .await
            .is_err());
            assert_eq!(calls.load(Ordering::SeqCst), expected);
        }
    }
}
