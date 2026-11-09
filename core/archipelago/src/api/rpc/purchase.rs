//! Owner RPC for permanent Cloud purchases. Registered app rentals use the
//! separate native installed-app context + opaque playback-handle dispatcher.
use super::RpcHandler;
use crate::{
    content_purchase::Journal,
    content_purchase_caller::{self as caller, PurchaseConsent, PurchaseTransport, ReadyPurchase},
    content_purchase_transport::FipsPurchaseTransport,
};
use anyhow::{Context, Result};
use serde::Deserialize;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PurchaseParams {
    onion: String,
    content_id: String,
    filename: Option<String>,
    max_wallet_debit: u64,
    consent: Option<PurchaseConsent>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelParams {
    onion: String,
    operation_id: String,
}
impl RpcHandler {
    pub(super) async fn handle_native_rental_inspect(
        &self,
        input: Option<serde_json::Value>,
        session: &Option<String>,
    ) -> Result<serde_json::Value> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Inspect {
            publication: crate::native_rental_checkout::Publication,
        }
        let params: Inspect = serde_json::from_value(input.context("Missing signed rental")?)?;
        self.playback_context(session).await?;
        let expected = params.publication.selection("cashu")?;
        let identity =
            crate::identity::NodeIdentity::load_existing(&self.config.data_dir.join("identity"))
                .await?;
        let buyer = identity.did_key()?;
        if buyer == expected.seller_did {
            return Ok(serde_json::json!({"state":"owner"}));
        }
        let original = {
            let Some(journal) = Journal::inspect(&self.config.data_dir).await? else {
                return Ok(serde_json::json!({"state":"none"}));
            };
            let records = journal
                .find_buyers(&buyer, &expected.seller_did, &expected.content_id)
                .await?;
            let live: Vec<_> = records
                .iter()
                .filter(|r| {
                    !matches!(
                        r.phase,
                        crate::content_purchase::BuyerPhase::Delivered
                            | crate::content_purchase::BuyerPhase::Cancelled
                    )
                })
                .collect();
            let record = if live.len() == 1 {
                live[0]
            } else if live.is_empty() && records.len() == 1 {
                &records[0]
            } else if records.is_empty() {
                return Ok(serde_json::json!({"state":"none"}));
            } else {
                return Ok(serde_json::json!({"state":"recovery"}));
            };
            let Some(_) = record.receipt() else {
                return Ok(
                    serde_json::json!({"state":"recovery","operation_id":record.contract.id}),
                );
            };
            let (receipt, _) = journal
                .original_settled_rental(&record.contract, &params.publication)
                .await?;
            (record.contract.clone(), receipt.capability)
        };
        let onion = crate::content_purchase_transport::seller_onion_for_did(
            &self.config.data_dir,
            &expected.seller_did,
        )
        .await?;
        let transport = FipsPurchaseTransport::load(self.config.data_dir.clone(), onion).await?;
        let mut result = tokio::time::timeout(
            std::time::Duration::from_secs(25),
            transport.inspect_rental_window(&original.0, &original.1, expected.viewing_seconds),
        )
        .await??;
        result["operation_id"] = original.0.id.into();
        Ok(result)
    }

    pub(super) async fn handle_content_purchase(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params: PurchaseParams =
            serde_json::from_value(params.context("Missing purchase parameters")?)?;
        anyhow::ensure!(
            !params.content_id.starts_with("registered_"),
            "Registered rentals require the native app purchase context"
        );
        let transport =
            FipsPurchaseTransport::load(self.config.data_dir.clone(), params.onion.clone()).await?;
        let identity =
            crate::identity::NodeIdentity::load_existing(&self.config.data_dir.join("identity"))
                .await?;
        let buyer = identity.did_key()?;
        let _rail = crate::content_payment_admission::lock(
            &self.config.data_dir,
            &buyer,
            transport.seller_did(),
            &params.content_id,
        )
        .await?;
        self.ensure_onchain_allows_other_rail(&buyer, transport.seller_did(), &params.content_id)
            .await?;
        self.ensure_invoice_allows_other_rail(&buyer, transport.seller_did(), &params.content_id)
            .await?;

        let result = caller::purchase(
            &self.config.data_dir,
            &buyer,
            &params.content_id,
            params.filename.as_deref(),
            params.max_wallet_debit,
            params.consent.as_ref(),
            &transport,
        )
        .await?;
        match result {
            ReadyPurchase::Preparing { .. } => {
                anyhow::bail!("Ordinary purchase cannot prepare a timed rental")
            }
            ReadyPurchase::AwaitingConfirmation {
                operation_id,
                envelope_sha256,
                gross_token_sats,
                seller_net_sats,
                wallet_debit_sats,
                expires_at,
                network,
                mint_url,
            } => Ok(
                serde_json::json!({"state":"confirmation_required","operation_id":operation_id,
                    "envelope_sha256":envelope_sha256,"gross_token_sats":gross_token_sats,
                    "seller_net_sats":seller_net_sats,"wallet_debit_sats":wallet_debit_sats,"expires_at":expires_at,"network":network,"mint_url":mint_url}),
            ),
            ReadyPurchase::Cancelled { operation_id } => {
                Ok(serde_json::json!({"state":"cancelled_unspent","operation_id":operation_id}))
            }
            ReadyPurchase::Cached { content_id, .. } => Ok(
                serde_json::json!({"state":"delivered","owned":true,"owned_content_id":content_id}),
            ),
            ReadyPurchase::Entitlement { contract, receipt } => {
                let item = crate::content_purchase_download::cache(
                    &self.config.data_dir,
                    &params.onion,
                    &contract,
                    &receipt,
                )
                .await?;
                Ok(
                    serde_json::json!({"state":"delivered","owned":true,"operation_id":contract.id,
                    "owned_content_id":item.content_id,"mime_type":item.mime_type,"size_bytes":item.size_bytes}),
                )
            }
        }
    }
    pub(super) async fn handle_content_cancel_purchase(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params: CancelParams =
            serde_json::from_value(params.context("Missing cancellation parameters")?)?;
        let transport =
            FipsPurchaseTransport::load(self.config.data_dir.clone(), params.onion).await?;
        let identity =
            crate::identity::NodeIdentity::load_existing(&self.config.data_dir.join("identity"))
                .await?;
        let (envelope, plan) = {
            let journal = Journal::open(&self.config.data_dir).await?;
            let record = journal
                .buyer(&params.operation_id)
                .await?
                .context("Original purchase not found")?;
            anyhow::ensure!(
                record.contract.buyer_did == identity.did_key()?
                    && record.contract.seller_did == transport.seller_did(),
                "Cancellation purchase binding changed"
            );
            (
                journal
                    .protocol_envelope("buyer", &params.operation_id)
                    .await?
                    .context("Original payment shape missing")?,
                journal
                    .buyer_plan(&params.operation_id)
                    .await?
                    .context("Original wallet plan missing")?,
            )
        };
        caller::cancel_purchase(&self.config.data_dir, &envelope, &plan, &transport).await?;
        Ok(serde_json::json!({"state":"cancelled_unspent","operation_id":params.operation_id}))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RentalParams {
    publication: Option<crate::native_rental_checkout::Publication>,
    payment_method: Option<String>,
    fee_limit_sats: Option<u64>,
    #[serde(default)]
    retry_preparation: bool,
    #[serde(default)]
    renew_expired: bool,
    seller_did: String,
    content_id: String,
    expected_sha256: String,
    expected_price_sats: u64,
    expected_viewing_seconds: u64,
    max_wallet_debit: u64,
    consent: Option<PurchaseConsent>,
}

#[cfg(test)]
mod native_checkout_tests {
    use super::*;
    use std::{path::Path, sync::Arc};

    const PASSWORD: &str = "rental-fixture-password";

    async fn checkout_handler(
        root: &Path,
        sessions: &crate::session::SessionStore,
    ) -> Arc<RpcHandler> {
        let mut config = crate::config::Config::default();
        config.data_dir = root.into();
        Arc::new(
            RpcHandler::new(
                config,
                Arc::new(crate::state::StateManager::new()),
                Arc::new(crate::monitoring::MetricsStore::new()),
                sessions.clone(),
                None,
                None,
            )
            .await
            .unwrap(),
        )
    }

    async fn dispatch_with_fresh_proof(
        handler: &Arc<RpcHandler>,
        method: &str,
        mut params: serde_json::Value,
        session: &Option<String>,
    ) -> Result<serde_json::Value> {
        let grant = handler
            .dispatch(
                "auth.reauthenticate",
                Some(serde_json::json!({
                    "method": method, "params": params.clone(), "password": PASSWORD
                })),
                session,
            )
            .await
            .expect("real password proof must authorize this exact fixture request");
        assert!(grant["reauth_token"].as_str().is_some());
        params["reauth_token"] = grant["reauth_token"].clone();
        // Keep the central authorization dispatcher in the exercised path.
        let result = handler.dispatch(method, Some(params), session).await;
        if let Err(error) = &result {
            assert!(
                !error.to_string().starts_with("Requires fresh"),
                "fixture proof did not reach the rental gate: {method}: {error}"
            );
        }
        result
    }

    #[tokio::test]
    async fn unsigned_checkout_and_self_rental_refuse_before_peer_or_payment_journals() {
        let root = tempfile::tempdir().unwrap();
        let identity = crate::identity::NodeIdentity::load_or_create(&root.path().join("identity"))
            .await
            .unwrap();
        let sessions =
            crate::session::SessionStore::new_for_tests(root.path().join("sessions.json"));
        let handler = checkout_handler(root.path(), &sessions).await;
        handler.auth_manager.setup_user(PASSWORD).await.unwrap();
        let session = Some(sessions.create().await);
        let params = serde_json::json!({"seller_did":identity.did_key().unwrap(),
            "content_id":"registered_fixture", "expected_sha256":"ab".repeat(32),
            "expected_price_sats":8,"expected_viewing_seconds":3600,"max_wallet_debit":8});
        // Neither an anonymous caller nor a logged-in session without fresh
        // proof may reach either payment-capable rental entrypoint.
        for method in ["content.rental-purchase", "content.native-rental-checkout"] {
            for caller in [None, session.clone()] {
                let error = handler
                    .dispatch(method, Some(params.clone()), &caller)
                    .await
                    .unwrap_err();
                assert!(
                    error.to_string().starts_with("Requires fresh"),
                    "{method}: {error}"
                );
            }
        }
        let missing = dispatch_with_fresh_proof(
            &handler,
            "content.native-rental-checkout",
            params.clone(),
            &session,
        )
        .await
        .unwrap_err();
        assert!(missing
            .to_string()
            .contains("Signed rental publication required"));
        let owner = dispatch_with_fresh_proof(
            &handler,
            "content.rental-purchase",
            params.clone(),
            &session,
        )
        .await
        .unwrap_err();
        assert!(owner.to_string().contains("Owner preview required"));
        // Use separate handler lifetimes for the independent phases, retaining
        // account/session/data while staying within the unchanged five-proof
        // budget. No limiter state or authorization policy is modified.
        drop(handler);
        let handler = checkout_handler(root.path(), &sessions).await;
        // Actual legacy dispatch, distinct seller, and unknown consent must
        // all refuse omission before peer lookup, wallet planning or journals.
        let mut foreign = params;
        foreign["seller_did"] = crate::identity::did_key_from_pubkey_hex(&"02".repeat(32))
            .unwrap()
            .into();
        for method in ["content.rental-purchase", "content.native-rental-checkout"] {
            for consent in [
                serde_json::Value::Null,
                serde_json::json!({
                    "operation_id":uuid::Uuid::new_v4().to_string(),
                    "envelope_sha256":"ab".repeat(32),"wallet_debit_sats":8
                }),
            ] {
                foreign["consent"] = consent;
                let error = dispatch_with_fresh_proof(&handler, method, foreign.clone(), &session)
                    .await
                    .unwrap_err();
                assert!(
                    error
                        .to_string()
                        .contains("Signed rental publication required"),
                    "{method}: {error}"
                );
            }
        }
        assert!(!root.path().join("content-purchases").exists());
        // An original publication remains binding after restart. Its presence
        // cannot turn an omitted-publication/unknown-consent request into a new
        // attempt. No transport or wallet fixture is needed to pass this gate.
        let terms = serde_json::json!({"nodeDid":foreign["seller_did"],"contentId":"registered_fixture",
            "sha256":"ab".repeat(32),"priceSats":8,"viewingSeconds":3600,"paymentMethods":["cashu"]});
        let tags = [
            ("d", "project".to_owned()),
            ("title", "Fixture".to_owned()),
            ("protocol", "archipelago-rental-v1".to_owned()),
            ("t", "archipelago-rental-v1".to_owned()),
            ("rental", terms.to_string()),
            ("expiration", "2000".to_owned()),
        ]
        .into_iter()
        .map(|(k, v)| nostr_sdk::Tag::parse(vec![k.to_owned(), v]).unwrap());
        let event = nostr_sdk::EventBuilder::new(nostr_sdk::Kind::Custom(34235), "fixture")
            .tags(tags)
            .custom_created_at(nostr_sdk::Timestamp::from(1000u64))
            .sign_with_keys(&nostr_sdk::Keys::generate())
            .unwrap();
        let publication: crate::native_rental_checkout::Publication =
            serde_json::from_value(serde_json::to_value(event).unwrap()).unwrap();
        let original_id = uuid::Uuid::new_v4().to_string();
        {
            let journal = Journal::open(root.path()).await.unwrap();
            journal
                .retain_rental_publication(&original_id, &publication)
                .await
                .unwrap();
        }
        drop(handler);
        let handler = checkout_handler(root.path(), &sessions).await;
        foreign["consent"]["operation_id"] = original_id.clone().into();
        let error = dispatch_with_fresh_proof(
            &handler,
            "content.rental-purchase",
            foreign.clone(),
            &session,
        )
        .await
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("Signed rental publication required"));
        foreign["publication"] = serde_json::to_value(&publication).unwrap();
        foreign["publication"]["content"] = "tampered".into();
        assert!(dispatch_with_fresh_proof(
            &handler,
            "content.rental-purchase",
            foreign.clone(),
            &session,
        )
        .await
        .is_err());
        let journal = Journal::open(root.path()).await.unwrap();
        journal
            .check_rental_publication(&original_id, &publication)
            .await
            .unwrap();
        assert!(journal
            .find_buyers(
                &identity.did_key().unwrap(),
                foreign["seller_did"].as_str().unwrap(),
                "registered_fixture"
            )
            .await
            .unwrap()
            .is_empty());
        assert!(!root.path().join("wallet/ecash.json").exists());
        assert!(!root.path().join("wallet/send-operations").exists());
    }
}
impl RpcHandler {
    pub(super) async fn handle_native_rental_checkout(
        &self,
        input: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let value = input.context("Missing signed rental checkout")?;
        let params: RentalParams = serde_json::from_value(value.clone())?;
        anyhow::ensure!(
            params.publication.is_some(),
            "Signed rental publication required"
        );
        if params.payment_method.as_deref() == Some("lightning") {
            anyhow::ensure!(
                !params.renew_expired,
                "Recover the original Lightning rental; renewal is not offered"
            );
            let publication = params.publication.unwrap();
            let selected = publication.selection("lightning")?;
            anyhow::ensure!(
                selected.seller_did == params.seller_did
                    && selected.content_id == params.content_id
                    && selected.sha256 == params.expected_sha256
                    && selected.price_sats == params.expected_price_sats
                    && selected.viewing_seconds == params.expected_viewing_seconds,
                "Signed rental selection changed"
            );
            return self
                .handle_native_lightning_checkout(
                    publication,
                    params
                        .fee_limit_sats
                        .context("Choose an explicit routing fee limit")?,
                    params.max_wallet_debit,
                    params.consent,
                )
                .await;
        }
        anyhow::ensure!(
            params
                .payment_method
                .as_deref()
                .is_none_or(|method| method == "cashu")
                && params.fee_limit_sats.is_none(),
            "Not offered"
        );
        self.handle_content_rental_purchase(Some(value)).await
    }

    pub(super) async fn handle_content_rental_purchase(
        &self,
        input: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params: RentalParams =
            serde_json::from_value(input.context("Missing rental purchase terms")?)?;
        anyhow::ensure!(
            params.content_id.starts_with("registered_")
                && params.expected_price_sats > 0
                && (1..=31_536_000).contains(&params.expected_viewing_seconds)
                && params.expected_sha256.len() == 64
                && params
                    .expected_sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "Invalid published rental terms"
        );
        let identity =
            crate::identity::NodeIdentity::load_existing(&self.config.data_dir.join("identity"))
                .await?;
        let buyer = identity.did_key()?;
        anyhow::ensure!(
            buyer != params.seller_did,
            "Owner preview required; no rental payment started"
        );
        let expected = caller::ExpectedRental {
            publication: params.publication,
            seller_did: params.seller_did,
            content_id: params.content_id.clone(),
            sha256: params.expected_sha256,
            price_sats: params.expected_price_sats,
            viewing_seconds: params.expected_viewing_seconds,
        };
        // This dispatched legacy RPC is also a creation entrypoint. Omitting
        // publication must not bypass either signature or retained binding.
        expected
            .publication
            .as_ref()
            .context("Signed rental publication required")?
            .verify(&expected)?;
        // Node DID is the native principal. The app's authenticated owner API
        // guards creator preview; a Nostr key is not an Ed25519 node key.
        let onion = crate::content_purchase_transport::seller_onion_for_did(
            &self.config.data_dir,
            &expected.seller_did,
        )
        .await?;
        let transport = FipsPurchaseTransport::load(self.config.data_dir.clone(), onion.clone())
            .await?
            .retry_preparation(params.retry_preparation)
            .expected_rental(expected.clone());
        // Hold the same outer admission lock as every other payment rail,
        // including quote recovery and delayed consent callbacks. Check journals
        // only after locking so an in-flight alternate rail cannot be missed.
        let _rail = crate::content_payment_admission::lock(
            &self.config.data_dir,
            &buyer,
            transport.seller_did(),
            &params.content_id,
        )
        .await?;
        self.ensure_onchain_allows_other_rail(&buyer, transport.seller_did(), &params.content_id)
            .await?;
        self.ensure_invoice_allows_other_rail(&buyer, transport.seller_did(), &params.content_id)
            .await?;
        let (state, _) = self.state_manager.get_snapshot().await;
        let data = self.config.data_dir.clone();
        tokio::task::spawn_blocking(move || {
            crate::container::registration_pin::installed_context(&data, &identity, &state)
        })
        .await??;
        if params.renew_expired {
            let journal = Journal::open(&self.config.data_dir).await?;
            let matching = journal
                .find_buyers(&buyer, transport.seller_did(), &params.content_id)
                .await?;
            let settled: Vec<_> = matching
                .into_iter()
                .filter(|record| record.phase == crate::content_purchase::BuyerPhase::ReceiptSaved)
                .collect();
            anyhow::ensure!(
                settled.len() <= 1,
                "Multiple original rentals require recovery"
            );
            if let Some(record) = settled.into_iter().next() {
                // Explicit renewal first reconciles only the original paid
                // lease. Missing historical publication is never backfilled,
                // and normal new-spend admission stays strict. Authenticated
                // original expiry below must succeed before retiring this lease.
                let publication = expected
                    .publication
                    .as_ref()
                    .context("Signed rental publication required")?;
                let (receipt, original_duration) = journal
                    .original_settled_rental(&record.contract, publication)
                    .await?;
                let capability = receipt.capability;
                let (started, expires) = transport
                    .expired_rental_window(&record.contract, &capability, original_duration)
                    .await?;
                journal
                    .record_rental_expiry(
                        &record.contract,
                        started,
                        expires,
                        original_duration,
                        u64::try_from(chrono::Utc::now().timestamp()).unwrap_or(0),
                    )
                    .await?;
            }
        }
        match caller::purchase_bound(
            &self.config.data_dir,
            &buyer,
            &params.content_id,
            None,
            params.max_wallet_debit,
            params.consent.as_ref(),
            &transport,
            Some(&expected),
        )
        .await?
        {
            ReadyPurchase::Preparing {
                completed_bytes,
                total_bytes,
            } => Ok(serde_json::json!({
                "state":"preparing", "completed_bytes":completed_bytes,"total_bytes":total_bytes})),
            ReadyPurchase::AwaitingConfirmation {
                operation_id,
                envelope_sha256,
                gross_token_sats,
                seller_net_sats,
                wallet_debit_sats,
                expires_at,
                network,
                mint_url,
            } => Ok(serde_json::json!({
                "state":"confirmation_required","operation_id":operation_id,"envelope_sha256":envelope_sha256,
                "gross_token_sats":gross_token_sats,"seller_net_sats":seller_net_sats,"wallet_debit_sats":wallet_debit_sats,
                "expires_at":expires_at,"seller_onion":onion,"network":network,"mint_url":mint_url})),
            ReadyPurchase::Entitlement { contract, .. } => Ok(
                serde_json::json!({"state":"entitled","operation_id":contract.id,"seller_onion":onion}),
            ),
            ReadyPurchase::Cancelled { operation_id } => Ok(
                serde_json::json!({"state":"cancelled_unspent","operation_id":operation_id,"seller_onion":onion}),
            ),
            ReadyPurchase::Cached { .. } => {
                anyhow::bail!("A timed rental cannot use a permanent owned copy")
            }
        }
    }
}
