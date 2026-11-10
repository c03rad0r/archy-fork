//! Receipt-derived accounting. No wallet receive-total inference or payout policy.
//! Only trusted settlement adapters may call record_receipt; no public write RPC.
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::Path;

#[path = "profits_legacy.rs"]
mod legacy;
// Existing content-server caller remains a legacy, unclassified writer. It cannot
// mint a confirmed film receipt from a generic download payment.
pub use legacy::record_content_sale;
const PROFITS_FILE: &str = "wallet/profits.json";
const RECEIPTS_FILE: &str = "wallet/profits-receipts-v2.json";
const INITIALIZED_FILE: &str = "wallet/profits-receipts-v2.initialized";
const LOCK_FILE: &str = "wallet/profits-receipts-v2.lock";
const PENDING_FILE: &str = "wallet/profits-receipts-v2.pending";
const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ENTRIES: usize = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfitSource {
    ContentFileSale,
    FixedFilmSale,
    MeteredFilmStream,
    CreatorTip,
    NetworkService,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptStatus {
    Confirmed,
    Pending,
    Unknown,
}

/// Amounts are integer mainnet BTC sats. Other denominations/networks fail closed;
/// adapters must not silently round msats, convert currency or mix test balances.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfitEntry {
    pub receipt_id: String,
    pub operation_id: String,
    pub source: ProfitSource,
    pub status: ReceiptStatus,
    /// Contracted gross revenue; unclassified excess is never sale revenue.
    pub gross_sats: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unclassified_excess_sats: Option<u64>,
    pub fee_sats: Option<u64>,
    pub net_sats: Option<u64>,
    pub currency: String,
    pub denomination: String,
    pub network: String,
    pub rail: String,
    pub timestamp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<ReceiptVerification>,
    pub reverses_receipt_id: Option<String>,
}

/// Custodial verification is an observation time, never an invented paid time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiptVerification {
    pub time_basis: String,
    pub verified_at: String,
    pub proof_basis: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiptLedger {
    pub version: u32,
    pub entries: Vec<ProfitEntry>,
}
impl Default for ReceiptLedger {
    fn default() -> Self {
        Self {
            version: 2,
            entries: Vec::new(),
        }
    }
}

/// Old breakdown keys remain serialized as null: generic content/service/routing
/// totals are not interchangeable with the four film/tip/network categories.
/// Updated clients use schema_version=2 and the explicitly named categories.
/// total_sats is explicitly confirmed gross, never the old receive heuristic.
#[derive(Debug, Clone, Serialize)]
pub struct ProfitsSummary {
    pub schema_version: u32,
    pub availability: String,
    pub currency: &'static str,
    pub denomination: &'static str,
    pub network: &'static str,
    pub accounting_basis: &'static str,
    pub total_sats: Option<u64>,
    pub fee_sats: Option<u64>,
    pub net_sats: Option<u64>,
    pub content_file_sale_sats: Option<u64>,
    pub fixed_film_sale_sats: Option<u64>,
    pub metered_film_stream_sats: Option<u64>,
    pub creator_tip_sats: Option<u64>,
    pub network_service_sats: Option<u64>,
    pub content_sales_sats: Option<u64>,
    pub streaming_revenue_sats: Option<u64>,
    pub routing_fees_sats: Option<u64>,
    pub pending_sats: Option<u64>,
    pub unknown_sats: Option<u64>,
    pub recent: Vec<ProfitEntry>,
    pub history_complete: bool,
    pub legacy_reported: Option<legacy::ProfitsSummary>,
}

