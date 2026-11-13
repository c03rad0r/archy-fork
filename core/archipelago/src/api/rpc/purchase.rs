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
fn parallel_unpaid_external_receipts(
    lightning: &crate::content_lightning::BuyerRecord,
    lightning_authority: bool,
    onchain: &crate::content_onchain::Record,
) -> bool {
    use crate::content_lightning::Phase as InvoicePhase;
    use crate::content_onchain::Phase as ChainPhase;
    lightning.external_exposure
        && !lightning.native_dispatched
        && lightning.native_replacement.is_none()
        && !lightning_authority
        && lightning
            .last
            .as_ref()
            .is_some_and(|status| status.state == InvoicePhase::Issued)
        && onchain.externally_exposed
        && onchain.phase == ChainPhase::Quoted
        && onchain.quote.is_some()
        && onchain.plan.is_none()
        && onchain.observed_leases.is_empty()
        && onchain.template.is_none()
        && onchain.funded.is_none()
        && onchain.signed.is_none()
        && !onchain.settled
        && onchain.rental_authority.is_none()
}
impl RpcHandler {
    pub(super) async fn handle_native_rental_history(
        &self,
        input: Option<serde_json::Value>,
        session: &Option<String>,
    ) -> Result<serde_json::Value> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Page {
            offset: usize,
            limit: usize,
        }
        let page: Page = serde_json::from_value(input.context("Missing history page")?)?;
        anyhow::ensure!(
            (1..=30).contains(&page.limit) && page.offset <= 20000,
            "Invalid history page"
        );
        self.playback_context(session).await?;
        let buyer =
            crate::identity::NodeIdentity::load_existing(&self.config.data_dir.join("identity"))
                .await?
                .did_key()?;
        let mut rows = Vec::new();
        if let Some(journal) = Journal::inspect(&self.config.data_dir).await? {
            rows.extend(journal.rental_history(&buyer).await?);
        }
        if let Some(journal) =
            crate::content_lightning::Journal::inspect(&self.config.data_dir).await?
        {
            rows.extend(journal.rental_history(&buyer)?);
        }
        rows.extend(crate::content_onchain::Journal::rental_history(
            &self.config.data_dir,
            &buyer,
        )?);
        rows.sort_by(|a, b| {
            b.rented_at
                .cmp(&a.rented_at)
                .then(a.operation_id.cmp(&b.operation_id))
        });
        let has_more = page.offset.saturating_add(page.limit) < rows.len();
        Ok(
            serde_json::json!({"items":rows.into_iter().skip(page.offset).take(page.limit).collect::<Vec<_>>(),"has_more":has_more}),
        )
    }

    pub(super) async fn handle_native_rental_inspect(
        &self,
        input: Option<serde_json::Value>,
        session: &Option<String>,
    ) -> Result<serde_json::Value> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Inspect {
            publication: crate::native_rental_checkout::Publication,
            operation_id: Option<String>,
        }
        let params: Inspect = serde_json::from_value(input.context("Missing signed rental")?)?;
        if let Some(id) = params.operation_id.as_deref() {
            anyhow::ensure!(
                uuid::Uuid::parse_str(id)?.to_string() == id,
                "Invalid original rental operation"
            );
        }
        self.playback_context(session).await?;
        let expected = params
            .publication
            .selection("cashu")
            .or_else(|_| params.publication.selection("lightning"))
            .or_else(|_| params.publication.selection("onchain"))?;
        let identity =
            crate::identity::NodeIdentity::load_existing(&self.config.data_dir.join("identity"))
                .await?;
        let buyer = identity.did_key()?;
        if buyer == expected.seller_did {
            return Ok(serde_json::json!({"state":"owner"}));
        }
        let lightning =
            match crate::content_lightning::Journal::inspect(&self.config.data_dir).await? {
                Some(journal) => {
                    match journal.buyer_for(&buyer, &expected.seller_did, &expected.content_id)? {
                        Some(record) => {
                            let selection = journal
                                .checkout_buyer(&record.binding.id)?
                                .context("Original Lightning checkout terms missing")?;
                            anyhow::ensure!(
                                selection.publication == params.publication
                                    && selection.binding == record.binding,
                                "Original Lightning selection changed"
                            );
                            let authority = journal.buyer_rental_authority(&record.binding)?;
                            Some((
                                record,
                                selection.fee_limit_sats,
                                selection.external,
                                authority,
                            ))
                        }
                        None => None,
                    }
                }
                None => None,
            };
        let onchain = crate::content_onchain::Journal::find_for(
            &self.config.data_dir,
            &buyer,
            &expected.seller_did,
            &expected.content_id,
        )?;
        if let Some(record) = &onchain {
            anyhow::ensure!(
                record
                    .rental_selection
                    .as_ref()
                    .is_some_and(|selection| selection.publication == params.publication),
                "Original on-chain selection changed"
            );
        }
        let cashu_records = if let Some(journal) = Journal::inspect(&self.config.data_dir).await? {
            let records = journal
                .find_buyers(&buyer, &expected.seller_did, &expected.content_id)
                .await?
                .into_iter()
                .filter(|record| record.phase != crate::content_purchase::BuyerPhase::Cancelled)
                .collect::<Vec<_>>();
            for record in &records {
                if matches!(
                    record.phase,
                    crate::content_purchase::BuyerPhase::ReceiptSaved
                        | crate::content_purchase::BuyerPhase::Delivered
                ) {
                    // Older settled originals did not retain a separate
                    // publication record. Verify their paid envelope and
                    // receipt without inventing or rewriting that history.
                    journal
                        .original_settled_rental(&record.contract, &params.publication)
                        .await?;
                } else {
                    journal
                        .check_rental_publication(&record.contract.id, &params.publication)
                        .await?;
                }
            }
            records
        } else {
            Vec::new()
        };
        let mut saved = Vec::new();
        if let Some(record) = &onchain {
            saved.push(serde_json::json!({
                "operation_id":record.binding.id,"payment_method":"onchain",
                "payment_origin":if record.rental_selection.as_ref().is_some_and(|s| s.external) {"external"} else {"node"},
                "state":if record.rental_authority.is_some() {"settled"} else if record.externally_exposed {"external_receive"} else {"recovery"},
            }));
        }
        if let Some((record, _, external, authority)) = &lightning {
            saved.push(serde_json::json!({
                "operation_id":record.binding.id,"payment_method":"lightning",
                "payment_origin":if *external {"external"} else {"node"},
                "state":if authority.is_some() {"settled"} else if record.external_exposure {"external_receive"} else {"recovery"},
            }));
        }
        for record in &cashu_records {
            saved.push(serde_json::json!({
                "operation_id":record.contract.id,"payment_method":"cashu",
                "payment_origin":if record.external_token().is_some() {"external"} else {"node"},
                "state":if record.receipt().is_some() {"settled"} else {"recovery"},
            }));
        }
        anyhow::ensure!(saved.len() <= 100, "Rental attempts require maintenance");
        let settled_ids = saved
            .iter()
            .filter(|entry| entry["state"] == "settled")
            .filter_map(|entry| entry["operation_id"].as_str())
            .collect::<Vec<_>>();
        // A local settlement marker only nominates an operation for the
        // seller entitlement check below. Other histories require an exact
        // choice; neither timestamps nor UUID order select a payable request.
        let selected_id = params
            .operation_id
            .clone()
            .or_else(|| (settled_ids.len() == 1).then(|| settled_ids[0].to_string()));
        if let Some(id) = selected_id.as_deref() {
            anyhow::ensure!(
                saved
                    .iter()
                    .filter(|entry| entry["operation_id"] == id)
                    .count()
                    == 1,
                "Selected original rental operation changed"
            );
        } else if saved.len() > 1 {
            return Ok(serde_json::json!({"state":"multiple_saved_payments","items":saved}));
        }
        let with_saved_choices = |result: serde_json::Value| {
            if params.operation_id.is_none() && saved.len() > 1 && result["state"] == "expired" {
                // Seller verified the old entitlement, but it is no longer
                // current. Keep all exposed attempts selectable by exact ID.
                serde_json::json!({
                    "state":"multiple_saved_payments",
                    "items":&saved,
                    "expired_entitlement_operation_id":result["operation_id"],
                })
            } else {
                result
            }
        };
        let onchain = onchain.filter(|record| {
            selected_id
                .as_deref()
                .is_none_or(|id| record.binding.id == id)
        });
        let lightning = lightning.filter(|(record, _, _, _)| {
            selected_id
                .as_deref()
                .is_none_or(|id| record.binding.id == id)
        });
        anyhow::ensure!(
            lightning.is_none()
                || onchain.is_none()
                || lightning.as_ref().zip(onchain.as_ref()).is_some_and(
                    |((record, _, _, authority), chain)| parallel_unpaid_external_receipts(
                        record,
                        authority.is_some(),
                        chain
                    )
                ),
            "Conflicting original payment histories; recover without another payment"
        );
        if let Some(record) = onchain {
            let selected = record
                .rental_selection
                .as_ref()
                .context("Original on-chain selection missing")?;
            anyhow::ensure!(
                selected.publication == params.publication,
                "Original on-chain selection changed"
            );
            let mut result = if let Some(authority) = &record.rental_authority {
                let transport = FipsPurchaseTransport::load(
                    self.config.data_dir.clone(),
                    record.seller_onion.clone(),
                )
                .await?;
                anyhow::ensure!(
                    transport.seller_did() == expected.seller_did,
                    "Original seller changed"
                );
                tokio::time::timeout(
                    std::time::Duration::from_secs(25),
                    transport.inspect_rental_selection(
                        &expected.content_id,
                        &record.binding.id,
                        &authority.capability,
                        expected.viewing_seconds,
                    ),
                )
                .await??
            } else {
                serde_json::json!({"state":"recovery"})
            };
            result["operation_id"] = record.binding.id.into();
            result["payment_method"] = "onchain".into();
            result["payment_origin"] = if selected.external {
                "external"
            } else {
                "node"
            }
            .into();
            result["fee_limit_sats"] = record.plan.as_ref().map(|p| p.max_fee_sats).into();
            return Ok(with_saved_choices(result));
        }
        if let Some((record, fee_limit, external, authority)) = lightning {
            let mut result = if let Some(authority) = authority {
                let transport =
                    FipsPurchaseTransport::load(self.config.data_dir.clone(), record.seller_onion)
                        .await?;
                anyhow::ensure!(
                    transport.seller_did() == expected.seller_did,
                    "Original seller identity changed"
                );
                tokio::time::timeout(
                    std::time::Duration::from_secs(25),
                    transport.inspect_rental_selection(
                        &expected.content_id,
                        &record.binding.id,
                        &authority.capability,
                        expected.viewing_seconds,
                    ),
                )
                .await??
            } else {
                serde_json::json!({"state":"recovery"})
            };
            result["operation_id"] = record.binding.id.into();
            result["payment_method"] = "lightning".into();
            result["payment_origin"] = if external { "external" } else { "node" }.into();
            result["fee_limit_sats"] = fee_limit.into();
            return Ok(with_saved_choices(result));
        }
        let original = {
            let Some(journal) = Journal::inspect(&self.config.data_dir).await? else {
                return Ok(serde_json::json!({"state":"none"}));
            };
            let records = cashu_records
                .into_iter()
                .filter(|record| {
                    selected_id
                        .as_deref()
                        .is_none_or(|id| record.contract.id == id)
                })
                .collect::<Vec<_>>();
            let record = if records.len() == 1 {
                &records[0]
            } else if records.is_empty() {
                return Ok(serde_json::json!({"state":"none"}));
            } else {
                anyhow::bail!("Select an exact saved rental operation");
            };
            let Some(_) = record.receipt() else {
                return Ok(
                    serde_json::json!({"state":"recovery","operation_id":record.contract.id,"payment_method":"cashu","payment_origin":if record.external_token().is_some() {"external"} else {"node"}}),
                );
            };
            let (receipt, _) = journal
                .original_settled_rental(&record.contract, &params.publication)
                .await?;
            (
                record.contract.clone(),
                receipt.capability,
                record.external_token().is_some(),
            )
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
        result["payment_method"] = "cashu".into();
        result["payment_origin"] = if original.2 { "external" } else { "node" }.into();
        Ok(with_saved_choices(result))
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
        self.ensure_onchain_allows_cashu_rail(&buyer, transport.seller_did(), &params.content_id)?;
        self.ensure_invoice_allows_cashu_rail(&buyer, transport.seller_did(), &params.content_id)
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
            ReadyPurchase::Preparing { .. } | ReadyPurchase::ExternalTokenRequired { .. } => {
                anyhow::bail!("Ordinary purchase cannot prepare a timed rental")
            }
            ReadyPurchase::AwaitingConfirmation {
                operation_id,
                envelope_sha256,
                gross_token_sats,
                seller_net_sats,
                wallet_debit_sats,
                redemption_fee_sats,
                expires_at,
                network,
                mint_url,
            } => Ok(
                serde_json::json!({"state":"confirmation_required","operation_id":operation_id,
                    "envelope_sha256":envelope_sha256,"gross_token_sats":gross_token_sats,
                    "seller_net_sats":seller_net_sats,"wallet_debit_sats":wallet_debit_sats,"redemption_fee_sats":redemption_fee_sats,"expires_at":expires_at,"network":network,"mint_url":mint_url}),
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
        let (envelope, plan, external) = {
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
                journal.buyer_plan(&params.operation_id).await?,
                record.external_token().is_some(),
            )
        };
        if external {
            let contract = envelope.contract()?;
            let _rail = crate::content_payment_admission::lock(
                &self.config.data_dir,
                &contract.buyer_did,
                &contract.seller_did,
                &contract.content_id,
            )
            .await?;
            crate::content_purchase_external::cancel(&self.config.data_dir, &envelope, &transport)
                .await?;
        } else {
            caller::cancel_purchase(
                &self.config.data_dir,
                &envelope,
                &plan.context("Original wallet plan missing")?,
                &transport,
            )
            .await?;
        }
        Ok(serde_json::json!({"state":"cancelled_unspent","operation_id":params.operation_id}))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RentalParams {
    publication: Option<crate::native_rental_checkout::Publication>,
    payment_method: Option<String>,
    external_token: Option<String>,
    fee_limit_sats: Option<u64>,
    #[serde(default)]
    retry_preparation: bool,
    #[serde(default)]
    renew_expired: bool,
    renewal_from_operation_id: Option<String>,
    seller_did: String,
    content_id: String,
    expected_sha256: String,
    expected_price_sats: u64,
    expected_viewing_seconds: u64,
    max_wallet_debit: u64,
    consent: Option<PurchaseConsent>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedRentalPaymentParams {
    publication: crate::native_rental_checkout::Publication,
    operation_id: String,
}

fn saved_external_onchain_is_unpaid(record: &crate::content_onchain::Record) -> bool {
    record.externally_exposed
        && record.phase == crate::content_onchain::Phase::Quoted
        && !record.settled
        && record.retirement.is_none()
        && record.signed.is_none()
        && record.plan.is_none()
}

fn saved_external_lightning_is_unpaid(record: &crate::content_lightning::BuyerRecord) -> bool {
    record.external_exposure
        && !record.native_dispatched
        && !record.native_retired
        && record.native_replacement.is_none()
        && record.native_result.is_none()
        && record.last.as_ref().is_some_and(|status| {
            status.state == crate::content_lightning::Phase::Issued
                && !status.can_switch_method
                && status.source.is_none()
        })
}

impl RpcHandler {
    /// Show the original external receive request from the buyer journal.
    /// This has no peer call, quote creation, exposure transition or wallet
    /// status poll. A separate explicit recovery action handles liability.
    pub(super) async fn handle_native_rental_saved_payment(
        &self,
        input: Option<serde_json::Value>,
        session: &Option<String>,
    ) -> Result<serde_json::Value> {
        let params: SavedRentalPaymentParams =
            serde_json::from_value(input.context("Missing saved rental payment")?)?;
        anyhow::ensure!(
            uuid::Uuid::parse_str(&params.operation_id)?.to_string() == params.operation_id,
            "Invalid original payment operation"
        );
        self.playback_context(session).await?;
        let data = &self.config.data_dir;
        let buyer = crate::identity::NodeIdentity::load_existing(&data.join("identity"))
            .await?
            .did_key()?;
        let chain = crate::content_onchain::Journal::read_existing(data, &params.operation_id)?;
        let invoices = crate::content_lightning::Journal::inspect(data).await?;
        let lightning = invoices
            .as_ref()
            .map(|journal| journal.buyer(&params.operation_id))
            .transpose()?
            .flatten();
        anyhow::ensure!(
            chain.is_none() || lightning.is_none(),
            "Ambiguous saved payment"
        );
        if let Some(record) = chain {
            let selected = record
                .rental_selection
                .as_ref()
                .context("Original signed on-chain selection missing")?;
            anyhow::ensure!(
                selected.publication == params.publication
                    && selected.external
                    && record.binding.buyer_did == buyer
                    && record.binding.id == params.operation_id,
                "Original external on-chain payment changed"
            );
            selected.verify(&record.binding)?;
            anyhow::ensure!(
                saved_external_onchain_is_unpaid(&record),
                "Original on-chain payment needs recovery before display"
            );
            let quote = record
                .quote
                .as_ref()
                .context("Original address unavailable")?;
            return Ok(serde_json::json!({
                "state":"external_payment_required", "operation_id":record.binding.id,
                "rail":"onchain", "payment_origin":"external",
                "price_sats":record.binding.price_sats,
                "network":quote.network, "address":quote.address, "expires_at":null,
            }));
        }
        let record = lightning.context("Original external payment unavailable")?;
        let journal = invoices
            .as_ref()
            .context("Original invoice journal unavailable")?;
        let selected = journal
            .checkout_buyer(&record.binding.id)?
            .context("Original signed Lightning selection missing")?;
        anyhow::ensure!(
            selected.publication == params.publication
                && selected.external
                && selected.binding == record.binding
                && record.binding.buyer_did == buyer
                && record.binding.id == params.operation_id
                && saved_external_lightning_is_unpaid(&record),
            "Original external Lightning payment changed"
        );
        let expected = params.publication.selection("lightning")?;
        anyhow::ensure!(
            expected.seller_did == record.binding.seller_did
                && expected.content_id == record.binding.content_id
                && expected.price_sats == record.binding.price_sats,
            "Original signed Lightning terms changed"
        );
        let status = record
            .last
            .as_ref()
            .context("Original invoice unavailable")?;
        anyhow::ensure!(
            status.state == crate::content_lightning::Phase::Issued
                && status.binding == record.binding,
            "Original Lightning payment needs recovery before display"
        );
        let bolt11 = status
            .bolt11
            .as_ref()
            .context("Original invoice unavailable")?;
        let signed: lightning_invoice::Bolt11Invoice = bolt11.parse()?;
        signed.check_signature()?;
        anyhow::ensure!(
            signed.amount_milli_satoshis() == record.binding.price_sats.checked_mul(1000)
                && signed.payment_hash().to_string() == status.payment_hash
                && crate::content_lightning::rental_network_name(&signed.currency())
                    == selected.metadata.network,
            "Original invoice terms changed"
        );
        let expiry = signed
            .timestamp()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs()
            .checked_add(signed.expiry_time().as_secs())
            .context("Original invoice expiry overflow")?;
        Ok(serde_json::json!({
            "state":"external_payment_required", "operation_id":record.binding.id,
            "rail":"lightning", "payment_origin":"external",
            "price_sats":record.binding.price_sats,
            "network":crate::content_lightning::rental_network_name(&signed.currency()),
            "invoice":bolt11, "expires_at":expiry,
        }))
    }
}

#[cfg(test)]
mod native_checkout_tests {
    use super::*;

    #[tokio::test]
    async fn saved_payment_journal_inspection_creates_no_operation_or_invoice() {
        let data = tempfile::tempdir().unwrap();
        let operation = uuid::Uuid::new_v4().to_string();
        assert!(
            crate::content_onchain::Journal::read_existing(data.path(), &operation)
                .unwrap()
                .is_none()
        );
        assert!(crate::content_lightning::Journal::inspect(data.path())
            .await
            .unwrap()
            .is_none());
        assert_eq!(std::fs::read_dir(data.path()).unwrap().count(), 0);
    }
    use std::{path::Path, sync::Arc};

    const PASSWORD: &str = "rental-fixture-password";

    #[test]
    fn external_receive_reopen_requires_two_unpaid_requests() {
        use crate::content_lightning::{Binding, BuyerRecord, Phase as InvoicePhase, Status};
        use crate::content_onchain::{ChainNetwork, Phase as ChainPhase, Quote, Record};
        let binding = Binding {
            id: uuid::Uuid::new_v4().to_string(),
            buyer_did: crate::identity::did_key_from_pubkey_hex(&hex::encode([7; 32])).unwrap(),
            seller_did: crate::identity::did_key_from_pubkey_hex(&hex::encode([8; 32])).unwrap(),
            content_id: "registered_11111111-1111-4111-8111-111111111111".into(),
            price_sats: 546,
            rental: Some(crate::registered_rental_terms::RegisteredRentalTerms {
                version: 1,
                content_sha256: "a".repeat(64),
                content_size: 10,
                terms_sha256: "b".repeat(64),
                viewing_seconds: 3600,
            }),
        };
        let onion = format!("{}.onion", "a".repeat(56));
        let lightning = BuyerRecord {
            binding: binding.clone(),
            seller_onion: onion.clone(),
            external_exposure: true,
            native_retired: false,
            native_replacement: None,
            native_dispatched: false,
            native_result: None,
            last: Some(Status {
                binding: binding.clone(),
                payment_hash: "c".repeat(64),
                bolt11: Some("lnbcfixture".into()),
                state: InvoicePhase::Issued,
                can_switch_method: false,
                source: None,
            }),
        };
        let mut onchain = Record::new(binding.clone(), onion).unwrap();
        onchain.quote = Some(Quote {
            binding,
            address: "bc1qexampleaddress".into(),
            network: ChainNetwork::Mainnet,
            source: crate::content_lightning::RetainedFile {
                sha256: "a".repeat(64),
                size: 10,
                filename: "film.mp4".into(),
                mime_type: "video/mp4".into(),
            },
        });
        onchain.phase = ChainPhase::Quoted;
        onchain.externally_exposed = true;
        assert!(saved_external_lightning_is_unpaid(&lightning));
        assert!(saved_external_onchain_is_unpaid(&onchain));
        assert!(parallel_unpaid_external_receipts(
            &lightning, false, &onchain
        ));
        assert!(!parallel_unpaid_external_receipts(
            &lightning, true, &onchain
        ));
        let mut sent = lightning.clone();
        sent.native_dispatched = true;
        assert!(!saved_external_lightning_is_unpaid(&sent));
        assert!(!parallel_unpaid_external_receipts(&sent, false, &onchain));
        let mut unknown = lightning.clone();
        unknown.native_result = Some("unknown".into());
        assert!(!saved_external_lightning_is_unpaid(&unknown));
        let mut settled = lightning.clone();
        settled.last.as_mut().unwrap().state = InvoicePhase::Settled;
        assert!(!saved_external_lightning_is_unpaid(&settled));
        assert!(!parallel_unpaid_external_receipts(
            &settled, false, &onchain
        ));
        onchain.settled = true;
        assert!(!saved_external_onchain_is_unpaid(&onchain));
        assert!(!parallel_unpaid_external_receipts(
            &lightning, false, &onchain
        ));
    }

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
        // A quote without explicit consent is intentionally exempt. Minting
        // and attaching a token there leaves it unconsumed; RentalParams then
        // correctly rejects that unknown field before the intended guard.
        let needs_proof = params.get("consent").is_some_and(|value| !value.is_null());
        if needs_proof {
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
        }
        // Keep the central authorization dispatcher in the exercised path.
        let result = handler.dispatch(method, Some(params), session).await;
        if let (true, Err(error)) = (needs_proof, &result) {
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
        // Exercise the optional funds-password policy explicitly. The owner
        // preference defaults off, so an ordinary session must not be
        // challenged solely for choosing a payment method.
        let mut policy = crate::settings::session_policy::SessionPolicy::default();
        policy.reauth_for_funds = true;
        crate::settings::session_policy::save(root.path(), policy)
            .await
            .unwrap();
        let session = Some(sessions.create().await);
        let params = serde_json::json!({"seller_did":identity.did_key().unwrap(),
            "content_id":"registered_fixture", "expected_sha256":"ab".repeat(32),
            "expected_price_sats":8,"expected_viewing_seconds":3600,"max_wallet_debit":8});
        // Quote/inspection without consent never asks for a payment password,
        // even when the optional preference is enabled. The independent
        // owner/publication guards still refuse this unsigned fixture before
        // peer lookup or wallet work.
        for method in ["content.rental-purchase", "content.native-rental-checkout"] {
            for caller in [None, session.clone()] {
                let error = handler
                    .dispatch(method, Some(params.clone()), &caller)
                    .await
                    .unwrap_err();
                assert!(
                    error
                        .to_string()
                        .contains(if method == "content.rental-purchase" {
                            "Owner preview required"
                        } else {
                            "Signed rental publication required"
                        }),
                    "{method}: {error}"
                );
            }
            // Only an explicit payment consent crosses the fresh-authority
            // boundary when the owner has opted into that preference.
            let mut consented = params.clone();
            consented["consent"] = serde_json::json!({
                "operation_id": uuid::Uuid::new_v4().to_string(),
                "envelope_sha256": "ab".repeat(32),
                "wallet_debit_sats": 8
            });
            let error = handler
                .dispatch(method, Some(consented), &session)
                .await
                .unwrap_err();
            assert!(
                error.to_string().starts_with("Requires fresh"),
                "{method}: {error}"
            );
        }
        let missing = dispatch_with_fresh_proof(
            &handler,
            "content.native-rental-checkout",
            params.clone(),
            &session,
        )
        .await
        .unwrap_err();
        assert!(
            missing
                .to_string()
                .contains("Signed rental publication required"),
            "{missing}"
        );
        let owner = dispatch_with_fresh_proof(
            &handler,
            "content.rental-purchase",
            params.clone(),
            &session,
        )
        .await
        .unwrap_err();
        assert!(
            owner.to_string().contains("Owner preview required"),
            "{owner}"
        );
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
        assert!(
            error
                .to_string()
                .contains("Signed rental publication required"),
            "{error}"
        );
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
    pub(super) async fn ensure_cashu_allows_rental_switch(
        &self,
        buyer: &str,
        seller: &str,
        content: &str,
        publication: &crate::native_rental_checkout::Publication,
        renewal: Option<&super::rental_renewal::VerifiedExpiredRental>,
    ) -> Result<()> {
        let Some(journal) = Journal::inspect(&self.config.data_dir).await? else {
            return Ok(());
        };
        for record in journal.find_buyers(buyer, seller, content).await? {
            if record.phase == crate::content_purchase::BuyerPhase::Cancelled {
                continue;
            }
            let verified_expired = renewal.is_some_and(|proof| {
                proof.matches(
                    "cashu",
                    &record.contract.id,
                    buyer,
                    seller,
                    content,
                    publication,
                ) && matches!(
                    record.phase,
                    crate::content_purchase::BuyerPhase::ReceiptSaved
                        | crate::content_purchase::BuyerPhase::Delivered
                ) && record.receipt().is_some()
            });
            anyhow::ensure!(
                verified_expired,
                "Recover or cancel original ecash rental before choosing another method"
            );
        }
        Ok(())
    }

    pub(super) async fn handle_native_rental_checkout(
        &self,
        input: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let value = input.context("Missing signed rental checkout")?;
        let params: RentalParams = serde_json::from_value(value.clone())?;
        anyhow::ensure!(
            params.external_token.is_none()
                || params.payment_method.as_deref() == Some("external-cashu"),
            "External token is only accepted for external ecash checkout"
        );
        anyhow::ensure!(
            params.publication.is_some(),
            "Signed rental publication required"
        );
        if matches!(
            params.payment_method.as_deref(),
            Some("onchain" | "external-onchain")
        ) {
            let publication = params.publication.unwrap();
            let selected = publication.selection("onchain")?;
            anyhow::ensure!(
                selected.seller_did == params.seller_did
                    && selected.content_id == params.content_id
                    && selected.sha256 == params.expected_sha256
                    && selected.price_sats == params.expected_price_sats
                    && selected.viewing_seconds == params.expected_viewing_seconds,
                "Signed rental selection changed"
            );
            return self
                .handle_native_onchain_checkout(
                    publication,
                    params.payment_method.as_deref() == Some("external-onchain"),
                    params.renew_expired,
                    params.fee_limit_sats,
                    params.max_wallet_debit,
                    params.consent,
                    params.renewal_from_operation_id,
                )
                .await;
        }
        if matches!(
            params.payment_method.as_deref(),
            Some("lightning" | "external-lightning")
        ) {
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
                    params.renew_expired,
                    params.payment_method.as_deref() == Some("external-lightning"),
                    if params.payment_method.as_deref() == Some("external-lightning") {
                        0
                    } else {
                        params
                            .fee_limit_sats
                            .context("Choose an explicit routing fee limit")?
                    },
                    params.max_wallet_debit,
                    params.consent,
                    params.renewal_from_operation_id,
                )
                .await;
        }
        anyhow::ensure!(
            params
                .payment_method
                .as_deref()
                .is_none_or(|method| matches!(method, "cashu" | "external-cashu"))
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
        let external = params.payment_method.as_deref() == Some("external-cashu");
        anyhow::ensure!(
            external || params.external_token.is_none(),
            "External funding method changed"
        );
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
        let publication = expected
            .publication
            .as_ref()
            .context("Signed rental publication required")?;
        let renewal = self
            .verify_cross_rail_renewal(
                publication,
                &buyer,
                transport.seller_did(),
                &params.content_id,
                "cashu",
                params.renew_expired,
                params.renewal_from_operation_id.as_deref(),
            )
            .await?;
        self.ensure_onchain_allows_rental_switch(
            &buyer,
            transport.seller_did(),
            &params.content_id,
            publication,
            renewal.as_ref(),
        )?;
        self.ensure_invoice_allows_rental_switch(
            &buyer,
            transport.seller_did(),
            &params.content_id,
            publication,
            renewal.as_ref(),
        )
        .await?;
        let (state, _) = self.state_manager.get_snapshot().await;
        let data = self.config.data_dir.clone();
        tokio::task::spawn_blocking(move || {
            crate::container::registration_pin::installed_context(&data, &identity, &state)
        })
        .await??;
        if params.renew_expired && renewal.is_none() {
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
        let result = if external {
            crate::content_purchase_external::purchase(
                &self.config.data_dir,
                &buyer,
                &expected,
                params.external_token.as_deref(),
                params.max_wallet_debit,
                params.consent.as_ref(),
                &transport,
            )
            .await?
        } else {
            caller::purchase_bound(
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
        };
        match result {
            ReadyPurchase::ExternalTokenRequired {
                network,
                mint_url,
                seller_net_sats,
            } => Ok(serde_json::json!({
                "state":"external_token_required", "rail":"cashu", "payment_origin":"external",
                "network":network, "mint_url":mint_url, "seller_net_sats":seller_net_sats})),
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
                redemption_fee_sats,
                expires_at,
                network,
                mint_url,
            } => Ok(serde_json::json!({
                "state":"confirmation_required","payment_origin":if external {"external"} else {"node"},"operation_id":operation_id,"envelope_sha256":envelope_sha256,
                "gross_token_sats":gross_token_sats,"seller_net_sats":seller_net_sats,"wallet_debit_sats":wallet_debit_sats,"redemption_fee_sats":redemption_fee_sats,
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
