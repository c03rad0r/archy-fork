//! Original native Lightning checkout bindings. All financial writes reuse the
//! invoice journal and its flock; no separate payment/retry ledger.
use super::{Binding, BuyerRecord, Journal, NativeInvoiceNode, Phase, PreparedPayment};
use crate::{media_registration::Receipt, native_rental_checkout::Publication};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Metadata {
    pub receipt: Receipt,
    pub network: String,
    pub payee: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub cashu_receive: bool,
}
impl Metadata {
    pub fn verify(&self, publication: &Publication) -> Result<()> {
        let selected = publication.selection("lightning")?;
        publication.verify_registration(&self.receipt)?;
        let key = hex::encode(crate::identity::pubkey_bytes_from_did_key(
            &selected.seller_did,
        )?);
        anyhow::ensure!(
            crate::identity::NodeIdentity::verify(
                &key,
                &self.receipt.preimage()?,
                &self.receipt.signature
            )?,
            "Registration signature changed"
        );
        super::rental_currency(&self.network)?;
        validate_payee(&self.payee)?;
        anyhow::ensure!(
            !self.cashu_receive || self.network == "mainnet",
            "Cashu receiver requires mainnet"
        );
        Ok(())
    }
    pub fn binding(&self, id: String, buyer: String) -> Result<Binding> {
        let r = &self.receipt;
        let binding = Binding {
            id,
            buyer_did: buyer,
            seller_did: r.node_did.clone(),
            content_id: r.content_id.clone(),
            price_sats: r.price_sats,
            rental: Some(crate::registered_rental_terms::RegisteredRentalTerms {
                version: 1,
                content_sha256: r.sha256.clone(),
                content_size: r.size_bytes.parse()?,
                terms_sha256: crate::registered_media::terms(r)?,
                viewing_seconds: r.viewing_seconds,
            }),
        };
        binding.validate()?;
        Ok(binding)
    }
}