fn add(a: u64, b: u64) -> Result<u64> {
    a.checked_add(b).context("profits overflow")
}
fn optional_add(a: Option<u64>, b: Option<u64>) -> Result<Option<u64>> {
    match (a, b) {
        (Some(a), Some(b)) => Ok(Some(add(a, b)?)),
        _ => Ok(None),
    }
}
fn category(source: ProfitSource) -> usize {
    match source {
        ProfitSource::ContentFileSale => 4,
        ProfitSource::FixedFilmSale => 0,
        ProfitSource::MeteredFilmStream => 1,
        ProfitSource::CreatorTip => 2,
        ProfitSource::NetworkService => 3,
    }
}
impl ProfitEntry {
    fn validate(&self) -> Result<()> {
        for id in [&self.receipt_id, &self.operation_id] {
            ensure!(
                !id.trim().is_empty() && id.len() <= 256 && !id.chars().any(char::is_control),
                "invalid receipt identity"
            );
        }
        ensure!(
            self.currency == "BTC" && self.denomination == "sat" && self.network == "mainnet",
            "unsupported denomination/network"
        );
        ensure!(
            matches!(
                self.rail.as_str(),
                "cashu" | "fedimint" | "lightning" | "onchain"
            ),
            "unsupported rail"
        );
        ensure!(self.timestamp.len() <= 64, "invalid effective timestamp");
        chrono::DateTime::parse_from_rfc3339(&self.timestamp)
            .context("invalid effective timestamp")?;
        if let Some(verification) = &self.verification {
            ensure!(
                verification.time_basis == "first_verified"
                    && verification.verified_at == self.timestamp
                    && matches!(
                        verification.proof_basis.as_str(),
                        "provider_attestation" | "invoice_preimage"
                    )
                    && self.rail == "lightning"
                    && self.fee_sats.is_none()
                    && self.net_sats.is_none(),
                "Invalid custodial receipt verification"
            );
        }
        if let Some(excess) = self.unclassified_excess_sats {
            ensure!(
                self.rail == "onchain"
                    && self
                        .gross_sats
                        .checked_add(excess)
                        .is_some_and(|n| n <= 2_100_000_000_000_000),
                "Invalid unclassified excess"
            );
        }
        if let Some(fee) = self.fee_sats {
            ensure!(fee <= self.gross_sats, "fee exceeds gross");
        }
        if let Some(net) = self.net_sats {
            ensure!(net <= self.gross_sats, "net exceeds gross");
        }
        if let (Some(fee), Some(net)) = (self.fee_sats, self.net_sats) {
            ensure!(
                self.gross_sats.checked_sub(fee) == Some(net),
                "gross/fee/net mismatch"
            );
        }
        Ok(())
    }
}
impl ReceiptLedger {
    /// Whole-ledger validation also runs on reads: malformed or duplicated disk
    /// entries never silently become zero or receive duplicate accounting credit.
    pub fn summarize(&self) -> Result<ProfitsSummary> {
        ensure!(
            self.version == 2 && self.entries.len() <= MAX_ENTRIES,
            "unsupported or oversized ledger"
        );
        let mut ids: HashMap<&str, &ProfitEntry> = HashMap::new();
        let mut operations = HashSet::new();
        let mut reversed = HashSet::new();
        for e in &self.entries {
            e.validate()?;
            ensure!(
                ids.insert(&e.receipt_id, e).is_none(),
                "conflicting receipt identity in history"
            );
            ensure!(
                operations.insert(&e.operation_id),
                "duplicate operation identity in history"
            );
            if let Some(target) = &e.reverses_receipt_id {
                let original = ids
                    .get(target.as_str())
                    .context("missing reversal target")?;
                ensure!(
                    original.receipt_id != e.receipt_id
                        && original.reverses_receipt_id.is_none()
                        && original.status == ReceiptStatus::Confirmed
                        && e.status == ReceiptStatus::Confirmed,
                    "invalid reversal target state"
                );
                ensure!(
                    original.source == e.source
                        && original.gross_sats == e.gross_sats
                        && original.fee_sats == e.fee_sats
                        && original.net_sats == e.net_sats
                        && original.currency == e.currency
                        && original.denomination == e.denomination
                        && original.network == e.network
                        && original.rail == e.rail,
                    "reversal target amounts/category/denomination mismatch"
                );
                ensure!(
                    reversed.insert(target.as_str()),
                    "duplicate reversal target"
                );
            }
        }
        let mut totals = [0_u64; 5];
        let (mut fees, mut net) = (Some(0), Some(0));
        let (mut pending, mut unknown) = (0, 0);
        let mut recent = Vec::new();
        for e in &self.entries {
            match e.status {
                ReceiptStatus::Pending => {
                    pending = add(pending, e.gross_sats)?;
                }
                ReceiptStatus::Unknown => {
                    unknown = add(unknown, e.gross_sats)?;
                }
                ReceiptStatus::Confirmed => {
                    // Keep linked adjustments in returned history. All-time totals
                    // exclude fully reversed pairs, without deleting either record.
                    recent.push(e.clone());
                    // Unknown original/reversal fee effects remain unknown even
                    // when the gross pair cancels; do not invent a fee refund.
                    if e.fee_sats.is_none() {
                        fees = None;
                    }
                    if e.net_sats.is_none() {
                        net = None;
                    }
                    if e.reverses_receipt_id.is_some() || reversed.contains(e.receipt_id.as_str()) {
                        continue;
                    }
                    let i = category(e.source);
                    totals[i] = add(totals[i], e.gross_sats)?;
                    fees = optional_add(fees, e.fee_sats)?;
                    net = optional_add(net, e.net_sats)?;
                }
            }
        }
        let total = totals.iter().try_fold(0_u64, |a, b| add(a, *b))?;
        // Sort by effective instant, not RFC3339 text with differing offsets.
        recent.sort_by_key(|e| {
            std::cmp::Reverse(
                chrono::DateTime::parse_from_rfc3339(&e.timestamp).expect("validated timestamp"),
            )
        });
        Ok(ProfitsSummary {
            schema_version: 2,
            availability: "available".into(),
            currency: "BTC",
            denomination: "sat",
            network: "mainnet",
            accounting_basis: "confirmed_gross",
            total_sats: Some(total),
            fee_sats: fees,
            net_sats: net,
            content_file_sale_sats: Some(totals[4]),
            fixed_film_sale_sats: Some(totals[0]),
            metered_film_stream_sats: Some(totals[1]),
            creator_tip_sats: Some(totals[2]),
            network_service_sats: Some(totals[3]),
            content_sales_sats: None,
            streaming_revenue_sats: None,
            routing_fees_sats: None,
            pending_sats: Some(pending),
            unknown_sats: Some(unknown),
            recent,
            history_complete: true,
            legacy_reported: None,
        })
    }
    pub fn insert(&mut self, entry: ProfitEntry) -> Result<bool> {
        self.summarize()?;
        if let Some(existing) = self
            .entries
            .iter()
            .find(|e| e.receipt_id == entry.receipt_id)
        {
            ensure!(existing == &entry, "conflicting receipt replay");
            return Ok(false);
        }
        ensure!(
            !self
                .entries
                .iter()
                .any(|e| e.operation_id == entry.operation_id),
            "duplicate operation replay"
        );
        self.entries.push(entry);
        if let Err(error) = self.summarize() {
            self.entries.pop();
            return Err(error);
        }
        Ok(true)
    }
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).context("profits history unavailable"),
    };
    ensure!(
        metadata.file_type().is_file(),
        "profits history is not a regular file"
    );
    let file = std::fs::File::open(path).context("profits history became unavailable")?;
    let mut data = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut data)
        .context("profits history unreadable")?;
    ensure!(
        data.len() as u64 <= MAX_BYTES,
        "profits history exceeds bound; reconciliation required"
    );
    Ok(Some(data))
}
fn read_ledger(dir: &Path) -> Result<ReceiptLedger> {
    let initialized = read_optional(&dir.join(INITIALIZED_FILE))?;
    if let Some(marker) = &initialized {
        ensure!(marker == b"2\n", "corrupt receipt enrollment marker");
    }
    match read_optional(&dir.join(RECEIPTS_FILE))? {
        Some(bytes) => {
            ensure!(
                initialized.is_some(),
                "receipt enrollment marker missing; reconciliation required"
            );
            let ledger: ReceiptLedger =
                serde_json::from_slice(&bytes).context("corrupt receipt history")?;
            ledger.summarize()?;
            Ok(ledger)
        }
        None => {
            ensure!(
                initialized.is_none(),
                "initialized receipt history missing; unavailable"
            );
            Ok(ReceiptLedger::default())
        }
    }
}
/// Compatibility is deliberately conservative. No category/IDs/fee certainty can
/// be reconstructed from truncated legacy totals. Nonempty legacy or wallet
/// history must be independently reconciled; original bytes are never rewritten.
fn legacy_history(dir: &Path) -> Result<(bool, Option<legacy::ProfitsSummary>)> {
    let old: Option<legacy::ProfitsSummary> = read_optional(&dir.join(PROFITS_FILE))?
        .map(|b| serde_json::from_slice(&b).context("corrupt legacy profits history"))
        .transpose()?;
    let mut needs_migration = old.as_ref().map_or(false, |s| {
        s.total_sats != 0
            || s.content_sales_sats != 0
            || s.streaming_revenue_sats != 0
            || s.routing_fees_sats != 0
            || !s.recent.is_empty()
    });
    for name in ["wallet/ecash.json", "wallet/ecash.testnet.json"] {
        if let Some(bytes) = read_optional(&dir.join(name))? {
            let value: serde_json::Value =
                serde_json::from_slice(&bytes).context("corrupt legacy wallet history")?;
            let transactions = value
                .get("transactions")
                .and_then(|v| v.as_array())
                .context("unrecognized legacy wallet history")?;
            let proofs = value
                .get("proofs")
                .and_then(|v| v.as_array())
                .context("unrecognized legacy wallet proofs")?;
            needs_migration |= !transactions.is_empty() || !proofs.is_empty();
            if let Some(tokens) = value.get("tokens") {
                needs_migration |= !tokens
                    .as_array()
                    .context("corrupt legacy tokens")?
                    .is_empty();
            }
            if let Some(commits) = value.get("receive_commits") {
                needs_migration |= !commits
                    .as_object()
                    .context("corrupt legacy receive commits")?
                    .is_empty();
            }
        }
    }
    Ok((needs_migration, old))
}
fn load_summary(dir: &Path) -> Result<ProfitsSummary> {
    let mut s = read_ledger(dir)?.summarize()?;
    let (needs_migration, old) = legacy_history(dir)?;
    if read_optional(&dir.join(INITIALIZED_FILE))?.is_some() {
        // Forward enrollment is not an assertion about the node's entire past,
        // even if old wallet history is later pruned or the balance reaches zero.
        s.availability = "forward_verified".into();
        s.history_complete = false;
        s.legacy_reported = old;
    } else if needs_migration {
        // Until a verified new receipt exists, unknown history is not zero.
        s.availability = "migration_required".into();
        s.history_complete = false;
        s.legacy_reported = old;
        s.total_sats = None;
        s.fee_sats = None;
        s.net_sats = None;
        s.content_file_sale_sats = None;
        s.fixed_film_sale_sats = None;
        s.metered_film_stream_sats = None;
        s.creator_tip_sats = None;
        s.network_service_sats = None;
        s.pending_sats = None;
        s.unknown_sats = None;
    }

    Ok(s)
}
pub(crate) fn recorded_receipt_ids(data_dir: &Path) -> Result<HashSet<String>> {
    ensure!(
        std::fs::symlink_metadata(data_dir.join(LOCK_FILE))
            .map_or_else(|e| e.kind() == std::io::ErrorKind::NotFound, |_| false),
        "receipt writer uncertain; unavailable"
    );
    ensure!(
        read_optional(&data_dir.join(PENDING_FILE))?.is_none(),
        "unfinished receipt write; reconciliation required"
    );
    Ok(read_ledger(data_dir)?
        .entries
        .into_iter()
        .map(|entry| entry.receipt_id)
        .collect())
}

