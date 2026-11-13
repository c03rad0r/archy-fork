use super::RpcHandler;
use crate::{
    content_onchain::{Journal, Phase},
    content_onchain_rental::{Metadata, Selection},
    content_purchase_caller::{PurchaseConsent, PurchaseTransport},
    native_rental_checkout::Publication,
};
use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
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
    pub(super) async fn handle_native_onchain_checkout(
        &self,
        publication: Publication,
        external: bool,
        renew: bool,
        fee_limit: Option<u64>,
        maximum: u64,
        consent: Option<PurchaseConsent>,
        renewal_from_operation_id: Option<String>,
    ) -> Result<Value> {
        anyhow::ensure!(
            !external || (consent.is_none() && fee_limit.is_none()),
            "External payment cannot debit the node wallet"
        );
        let expected = publication.selection("onchain")?;
        let data = &self.config.data_dir;
        let identity = crate::identity::NodeIdentity::load_existing(&data.join("identity")).await?;
        let buyer = identity.did_key()?;
        anyhow::ensure!(
            buyer != expected.seller_did && expected.price_sats >= 546,
            "Invalid on-chain rental"
        );
        let (state, _) = self.state_manager.get_snapshot().await;
        crate::container::registration_pin::installed_context(data, &identity, &state)?;
        if renew {
            let _lock = crate::content_payment_admission::lock(
                data,
                &buyer,
                &expected.seller_did,
                &expected.content_id,
            )
            .await?;
            if let Some(mut original) =
                Journal::find_for(data, &buyer, &expected.seller_did, &expected.content_id)?
            {
                if original.settled {
                    anyhow::ensure!(consent.is_none(), "A new rental needs a fresh quote");
                    let selected = original
                        .rental_selection
                        .as_ref()
                        .context("Original selection missing")?;
                    anyhow::ensure!(
                        selected.publication == publication && selected.external == external,
                        "Original selection changed"
                    );
                    let grant = original
                        .rental_authority
                        .as_ref()
                        .context("Original grant missing")?;
                    let transport = crate::content_purchase_transport::FipsPurchaseTransport::load(
                        data.clone(),
                        original.seller_onion.clone(),
                    )
                    .await?;
                    anyhow::ensure!(
                        transport.seller_did() == expected.seller_did,
                        "Original seller changed"
                    );
                    let window = transport
                        .inspect_rental_selection(
                            &expected.content_id,
                            &original.binding.id,
                            &grant.capability,
                            expected.viewing_seconds,
                        )
                        .await?;
                    let start = window["started_at"]
                        .as_u64()
                        .context("Original start missing")?;
                    let end = window["expires_at"]
                        .as_u64()
                        .context("Original expiry missing")?;
                    anyhow::ensure!(
                        window["state"] == "expired"
                            && end <= u64::try_from(chrono::Utc::now().timestamp())?,
                        "Original rental is still available"
                    );
                    original.rental_expiry = Some((start, end));
                    Journal::open(data, &original.binding.id)
                        .await?
                        .save(&original)?;
                }
            }
        }
        let original = Journal::find_for(data, &buyer, &expected.seller_did, &expected.content_id)?;
        let (selection, onion) = if let Some(original) = &original {
            let selected = original
                .rental_selection
                .clone()
                .context("Recover original purchase")?;
            anyhow::ensure!(
                selected.publication == publication && selected.external == external,
                "Original on-chain selection changed"
            );
            selected.verify(&original.binding)?;
            (selected, original.seller_onion.clone())
        } else {
            anyhow::ensure!(consent.is_none(), "Approval has no original on-chain quote");
            publication.verify_fresh(u64::try_from(chrono::Utc::now().timestamp())?)?;
            let onion =
                crate::content_purchase_transport::seller_onion_for_did(data, &expected.seller_did)
                    .await?;
            let response: MetadataReply = crate::native_rental_peer::exchange(
                data,
                &expected.seller_did,
                &onion,
                crate::native_rental_peer::ONCHAIN_METADATA,
                &publication,
            )
            .await?;
            let metadata = match response {
                MetadataReply::Ready { metadata } => metadata,
                MetadataReply::Preparing {
                    completed_bytes,
                    total_bytes,
                } => {
                    return Ok(
                        json!({"state":"preparing","completed_bytes":completed_bytes,"total_bytes":total_bytes}),
                    )
                }
                MetadataReply::Unavailable => anyhow::bail!("Not offered"),
            };
            let selected = Selection {
                publication,
                metadata,
                external,
            };
            selected.binding(uuid::Uuid::new_v4().to_string(), buyer.clone())?;
            (selected, onion)
        };
        let base = json!({"onion":onion,"content_id":expected.content_id,"price_sats":expected.price_sats});
        let mut state = self
            .handle_onchain_operation_bound(
                Some(base.clone()),
                if external {
                    "expose"
                } else if original.as_ref().is_some_and(|r| r.offer.is_some()) {
                    // Finish only the retained signed transaction; the exact
                    // rental selection is verified before this call.
                    "recover"
                } else {
                    "create"
                },
                Some(selection.clone()),
                renewal_from_operation_id.clone(),
            )
            .await?;
        let id = state["operation_id"]
            .as_str()
            .context("Original operation missing")?
            .to_owned();
        let mut record =
            Journal::read_existing(data, &id)?.context("Original operation missing")?;
        if record.settled {
            record
                .rental_authority
                .as_ref()
                .context("Original grant missing")?;
            return Ok(json!({"state":"entitled","operation_id":id}));
        }
        if external {
            return Ok(
                json!({"state":"external_payment_required","rail":"onchain","payment_origin":"external",
                "operation_id":id,"address":state["address"],"price_sats":expected.price_sats,"network":state["network"]}),
            );
        }
        anyhow::ensure!(!record.externally_exposed, "Recover the external payment");
        if record.phase == Phase::Published {
            return Ok(
                json!({"state":"onchain_pending","rail":"onchain","operation_id":id,"network":record.network(),"price_sats":expected.price_sats}),
            );
        }
        let mut params = base;
        params["operation_id"] = json!(id);
        if record.plan.is_none() {
            anyhow::ensure!(consent.is_none(), "Review the original funding plan first");
            let fee = fee_limit.context("Choose a maximum network fee")?;
            anyhow::ensure!(
                fee > 0
                    && fee
                        .checked_add(expected.price_sats)
                        .is_some_and(|v| v <= 9_007_199_254_740_991),
                "Invalid maximum fee"
            );
            params["max_fee_sats"] = json!(fee);
            state = self
                .handle_onchain_operation_bound(
                    Some(params.clone()),
                    "prepare",
                    Some(selection.clone()),
                    renewal_from_operation_id.clone(),
                )
                .await?;
            record = Journal::read_existing(data, &id)?.context("Original quote missing")?;
        }
        let plan = record
            .plan
            .as_ref()
            .context("Original funding plan missing")?;
        plan.validate(&record)?;
        anyhow::ensure!(
            fee_limit == Some(plan.max_fee_sats),
            "Original fee limit changed"
        );
        let debit = expected
            .price_sats
            .checked_add(plan.fee_sats)
            .context("Amount overflow")?;
        anyhow::ensure!(debit <= maximum, "Original amount exceeds approval");
        let hash = plan.hash()?;
        if let Some(approval) = &consent {
            anyhow::ensure!(
                approval.operation_id == id
                    && approval.envelope_sha256 == hash
                    && approval.wallet_debit_sats == debit,
                "Original payment approval changed"
            );
        } else if record.phase < Phase::PlanLeaseDispatched {
            return Ok(
                json!({"state":"confirmation_required","rail":"onchain","operation_id":id,"envelope_sha256":hash,
                "wallet_debit_sats":debit,"gross_token_sats":expected.price_sats,"seller_net_sats":expected.price_sats,
                "fee_limit_sats":plan.max_fee_sats,"network_fee_sats":plan.fee_sats,"network":record.network(),"expires_at":null}),
            );
        }
        params["plan_sha256"] = json!(hash);
        self.handle_onchain_operation_bound(
            Some(params),
            "pay",
            Some(selection),
            renewal_from_operation_id,
        )
        .await?;
        Ok(
            json!({"state":"onchain_pending","rail":"onchain","operation_id":id,"network":state["network"],"price_sats":expected.price_sats}),
        )
    }
}
