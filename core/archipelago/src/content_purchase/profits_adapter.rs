//! Trusted forward Cashu accounting. New seller offers explicitly enroll their
//! revenue category; only the original committed receive supplies settlement time.
//! Historical records without either field remain unclassified, never backfilled.
//! The legacy adapter below still refuses incomplete old producer evidence.
use super::{Journal, SellerPhase, SellerRecord};
use crate::wallet::{ecash::EcashNetwork, profits::ProfitEntry};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};

/// Diagnostic retry binding, NOT an authorization token or ingestible receipt.
/// It is recomputed from the validated seller journal, never accepted from RPC.
/// Versioning/strict decoding prevents optional caller fields upgrading authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RetryBinding {
    version: u8,
    operation_id: String,
    receipt_id: String,
    contract_hash: String,
    gross_token_sats: u64,
    amount_received_sats: u64,
}
impl RetryBinding {
    fn ensure_same_retry(&self, original: &Self) -> Result<()> {
        ensure!(
            self.version == 1 && original.version == 1,
            "Unsupported profit retry binding"
        );
        ensure!(
            self == original,
            "Original profit operation changed; do not allocate a new operation"
        );
        Ok(())
    }
}

#[derive(Debug)]
struct MissingProfitEvidence {
    binding: RetryBinding,
    fields: [&'static str; 3],
}
impl std::fmt::Display for MissingProfitEvidence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Content settlement cannot become profit: missing {} (original operation {})",
            self.fields.join(", "),
            self.binding.operation_id
        )
    }
}
impl std::error::Error for MissingProfitEvidence {}

fn settlement_binding(record: &SellerRecord, local_seller_did: &str) -> Result<RetryBinding> {
    // Child of content_purchase: use its actual record/receipt validation, including
    // durable token binding and receipt contract hash. Do not reimplement a model.
    record.validate()?;
    let contract = &record.contract;
    ensure!(
        contract.seller_did == local_seller_did,
        "Settlement belongs to another recipient"
    );
    ensure!(
        contract.network == EcashNetwork::Mainnet,
        "Unsupported profit settlement network"
    );
    let received = match &record.phase {
        SellerPhase::Settled { amount_received } => *amount_received,
        SellerPhase::ReceiptSaved(receipt) => receipt.amount_received,
        SellerPhase::Intent | SellerPhase::Cancelled => {
            anyhow::bail!("Original purchase is not settled")
        }
    };
    // Only this Cashu producer is supported: its validated PreparedToken and
    // receive_token_recoverable path bind the mint/unit/amount to the contract.
    // Original UUID is scoped to the authenticated local seller; NOT to mutable
    // terms, content name, amount, status, capability, current time or retries.
    let digest = super::hash(&serde_json::to_vec(&(
        "archipelago.profits.content-purchase.cashu.v1",
        &contract.seller_did,
        &contract.id,
    ))?);
    Ok(RetryBinding {
        version: 1,
        operation_id: format!("content-purchase:cashu:v1:{digest}"),
        receipt_id: format!("content-purchase:cashu:v1:{digest}:settled"),
        // A changed immutable payload conflicts under the SAME identity.
        contract_hash: contract.context_hash()?,
        gross_token_sats: contract.gross_token_sats,
        amount_received_sats: received,
    })
}

fn prepare_receipt(record: &SellerRecord, local_seller_did: &str) -> Result<ProfitEntry> {
    let binding = settlement_binding(record, local_seller_did)?;
    // No pending row: Intent is refused, and Settled/ReceiptSaved share one final
    // key. No Utc::now(), offer/acceptance-time substitution, fee=0, or category
    // inference from content_id, MIME, generic receive history or wallet balance.
    // Token gross and received amount above are transfer facts, not an approved
    // revenue/fee split. Neither a filename nor a fee-funded token supplies it.
    Err(MissingProfitEvidence {
        binding,
        fields: [
            "contract_bound_profit_source",
            "original_settled_at",
            "recipient_revenue_gross_sats",
        ],
    }
    .into())
}