pub async fn get_networking_profits(data_dir: &Path) -> Result<ProfitsSummary> {
    let cashu_pending =
        crate::content_purchase::profits_adapter::reconcile_forward_profits(data_dir).await?;
    let pending_sats = add(
        cashu_pending,
        add(
            crate::content_lightning::profits::reconcile(data_dir).await?,
            crate::content_onchain_seller::profits::reconcile(data_dir).await?,
        )?,
    )?;
    let dir = data_dir.to_owned();
    tokio::task::spawn_blocking(move || {
        ensure!(
            std::fs::symlink_metadata(dir.join(LOCK_FILE))
                .map_or_else(|e| e.kind() == std::io::ErrorKind::NotFound, |_| false),
            "receipt writer uncertain; unavailable"
        );
        ensure!(
            read_optional(&dir.join(PENDING_FILE))?.is_none(),
            "unfinished receipt write; reconciliation required"
        );
        let mut summary = load_summary(&dir)?;
        if pending_sats > 0 {
            summary.unknown_sats = Some(add(summary.unknown_sats.unwrap_or(0), pending_sats)?);
            summary.history_complete = false;
        }
        Ok(summary)
    })
    .await
    .context("profits read task failed")?
}

/// Durable, append-only logical history with create-new interprocess exclusion.
/// A crash leaves lock/pending evidence and stops for reconciliation, not replay
/// from a stale backup. Release admission must fault-test every fsync/rename edge.
/// Pending/unknown status changes, partial/unequal-fee reversals and legacy import
/// are intentionally refused until an independently reviewed adapter is supplied.
pub async fn record_receipt(data_dir: &Path, entry: ProfitEntry) -> Result<bool> {
    let dir = data_dir.to_owned();
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(dir.join("wallet"))?;
        let lock_path = dir.join(LOCK_FILE);
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
            .context("receipt writer busy or uncertain; reconciliation required")?;
        struct Lock(std::path::PathBuf, std::fs::File, bool);
        impl Drop for Lock {
            fn drop(&mut self) {
                if self.2 {
                    let _ = std::fs::remove_file(&self.0);
                }
            }
        }
        let mut guard = Lock(lock_path, lock, true);
        guard.1.sync_all()?;
        std::fs::File::open(dir.join("wallet"))?.sync_all()?;
        ensure!(
            read_optional(&dir.join(PENDING_FILE))?.is_none(),
            "unfinished receipt write; reconciliation required"
        );
        // Validate retained legacy data, but never mix it into the new ledger.
        // Nonempty existing wallets must be able to record verified future sales.
        legacy_history(&dir)?;
        let mut ledger = read_ledger(&dir)?;
        if !ledger.insert(entry)? {
            return Ok(false);
        }
        let bytes = serde_json::to_vec(&ledger)?;
        ensure!(
            bytes.len() as u64 <= MAX_BYTES,
            "receipt history exceeds bound"
        );
        guard.2 = false; // Any following I/O error retains exclusion evidence.
        if read_optional(&dir.join(INITIALIZED_FILE))?.is_none() {
            let mut marker = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(dir.join(INITIALIZED_FILE))?;
            marker.write_all(b"2\n")?;
            marker.sync_all()?;
            std::fs::File::open(dir.join("wallet"))?.sync_all()?;
            std::fs::File::open(&dir)?.sync_all()?;
        }
        let mut pending = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(dir.join(PENDING_FILE))?;
        pending.write_all(&bytes)?;
        pending.sync_all()?;
        std::fs::rename(dir.join(PENDING_FILE), dir.join(RECEIPTS_FILE))?;
        std::fs::File::open(dir.join("wallet"))?.sync_all()?;
        guard.2 = true;
        Ok(true)
    })
    .await
    .context("receipt write task failed")?
}

