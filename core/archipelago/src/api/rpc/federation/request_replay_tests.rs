//! Admission gate across handler recreation; signed replay is exercised in the
//! production-store correlation_tests.rs sources. Neither suite has run here.
use super::*;

#[tokio::test]
async fn migration_and_policy_status_survive_handler_recreation_without_membership() {
    for legacy in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let before = if legacy {
            pending::insert_inbound(
                dir.path(),
                "22".repeat(32),
                String::new(),
                "did:key:legacy".into(),
                None,
                None,
            )
            .await
            .unwrap();
            Some(
                tokio::fs::read(dir.path().join("federation/pending_requests.json"))
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        tokio::fs::write(
            dir.path()
                .join(crate::nostr_handshake::DISCOVERY_STATE_FILE),
            br#"{"enabled":true}"#,
        )
        .await
        .unwrap();
        for _ in 0..2 {
            let handler = protected_handler(dir.path()).await;
            let status = handler
                .handle_federation_list_pending_requests()
                .await
                .unwrap();
            assert_eq!(status["protocol"]["migration_required"], true);
            assert_eq!(status["protocol"]["status"], "activation-blocked");
            let error = handler
                .handle_handshake_poll()
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("C01_POLICY_PENDING"));
            assert_eq!(
                pending::load_pending(dir.path()).await.unwrap().len(),
                usize::from(legacy)
            );
            if let Some(before) = &before {
                assert_eq!(
                    &tokio::fs::read(dir.path().join("federation/pending_requests.json"))
                        .await
                        .unwrap(),
                    before
                );
            }
            assert!(crate::federation::load_nodes(dir.path())
                .await
                .unwrap()
                .is_empty());
        }
    }
}