impl Journal {
    /// Dormant integration seam; no settlement/RPC caller is enabled by this patch.
    /// The already-held local seller journal is the only producer input; use the
    /// node identity, not a recipient/category/rail/status supplied by the buyer.
    /// Current producer schema ALWAYS refuses before record_receipt. Do not bypass
    /// this refusal with caller assertions. Adding producer evidence requires review
    /// of original-operation coverage/nonempty-wallet reconciliation BEFORE enablement.
    pub(crate) async fn record_settled_profit(
        &self,
        identity: &crate::identity::NodeIdentity,
        original_purchase_id: &str,
    ) -> Result<bool> {
        let record = self
            .seller(original_purchase_id)
            .await?
            .context("Original seller settlement is not durable")?;
        let entry = prepare_receipt(&record, &identity.did_key()?)?;
        // No caller-selectable destination: keep the ledger in this journal's root.
        let data_dir = self
            .directory
            .parent()
            .context("Purchase journal root missing")?;
        crate::wallet::profits::record_receipt(data_dir, entry).await
    }
}

/// Private seller-owned provenance, persisted before a newly issued offer.
/// Not part of client JSON and never inferred from a content ID or filename.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ForwardProfitTerms {
    offer: crate::content_purchase_protocol::Offer,
    source: crate::wallet::profits::ProfitSource,
}
impl Journal {
    pub(crate) async fn pin_forward_profit_offer(
        &self,
        offer: &crate::content_purchase_protocol::Offer,
        source: crate::wallet::profits::ProfitSource,
    ) -> Result<()> {
        use crate::wallet::profits::ProfitSource;
        ensure!(
            matches!(
                source,
                ProfitSource::ContentFileSale
                    | ProfitSource::FixedFilmSale
                    | ProfitSource::MeteredFilmStream
            ),
            "Unsupported content revenue source"
        );
        offer.validate()?;
        let terms = ForwardProfitTerms {
            offer: offer.clone(),
            source,
        };
        if let Some(old) = self
            .read::<ForwardProfitTerms>("profit-terms", &offer.id)
            .await?
        {
            ensure!(old == terms, "Original earnings offer changed");
            return Ok(());
        }
        self.write("profit-terms", &offer.id, &terms).await
    }
}

/// Retry only forward-enrolled, durably settled sales when earnings are read.
/// This closes the crash window after payment completion without another debit.
/// A bounded pass skips already-accounted receipts; old wallet history is never
/// scanned or reclassified. Original journal errors remain visible, not zero.
pub(crate) async fn reconcile_forward_profits(data_dir: &std::path::Path) -> Result<u64> {
    let directory = data_dir.join("content-purchases");
    let mut entries = match tokio::fs::read_dir(&directory).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error.into()),
    };
    let dir = data_dir.to_owned();
    let known =
        tokio::task::spawn_blocking(move || crate::wallet::profits::recorded_receipt_ids(&dir))
            .await??;
    let mut candidates = Vec::new();
    let mut scanned = 0usize;
    while let Some(entry) = entries.next_entry().await? {
        scanned += 1;
        ensure!(
            scanned <= 100_000,
            "Forward earnings scan requires reconciliation"
        );
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(id) = name
            .strip_prefix("profit-terms-")
            .and_then(|s| s.strip_suffix(".json"))
        else {
            continue;
        };
        candidates.push(id.to_owned());
    }
    candidates.sort();
    let mut pending = Vec::new();
    if !candidates.is_empty() {
        let journal = Journal::open(data_dir).await?;
        for id in candidates {
            let Some(record) = journal.seller(&id).await? else {
                continue;
            };
            if !matches!(
                record.phase,
                SellerPhase::Settled { .. } | SellerPhase::ReceiptSaved(_)
            ) {
                continue;
            }
            let digest = super::hash(&serde_json::to_vec(&(
                "archipelago.profits.content-purchase.cashu.v1",
                &record.contract.seller_did,
                &record.contract.id,
            ))?);
            if !known.contains(&format!("content-purchase:cashu:v1:{digest}:settled")) {
                pending.push(id)
            }
        }
    }
    let mut recorded = 0usize;
    let mut unknown = 0u64;
    for id in pending {
        let Some(entry) = prepare_forward_receipt(data_dir, &id).await? else {
            continue;
        };
        if recorded == 64 {
            unknown = unknown
                .checked_add(entry.gross_sats)
                .context("Pending Cashu earnings overflow")?;
        } else if crate::wallet::profits::record_receipt(data_dir, entry).await? {
            recorded += 1;
        }
    }
    Ok(unknown)
}