// Test-first A12 specification, compiled inside wallet::profits, not a replacement model.
// UNEXECUTED: R3 compiler/runtime admission is required.
#[cfg(test)]
mod receipt_tests {
    use super::*;
    use tempfile::TempDir;

    fn receipt(id: &str, category: ProfitSource) -> ProfitEntry {
        ProfitEntry {
            receipt_id: id.into(),
            operation_id: format!("op:{id}"),
            source: category,
            status: ReceiptStatus::Confirmed,
            gross_sats: 100,
            unclassified_excess_sats: None,
            fee_sats: Some(3),
            net_sats: Some(97),
            currency: "BTC".into(),
            denomination: "sat".into(),
            network: "mainnet".into(),
            rail: "cashu".into(),
            timestamp: "2026-10-24T00:00:00Z".into(),
            verification: None,
            reverses_receipt_id: None,
        }
    }

    #[test]
    fn five_categories_are_exclusive_and_duplicate_is_idempotent() {
        let mut ledger = ReceiptLedger::default();
        for (id, category) in [
            ("c", ProfitSource::ContentFileSale),
            ("f", ProfitSource::FixedFilmSale),
            ("m", ProfitSource::MeteredFilmStream),
            ("t", ProfitSource::CreatorTip),
            ("n", ProfitSource::NetworkService),
        ] {
            let r = receipt(id, category);
            assert!(ledger.insert(r.clone()).unwrap());
            assert!(!ledger.insert(r).unwrap());
        }
        let s = ledger.summarize().unwrap();
        assert_eq!(s.total_sats, Some(500));
        assert_eq!(s.net_sats, Some(485));
        assert_eq!(s.creator_tip_sats, Some(100));
        assert_eq!(s.content_sales_sats, None);
        assert_eq!(s.routing_fees_sats, None);
        assert_eq!(s.streaming_revenue_sats, None);
        assert_eq!(s.recent.len(), 5);
        assert_eq!(s.content_file_sale_sats, Some(100));
    }

