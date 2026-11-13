//! Metered film accounting. The caller holds the buyer/film journal lock and
//! persists transitions before returning bytes or dispatching a payment. Media
//! time comes from the pinned segment manifest, never the browser playhead.
use crate::content_purchase::{Contract, Journal, SellerPhase};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
const MAX_SAFE: u64 = 9_007_199_254_740_991;
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Policy {
    pub interval_micros: u64,
    pub price_sats: u64,
    pub ownership_cap_sats: Option<u64>,
}
impl Policy {
    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            (1_000_000..=3_600_000_000).contains(&self.interval_micros)
                && self.interval_micros % 1_000_000 == 0
                && (1..=MAX_SAFE).contains(&self.price_sats)
                && self
                    .ownership_cap_sats
                    .is_none_or(|cap| (1..=MAX_SAFE).contains(&cap)),
            "Invalid film rate"
        );
        Ok(())
    }
    pub fn full_price(&self, duration: u64) -> Result<u64> {
        self.validate()?;
        let cost =
            u128::from(duration.div_ceil(self.interval_micros)) * u128::from(self.price_sats);
        let capped = self
            .ownership_cap_sats
            .map_or(cost, |cap| cost.min(u128::from(cap)));
        anyhow::ensure!(
            capped <= u128::from(MAX_SAFE),
            "Film price exceeds supported amount"
        );
        Ok(capped as u64)
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Segment {
    pub sha256: String,
    pub size: u64,
    pub duration_micros: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    pub film_key: String,
    pub source_sha256: String,
    pub policy: Policy,
    pub segments: Vec<Segment>,
}
fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
pub(crate) fn film_key(
    node: &str,
    audience: &str,
    producer: &str,
    project: &str,
    source: &str,
) -> Result<String> {
    Ok(hash(&serde_json::to_vec(&(
        "archipelago-metered-film-scope-v1",
        node,
        audience,
        producer,
        project,
        source,
    ))?))
}
fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
impl Manifest {
    pub fn validate(&self) -> Result<()> {
        self.policy.validate()?;
        anyhow::ensure!(
            valid_hash(&self.film_key)
                && valid_hash(&self.source_sha256)
                && !self.segments.is_empty()
                && self.segments.len() <= 100_000,
            "Invalid film manifest"
        );
        let mut duration = 0u64;
        for segment in &self.segments {
            anyhow::ensure!(
                valid_hash(&segment.sha256)
                    && (1..=256 * 1024 * 1024).contains(&segment.size)
                    && (1..=3_600_000_000).contains(&segment.duration_micros),
                "Invalid film segment"
            );
            duration = duration
                .checked_add(segment.duration_micros)
                .context("Film duration overflow")?;
        }
        anyhow::ensure!(duration <= 86_400_000_000, "Film duration exceeds one day");
        self.policy.full_price(duration)?;
        Ok(())
    }
    pub fn commitment(&self) -> Result<String> {
        self.validate()?;
        Ok(hash(&serde_json::to_vec(&(
            "archipelago-metered-film-manifest-v1",
            self,
        ))?))
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Credit {
    pub operation_id: String,
    pub previous_paid_sats: u64,
    pub previous_credit_micros: u64,
    pub price_sats: u64,
    pub credit_micros: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Account {
    pub buyer_did: String,
    pub seller_did: String,
    pub manifest_sha256: String,
    pub credits: Vec<Credit>,
    #[serde(default)]
    pub retired: Vec<Credit>,
    pub delivered: BTreeSet<usize>,
    pub pending: Option<Credit>,
}
impl Account {
    pub fn validate(&self, manifest: &Manifest) -> Result<(u64, u64, u64)> {
        anyhow::ensure!(
            self.manifest_sha256 == manifest.commitment()? && self.buyer_did != self.seller_did,
            "Original film terms changed"
        );
        crate::identity::pubkey_bytes_from_did_key(&self.buyer_did)?;
        crate::identity::pubkey_bytes_from_did_key(&self.seller_did)?;
        anyhow::ensure!(
            self.credits.len().saturating_add(self.retired.len()) <= 100_000,
            "Film history requires maintenance"
        );
        let mut ids = BTreeSet::new();
        let mut paid = 0u64;
        let mut credit = 0u64;
        let mut prefixes = BTreeSet::from([(0u64, 0u64)]);
        for entry in &self.credits {
            Self::validate_credit(entry, &manifest.policy, paid, credit)?;
            anyhow::ensure!(ids.insert(&entry.operation_id), "Duplicate film payment");
            paid = paid
                .checked_add(entry.price_sats)
                .context("Film amount overflow")?;
            credit = credit
                .checked_add(entry.credit_micros)
                .context("Film credit overflow")?;
            prefixes.insert((paid, credit));
        }
        for retired in &self.retired {
            anyhow::ensure!(
                prefixes.contains(&(retired.previous_paid_sats, retired.previous_credit_micros))
                    && ids.insert(&retired.operation_id),
                "Retired film credit history changed"
            );
            Self::validate_credit(
                retired,
                &manifest.policy,
                retired.previous_paid_sats,
                retired.previous_credit_micros,
            )?;
        }
        if let Some(pending) = &self.pending {
            Self::validate_credit(pending, &manifest.policy, paid, credit)?;
            anyhow::ensure!(
                !ids.contains(&pending.operation_id),
                "Settled payment cannot remain pending"
            );
        }
        let mut used = 0u64;
        for index in &self.delivered {
            used = used
                .checked_add(
                    manifest
                        .segments
                        .get(*index)
                        .context("Unknown film segment")?
                        .duration_micros,
                )
                .context("Film usage overflow")?;
        }
        anyhow::ensure!(
            used <= credit || manifest.policy.ownership_cap_sats == Some(paid),
            "Film usage exceeds settled credit"
        );
        Ok((paid, credit, used))
    }
    fn validate_credit(c: &Credit, p: &Policy, paid: u64, credit: u64) -> Result<()> {
        anyhow::ensure!(
            uuid::Uuid::parse_str(&c.operation_id)?.to_string() == c.operation_id
                && c.previous_paid_sats == paid
                && c.previous_credit_micros == credit
                && c.credit_micros > 0
                && c.credit_micros <= 86_400_000_000
                && c.credit_micros % p.interval_micros == 0,
            "Original film credit changed"
        );
        let nominal = u128::from(c.credit_micros / p.interval_micros) * u128::from(p.price_sats);
        let expected = p.ownership_cap_sats.map_or(nominal, |cap| {
            nominal.min(u128::from(cap.saturating_sub(paid)))
        });
        anyhow::ensure!(
            expected > 0
                && expected == u128::from(c.price_sats)
                && paid
                    .checked_add(c.price_sats)
                    .is_some_and(|v| v <= MAX_SAFE),
            "Original film charge changed"
        );
        Ok(())
    }
    /// Return the same pending payment after a lost reply. Never allocate a
    /// second payment while the original outcome remains unknown.
    pub fn prepare(&mut self, manifest: &Manifest, index: usize) -> Result<Option<Credit>> {
        let (paid, credit, used) = self.validate(manifest)?;
        let duration = manifest
            .segments
            .get(index)
            .context("Unknown film segment")?
            .duration_micros;
        if self.delivered.contains(&index)
            || manifest.policy.ownership_cap_sats == Some(paid)
            || used.checked_add(duration).is_some_and(|v| v <= credit)
        {
            return Ok(None);
        }
        if let Some(pending) = &self.pending {
            return Ok(Some(pending.clone()));
        }
        let needed = used
            .checked_add(duration)
            .context("Film usage overflow")?
            .saturating_sub(credit);
        let blocks = needed.div_ceil(manifest.policy.interval_micros);
        let micros = blocks
            .checked_mul(manifest.policy.interval_micros)
            .context("Film credit overflow")?;
        let nominal = u128::from(blocks) * u128::from(manifest.policy.price_sats);
        let price = manifest.policy.ownership_cap_sats.map_or(nominal, |cap| {
            nominal.min(u128::from(cap.saturating_sub(paid)))
        });
        anyhow::ensure!(
            price <= u128::from(MAX_SAFE),
            "Film price exceeds supported amount"
        );
        let pending = Credit {
            operation_id: uuid::Uuid::new_v4().to_string(),
            previous_paid_sats: paid,
            previous_credit_micros: credit,
            price_sats: price as u64,
            credit_micros: micros,
        };
        Self::validate_credit(&pending, &manifest.policy, paid, credit)?;
        self.pending = Some(pending.clone());
        Ok(Some(pending))
    }
    pub fn credit_terms(&self, credit: &Credit) -> Result<String> {
        Ok(hash(&serde_json::to_vec(&(
            "archipelago-metered-film-credit-v1",
            &self.buyer_did,
            &self.seller_did,
            &self.manifest_sha256,
            credit,
        ))?))
    }
    /// Only the durable seller settlement journal can add viewing credit.
    pub async fn settle(&mut self, manifest: &Manifest, journal: &Journal) -> Result<()> {
        self.validate(manifest)?;
        let pending = self.pending.as_ref().context("No original film payment")?;
        let record = journal
            .seller(&pending.operation_id)
            .await?
            .context("Original film payment missing")?;
        record.contract.validate()?;
        let c: &Contract = &record.contract;
        anyhow::ensure!(
            c.buyer_did == self.buyer_did
                && c.seller_did == self.seller_did
                && c.content_id == format!("metered_{}", self.manifest_sha256)
                && c.content_sha256 == manifest.source_sha256
                && c.content_size == manifest.segments.iter().map(|s| s.size).sum::<u64>()
                && c.terms_sha256 == self.credit_terms(pending)?
                && c.minimum_net_sats == pending.price_sats,
            "Original film settlement changed"
        );
        let SellerPhase::ReceiptSaved(receipt) = record.phase else {
            anyhow::bail!("Film payment is not settled")
        };
        anyhow::ensure!(
            receipt.contract_hash == c.context_hash()?
                && receipt.amount_received >= pending.price_sats,
            "Film payment receipt changed"
        );
        self.credits.push(pending.clone());
        self.pending = None;
        self.validate(manifest)?;
        Ok(())
    }
    /// Only a terminal seller cancellation or retained unaccepted-quote tombstone
    /// permits a new UUID. Timeouts and missing records never imply nonpayment.
    pub async fn retire_unfunded(&mut self, manifest: &Manifest, journal: &Journal) -> Result<()> {
        self.validate(manifest)?;
        let pending = self.pending.as_ref().context("No original film payment")?;
        if let Some(record) = journal.seller(&pending.operation_id).await? {
            let c = &record.contract;
            anyhow::ensure!(
                matches!(record.phase, SellerPhase::Cancelled)
                    && c.buyer_did == self.buyer_did
                    && c.seller_did == self.seller_did
                    && c.content_id == format!("metered_{}", self.manifest_sha256)
                    && c.content_sha256 == manifest.source_sha256
                    && c.content_size == manifest.segments.iter().map(|s| s.size).sum::<u64>()
                    && c.terms_sha256 == self.credit_terms(pending)?
                    && c.minimum_net_sats == pending.price_sats,
                "Original film payment is not terminally cancelled"
            );
        } else {
            anyhow::ensure!(
                journal
                    .retired_unaccepted_offer(&pending.operation_id, &self.buyer_did)
                    .await?,
                "Original film payment outcome is unresolved"
            );
        }
        self.retired.push(pending.clone());
        self.pending = None;
        self.validate(manifest)?;
        Ok(())
    }
    /// Persist this transition before delivering the segment. A failed network
    /// response can replay that exact segment without consuming more credit.
    pub fn deliver(&mut self, manifest: &Manifest, index: usize) -> Result<()> {
        anyhow::ensure!(
            self.prepare(manifest, index)?.is_none(),
            "Film payment required"
        );
        self.delivered.insert(index);
        self.validate(manifest)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (Manifest, Account) {
        let manifest = Manifest {
            film_key: "12".repeat(32),
            source_sha256: "ab".repeat(32),
            policy: Policy {
                interval_micros: 60_000_000,
                price_sats: 10,
                ownership_cap_sats: Some(15),
            },
            segments: vec![
                Segment {
                    sha256: "cd".repeat(32),
                    size: 1024,
                    duration_micros: 6_000_000
                };
                20
            ],
        };
        let account = Account {
            buyer_did: crate::identity::did_key_from_pubkey_hex(&"01".repeat(32)).unwrap(),
            seller_did: crate::identity::did_key_from_pubkey_hex(&"02".repeat(32)).unwrap(),
            manifest_sha256: manifest.commitment().unwrap(),
            credits: vec![],
            retired: vec![],
            delivered: BTreeSet::new(),
            pending: None,
        };
        (manifest, account)
    }
    async fn receipt(account: &Account, manifest: &Manifest, journal: &Journal) {
        let pending = account.pending.as_ref().unwrap();
        let contract = Contract {
            version: 1,
            id: pending.operation_id.clone(),
            buyer_did: account.buyer_did.clone(),
            seller_did: account.seller_did.clone(),
            content_id: format!("metered_{}", account.manifest_sha256),
            content_sha256: manifest.source_sha256.clone(),
            content_size: 20 * 1024,
            terms_sha256: account.credit_terms(pending).unwrap(),
            network: crate::wallet::ecash::EcashNetwork::Mainnet,
            mint_url: "https://mint.invalid".into(),
            gross_token_sats: pending.price_sats,
            minimum_net_sats: pending.price_sats,
            offered_at: 1000,
            expires_at: 2000,
        };
        journal.prepare_seller(&contract, 1100).await.unwrap();
        let key = bitcoin::secp256k1::SecretKey::from_slice(&[7; 32]).unwrap();
        let point = bitcoin::secp256k1::PublicKey::from_secret_key(
            &bitcoin::secp256k1::Secp256k1::new(),
            &key,
        )
        .to_string();
        let proofs = (0..53)
            .filter(|bit| pending.price_sats & (1u64 << bit) != 0)
            .map(|bit| crate::wallet::cashu::Proof {
                id: "0011223344556677".into(),
                amount: 1u64 << bit,
                secret: format!("{}-{bit}", contract.id),
                c: point.clone(),
            })
            .collect();
        let token = crate::wallet::cashu::CashuToken::new(&contract.mint_url, proofs)
            .serialize()
            .unwrap();
        journal
            .record_incoming_token(&contract, &token)
            .await
            .unwrap();
        journal
            .record_settlement(&contract, pending.price_sats)
            .await
            .unwrap();
        journal.issue_receipt(&contract).await.unwrap();
    }
    #[tokio::test]
    async fn film_credit_recovers_settled_payment_replays_free_and_caps_final_charge() {
        let (manifest, mut account) = fixture();
        let root = tempfile::tempdir().unwrap();
        let journal = Journal::open(root.path()).await.unwrap();
        let first = account.prepare(&manifest, 0).unwrap().unwrap();
        assert_eq!(first.price_sats, 10);
        assert_eq!(account.prepare(&manifest, 19).unwrap(), Some(first.clone()));
        assert!(account.deliver(&manifest, 0).is_err());
        assert!(account.settle(&manifest, &journal).await.is_err());
        let original = serde_json::to_vec(&account).unwrap();
        receipt(&account, &manifest, &journal).await;
        // Simulate a crash after mint settlement but before accounting save.
        account = serde_json::from_slice(&original).unwrap();
        account.settle(&manifest, &journal).await.unwrap();
        assert!(account.settle(&manifest, &journal).await.is_err());
        for index in 0..10 {
            account.deliver(&manifest, index).unwrap();
        }
        for _ in 0..20 {
            account.deliver(&manifest, 0).unwrap();
        }
        assert_eq!(
            account.validate(&manifest).unwrap(),
            (10, 60_000_000, 60_000_000)
        );
        let final_credit = account.prepare(&manifest, 19).unwrap().unwrap();
        assert_eq!(final_credit.price_sats, 5);
        receipt(&account, &manifest, &journal).await;
        account.settle(&manifest, &journal).await.unwrap();
        for index in 0..20 {
            account.deliver(&manifest, index).unwrap();
        }
        assert_eq!(account.validate(&manifest).unwrap().0, 15);
        assert!(account.prepare(&manifest, 0).unwrap().is_none());
        let replay: Account =
            serde_json::from_slice(&serde_json::to_vec(&account).unwrap()).unwrap();
        assert_eq!(replay, account);
    }
    #[test]
    fn film_estimate_caps_overflow_without_rounding_and_rejects_changed_terms() {
        let (mut manifest, account) = fixture();
        assert_eq!(manifest.policy.full_price(120_000_000).unwrap(), 15);
        manifest.policy.price_sats = MAX_SAFE;
        assert_eq!(manifest.policy.full_price(86_400_000_000).unwrap(), 15);
        assert!(account.validate(&manifest).is_err());
        manifest.policy.ownership_cap_sats = None;
        assert!(manifest.policy.full_price(86_400_000_000).is_err());
        manifest.policy.interval_micros = 0;
        assert!(manifest.validate().is_err());
    }
    #[test]
    fn film_unknown_segments_and_changed_pending_amount_never_authorize_bytes() {
        let (manifest, mut account) = fixture();
        assert!(account.prepare(&manifest, 20).is_err());
        account.prepare(&manifest, 0).unwrap();
        account.pending.as_mut().unwrap().price_sats = 1;
        assert!(account.validate(&manifest).is_err());
        assert!(account.deliver(&manifest, 0).is_err());
    }
}