/// Best-effort accounting AFTER durable payment and delivery receipt. Failures
/// never withdraw delivery or cause another debit. Replays use the same IDs.
pub(crate) async fn record_forward_profit(data_dir: &std::path::Path, id: &str) -> Result<bool> {
    let Some(entry) = prepare_forward_receipt(data_dir, id).await? else {
        return Ok(false);
    };
    crate::wallet::profits::record_receipt(data_dir, entry).await
}
async fn prepare_forward_receipt(
    data_dir: &std::path::Path,
    id: &str,
) -> Result<Option<ProfitEntry>> {
    use crate::wallet::profits::{ProfitSource, ReceiptStatus};
    let identity = crate::identity::NodeIdentity::load_existing(&data_dir.join("identity")).await?;
    // Release purchase lock before acquiring wallet lock: wallet -> purchase is
    // the established mutation order, never invert it during accounting reads.
    let (record, terms, binding) = {
        let journal = Journal::open(data_dir).await?;
        let Some(terms) = journal
            .read::<ForwardProfitTerms>("profit-terms", id)
            .await?
        else {
            return Ok(None);
        };
        let record = journal.seller(id).await?.context("Original sale missing")?;
        let binding = settlement_binding(&record, &identity.did_key()?)?;
        let envelope = journal
            .protocol_envelope("seller", id)
            .await?
            .context("Original accepted offer missing")?;
        ensure!(
            envelope.offer == terms.offer && envelope.contract()? == record.contract,
            "Original revenue terms changed"
        );
        ensure!(
            matches!(
                terms.source,
                ProfitSource::ContentFileSale
                    | ProfitSource::FixedFilmSale
                    | ProfitSource::MeteredFilmStream
            ),
            "Invalid sale classification"
        );
        (record, terms, binding)
    };
    let contract = &record.contract;
    let Some((received, at)) = crate::wallet::ecash::original_receive_evidence(
        data_dir,
        &contract.id,
        contract.network,
        &contract.mint_url,
        record
            .token_hash
            .as_deref()
            .context("Original sale token missing")?,
        &contract.context_hash()?,
        contract.minimum_net_sats,
    )
    .await?
    else {
        return Ok(None);
    };
    ensure!(
        received == binding.amount_received_sats && received >= terms.offer.seller_net_sats,
        "Original revenue credit changed"
    );
    // The agreed seller price is revenue; fee-funded token face value and any
    // denomination rounding excess are not additional sales or invented fees.
    let entry = ProfitEntry {
        receipt_id: binding.receipt_id,
        operation_id: binding.operation_id,
        source: terms.source,
        status: ReceiptStatus::Confirmed,
        gross_sats: terms.offer.seller_net_sats,
        unclassified_excess_sats: None,
        fee_sats: None,
        net_sats: None,
        currency: "BTC".into(),
        denomination: "sat".into(),
        network: "mainnet".into(),
        rail: "cashu".into(),
        timestamp: at,
        verification: None,
        reverses_receipt_id: None,
    };
    Ok(Some(entry))
}

// Actual child-module tests; native execution UNRUN pending admission.
#[cfg(test)]
mod tests {
    use super::*;

    fn settled() -> SellerRecord {
        let contract = super::super::Contract {
            version: 1,
            id: "12345678-1234-4234-8234-123456789abd".into(),
            buyer_did: crate::identity::did_key_from_pubkey_hex(&hex::encode([1; 32])).unwrap(),
            seller_did: crate::identity::did_key_from_pubkey_hex(&hex::encode([2; 32])).unwrap(),
            content_id: "film-1".into(),
            content_sha256: "ab".repeat(32),
            content_size: 1024,
            terms_sha256: "cd".repeat(32),
            network: EcashNetwork::Mainnet,
            mint_url: "https://mint.invalid".into(),
            gross_token_sats: 8,
            minimum_net_sats: 7,
            offered_at: 1000,
            expires_at: 2000,
        };
        SellerRecord {
            contract,
            accepted_at: 1100,
            token_hash: Some("ab".repeat(32)),
            phase: SellerPhase::Settled { amount_received: 7 },
        }
    }

