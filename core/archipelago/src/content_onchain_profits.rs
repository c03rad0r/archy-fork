//! Seller-bound confirmed outputs and original block headers, never wallet totals.
use super::{Journal, Record};
use crate::{
    content_onchain::ChainNetwork,
    wallet::profits::{ProfitEntry, ProfitSource, ReceiptStatus},
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, path::Path};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConfirmedOutput {
    pub txid: String,
    pub raw_tx_hex: String,
    pub output_index: u32,
    pub amount_sats: u64,
    pub block_hash: String,
    pub block_height: u64,
    pub raw_header_hex: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settlement {
    pub outputs: Vec<ConfirmedOutput>,
}
impl Settlement {
    pub(crate) fn validate(&self, record: &Record) -> Result<()> {
        ensure!(
            record.paid
                && record.network == ChainNetwork::Mainnet
                && !self.outputs.is_empty()
                && self.outputs.len() <= 64,
            "Invalid on-chain revenue settlement"
        );
        let script = record
            .quote()?
            .context("Original seller address missing")?
            .script()?;
        let mut seen = HashSet::new();
        let mut amount = 0u64;
        let mut heights = std::collections::HashMap::new();
        for output in &self.outputs {
            ensure!(
                seen.insert((&output.txid, output.output_index)) && output.block_height > 0,
                "Duplicate or unconfirmed earnings output"
            );
            ensure!(
                output.raw_tx_hex.len() <= 16_000
                    && output
                        .raw_header_hex
                        .as_ref()
                        .is_none_or(|header| header.len() == 160),
                "Invalid retained chain evidence size"
            );
            use std::str::FromStr;
            bitcoin::BlockHash::from_str(&output.block_hash)?;
            if let Some(previous) = heights.insert(output.block_height, &output.block_hash) {
                ensure!(
                    previous == &output.block_hash,
                    "Conflicting confirmed block mapping"
                );
            }
            let tx: bitcoin::Transaction =
                bitcoin::consensus::deserialize(&hex::decode(&output.raw_tx_hex)?)?;
            let header = output
                .raw_header_hex
                .as_ref()
                .map(|raw| -> Result<bitcoin::block::Header> {
                    Ok(bitcoin::consensus::deserialize(&hex::decode(raw)?)?)
                })
                .transpose()?;
            let txout = tx
                .output
                .get(output.output_index as usize)
                .context("Original output missing")?;
            ensure!(
                tx.compute_txid().to_string() == output.txid
                    && txout.script_pubkey == script
                    && txout.value.to_sat() == output.amount_sats
                    && output.amount_sats > 0
                    && header.as_ref().is_none_or(|h| h.block_hash().to_string()
                        == output.block_hash
                        && h.time > 0),
                "Original confirmed earnings output changed"
            );
            amount = amount
                .checked_add(output.amount_sats)
                .filter(|v| *v <= 2_100_000_000_000_000)
                .context("Output total overflow")?;
        }
        ensure!(
            amount >= record.binding.price_sats,
            "Original seller outputs underpaid"
        );
        Ok(())
    }
    pub(crate) fn complete(&self) -> bool {
        self.outputs.iter().all(|o| o.raw_header_hex.is_some())
    }
    pub(crate) fn preserves(&self, original: &Self) -> bool {
        self.outputs.len() == original.outputs.len()
            && self
                .outputs
                .iter()
                .zip(&original.outputs)
                .all(|(new, old)| {
                    let mut normalized = new.clone();
                    normalized.raw_header_hex = old.raw_header_hex.clone();
                    normalized == *old
                        && old
                            .raw_header_hex
                            .as_ref()
                            .is_none_or(|h| new.raw_header_hex.as_ref() == Some(h))
                })
    }
    fn timestamp(&self) -> Result<String> {
        let output = self
            .outputs
            .iter()
            .max_by_key(|o| o.block_height)
            .context("Missing original block")?;
        let header: bitcoin::block::Header = bitcoin::consensus::deserialize(&hex::decode(
            output
                .raw_header_hex
                .as_ref()
                .context("Original header pending")?,
        )?)?;
        let latest = header.time;
        Ok(chrono::DateTime::from_timestamp(i64::from(latest), 0)
            .context("Invalid original block time")?
            .to_rfc3339())
    }
}
pub(super) fn validate_record(record: &Record) -> Result<()> {
    if let Some(source) = record.revenue_source {
        ensure!(
            matches!(
                (source, record.binding.rental.is_some()),
                (ProfitSource::ContentFileSale, false) | (ProfitSource::FixedFilmSale, true)
            ),
            "Invalid on-chain revenue category"
        );
    }
    if let Some(proof) = &record.settlement {
        ensure!(
            record.revenue_source.is_some(),
            "Unenrolled on-chain income"
        );
        proof.validate(record)?;
    }
    Ok(())
}
async fn enrolled_records(data_dir: &Path) -> Result<Vec<Record>> {
    let Some(journal) = Journal::inspect(data_dir).await? else {
        return Ok(Vec::new());
    };
    let mut candidates = Vec::new();
    let mut scanned = 0usize;
    for entry in std::fs::read_dir(data_dir.join("content-onchain-seller"))? {
        scanned += 1;
        ensure!(
            scanned <= 100_000,
            "On-chain earnings scan requires reconciliation"
        );
        let name = entry?.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_prefix("seller-"))
            .and_then(|s| s.strip_suffix(".json"))
        else {
            continue;
        };
        let Some(raw) = journal.read::<Record>("seller", id)? else {
            continue;
        };
        ensure!(
            raw.binding.id == id,
            "Original on-chain filename binding changed"
        );
        if raw.revenue_source.is_none() || !raw.paid {
            continue;
        }
        candidates.push(
            journal
                .load(&raw.binding)?
                .context("Original seller missing")?,
        );
    }
    drop(journal);
    Ok(candidates)
}