    #[test]
    fn operation_replay_and_receipt_collision_are_rejected() {
        let mut ledger = ReceiptLedger::default();
        let a = receipt("a", ProfitSource::FixedFilmSale);
        ledger.insert(a.clone()).unwrap();
        let mut b = a.clone();
        b.receipt_id = "b".into();
        assert!(ledger.insert(b).is_err());
        let mut c = a;
        c.gross_sats = 101;
        assert!(ledger.insert(c).is_err());
        assert_eq!(ledger.entries.len(), 1);
    }

    #[test]
    fn pending_and_unknown_do_not_become_confirmed() {
        let mut ledger = ReceiptLedger::default();
        let mut a = receipt("a", ProfitSource::CreatorTip);
        a.status = ReceiptStatus::Pending;
        ledger.insert(a).unwrap();
        let mut b = receipt("b", ProfitSource::CreatorTip);
        b.status = ReceiptStatus::Unknown;
        ledger.insert(b).unwrap();
        let s = ledger.summarize().unwrap();
        assert_eq!(s.total_sats, Some(0));
        assert_eq!(s.pending_sats, Some(100));
        assert_eq!(s.unknown_sats, Some(100));
        assert!(s.recent.is_empty());
    }

    #[test]
    fn linked_reversal_retains_history_and_cannot_be_replayed_under_new_id() {
        let mut ledger = ReceiptLedger::default();
        ledger
            .insert(receipt("a", ProfitSource::FixedFilmSale))
            .unwrap();
        let mut reversal = receipt("r", ProfitSource::FixedFilmSale);
        reversal.reverses_receipt_id = Some("a".into());
        ledger.insert(reversal.clone()).unwrap();
        assert!(!ledger.insert(reversal.clone()).unwrap());
        reversal.receipt_id = "r2".into();
        reversal.operation_id = "op:r2".into();
        assert!(ledger.insert(reversal).is_err());
        assert_eq!(ledger.entries.len(), 2);
        assert_eq!(ledger.summarize().unwrap().total_sats, Some(0));
        let restored: ReceiptLedger =
            serde_json::from_slice(&serde_json::to_vec(&ledger).unwrap()).unwrap();
        assert_eq!(restored.summarize().unwrap().total_sats, Some(0));
    }