pub(crate) fn validate_payee(value: &str) -> Result<()> {
    let key = bitcoin::secp256k1::PublicKey::from_slice(&hex::decode(value)?)?;
    anyhow::ensure!(key.to_string() == value, "Noncanonical installed LND payee");
    Ok(())
}
pub(crate) fn native_payee(info: &serde_json::Value) -> Result<String> {
    let key = info["identity_pubkey"]
        .as_str()
        .context("Installed LND identity unavailable")?;
    validate_payee(key)?;
    Ok(key.into())
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BuyerSelection {
    #[serde(default, skip_serializing_if = "is_false")]
    pub external: bool,
    pub publication: Publication,
    pub metadata: Metadata,
    pub binding: Binding,
    pub fee_limit_sats: u64,
    pub payer: String,
}
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct SellerPin {
    binding: Binding,
    network: String,
    payee: String,
    service_key: String,
}

impl Journal {
    pub(crate) fn retain_checkout_buyer(&self, selection: &BuyerSelection) -> Result<()> {
        selection.metadata.verify(&selection.publication)?;
        if selection.external {
            anyhow::ensure!(
                selection.payer.is_empty() && selection.fee_limit_sats == 0,
                "External checkout cannot authorize a native payer"
            );
        } else {
            validate_payee(&selection.payer)?;
        }
        anyhow::ensure!(
            selection.binding
                == selection.metadata.binding(
                    selection.binding.id.clone(),
                    selection.binding.buyer_did.clone()
                )?,
            "Checkout binding changed"
        );
        selection
            .binding
            .price_sats
            .checked_add(selection.fee_limit_sats)
            .context("Debit overflow")?;
        if let Some(saved) = self.checkout_buyer(&selection.binding.id)? {
            anyhow::ensure!(
                serde_json::to_vec(&saved)? == serde_json::to_vec(selection)?,
                "Original signed checkout changed"
            );
            return Ok(());
        }
        anyhow::ensure!(
            self.buyer(&selection.binding.id)?.is_none(),
            "Legacy buyer requires original recovery"
        );
        self.write("checkout-buyer", &selection.binding.id, selection)
    }
    pub(crate) fn checkout_buyer(&self, id: &str) -> Result<Option<BuyerSelection>> {
        let saved: Option<BuyerSelection> = self.read("checkout-buyer", id)?;
        if let Some(s) = &saved {
            s.metadata.verify(&s.publication)?;
            anyhow::ensure!(
                s.binding.id == id
                    && s.binding == s.metadata.binding(id.into(), s.binding.buyer_did.clone())?,
                "Original checkout damaged"
            );
        }
        Ok(saved)
    }
    pub(crate) fn pin_checkout_seller(
        &self,
        binding: &Binding,
        info: &serde_json::Value,
        service_key: &str,
    ) -> Result<()> {
        let pin = SellerPin {
            binding: binding.clone(),
            network: super::native_rental_network(info)?.into(),
            payee: native_payee(info)?,
            service_key: service_key.into(),
        };
        if let Some(saved) = self.read::<SellerPin>("checkout-payee", &binding.id)? {
            anyhow::ensure!(
                saved == pin,
                "Original installed wallet or admission identity changed"
            );
            return Ok(());
        }
        anyhow::ensure!(
            self.seller(binding)?.is_none(),
            "Cannot infer payee for legacy invoice"
        );
        self.write("checkout-payee", &binding.id, &pin)
    }
    pub(crate) fn checkout_seller_payee(&self, binding: &Binding) -> Result<Option<String>> {
        let pin: Option<SellerPin> = self.read("checkout-payee", &binding.id)?;
        if let Some(p) = &pin {
            anyhow::ensure!(p.binding == *binding, "Original payee binding changed");
            validate_payee(&p.payee)?;
        }
        Ok(pin.map(|p| p.payee))
    }
    pub(crate) fn checkout_service_key(&self, binding: &Binding) -> Result<String> {
        let pin: SellerPin = self
            .read("checkout-payee", &binding.id)?
            .context("Original checkout payee missing")?;
        anyhow::ensure!(
            pin.binding == *binding,
            "Original checkout identity changed"
        );
        Ok(pin.service_key)
    }
}

pub(crate) fn validate_invoice(
    selection: &BuyerSelection,
    record: &BuyerRecord,
    now: Option<u64>,
) -> Result<()> {
    anyhow::ensure!(
        record.binding == selection.binding
            && (!selection.metadata.cashu_receive || selection.metadata.network == "mainnet")
            && (!record.external_exposure || selection.external)
            && !record.native_retired,
        "Original native checkout changed"
    );
    let status = record
        .last
        .as_ref()
        .context("Original invoice unavailable")?;
    anyhow::ensure!(
        status.binding == record.binding && status.source.is_none(),
        "Original invoice binding changed"
    );
    let invoice: lightning_invoice::Bolt11Invoice = status
        .bolt11
        .as_deref()
        .context("Original invoice unavailable")?
        .parse()?;
    invoice.check_signature()?;
    anyhow::ensure!(
        invoice.payment_hash().to_string() == status.payment_hash
            && invoice.amount_milli_satoshis() == record.binding.price_sats.checked_mul(1000)
            && super::rental_network_name(&invoice.currency()) == selection.metadata.network
            && (selection.metadata.cashu_receive
                || invoice.recover_payee_pub_key().to_string() == selection.metadata.payee),
        "Original invoice amount/network/payee changed"
    );
    if let Some(now) = now {
        anyhow::ensure!(
            invoice.duration_since_epoch().as_secs() <= now
                && invoice.expires_at().is_some_and(|end| now < end.as_secs()),
            "Original invoice expired or future dated"
        );
    }
    Ok(())
}

pub(crate) fn consent_hash(selection: &BuyerSelection, record: &BuyerRecord) -> Result<String> {
    validate_invoice(selection, record, None)?;
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(
        &serde_json::json!([
            "archipelago.native-rental-consent.v1",
            selection.binding,
            selection.publication.id,
            selection.metadata.network,
            selection.metadata.payee,
            selection.payer,
            selection.fee_limit_sats,
            record.last.as_ref().unwrap().payment_hash,
            record.last.as_ref().unwrap().bolt11
        ]),
    )?)))
}

/// Caller holds the cross-rail lock. A possibly dispatched payment is lookup
/// only, even after timeout/restart or a locally definitive failed result.
pub(crate) async fn pay<N: NativeInvoiceNode>(
    data: &std::path::Path,
    id: &str,
    approved: Option<&str>,
    node: &N,
    now: u64,
) -> Result<serde_json::Value> {
    let journal = Journal::open(data).await?;
    let mut buyer = journal.buyer(id)?.context("Original buyer missing")?;
    let selection = journal
        .checkout_buyer(id)?
        .context("Original signed checkout missing")?;
    anyhow::ensure!(
        !selection.external,
        "External invoice cannot dispatch a native payment"
    );
    validate_invoice(&selection, &buyer, None)?;
    let status = buyer.last.as_ref().unwrap();
    if status.state == Phase::Settled {
        return Ok(serde_json::json!({"status":"succeeded"}));
    }
    anyhow::ensure!(!status.can_switch_method, "Original invoice canceled");
    let hash = status.payment_hash.clone();
    if buyer.native_dispatched {
        drop(journal);
        return node.lookup_payment(&hash).await;
    }
    anyhow::ensure!(
        approved == Some(consent_hash(&selection, &buyer)?.as_str()),
        "Explicit original native payment approval required"
    );
    anyhow::ensure!(
        status.state == Phase::Issued,
        "Original invoice is not payable"
    );
    validate_invoice(&selection, &buyer, Some(now))?;
    let prepared = node
        .prepare(
            status.bolt11.as_ref().unwrap(),
            &hash,
            buyer.binding.price_sats,
        )
        .await?;
    buyer.native_dispatched = true;
    journal.save_buyer(&buyer)?;
    drop(journal);
    // Never infer settlement/capability from the payer result. The seller's
    // original invoice status/receipt is the sole entitlement authority.
    prepared.execute().await
}