pub(crate) async fn pending(data_dir: &Path) -> Result<Vec<Record>> {
    let pending: Vec<_> = enrolled_records(data_dir)
        .await?
        .into_iter()
        .filter(|r| r.settlement.as_ref().is_some_and(|p| !p.complete()))
        .collect();
    if !pending.is_empty() {
        let identity =
            crate::identity::NodeIdentity::load_existing(&data_dir.join("identity")).await?;
        let seller = identity.did_key()?;
        ensure!(
            pending.iter().all(|r| r.binding.seller_did == seller),
            "Pending earnings belong to another seller"
        );
    }
    Ok(pending)
}

pub(crate) async fn retain_headers(
    data_dir: &Path,
    original: &Record,
    enriched: Settlement,
) -> Result<()> {
    let journal = Journal::update_existing(data_dir)
        .await?
        .context("Original seller journal missing")?;
    let mut current = journal
        .load(&original.binding)?
        .context("Original seller missing")?;
    let old = current
        .settlement
        .as_ref()
        .context("Original output evidence missing")?;
    ensure!(
        enriched.preserves(old),
        "Original output evidence changed during header lookup"
    );
    enriched.validate(&current)?;
    current.settlement = Some(enriched);
    journal.save(&current)
}

pub(crate) async fn reconcile(data_dir: &Path) -> Result<u64> {
    let candidates = enrolled_records(data_dir).await?;
    if candidates.is_empty() {
        return Ok(0);
    }
    let identity = crate::identity::NodeIdentity::load_existing(&data_dir.join("identity")).await?;
    let seller = identity.did_key()?;
    ensure!(
        candidates.iter().all(|r| r.binding.seller_did == seller),
        "On-chain earnings belong to another seller"
    );
    let mut unknown = candidates
        .iter()
        .filter(|r| r.settlement.as_ref().is_none_or(|p| !p.complete()))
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
        if record
            .settlement
            .as_ref()
            .is_none_or(|proof| !proof.complete())
        {
            continue;
        }
        ensure!(
            record.binding.seller_did == seller,
            "On-chain earnings belong to another seller"
        );
        let digest = hex::encode(Sha256::digest(serde_json::to_vec(&(
            "archipelago.profits.onchain.v1",
            &seller,
            &record.binding.id,
        ))?));
        let operation_id = format!("content-onchain:v1:{digest}");
        let entry = ProfitEntry {
            receipt_id: format!("{operation_id}:settled"),
            operation_id,
            source: record.revenue_source.context("Original category missing")?,
            status: ReceiptStatus::Confirmed,
            gross_sats: record.binding.price_sats,
            unclassified_excess_sats: Some(
                record
                    .settlement
                    .as_ref()
                    .context("Original outputs missing")?
                    .outputs
                    .iter()
                    .try_fold(0u64, |sum, out| {
                        sum.checked_add(out.amount_sats).context("Output overflow")
                    })?
                    .checked_sub(record.binding.price_sats)
                    .context("Underpaid revenue")?,
            ),
            fee_sats: None,
            net_sats: None,
            currency: "BTC".into(),
            denomination: "sat".into(),
            network: "mainnet".into(),
            rail: "onchain".into(),
            timestamp: record
                .settlement
                .as_ref()
                .context("Original chain evidence missing")?
                .timestamp()?,
            verification: None,
            reverses_receipt_id: None,
        };
        if written == 64 && !known.contains(&entry.receipt_id) {
            unknown = unknown
                .checked_add(entry.gross_sats)
                .context("Pending earnings overflow")?;
            continue;
        }
        if crate::wallet::profits::record_receipt(data_dir, entry).await? {
            written += 1;
        }
    }
    Ok(unknown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content_lightning::{Binding, RetainedFile};
    use crate::content_onchain_seller::{Allocation, Wallet};
    struct Fixture {
        address: String,
        proof: Settlement,
    }
    impl Wallet for Fixture {
        async fn preflight(&self, _: ChainNetwork) -> Result<()> {
            Ok(())
        }
        async fn allocate(&self) -> Result<String> {
            Ok(self.address.clone())
        }
        async fn received(&self, _: &str, _: u64) -> Result<bool> {
            Ok(true)
        }
        async fn received_with_evidence(
            &self,
            _: &str,
            _: u64,
        ) -> Result<(bool, Option<Settlement>)> {
            Ok((true, Some(self.proof.clone())))
        }
    }
    fn fixture() -> Fixture {
        let script = bitcoin::ScriptBuf::from_bytes(
            hex::decode(format!("0014{}", "11".repeat(20))).unwrap(),
        );
        let address = bitcoin::Address::from_script(&script, bitcoin::Network::Bitcoin)
            .unwrap()
            .to_string();
        let tx = bitcoin::Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![bitcoin::TxIn {
                previous_output: bitcoin::OutPoint::null(),
                script_sig: bitcoin::ScriptBuf::new(),
                sequence: bitcoin::Sequence::MAX,
                witness: bitcoin::Witness::default(),
            }],
            output: vec![bitcoin::TxOut {
                value: bitcoin::Amount::from_sat(600),
                script_pubkey: script,
            }],
        };
        let header = bitcoin::blockdata::constants::genesis_block(bitcoin::Network::Bitcoin).header;
        Fixture {
            address,
            proof: Settlement {
                outputs: vec![ConfirmedOutput {
                    txid: tx.compute_txid().to_string(),
                    raw_tx_hex: hex::encode(bitcoin::consensus::serialize(&tx)),
                    output_index: 0,
                    amount_sats: 600,
                    block_hash: header.block_hash().to_string(),
                    block_height: 1,
                    raw_header_hex: Some(hex::encode(bitcoin::consensus::serialize(&header))),
                }],
            },
        }
    }
    #[tokio::test]
    async fn paid_sale_later_retains_exact_output_evidence_once_without_repayment() {
        let root = tempfile::tempdir().unwrap();
        let identity = crate::identity::NodeIdentity::load_or_create(&root.path().join("identity"))
            .await
            .unwrap();
        let binding = Binding {
            id: uuid::Uuid::new_v4().to_string(),
            buyer_did: crate::identity::did_key_from_pubkey_hex(&hex::encode([2; 32])).unwrap(),
            seller_did: identity.did_key().unwrap(),
            content_id: "later-evidence".into(),
            price_sats: 546,
            rental: None,
        };
        let wallet = fixture();
        let journal = Journal::open(root.path()).await.unwrap();
        journal
            .prepare_revenue_selected(
                binding.clone(),
                RetainedFile {
                    sha256: "a".repeat(64),
                    size: 10,
                    filename: "later.txt".into(),
                    mime_type: "text/plain".into(),
                },
                ChainNetwork::Mainnet,
                None,
                Some(ProfitSource::ContentFileSale),
            )
            .unwrap();
        let no_proof = Fixture {
            address: wallet.address.clone(),
            proof: Settlement { outputs: vec![] },
        };
        let first = super::super::drive(&journal, &binding, true, &no_proof)
            .await
            .unwrap();
        assert!(first.paid && first.settlement.is_none());
        let mut invalid = wallet.proof.clone();
        invalid.outputs[0].amount_sats -= 1;
        let invalid_wallet = Fixture {
            address: wallet.address.clone(),
            proof: invalid,
        };
        let unchanged = super::super::drive(&journal, &binding, false, &invalid_wallet)
            .await
            .unwrap();
        assert_eq!(unchanged, first);
        let mut valid = wallet.proof.clone();
        valid.outputs[0].raw_header_hex = None;
        let valid_wallet = Fixture {
            address: wallet.address.clone(),
            proof: valid.clone(),
        };
        let recovered = super::super::drive(&journal, &binding, false, &valid_wallet)
            .await
            .unwrap();
        assert!(recovered.paid && recovered.settlement.is_some());
        assert_eq!(recovered.allocation, first.allocation);
        assert_eq!(recovered.binding, first.binding);
        assert_eq!(recovered.source, first.source);
        assert_eq!(recovered.settlement.as_ref(), Some(&valid));
        assert_eq!(
            super::super::drive(&journal, &binding, false, &valid_wallet)
                .await
                .unwrap(),
            recovered
        );
        drop(journal);
        let pending = crate::wallet::profits::get_networking_profits(root.path())
            .await
            .unwrap();
        assert_eq!(pending.unknown_sats, Some(546));
        assert!(pending.recent.is_empty());
        retain_headers(root.path(), &recovered, wallet.proof)
            .await
            .unwrap();
        let confirmed = crate::wallet::profits::get_networking_profits(root.path())
            .await
            .unwrap();
        assert_eq!(confirmed.total_sats, Some(546));
        assert_eq!(confirmed.unknown_sats, Some(0));
        assert_eq!(confirmed.recent.len(), 1);
        let first_receipt =
            std::fs::read(root.path().join("wallet/profits-receipts-v2.json")).unwrap();
        reconcile(root.path()).await.unwrap();
        assert_eq!(
            std::fs::read(root.path().join("wallet/profits-receipts-v2.json")).unwrap(),
            first_receipt
        );
    }
    #[tokio::test]
    async fn onchain_earnings_original_confirmed_output_and_block_time_replay_once() {
        let root = tempfile::tempdir().unwrap();
        let identity = crate::identity::NodeIdentity::load_or_create(&root.path().join("identity"))
            .await
            .unwrap();
        let binding = Binding {
            id: uuid::Uuid::new_v4().to_string(),
            buyer_did: crate::identity::did_key_from_pubkey_hex(&hex::encode([2; 32])).unwrap(),
            seller_did: identity.did_key().unwrap(),
            content_id: "fixture".into(),
            price_sats: 546,
            rental: None,
        };
        let source = RetainedFile {
            sha256: "a".repeat(64),
            size: 10,
            filename: "fixture.txt".into(),
            mime_type: "text/plain".into(),
        };
        let mut wallet = fixture();
        let completed = wallet.proof.clone();
        wallet.proof.outputs[0].raw_header_hex = None;
        let journal = Journal::open(root.path()).await.unwrap();
        journal
            .prepare_revenue_selected(
                binding.clone(),
                source.clone(),
                ChainNetwork::Mainnet,
                None,
                Some(ProfitSource::ContentFileSale),
            )
            .unwrap();
        let record = super::super::drive(&journal, &binding, true, &wallet)
            .await
            .unwrap();
        assert!(record.paid && record.settlement.is_some());
        assert!(matches!(record.allocation, Allocation::Ready { .. }));
        for case in 0..4 {
            let mut changed = record.clone();
            let output = &mut changed.settlement.as_mut().unwrap().outputs[0];
            match case {
                0 => output.amount_sats += 1,
                1 => output.output_index = 1,
                2 => output.block_hash = "ab".repeat(32),
                _ => output.block_height = 0,
            }
            assert!(journal.save(&changed).is_err());
        }
        let mut missing_binding = binding.clone();
        missing_binding.id = uuid::Uuid::new_v4().to_string();
        journal
            .prepare_revenue_selected(
                missing_binding.clone(),
                source.clone(),
                ChainNetwork::Mainnet,
                None,
                Some(ProfitSource::ContentFileSale),
            )
            .unwrap();
        let no_proof = Fixture {
            address: wallet.address.clone(),
            proof: Settlement { outputs: vec![] },
        };
        let missing = super::super::drive(&journal, &missing_binding, true, &no_proof)
            .await
            .unwrap();
        assert!(missing.paid && missing.settlement.is_none());
        let mut old_binding = binding.clone();
        old_binding.id = uuid::Uuid::new_v4().to_string();
        journal
            .prepare(old_binding.clone(), source.clone(), ChainNetwork::Mainnet)
            .unwrap();
        let old = journal
            .prepare_revenue_selected(
                old_binding,
                source,
                ChainNetwork::Mainnet,
                None,
                Some(ProfitSource::ContentFileSale),
            )
            .unwrap();
        assert!(old.revenue_source.is_none());
        drop(journal);
        let waiting = crate::wallet::profits::get_networking_profits(root.path())
            .await
            .unwrap();
        assert_eq!(waiting.unknown_sats, Some(1092));
        assert!(!waiting.history_complete);
        assert!(waiting.recent.is_empty());
        assert!(!root.path().join("wallet/profits-receipts-v2.json").exists());
        let mut wrong_header = completed.clone();
        wrong_header.outputs[0].raw_header_hex = Some("00".repeat(80));
        assert!(retain_headers(root.path(), &record, wrong_header)
            .await
            .is_err());
        // Header retention is a mutation and must wait for existing readers.
        let reader = Journal::inspect(root.path()).await.unwrap().unwrap();
        let directory = root.path().to_owned();
        let original_record = record.clone();
        let mut writer =
            tokio::spawn(
                async move { retain_headers(&directory, &original_record, completed).await },
            );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(25), &mut writer)
                .await
                .is_err()
        );
        drop(reader);
        writer.await.unwrap().unwrap();
        let summary = crate::wallet::profits::get_networking_profits(root.path())
            .await
            .unwrap();
        assert_eq!(summary.total_sats, Some(546));
        assert_eq!(summary.unknown_sats, Some(546)); // Overpayment is not extra sale revenue.
        assert_eq!(summary.recent.len(), 1);
        assert_eq!(summary.recent[0].unclassified_excess_sats, Some(54));
        assert_eq!(summary.recent[0].rail, "onchain");
        assert_eq!(
            summary.recent[0].timestamp,
            chrono::DateTime::from_timestamp(1231006505, 0)
                .unwrap()
                .to_rfc3339()
        );
        let path = root.path().join("wallet/profits-receipts-v2.json");
        let original = std::fs::read(&path).unwrap();
        reconcile(root.path()).await.unwrap();
        assert_eq!(std::fs::read(path).unwrap(), original);
        assert!(!root.path().join("wallet/ecash.json").exists());
    }
}
