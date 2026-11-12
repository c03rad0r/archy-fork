use super::{rental_network, rental_payment::RentalPayer, LND_REST_BASE_URL};
use crate::{
    api::rpc::RpcHandler,
    content_lightning::{
        checkout::{BuyerSelection, Metadata},
        BuyerCreationHistory, BuyerRecord, Journal, Phase,
    },
    content_purchase_caller::PurchaseConsent,
    lightning_rental_protocol as protocol,
    native_publication_admission::{
        preparation::{preparation_path, PublishedPreparationRequest},
        PublishedCreationRequest,
    },
    native_rental_checkout::Publication,
    native_rental_peer::exchange,
};
use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum MetadataReply {
    Ready {
        metadata: Metadata,
    },
    Preparing {
        completed_bytes: u64,
        total_bytes: u64,
    },
    Unavailable,
}

impl RpcHandler {
    pub(crate) async fn handle_native_lightning_checkout(
        &self,
        publication: Publication,
        renew_expired: bool,
        external: bool,
        fee_limit_sats: u64,
        max_wallet_debit: u64,
        consent: Option<PurchaseConsent>,
        renewal_from_operation_id: Option<String>,
    ) -> Result<serde_json::Value> {
        anyhow::ensure!(
            !external || (fee_limit_sats == 0 && consent.is_none()),
            "External checkout cannot authorize a native debit"
        );
        let expected = publication.selection("lightning")?;
        let data = &self.config.data_dir;
        let identity = crate::identity::NodeIdentity::load_existing(&data.join("identity")).await?;
        let buyer = identity.did_key()?;
        anyhow::ensure!(buyer != expected.seller_did, "Owner preview required");
        let debit = expected
            .price_sats
            .checked_add(fee_limit_sats)
            .context("Debit overflow")?;
        anyhow::ensure!(debit <= 9_007_199_254_740_991, "Debit overflow");
        let (state, _) = self.state_manager.get_snapshot().await;
        crate::container::registration_pin::installed_context(data, &identity, &state)?;
        let _lock = crate::content_payment_admission::lock(
            data,
            &buyer,
            &expected.seller_did,
            &expected.content_id,
        )
        .await?;
        // A settled rental may be reopened with a zero debit allowance. Check
        // its exact saved selection under the admission lock before admitting
        // that read-only lookup. Every new checkout and every consent still
        // needs the original explicit debit cap.
        let settled_original_lookup = if zero_debit_lookup_allowed(
            max_wallet_debit,
            consent.is_some(),
            renew_expired,
            external,
            true,
        ) {
            let journal = Journal::open(data).await?;
            if let Some(record) =
                journal.buyer_for(&buyer, &expected.seller_did, &expected.content_id)?
            {
                let exact_settled_original = record
                    .last
                    .as_ref()
                    .is_some_and(|status| status.state == Phase::Settled)
                    && journal
                        .checkout_buyer(&record.binding.id)?
                        .is_some_and(|saved| {
                            !saved.external
                                && saved.publication == publication
                                && saved.fee_limit_sats == fee_limit_sats
                                && saved.binding == record.binding
                        });
                zero_debit_lookup_allowed(
                    max_wallet_debit,
                    consent.is_some(),
                    renew_expired,
                    external,
                    exact_settled_original,
                )
            } else {
                false
            }
        } else {
            false
        };
        anyhow::ensure!(
            max_wallet_debit >= debit || settled_original_lookup,
            "Explicit maximum wallet debit required"
        );
        let renewal = self
            .verify_cross_rail_renewal(
                &publication,
                &buyer,
                &expected.seller_did,
                &expected.content_id,
                "lightning",
                renew_expired,
                renewal_from_operation_id.as_deref(),
            )
            .await?;
        // A different-rail renewal requires the exact settled operation and
        // seller-confirmed expiry. Unresolved operations still block payment.
        self.ensure_onchain_allows_rental_switch(
            &buyer,
            &expected.seller_did,
            &expected.content_id,
            &publication,
            renewal.as_ref(),
        )?;
        self.ensure_cashu_allows_rental_switch(
            &buyer,
            &expected.seller_did,
            &expected.content_id,
            &publication,
            renewal.as_ref(),
        )
        .await?;
        if renew_expired {
            let candidate = {
                let journal = Journal::open(data).await?;
                match journal.buyer_for(&buyer, &expected.seller_did, &expected.content_id)? {
                    Some(record)
                        if record
                            .last
                            .as_ref()
                            .is_some_and(|status| status.state == Phase::Settled) =>
                    {
                        anyhow::ensure!(
                            consent.is_none(),
                            "A new viewing period needs a fresh quote"
                        );
                        let selected = journal
                            .checkout_buyer(&record.binding.id)?
                            .context("Original rental selection missing")?;
                        anyhow::ensure!(
                            selected.publication == publication && selected.external == external,
                            "Original rental selection changed"
                        );
                        let authority = journal
                            .buyer_rental_authority(&record.binding)?
                            .context("Original settlement missing")?;
                        Some((record, authority))
                    }
                    _ => None,
                }
            };
            if let Some((record, authority)) = candidate {
                let transport = crate::content_purchase_transport::FipsPurchaseTransport::load(
                    data.clone(),
                    record.seller_onion,
                )
                .await?;
                use crate::content_purchase_caller::PurchaseTransport;
                anyhow::ensure!(
                    transport.seller_did() == expected.seller_did,
                    "Original seller changed"
                );
                let window = transport
                    .inspect_rental_selection(
                        &expected.content_id,
                        &record.binding.id,
                        &authority.capability,
                        expected.viewing_seconds,
                    )
                    .await?;
                anyhow::ensure!(
                    window["state"] == "expired",
                    "Original viewing period is still available"
                );
                Journal::open(data).await?.record_rental_expiry(
                    &record.binding,
                    window["started_at"]
                        .as_u64()
                        .context("Missing original start")?,
                    window["expires_at"]
                        .as_u64()
                        .context("Missing original expiry")?,
                    u64::try_from(chrono::Utc::now().timestamp())?,
                )?;
            }
        }
        let original = Journal::open(data).await?.buyer_for(
            &buyer,
            &expected.seller_did,
            &expected.content_id,
        )?;
        let (selection, onion) = if let Some(original) = original {
            let journal = Journal::open(data).await?;
            let saved = journal
                .checkout_buyer(&original.binding.id)?
                .context("Use original-only recovery for this legacy rental")?;
            anyhow::ensure!(
                saved.external == external
                    && saved.publication == publication
                    && saved.fee_limit_sats == fee_limit_sats
                    && saved.binding == original.binding,
                "Original checkout terms changed"
            );
            (saved, original.seller_onion)
        } else {
            anyhow::ensure!(consent.is_none(), "Approval has no original operation");
            publication.verify_fresh(u64::try_from(chrono::Utc::now().timestamp())?)?;
            let onion =
                crate::content_purchase_transport::seller_onion_for_did(data, &expected.seller_did)
                    .await?;
            let reply: MetadataReply = exchange(
                data,
                &expected.seller_did,
                &onion,
                crate::native_rental_peer::METADATA,
                &publication,
            )
            .await?;
            let metadata = match reply {
                MetadataReply::Ready { metadata } => metadata,
                MetadataReply::Preparing {
                    completed_bytes,
                    total_bytes,
                } => {
                    anyhow::ensure!(
                        total_bytes > 0 && completed_bytes <= total_bytes,
                        "Invalid preparation response"
                    );
                    return Ok(
                        serde_json::json!({"state":"preparing","completed_bytes":completed_bytes,"total_bytes":total_bytes}),
                    );
                }
                MetadataReply::Unavailable => anyhow::bail!("Not offered"),
            };
            metadata.verify(&publication)?;
            let info = if external {
                None
            } else {
                let (client, macaroon) = rental_network::installed_client().await?;
                let info = rental_network::get_info(
                    &client,
                    &format!("{LND_REST_BASE_URL}/v1/getinfo"),
                    &macaroon,
                )
                .await?;
                anyhow::ensure!(
                    crate::content_lightning::native_rental_network(&info)? == metadata.network,
                    "Your wallet uses another network"
                );
                Some(info)
            };
            let binding = metadata.binding(uuid::Uuid::new_v4().to_string(), buyer.clone())?;
            let selection = BuyerSelection {
                external,
                publication,
                metadata,
                binding: binding.clone(),
                fee_limit_sats,
                payer: info
                    .as_ref()
                    .map(crate::content_lightning::checkout::native_payee)
                    .transpose()?
                    .unwrap_or_default(),
            };
            let journal = Journal::open(data).await?;
            journal.retain_checkout_buyer(&selection)?;
            let prepared = BuyerRecord {
                binding,
                seller_onion: onion.clone(),
                external_exposure: false,
                native_retired: false,
                native_replacement: None,
                native_dispatched: false,
                native_result: None,
                last: None,
            };
            if let Some(info) = info {
                journal.prepare_buyer_rental_native_network(&prepared, &info)?;
            } else {
                journal.prepare_buyer_rental_external_network(&prepared, &selection)?;
            }
            (selection, onion)
        };
        let binding = &selection.binding;
        // Existing dispatch histories select lookup-only, independent of what
        // the browser thinks happened. No creation/payment is inferred from UI.
        let (history, last) = {
            let journal = Journal::open(data).await?;
            (
                journal.buyer_rental_creation_history(binding)?,
                journal
                    .buyer(&binding.id)?
                    .context("Original buyer missing")?
                    .last,
            )
        };
        let currency = Journal::open(data)
            .await?
            .buyer_rental_currency(binding)?
            .context("Original network missing")?;
        if matches!(history, BuyerCreationHistory::Undispatched) {
            if last.is_none() {
                let request = PublishedPreparationRequest::new(
                    binding.clone(),
                    selection.metadata.network.clone(),
                    selection.publication.id.clone(),
                )?;
                let response: protocol::Response = exchange(
                    data,
                    &binding.seller_did,
                    &onion,
                    &preparation_path(binding)?,
                    &request,
                )
                .await?;
                protocol::accept_response(
                    &Journal::open(data).await?,
                    binding,
                    &binding.seller_did,
                    currency.clone(),
                    response,
                )?;
            }
            let request = {
                let journal = Journal::open(data).await?;
                let hash = journal.admit_buyer_rental_creation(binding)?;
                PublishedCreationRequest::new(
                    binding.clone(),
                    selection.metadata.network.clone(),
                    hash,
                    selection.publication.id.clone(),
                )?
            };
            let response: protocol::Response = exchange(
                data,
                &binding.seller_did,
                &onion,
                &protocol::creation_path(binding)?,
                &request,
            )
            .await?;
            protocol::accept_response(
                &Journal::open(data).await?,
                binding,
                &binding.seller_did,
                currency,
                response,
            )?;
        } else {
            protocol::recover_buyer(data, binding, &onion).await?;
        }
        let journal = Journal::open(data).await?;
        let current = journal
            .buyer(&binding.id)?
            .context("Original buyer missing")?;
        let status = current
            .last
            .as_ref()
            .context("Original invoice unavailable")?;
        if status.state == Phase::Settled {
            journal
                .buyer_rental_authority(binding)?
                .context("Original settlement grant unavailable")?;
            return Ok(serde_json::json!({"state":"entitled","operation_id":binding.id}));
        }
        // The zero-cap exception is only a lookup of an already settled
        // operation. If recovery cannot reconfirm it, stop before the payer.
        anyhow::ensure!(
            !settled_original_lookup,
            "Original settled rental could not be verified"
        );
        if !matches!(status.state, Phase::Issued) {
            return Ok(
                serde_json::json!({"state":"unknown","operation_id":binding.id,"recovery_required":true}),
            );
        }
        if external {
            anyhow::ensure!(
                !current.native_dispatched,
                "Original node payment is still recoverable"
            );
            crate::content_lightning::checkout::validate_invoice(
                &selection,
                &current,
                Some(u64::try_from(chrono::Utc::now().timestamp())?),
            )?;
            let bolt11 = status.bolt11.clone().context("Original invoice missing")?;
            let mut exposed = current.clone();
            exposed.external_exposure = true;
            journal.save_buyer(&exposed)?;
            return Ok(
                serde_json::json!({"state":"external_payment_required", "rail":"lightning","payment_origin":"external",
                "operation_id":binding.id,"invoice":bolt11,"price_sats":binding.price_sats,
                "network":selection.metadata.network,"payee":selection.metadata.payee}),
            );
        }
        let hash = crate::content_lightning::checkout::consent_hash(&selection, &current)?;
        if consent.is_none() && !current.native_dispatched {
            let invoice: lightning_invoice::Bolt11Invoice =
                status.bolt11.as_ref().unwrap().parse()?;
            return Ok(
                serde_json::json!({"state":"confirmation_required","rail":"lightning","operation_id":binding.id,
                "envelope_sha256":hash,"wallet_debit_sats":debit,"seller_net_sats":binding.price_sats,
                "gross_token_sats":binding.price_sats,"fee_limit_sats":fee_limit_sats,"network":selection.metadata.network,
                "payee":selection.metadata.payee,"expires_at":invoice.expires_at().context("Invoice expiry missing")?.as_secs()}),
            );
        }
        if let Some(approval) = &consent {
            anyhow::ensure!(
                approval.operation_id == binding.id
                    && approval.envelope_sha256 == hash
                    && approval.wallet_debit_sats == debit,
                "Original native payment approval changed"
            );
        }
        drop(journal);
        let payer = RentalPayer(selection.clone());
        let _result = crate::content_lightning::checkout::pay(
            data,
            &binding.id,
            consent.as_ref().map(|c| c.envelope_sha256.as_str()),
            &payer,
            u64::try_from(chrono::Utc::now().timestamp())?,
        )
        .await;
        // Even an uncertain payer response can recover seller settlement. No
        // local payer assertion becomes a grant, and the payment is never resent.
        let recovered = protocol::recover_buyer(data, binding, &onion).await?;
        if recovered.state == Phase::Settled {
            Ok(serde_json::json!({"state":"entitled","operation_id":binding.id}))
        } else {
            Ok(
                serde_json::json!({"state":"unknown","operation_id":binding.id,"recovery_required":true}),
            )
        }
    }
}

fn zero_debit_lookup_allowed(
    max_wallet_debit: u64,
    has_consent: bool,
    renew_expired: bool,
    external: bool,
    exact_settled_original: bool,
) -> bool {
    max_wallet_debit == 0 && !has_consent && !renew_expired && !external && exact_settled_original
}

#[cfg(test)]
mod zero_debit_lookup_tests {
    use super::zero_debit_lookup_allowed;

    #[test]
    fn only_exact_settled_original_can_reopen_without_debit_allowance() {
        assert!(zero_debit_lookup_allowed(0, false, false, false, true));
        for (cap, consent, renewal, external, settled) in [
            (0, false, false, false, false), // New or unverified operation.
            (0, true, false, false, true),   // A consent must retain a debit cap.
            (0, false, true, false, true),   // Renewal is a new purchase.
            (0, false, false, true, true),   // External requests use their own path.
            (1, false, false, false, true),  // Partial caps cannot masquerade as lookup.
        ] {
            assert!(!zero_debit_lookup_allowed(
                cap, consent, renewal, external, settled
            ));
        }
    }
}
