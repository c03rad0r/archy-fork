//! Forward-only seller accounting from original authenticated native invoices.
//! Delivery does not depend on accounting; ordinary reads retry durable evidence.
use super::{Invoice, Journal, Phase, SellerRecord};
use crate::wallet::profits::{ProfitEntry, ProfitSource, ReceiptStatus};
use anyhow::{ensure, Context, Result};
use lightning_invoice::{Bolt11Invoice, Currency};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProviderSettlement {
    verified_at: String,
    pin: super::CashuReceivePin,
    attestation: Option<super::CashuProviderAttestation>,
    preimage: Option<String>,
}
impl ProviderSettlement {
    pub(super) fn capture(record: &SellerRecord) -> Result<Self> {
        let proof = Self {
            // First durable verification, not the provider's unknown paid time.
            verified_at: chrono::Utc::now().to_rfc3339(),
            pin: record
                .cashu_receive
                .clone()
                .context("Original provider pin missing")?,
            attestation: record.cashu_provider_attestation.clone(),
            preimage: if record.cashu_provider_attestation.is_none() {
                Some(record.preimage.clone())
            } else {
                None
            },
        };
        proof.validate(record)?;
        Ok(proof)
    }
    fn validate(&self, record: &SellerRecord) -> Result<()> {
        ensure!(
            record.phase == Phase::Settled
                && record.cashu_receive.as_ref() == Some(&self.pin)
                && record.bolt11.as_deref() == Some(self.pin.invoice()),
            "Original provider earnings pin changed"
        );
        self.pin.validate(&record.binding, &record.payment_hash)?;
        chrono::DateTime::parse_from_rfc3339(&self.verified_at)?;
        match (&self.attestation, &self.preimage) {
            (Some(attestation), None) => {
                attestation.validate(&record.binding, &self.pin, &record.payment_hash)?
            }
            (None, Some(preimage)) => ensure!(
                super::canonical_secret(preimage)
                    && hex::encode(Sha256::digest(hex::decode(preimage)?)) == record.payment_hash,
                "Original provider preimage changed"
            ),
            _ => anyhow::bail!("Mixed provider earnings proof"),
        }
        Ok(())
    }
    fn verification(&self) -> crate::wallet::profits::ReceiptVerification {
        crate::wallet::profits::ReceiptVerification {
            time_basis: "first_verified".into(),
            verified_at: self.verified_at.clone(),
            proof_basis: if self.attestation.is_some() {
                "provider_attestation"
            } else {
                "invoice_preimage"
            }
            .into(),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NativeSettlement {
    invoice: String,
    payment_hash: String,
    paid_sats: u64,
    paid_msats: u64,
    settle_date: u64,
}
impl NativeSettlement {
    pub(super) fn from_invoice(record: &SellerRecord, invoice: &Invoice) -> Result<Self> {
        let proof = Self {
            invoice: invoice.bolt11.clone(),
            payment_hash: invoice.payment_hash.clone(),
            paid_sats: invoice.paid_sats.context("Original paid amount missing")?,
            paid_msats: invoice
                .paid_msats
                .context("Original paid millisats missing")?,
            settle_date: invoice
                .settle_date
                .context("Original settlement time missing")?,
        };
        proof.validate(record)?;
        Ok(proof)
    }
    fn validate(&self, record: &SellerRecord) -> Result<()> {
        let signed: Bolt11Invoice = self.invoice.parse()?;
        let expected_msats = record
            .binding
            .price_sats
            .checked_mul(1000)
            .context("Amount overflow")?;
        ensure!(
            record.phase == Phase::Settled
                && record.cashu_receive.is_none()
                && record.bolt11.as_deref() == Some(self.invoice.as_str())
                && self.payment_hash == record.payment_hash
                && signed.currency() == Currency::Bitcoin
                && signed.payment_hash().to_string() == record.payment_hash
                && signed.amount_milli_satoshis() == Some(expected_msats)
                && self.paid_sats == record.binding.price_sats
                && self.paid_msats == expected_msats
                && self.settle_date >= signed.duration_since_epoch().as_secs()
                && self.settle_date > 0,
            "Original native earnings evidence changed"
        );
        self.timestamp()?;
        Ok(())
    }
    fn timestamp(&self) -> Result<String> {
        let seconds = i64::try_from(self.settle_date)?;
        Ok(chrono::DateTime::from_timestamp(seconds, 0)
            .context("Invalid settlement time")?
            .to_rfc3339())
    }
}

pub(super) fn validate_record(record: &SellerRecord) -> Result<()> {
    if let Some(source) = record.revenue_source {
        ensure!(
            matches!(
                source,
                ProfitSource::ContentFileSale | ProfitSource::FixedFilmSale
            ),
            "Invalid invoice revenue classification"
        );
        ensure!(
            matches!(
                (source, record.binding.rental.is_some()),
                (ProfitSource::ContentFileSale, false) | (ProfitSource::FixedFilmSale, true)
            ),
            "Invoice revenue terms changed"
        );
    }
    if let Some(proof) = &record.native_settlement {
        ensure!(
            record.revenue_source.is_some(),
            "Unenrolled invoice earnings proof"
        );
        proof.validate(record)?;
    }
    if let Some(proof) = &record.provider_settlement {
        ensure!(
            record.revenue_source.is_some() && record.native_settlement.is_none(),
            "Mixed invoice earnings evidence"
        );
        proof.validate(record)?;
    }
    Ok(())
}

pub(crate) async fn reconcile(data_dir: &Path) -> Result<u64> {
    let directory = data_dir.join("content-lightning");
    let Some(journal) = Journal::inspect(data_dir).await? else {
        return Ok(0);
    };
    let mut candidates = Vec::new();
    let mut scanned = 0;
    for entry in std::fs::read_dir(&directory)? {
        scanned += 1;
        ensure!(
            scanned <= 100_000,
            "Invoice earnings scan requires reconciliation"
        );
        let name = entry?.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_prefix("seller-"))
            .and_then(|s| s.strip_suffix(".json"))
        else {
            continue;
        };
        let Some(raw) = journal.read::<SellerRecord>("seller", id)? else {
            continue;
        };
        ensure!(
            raw.binding.id == id,
            "Original invoice filename binding changed"
        );
        if raw.revenue_source.is_none() || raw.phase != Phase::Settled {
            continue;
        }
        let record = journal
            .seller(&raw.binding)?
            .context("Original seller missing")?;
        candidates.push(record);
    }
    drop(journal);
    if candidates.is_empty() {
        return Ok(0);
    }
    let identity = crate::identity::NodeIdentity::load_existing(&data_dir.join("identity")).await?;
    let seller = identity.did_key()?;
    ensure!(
        candidates.iter().all(|r| r.binding.seller_did == seller),
        "Invoice earnings belong to another seller"
    );
    let mut unknown = candidates
        .iter()
        .filter(|r| r.native_settlement.is_none() && r.provider_settlement.is_none())
        .try_fold(0u64, |sum, r| {
            sum.checked_add(r.binding.price_sats)
                .context("Unknown earnings overflow")
        })?;
    let directory = data_dir.to_owned();
    let known = tokio::task::spawn_blocking(move || {
        crate::wallet::profits::recorded_receipt_ids(&directory)
    })
    .await??;
    let mut written = 0;
    for record in candidates {
        if record.native_settlement.is_none() && record.provider_settlement.is_none() {
            continue;
        }
        ensure!(
            record.binding.seller_did == seller,
            "Invoice earnings belong to another seller"
        );
        let (timestamp, verification) = if let Some(proof) = &record.native_settlement {
            (proof.timestamp()?, None)
        } else {
            let proof = record
                .provider_settlement
                .as_ref()
                .context("Original settlement missing")?;
            (proof.verified_at.clone(), Some(proof.verification()))
        };
        let digest = hex::encode(Sha256::digest(serde_json::to_vec(&(
            "archipelago.profits.content-invoice.v1",
            &seller,
            &record.binding.id,
        ))?));
        let operation_id = format!("content-invoice:lightning:v1:{digest}");
        let receipt = ProfitEntry {
            receipt_id: format!("{operation_id}:settled"),
            operation_id,
            source: record
                .revenue_source
                .context("Original classification missing")?,
            status: ReceiptStatus::Confirmed,
            gross_sats: record.binding.price_sats,
            unclassified_excess_sats: None,
            fee_sats: None,
            net_sats: None,
            currency: "BTC".into(),
            denomination: "sat".into(),
            network: "mainnet".into(),
            rail: "lightning".into(),
            timestamp,
            verification,
            reverses_receipt_id: None,
        };
        if written == 64 && !known.contains(&receipt.receipt_id) {
            unknown = unknown
                .checked_add(receipt.gross_sats)
                .context("Pending earnings overflow")?;
            continue;
        }
        if crate::wallet::profits::record_receipt(data_dir, receipt).await? {
            written += 1;
        }
    }
    Ok(unknown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[tokio::test]
    async fn provider_earnings_retains_first_verification_without_inventing_paid_time_or_net() {
        let root = tempfile::tempdir().unwrap();
        let identity = crate::identity::NodeIdentity::load_or_create(&root.path().join("identity"))
            .await
            .unwrap();
        let binding = super::super::Binding {
            id: uuid::Uuid::new_v4().to_string(),
            buyer_did: crate::identity::did_key_from_pubkey_hex(&hex::encode([2; 32])).unwrap(),
            seller_did: identity.did_key().unwrap(),
            content_id: "fixture".into(),
            price_sats: 8,
            rental: None,
        };
        let journal = Journal::open(root.path()).await.unwrap();
        journal
            .prepare_revenue_seller_source(
                binding.clone(),
                Some(super::super::RetainedFile {
                    sha256: "a".repeat(64),
                    size: 10,
                    filename: "fixture.txt".into(),
                    mime_type: "text/plain".into(),
                }),
                Some(ProfitSource::ContentFileSale),
            )
            .unwrap();
        let pin = super::super::tests::cashu_pin(&binding, Currency::Bitcoin);
        journal.pin_cashu_receive(&binding, pin.clone()).unwrap();
        let response =
            serde_json::json!({"status":"OK","pr":pin.invoice(),"settled":true,"preimage":null});
        let record = journal
            .observe_cashu_receive(&binding, &response, false)
            .unwrap();
        let first = record.provider_settlement.clone().unwrap();
        let mut changed = record.clone();
        changed.provider_settlement.as_mut().unwrap().verified_at = "2000-01-01T00:00:00Z".into();
        assert!(journal.save_seller(&changed).is_err());
        assert!(
            journal
                .observe_cashu_receive(&binding, &response, false)
                .unwrap()
                .provider_settlement
                == Some(first.clone())
        );
        drop(journal);
        let summary = crate::wallet::profits::get_networking_profits(root.path())
            .await
            .unwrap();
        assert_eq!(summary.total_sats, Some(8));
        assert_eq!(summary.net_sats, None);
        assert_eq!(summary.fee_sats, None);
        let entry = &summary.recent[0];
        let verification = entry.verification.as_ref().unwrap();
        assert_eq!(verification.time_basis, "first_verified");
        assert_eq!(verification.proof_basis, "provider_attestation");
        assert_eq!(verification.verified_at, first.verified_at);
        assert_eq!(entry.timestamp, first.verified_at);
        let original = std::fs::read(root.path().join("wallet/profits-receipts-v2.json")).unwrap();
        reconcile(root.path()).await.unwrap();
        assert_eq!(
            std::fs::read(root.path().join("wallet/profits-receipts-v2.json")).unwrap(),
            original
        );
        assert!(!root.path().join("wallet/ecash.json").exists());
    }

    fn invoice(record: &SellerRecord, currency: Currency) -> Invoice {
        let key = bitcoin::secp256k1::SecretKey::from_slice(&[7; 32]).unwrap();
        let bolt11 = lightning_invoice::InvoiceBuilder::new(currency)
            .description("isolated earnings fixture".into())
            .payment_hash(bitcoin::hashes::sha256::Hash::from_str(&record.payment_hash).unwrap())
            .payment_secret(lightning_invoice::PaymentSecret([42; 32]))
            .amount_milli_satoshis(record.binding.price_sats * 1000)
            .duration_since_epoch(std::time::Duration::from_secs(1000))
            .min_final_cltv_expiry_delta(144)
            .build_signed(|message| {
                bitcoin::secp256k1::Secp256k1::new().sign_ecdsa_recoverable(message, &key)
            })
            .unwrap()
            .to_string();
        Invoice {
            payment_hash: record.payment_hash.clone(),
            bolt11,
            price_sats: record.binding.price_sats,
            state: "SETTLED".into(),
            paid_sats: Some(record.binding.price_sats),
            paid_msats: Some(record.binding.price_sats * 1000),
            settle_date: Some(1234),
        }
    }

    #[tokio::test]
    async fn native_earnings_write_budget_keeps_the_65th_receipt_unknown_until_recorded() {
        let root = tempfile::tempdir().unwrap();
        let identity = crate::identity::NodeIdentity::load_or_create(&root.path().join("identity"))
            .await
            .unwrap();
        let journal = Journal::open(root.path()).await.unwrap();
        for _ in 0..65 {
            let binding = super::super::Binding {
                id: uuid::Uuid::new_v4().to_string(),
                buyer_did: crate::identity::did_key_from_pubkey_hex(&hex::encode([2; 32])).unwrap(),
                seller_did: identity.did_key().unwrap(),
                content_id: "fixture".into(),
                price_sats: 8,
                rental: None,
            };
            let mut record = journal
                .prepare_revenue_seller_source(binding, None, Some(ProfitSource::ContentFileSale))
                .unwrap();
            record.observe(invoice(&record, Currency::Bitcoin)).unwrap();
            journal.save_seller(&record).unwrap();
        }
        drop(journal);
        let first = crate::wallet::profits::get_networking_profits(root.path())
            .await
            .unwrap();
        assert_eq!(first.total_sats, Some(64 * 8));
        assert_eq!(first.unknown_sats, Some(8));
        assert!(!first.history_complete);
        assert_eq!(first.recent.len(), 64);
        let second = crate::wallet::profits::get_networking_profits(root.path())
            .await
            .unwrap();
        assert_eq!(second.total_sats, Some(65 * 8));
        assert_eq!(second.unknown_sats, Some(0));
        assert_eq!(second.recent.len(), 65);
    }

    #[tokio::test]
    async fn native_earnings_original_time_exactly_once_and_no_old_enrollment() {
        let root = tempfile::tempdir().unwrap();
        let identity = crate::identity::NodeIdentity::load_or_create(&root.path().join("identity"))
            .await
            .unwrap();
        let binding = super::super::Binding {
            id: uuid::Uuid::new_v4().to_string(),
            buyer_did: crate::identity::did_key_from_pubkey_hex(&hex::encode([2; 32])).unwrap(),
            seller_did: identity.did_key().unwrap(),
            content_id: "fixture".into(),
            price_sats: 8,
            rental: None,
        };
        let journal = Journal::open(root.path()).await.unwrap();
        let mut record = journal
            .prepare_revenue_seller_source(
                binding.clone(),
                None,
                Some(ProfitSource::ContentFileSale),
            )
            .unwrap();
        record.observe(invoice(&record, Currency::Bitcoin)).unwrap();
        assert!(record.native_settlement.is_some());
        journal.save_seller(&record).unwrap();
        // A provider observation on an existing unenrolled operation cannot
        // create accounting history, even when the provider supplies a date.
        let mut old_binding = binding.clone();
        old_binding.id = uuid::Uuid::new_v4().to_string();
        let mut old = journal.prepare_seller(old_binding.clone()).unwrap();
        old.observe(invoice(&old, Currency::Bitcoin)).unwrap();
        journal.save_seller(&old).unwrap();
        assert!(journal
            .prepare_revenue_seller_source(old_binding, None, Some(ProfitSource::ContentFileSale))
            .unwrap()
            .revenue_source
            .is_none());
        let mut tampered = record.clone();
        tampered.native_settlement.as_mut().unwrap().settle_date += 1;
        assert!(journal.save_seller(&tampered).is_err());
        drop(journal);
        // Ledger contention never changes settled delivery; a later read retries.
        std::fs::create_dir_all(root.path().join("wallet")).unwrap();
        let lock = root.path().join("wallet/profits-receipts-v2.lock");
        std::fs::write(&lock, b"test-held").unwrap();
        assert!(reconcile(root.path()).await.is_err());
        std::fs::remove_file(lock).unwrap();
        let summary = crate::wallet::profits::get_networking_profits(root.path())
            .await
            .unwrap();
        assert_eq!(summary.total_sats, Some(8));
        assert_eq!(summary.recent.len(), 1);
        assert_eq!(
            summary.recent[0].timestamp,
            chrono::DateTime::from_timestamp(1234, 0)
                .unwrap()
                .to_rfc3339()
        );
        let path = root.path().join("wallet/profits-receipts-v2.json");
        let original = std::fs::read(&path).unwrap();
        reconcile(root.path()).await.unwrap();
        assert_eq!(std::fs::read(path).unwrap(), original);
        assert!(!root.path().join("wallet/ecash.json").exists());
    }

    #[tokio::test]
    async fn native_earnings_missing_time_wrong_network_or_inexact_amount_never_invents_revenue() {
        let root = tempfile::tempdir().unwrap();
        let identity = crate::identity::NodeIdentity::load_or_create(&root.path().join("identity"))
            .await
            .unwrap();
        let journal = Journal::open(root.path()).await.unwrap();
        for case in 0..4 {
            let binding = super::super::Binding {
                id: uuid::Uuid::new_v4().to_string(),
                buyer_did: crate::identity::did_key_from_pubkey_hex(&hex::encode([2; 32])).unwrap(),
                seller_did: identity.did_key().unwrap(),
                content_id: "fixture".into(),
                price_sats: 8,
                rental: None,
            };
            let mut record = journal
                .prepare_revenue_seller_source(binding, None, Some(ProfitSource::ContentFileSale))
                .unwrap();
            let mut observed = invoice(
                &record,
                if case == 1 {
                    Currency::Regtest
                } else {
                    Currency::Bitcoin
                },
            );
            match case {
                0 => observed.settle_date = None,
                2 => observed.paid_msats = Some(8001),
                3 => observed.settle_date = Some(999),
                _ => {}
            }
            record.observe(observed).unwrap();
            assert_eq!(record.phase, Phase::Settled);
            assert!(record.native_settlement.is_none());
            journal.save_seller(&record).unwrap();
        }
        drop(journal);
        assert_eq!(reconcile(root.path()).await.unwrap(), 32);
        let summary = crate::wallet::profits::get_networking_profits(root.path())
            .await
            .unwrap();
        assert_eq!(summary.unknown_sats, Some(32));
        assert!(!summary.history_complete);
        assert!(!root.path().join("wallet/profits-receipts-v2.json").exists());
    }
}