    fn receipt_saved(record: &SellerRecord) -> SellerRecord {
        let mut next = record.clone();
        next.phase = SellerPhase::ReceiptSaved(super::super::Receipt {
            contract_hash: record.contract.context_hash().unwrap(),
            amount_received: 7,
            capability: "ef".repeat(32),
        });
        next
    }

    #[test]
    fn settled_and_receipt_saved_retry_have_identical_binding() {
        let record = settled();
        let a = settlement_binding(&record, &record.contract.seller_did).unwrap();
        let b = settlement_binding(&receipt_saved(&record), &record.contract.seller_did).unwrap();
        assert_eq!(a, b);
        b.ensure_same_retry(&a).unwrap();
        let wire = serde_json::to_vec(&a).unwrap();
        let restored: RetryBinding = serde_json::from_slice(&wire).unwrap();
        restored.ensure_same_retry(&a).unwrap();
        assert!(!String::from_utf8(wire).unwrap().contains("capability"));
    }

    #[test]
    fn changed_terms_keep_operation_identity_but_conflict_on_retry() {
        let record = settled();
        let original = settlement_binding(&record, &record.contract.seller_did).unwrap();
        let mut changed = record.clone();
        changed.contract.terms_sha256 = "ff".repeat(32);
        let changed = settlement_binding(&changed, &changed.contract.seller_did).unwrap();
        assert_eq!(original.operation_id, changed.operation_id);
        assert_eq!(original.receipt_id, changed.receipt_id);
        assert!(changed.ensure_same_retry(&original).is_err());
    }

    #[test]
    fn changed_settlement_amount_conflicts_without_new_operation() {
        let record = settled();
        let original = settlement_binding(&record, &record.contract.seller_did).unwrap();
        let mut changed = record.clone();
        changed.phase = SellerPhase::Settled { amount_received: 8 };
        let changed = settlement_binding(&changed, &changed.contract.seller_did).unwrap();
        assert_eq!(original.operation_id, changed.operation_id);
        assert!(changed.ensure_same_retry(&original).is_err());
    }

    #[test]
    fn pending_and_cancelled_never_mint_profit_entries() {
        let mut record = settled();
        for phase in [SellerPhase::Intent, SellerPhase::Cancelled] {
            record.phase = phase;
            record.token_hash = None;
            assert!(settlement_binding(&record, &record.contract.seller_did).is_err());
            assert!(prepare_receipt(&record, &record.contract.seller_did).is_err());
        }
    }

    #[test]
    fn wrong_recipient_testnet_and_unbound_credit_are_rejected() {
        let record = settled();
        assert!(settlement_binding(&record, &record.contract.buyer_did).is_err());
        let mut changed = record.clone();
        changed.contract.network = EcashNetwork::Testnet;
        assert!(settlement_binding(&changed, &changed.contract.seller_did).is_err());
        let mut changed = record.clone();
        changed.token_hash = None;
        assert!(settlement_binding(&changed, &changed.contract.seller_did).is_err());
        let mut changed = receipt_saved(&record);
        if let SellerPhase::ReceiptSaved(ref mut receipt) = changed.phase {
            receipt.contract_hash = "00".repeat(32);
        }
        assert!(settlement_binding(&changed, &changed.contract.seller_did).is_err());
    }