    #[test]
    fn bad_reversal_denomination_fee_and_overflow_fail_closed() {
        for field in [
            "currency",
            "denomination",
            "network",
            "fee",
            "time",
            "reversal",
        ] {
            let mut r = receipt("a", ProfitSource::CreatorTip);
            match field {
                "currency" => r.currency = "USD".into(),
                "denomination" => r.denomination = "msat".into(),
                "network" => r.network = "testnet".into(),
                "fee" => r.net_sats = Some(100),
                "time" => r.timestamp = "not-a-date".into(),
                _ => r.reverses_receipt_id = Some("missing".into()),
            }
            assert!(ReceiptLedger::default().insert(r).is_err(), "{field}");
        }
        let mut l = ReceiptLedger::default();
        let mut a = receipt("a", ProfitSource::CreatorTip);
        a.gross_sats = u64::MAX;
        a.fee_sats = None;
        a.net_sats = None;
        l.insert(a).unwrap();
        assert!(l.insert(receipt("b", ProfitSource::CreatorTip)).is_err());
    }

    #[test]
    fn reversing_unknown_fees_does_not_invent_a_fee_refund_or_net_zero() {
        let mut l = ReceiptLedger::default();
        let mut a = receipt("a", ProfitSource::CreatorTip);
        a.fee_sats = None;
        a.net_sats = None;
        l.insert(a).unwrap();
        let mut r = receipt("r", ProfitSource::CreatorTip);
        r.fee_sats = None;
        r.net_sats = None;
        r.reverses_receipt_id = Some("a".into());
        l.insert(r).unwrap();
        let s = l.summarize().unwrap();
        assert_eq!(s.total_sats, Some(0));
        assert_eq!(s.fee_sats, None);
        assert_eq!(s.net_sats, None);
    }