    #[test]
    fn identity_is_original_recipient_and_uuid_not_content_or_clock() {
        let record = settled();
        let original = settlement_binding(&record, &record.contract.seller_did).unwrap();
        let mut changed = record.clone();
        changed.contract.id = "12345678-1234-4234-8234-123456789abc".into();
        let other = settlement_binding(&changed, &changed.contract.seller_did).unwrap();
        assert_ne!(original.operation_id, other.operation_id);
        changed = record.clone();
        changed.contract.seller_did =
            crate::identity::did_key_from_pubkey_hex(&hex::encode([3; 32])).unwrap();
        let other = settlement_binding(&changed, &changed.contract.seller_did).unwrap();
        assert_ne!(original.operation_id, other.operation_id);
        changed.contract.id = changed.contract.id.to_uppercase();
        // A deliberately malformed literal must not be normalized into an ID.
        changed.contract.id.push(' ');
        assert!(settlement_binding(&changed, &changed.contract.seller_did).is_err());
    }

    #[test]
    fn generic_content_even_named_film_has_explicit_missing_fields() {
        let record = settled();
        for record in [record.clone(), receipt_saved(&record)] {
            let error = prepare_receipt(&record, &record.contract.seller_did).unwrap_err();
            let refusal = error.downcast_ref::<MissingProfitEvidence>().unwrap();
            assert_eq!(
                refusal.fields,
                [
                    "contract_bound_profit_source",
                    "original_settled_at",
                    "recipient_revenue_gross_sats",
                ]
            );
            assert_eq!(refusal.binding.amount_received_sats, 7);
            assert_eq!(refusal.binding.gross_token_sats, 8);
        }
    }

    #[test]
    fn retry_schema_rejects_unknown_fields_and_version_change() {
        let record = settled();
        let original = settlement_binding(&record, &record.contract.seller_did).unwrap();
        let mut wire = serde_json::to_value(&original).unwrap();
        wire["profit_source"] = serde_json::json!("fixed_film_sale");
        assert!(serde_json::from_value::<RetryBinding>(wire).is_err());
        let mut changed = original.clone();
        changed.version = 2;
        assert!(changed.ensure_same_retry(&original).is_err());
        assert!(changed.ensure_same_retry(&changed).is_err());
    }

    #[tokio::test]
    async fn refusal_retries_preserve_nonempty_wallet_and_purchase_bytes() {
        let root = tempfile::TempDir::new().unwrap();
        let identity = crate::identity::NodeIdentity::load_or_create(&root.path().join("identity"))
            .await
            .unwrap();
        let mut record = settled();
        record.contract.seller_did = identity.did_key().unwrap();
        let journal = Journal::open(root.path()).await.unwrap();
        journal
            .write("seller", &record.contract.id, &record)
            .await
            .unwrap();
        let seller_path = journal.path("seller", &record.contract.id).unwrap();
        let seller_before = std::fs::read(&seller_path).unwrap();
        std::fs::create_dir(root.path().join("wallet")).unwrap();
        let histories = [
            ("ecash.json", br#"{"transactions":[{"kind":"receive","amount":41}],"proofs":[{"retained":true}]}"#.as_slice()),
            ("profits.json", br#"{"total_sats":99,"recent":[]}"#.as_slice()),
            ("profits-receipts-v2.json", br#"{"retained_existing_history":true}"#.as_slice()),
        ];
        for (name, bytes) in &histories {
            std::fs::write(root.path().join("wallet").join(name), bytes).unwrap();
        }
        drop(journal);
        for _ in 0..2 {
            // Reopen the actual journal: response-loss/restart retries must not
            // allocate a new profit identity or repair existing wallet bytes.
            let journal = Journal::open(root.path()).await.unwrap();
            let error = journal
                .record_settled_profit(&identity, &record.contract.id)
                .await
                .unwrap_err();
            assert!(error.downcast_ref::<MissingProfitEvidence>().is_some());
        }
        assert_eq!(std::fs::read(seller_path).unwrap(), seller_before);
        for (name, bytes) in &histories {
            assert_eq!(
                std::fs::read(root.path().join("wallet").join(name))
                    .unwrap()
                    .as_slice(),
                *bytes
            );
        }
        for name in [
            "profits-receipts-v2.lock",
            "profits-receipts-v2.pending",
            "profits-receipts-v2.initialized",
        ] {
            assert!(!root.path().join("wallet").join(name).exists());
        }
    }
}