    #[test]
    fn unknown_fees_do_not_imply_net_equals_gross() {
        let mut l = ReceiptLedger::default();
        let mut r = receipt("a", ProfitSource::NetworkService);
        r.fee_sats = None;
        r.net_sats = None;
        l.insert(r).unwrap();
        let s = l.summarize().unwrap();
        assert_eq!(s.total_sats, Some(100));
        assert_eq!(s.net_sats, None);
        assert_eq!(s.fee_sats, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dangling_history_symlink_is_not_missing_legitimate_history() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("wallet")).unwrap();
        std::os::unix::fs::symlink("missing-target", tmp.path().join(PROFITS_FILE)).unwrap();
        assert!(get_networking_profits(tmp.path()).await.is_err());
    }

    #[tokio::test]
    async fn absent_history_is_zero_but_corrupt_and_unreadable_are_not() {
        let tmp = TempDir::new().unwrap();
        assert_eq!(
            get_networking_profits(tmp.path()).await.unwrap().total_sats,
            Some(0)
        );
        std::fs::create_dir_all(tmp.path().join("wallet")).unwrap();
        std::fs::write(tmp.path().join(PROFITS_FILE), b"{").unwrap();
        assert!(get_networking_profits(tmp.path()).await.is_err());
        std::fs::remove_file(tmp.path().join(PROFITS_FILE)).unwrap();
        std::fs::create_dir(tmp.path().join(PROFITS_FILE)).unwrap();
        assert!(get_networking_profits(tmp.path()).await.is_err());
    }

    #[tokio::test]
    async fn nonempty_legacy_is_preserved_and_requires_reconciliation() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("wallet")).unwrap();
        let old = br#"{"total_sats":5000,"content_sales_sats":5000,"routing_fees_sats":0,"recent":[{"source":"content_sale","amount_sats":100,"timestamp":"2026-10-24T00:00:00Z","description":"truncated history"}]}"#;
        std::fs::write(tmp.path().join(PROFITS_FILE), old).unwrap();
        let s = get_networking_profits(tmp.path()).await.unwrap();
        assert_eq!(s.availability, "migration_required");
        assert_eq!(s.total_sats, None);
        assert_eq!(s.legacy_reported.unwrap().total_sats, 5000);
        assert_eq!(std::fs::read(tmp.path().join(PROFITS_FILE)).unwrap(), old);
        let r = receipt("a", ProfitSource::ContentFileSale);
        assert!(record_receipt(tmp.path(), r.clone()).await.unwrap());
        assert!(!record_receipt(tmp.path(), r).await.unwrap());
        let forward = get_networking_profits(tmp.path()).await.unwrap();
        assert_eq!(forward.availability, "forward_verified");
        assert_eq!(forward.total_sats, Some(100));
        assert_eq!(forward.content_file_sale_sats, Some(100));
        assert!(!forward.history_complete);
        assert_eq!(forward.legacy_reported.unwrap().total_sats, 5000);
        assert_eq!(std::fs::read(tmp.path().join(PROFITS_FILE)).unwrap(), old);
    }

    #[tokio::test]
    async fn receive_history_is_never_classified_as_film_income() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("wallet")).unwrap();
        std::fs::write(
            tmp.path().join("wallet/ecash.json"),
            br#"{"proofs":[],"transactions":[{"amount_sats":900}]}"#,
        )
        .unwrap();
        let s = get_networking_profits(tmp.path()).await.unwrap();
        assert_eq!(s.total_sats, None);
        assert_eq!(s.availability, "migration_required");
    }

    #[tokio::test]
    async fn durable_retry_restart_and_nontruncated_history() {
        let tmp = TempDir::new().unwrap();
        for i in 0..110 {
            let r = receipt(&i.to_string(), ProfitSource::NetworkService);
            assert!(record_receipt(tmp.path(), r.clone()).await.unwrap());
            assert!(!record_receipt(tmp.path(), r).await.unwrap());
        }
        let s = get_networking_profits(tmp.path()).await.unwrap();
        assert_eq!(s.total_sats, Some(11000));
        assert_eq!(s.recent.len(), 110);
        assert_eq!(s.availability, "forward_verified");
        assert!(!s.history_complete);
    }

    #[test]
    fn duplicate_disk_rows_unknown_fields_and_pending_promotion_are_not_silently_accepted() {
        let a = receipt("a", ProfitSource::CreatorTip);
        let l = ReceiptLedger {
            version: 2,
            entries: vec![a.clone(), a.clone()],
        };
        assert!(l.summarize().is_err());
        let mut value = serde_json::to_value(a).unwrap();
        value["payer_private_allowance"] = serde_json::json!(10);
        assert!(serde_json::from_value::<ProfitEntry>(value).is_err());
        let mut l = ReceiptLedger::default();
        let mut pending = receipt("p", ProfitSource::CreatorTip);
        pending.status = ReceiptStatus::Pending;
        l.insert(pending.clone()).unwrap();
        pending.status = ReceiptStatus::Confirmed;
        assert!(l.insert(pending).is_err());
        assert_eq!(l.summarize().unwrap().total_sats, Some(0));
    }

    #[tokio::test]
    async fn empty_legacy_roundtrip_is_zero_but_hidden_old_proofs_require_migration() {
        let tmp = TempDir::new().unwrap();
        legacy::save_profits(tmp.path(), &legacy::ProfitsSummary::default())
            .await
            .unwrap();
        std::fs::write(
            tmp.path().join("wallet/ecash.json"),
            br#"{"proofs":[],"transactions":[]}"#,
        )
        .unwrap();
        assert_eq!(
            get_networking_profits(tmp.path()).await.unwrap().total_sats,
            Some(0)
        );
        std::fs::write(
            tmp.path().join("wallet/ecash.json"),
            br#"{"proofs":[{}],"transactions":[]}"#,
        )
        .unwrap();
        assert_eq!(
            get_networking_profits(tmp.path())
                .await
                .unwrap()
                .availability,
            "migration_required"
        );
    }

    #[tokio::test]
    async fn missing_previously_initialized_history_is_unavailable_not_zero() {
        let tmp = TempDir::new().unwrap();
        record_receipt(tmp.path(), receipt("a", ProfitSource::CreatorTip))
            .await
            .unwrap();
        std::fs::remove_file(tmp.path().join(RECEIPTS_FILE)).unwrap();
        assert!(get_networking_profits(tmp.path()).await.is_err());
        assert!(
            record_receipt(tmp.path(), receipt("b", ProfitSource::CreatorTip))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn concurrent_receipt_writers_never_double_credit() {
        let tmp = TempDir::new().unwrap();
        let a = receipt("a", ProfitSource::CreatorTip);
        let (left, right) = tokio::join!(
            record_receipt(tmp.path(), a.clone()),
            record_receipt(tmp.path(), a.clone())
        );
        assert!(left.is_ok() || right.is_ok());
        assert!(!record_receipt(tmp.path(), a).await.unwrap());
        assert_eq!(
            get_networking_profits(tmp.path()).await.unwrap().total_sats,
            Some(100)
        );
    }

    #[tokio::test]
    async fn pending_write_evidence_and_corrupt_legacy_are_never_overwritten() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("wallet")).unwrap();
        std::fs::write(tmp.path().join(PENDING_FILE), b"partial").unwrap();
        assert!(get_networking_profits(tmp.path()).await.is_err());
        assert!(
            record_receipt(tmp.path(), receipt("a", ProfitSource::CreatorTip))
                .await
                .is_err()
        );
        assert_eq!(
            std::fs::read(tmp.path().join(PENDING_FILE)).unwrap(),
            b"partial"
        );
        std::fs::write(tmp.path().join(PROFITS_FILE), b"{").unwrap();
        assert!(record_content_sale(tmp.path(), 10, "legacy").await.is_err());
        assert_eq!(std::fs::read(tmp.path().join(PROFITS_FILE)).unwrap(), b"{");
    }

    #[tokio::test]
    async fn uncertain_lock_or_incompatible_schema_never_resets_ledger() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("wallet")).unwrap();
        std::fs::write(tmp.path().join(LOCK_FILE), b"retained uncertain writer").unwrap();
        assert!(
            record_receipt(tmp.path(), receipt("a", ProfitSource::CreatorTip))
                .await
                .is_err()
        );
        std::fs::remove_file(tmp.path().join(LOCK_FILE)).unwrap();
        std::fs::write(tmp.path().join(INITIALIZED_FILE), b"2\n").unwrap();
        std::fs::write(
            tmp.path().join(RECEIPTS_FILE),
            br#"{"version":999,"entries":[]}"#,
        )
        .unwrap();
        assert!(get_networking_profits(tmp.path()).await.is_err());
    }
}
