//! Durable buyer allowance. One serialized credit at a time; unknown outcomes
//! retain both UUID and fee-inclusive reservation. This is not an RPC consent UI.
use super::{
    film::{Account, Credit, Manifest},
    film_registration::Receipt,
};
use crate::{
    content_purchase_caller::{self as caller, PurchaseConsent, PurchaseTransport, ReadyPurchase},
    content_purchase_protocol::Offer,
    media_registration::{self as io, Limits},
    wallet::ecash::EcashNetwork,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    ffi::CString,
    fs::File,
    io::{Read, Write},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::Path,
    time::{Duration, Instant},
};
const MAX_BYTES: u64 = 32 * 1024 * 1024;
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Allowance {
    pub approval_id: String,
    pub buyer_did: String,
    pub seller_did: String,
    pub network: EcashNetwork,
    pub mint_url: String,
    pub maximum_wallet_debit: u64,
    pub receipt: Receipt,
    pub manifest: Manifest,
}
impl Allowance {
    fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            uuid::Uuid::parse_str(&self.approval_id)?.to_string() == self.approval_id
                && self.buyer_did != self.seller_did
                && (1..=9_007_199_254_740_991).contains(&self.maximum_wallet_debit),
            "Invalid film allowance"
        );
        crate::identity::pubkey_bytes_from_did_key(&self.buyer_did)?;
        self.receipt.verify(&self.seller_did, &self.manifest)?;
        let url = reqwest::Url::parse(&self.mint_url)?;
        anyhow::ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && self.mint_url.len() <= 2048
                && !self.mint_url.ends_with('/'),
            "Invalid exact film mint"
        );
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Pending,
    Paid,
    Cancelled,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Payment {
    segment: usize,
    credit: Credit,
    offer: Offer,
    debit: Option<u64>,
    envelope: Option<String>,
    phase: Phase,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    allowance: Allowance,
    payments: Vec<Payment>,
    delivered: BTreeSet<usize>,
    #[serde(default)]
    pending_delivery: Option<usize>,
    #[serde(default)]
    ceiling_increases: Vec<u64>,
}
impl Ledger {
    fn ceiling(&self) -> u64 {
        self.ceiling_increases
            .last()
            .copied()
            .unwrap_or(self.allowance.maximum_wallet_debit)
    }

    fn account(&self) -> Account {
        Account {
            buyer_did: self.allowance.buyer_did.clone(),
            seller_did: self.allowance.seller_did.clone(),
            manifest_sha256: self.allowance.receipt.manifest_sha256.clone(),
            credits: self
                .payments
                .iter()
                .filter(|p| p.phase == Phase::Paid)
                .map(|p| p.credit.clone())
                .collect(),
            retired: self
                .payments
                .iter()
                .filter(|p| p.phase == Phase::Cancelled)
                .map(|p| p.credit.clone())
                .collect(),
            pending: self
                .payments
                .iter()
                .find(|p| p.phase == Phase::Pending)
                .map(|p| p.credit.clone()),
            delivered: self.delivered.clone(),
        }
    }
    fn validate(&self) -> Result<u64> {
        self.allowance.validate()?;
        let mut ceiling = self.allowance.maximum_wallet_debit;
        anyhow::ensure!(
            self.ceiling_increases.len() <= 10000,
            "Allowance approval history full"
        );
        for next in &self.ceiling_increases {
            anyhow::ensure!(
                *next > ceiling && *next <= 9_007_199_254_740_991,
                "Original allowance approvals changed"
            );
            ceiling = *next;
        }

        anyhow::ensure!(
            self.payments.len() <= 100_000
                && self
                    .payments
                    .iter()
                    .filter(|p| p.phase == Phase::Pending)
                    .count()
                    <= 1
                && self
                    .payments
                    .iter()
                    .take(self.payments.len().saturating_sub(1))
                    .all(|p| p.phase != Phase::Pending),
            "Recover original film payment"
        );
        let account = self.account();
        account.validate(&self.allowance.manifest)?;
        if let Some(index) = self.pending_delivery {
            let mut checked = account.clone();
            checked.deliver(&self.allowance.manifest, index)?;
        }
        let mut debit = 0u64;
        for p in &self.payments {
            p.offer.validate()?;
            anyhow::ensure!(
                p.segment < self.allowance.manifest.segments.len()
                    && p.offer.id == p.credit.operation_id
                    && p.offer.buyer_did == self.allowance.buyer_did
                    && p.offer.seller_did == self.allowance.seller_did
                    && p.offer.content_id == self.allowance.receipt.content_id
                    && p.offer.content_sha256 == self.allowance.receipt.source_sha256
                    && p.offer.content_size.to_string() == self.allowance.receipt.size_bytes
                    && p.offer.viewing_seconds.is_none()
                    && p.offer.network == self.allowance.network
                    && p.offer.mint_url == self.allowance.mint_url
                    && p.offer.seller_net_sats == p.credit.price_sats
                    && p.offer.terms_sha256 == account.credit_terms(&p.credit)?
                    && p.debit.is_some() == p.envelope.is_some()
                    && (p.phase != Phase::Paid || p.debit.is_some()),
                "Original film credit changed"
            );
            if let Some(amount) = p.debit {
                anyhow::ensure!(
                    amount >= p.credit.price_sats
                        && p.envelope.as_ref().is_some_and(|h| h.len() == 64
                            && h.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))),
                    "Invalid film fee reservation"
                );
                debit = debit
                    .checked_add(amount)
                    .context("Film allowance overflow")?;
            }
        }
        anyhow::ensure!(debit <= self.ceiling(), "Film allowance exhausted");
        Ok(debit)
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Disk {
    payload: String,
    sha256: String,
}
pub(crate) struct Store {
    directory: File,
    buyer: String,
    seller: String,
    manifest: String,
}
impl Store {
    /// Call on a bounded blocking worker, including while awaiting payment I/O.
    pub(crate) fn open(
        data: &Path,
        buyer: &str,
        seller: &str,
        manifest: &str,
        limits: &Limits<'_>,
    ) -> Result<Self> {
        crate::identity::pubkey_bytes_from_did_key(buyer)?;
        crate::identity::pubkey_bytes_from_did_key(seller)?;
        anyhow::ensure!(
            buyer != seller
                && manifest.len() == 64
                && manifest
                    .bytes()
                    .all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f')),
            "Invalid film buyer scope"
        );
        let name = hex::encode(Sha256::digest(serde_json::to_vec(&(
            "archipelago-metered-buyer-v1",
            buyer,
            seller,
            manifest,
        ))?));
        let root = io::open_directory(data)?;
        let accounts = io::private_directory(&root, "metered-film-buyers")?;
        let directory = io::private_directory(&accounts, &name)?;
        io::lock_operation(&directory, limits, Instant::now() + Duration::from_secs(30))?;
        Ok(Self {
            directory,
            buyer: buyer.into(),
            seller: seller.into(),
            manifest: manifest.into(),
        })
    }
    fn load(&self) -> Result<Option<Ledger>> {
        let file = match io::open_at(
            &self.directory,
            "allowance.json",
            libc::O_RDONLY | libc::O_NONBLOCK,
            0,
        ) {
            Ok(file) => file,
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Ok(None)
            }
            Err(e) => return Err(e),
        };
        let m = file.metadata()?;
        anyhow::ensure!(
            m.is_file() && m.mode() & 0o077 == 0 && m.len() <= MAX_BYTES,
            "Invalid film allowance history"
        );
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        anyhow::ensure!(bytes.len() as u64 <= MAX_BYTES, "Film history too large");
        let disk: Disk = serde_json::from_slice(&bytes)?;
        anyhow::ensure!(
            hex::encode(Sha256::digest(disk.payload.as_bytes())) == disk.sha256,
            "Film allowance checksum changed"
        );
        let value: Ledger = serde_json::from_str(&disk.payload)?;
        value.validate()?;
        self.scope(&value.allowance)?;
        Ok(Some(value))
    }
    fn scope(&self, a: &Allowance) -> Result<()> {
        anyhow::ensure!(
            a.buyer_did == self.buyer
                && a.seller_did == self.seller
                && a.receipt.manifest_sha256 == self.manifest,
            "Film allowance scope changed"
        );
        Ok(())
    }
    fn save(&self, value: &Ledger) -> Result<()> {
        self.scope(&value.allowance)?;
        value.validate()?;
        if let Some(old) = self.load()? {
            anyhow::ensure!(
                value.allowance == old.allowance
                    && old.delivered.is_subset(&value.delivered)
                    && value.ceiling_increases.starts_with(&old.ceiling_increases)
                    && value.ceiling_increases.len() <= old.ceiling_increases.len() + 1
                    && value.payments.len() >= old.payments.len()
                    && value.payments.len() <= old.payments.len() + 1,
                "Original film allowance cannot be replaced"
            );
            anyhow::ensure!(
                old.pending_delivery
                    .is_none_or(|index| value.pending_delivery == Some(index)
                        || (value.pending_delivery.is_none() && value.delivered.contains(&index))),
                "Recover original film segment before another delivery"
            );
            for (i, prior) in old.payments.iter().enumerate() {
                let next = &value.payments[i];
                anyhow::ensure!(
                    prior.credit == next.credit
                        && prior.offer == next.offer
                        && prior.segment == next.segment
                        && (prior.debit.is_none() || prior.debit == next.debit)
                        && (prior.envelope.is_none() || prior.envelope == next.envelope)
                        && (prior.phase == Phase::Pending || prior == next),
                    "Original film payment cannot be replaced"
                );
            }
        }
        let payload = serde_json::to_string(value)?;
        let bytes = serde_json::to_vec(&Disk {
            sha256: hex::encode(Sha256::digest(payload.as_bytes())),
            payload,
        })?;
        anyhow::ensure!(bytes.len() as u64 <= MAX_BYTES, "Film history too large");
        let mut pending = super::film_pending::create(&self.directory)?;
        pending.file.write_all(&bytes)?;
        pending.file.sync_all()?;
        let source = CString::new(pending.name.clone())?;
        let target = CString::new("allowance.json")?;
        if unsafe {
            libc::renameat(
                self.directory.as_raw_fd(),
                source.as_ptr(),
                self.directory.as_raw_fd(),
                target.as_ptr(),
            )
        } < 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        self.directory.sync_all()?;
        Ok(())
    }
    /// Only the native consent owner may install this exact allowance. Repeated
    /// approvals cannot reset paid/unknown debit history or change the ceiling.
    pub(crate) fn current(&self) -> Result<Option<Allowance>> {
        Ok(self.load()?.map(|v| {
            let mut a = v.allowance.clone();
            a.maximum_wallet_debit = v.ceiling();
            a
        }))
    }
    pub(crate) fn status(&self) -> Result<serde_json::Value> {
        let l = self.load()?.context("Film allowance missing")?;
        let (paid, _, used) = l.account().validate(&l.allowance.manifest)?;
        Ok(
            serde_json::json!({"maximum_wallet_debit":l.ceiling(),"reserved_debit":l.validate()?,"paid_sats":paid,"used_micros":used,"owned":l.allowance.manifest.policy.ownership_cap_sats==Some(paid),"pending":l.payments.iter().any(|p|p.phase==Phase::Pending)}),
        )
    }
    pub(crate) fn authorize(&self, allowance: Allowance) -> Result<()> {
        allowance.validate()?;
        if let Some(mut old) = self.load()? {
            let mut reviewed = allowance.clone();
            reviewed.maximum_wallet_debit = old.allowance.maximum_wallet_debit;
            anyhow::ensure!(
                old.allowance == reviewed && allowance.maximum_wallet_debit >= old.ceiling(),
                "Existing film allowance must be recovered"
            );
            if allowance.maximum_wallet_debit > old.ceiling() {
                old.ceiling_increases.push(allowance.maximum_wallet_debit);
                self.save(&old)?;
            }
            return Ok(());
        }
        self.save(&Ledger {
            allowance,
            payments: vec![],
            delivered: BTreeSet::new(),
            pending_delivery: None,
            ceiling_increases: vec![],
        })
    }
    pub(crate) async fn pay_credit(
        &self,
        data: &Path,
        index: usize,
        credit: Credit,
        offer: Offer,
        transport: &impl PurchaseTransport,
        authorization: &crate::wallet::ecash::FreshPaymentAuthorization,
    ) -> Result<ReadyPurchase> {
        let mut ledger = self
            .load()?
            .context("Explicit native film allowance required")?;
        anyhow::ensure!(
            transport.seller_did() == ledger.allowance.seller_did,
            "Film seller changed"
        );
        let existing = ledger
            .payments
            .iter()
            .position(|p| p.credit.operation_id == credit.operation_id);
        if let Some(i) = existing {
            let p = &ledger.payments[i];
            anyhow::ensure!(
                p.segment == index && p.credit == credit && p.offer == offer,
                "Original film credit changed"
            );
            anyhow::ensure!(
                i + 1 == ledger.payments.len(),
                "Recover later film credit first"
            );
        } else {
            anyhow::ensure!(
                ledger.payments.iter().all(|p| p.phase != Phase::Pending),
                "Original film payment outcome unknown"
            );
            let mut expected = ledger
                .account()
                .prepare(&ledger.allowance.manifest, index)?
                .context("This film segment needs no payment")?;
            expected.operation_id = credit.operation_id.clone();
            anyhow::ensure!(expected == credit, "Seller requested extra film credit");
            ledger.payments.push(Payment {
                segment: index,
                credit,
                offer: offer.clone(),
                debit: None,
                envelope: None,
                phase: Phase::Pending,
            });
            self.save(&ledger)?;
        }
        let reserved = ledger.validate()?;
        let last = ledger.payments.last().unwrap();
        let available = last.debit.unwrap_or(ledger.ceiling() - reserved);
        let outcome = caller::purchase_film_credit(
            data,
            &ledger.allowance.buyer_did,
            &offer,
            available,
            None,
            transport,
            authorization,
        )
        .await?;
        let outcome = if let ReadyPurchase::AwaitingConfirmation {
            operation_id,
            envelope_sha256,
            wallet_debit_sats,
            ..
        } = outcome
        {
            let last = ledger.payments.last_mut().unwrap();
            anyhow::ensure!(
                operation_id == last.credit.operation_id
                    && last.debit.is_none_or(|v| v == wallet_debit_sats)
                    && last.envelope.as_ref().is_none_or(|v| v == &envelope_sha256),
                "Original film fee plan changed"
            );
            last.debit = Some(wallet_debit_sats);
            last.envelope = Some(envelope_sha256.clone());
            self.save(&ledger)?;
            let consent = PurchaseConsent {
                operation_id,
                envelope_sha256,
                wallet_debit_sats,
            };
            caller::purchase_film_credit(
                data,
                &ledger.allowance.buyer_did,
                &offer,
                wallet_debit_sats,
                Some(&consent),
                transport,
                authorization,
            )
            .await?
        } else {
            outcome
        };
        match &outcome {
            ReadyPurchase::Entitlement { .. } => {
                anyhow::ensure!(
                    ledger.payments.last().unwrap().debit.is_some(),
                    "Recover original fee reservation"
                );
                ledger.payments.last_mut().unwrap().phase = Phase::Paid;
                self.save(&ledger)?;
            }
            ReadyPurchase::Cancelled { .. } => {
                ledger.payments.last_mut().unwrap().phase = Phase::Cancelled;
                self.save(&ledger)?;
            }
            _ => {}
        }
        Ok(outcome)
    }
    /// Hold this account's lock through one serialized fetch/payment/recovery.
    /// The browser gets only verified media bytes, never Cashu or source keys.
    pub(crate) async fn fetch_segment(
        &self,
        data: &Path,
        index: usize,
        publication: &super::film_publication::Publication,
        transport: &crate::content_purchase_transport::FipsPurchaseTransport,
        authorization: &crate::wallet::ecash::FreshPaymentAuthorization,
    ) -> Result<Vec<u8>> {
        let ledger = self
            .load()?
            .context("Explicit native film allowance required")?;
        anyhow::ensure!(
            index < ledger.allowance.manifest.segments.len(),
            "Unknown film segment"
        );
        if let Some(pending) = ledger.payments.last().filter(|p| p.phase == Phase::Pending) {
            let result = self
                .pay_credit(
                    data,
                    pending.segment,
                    pending.credit.clone(),
                    pending.offer.clone(),
                    transport,
                    authorization,
                )
                .await?;
            anyhow::ensure!(
                matches!(result, ReadyPurchase::Entitlement { .. }),
                "Original film credit needs recovery"
            );
        }
        let a = &ledger.allowance;
        // A lost response may already have consumed seller media credit. Recover
        // that exact segment before requesting another index, including seeks.
        if let Some(original) = ledger.pending_delivery {
            let bytes = transport
                .metered_segment(&a.receipt, &a.manifest, original)
                .await?;
            self.received(original, &bytes)?;
            if original == index {
                return Ok(bytes);
            }
        }
        match transport
            .metered_quote(&a.receipt.content_id, index, publication)
            .await?
        {
            super::film_publication::Quote::Ready { .. } => {}
            super::film_publication::Quote::Payment { credit, offer, .. } => {
                let result = self
                    .pay_credit(data, index, credit, offer, transport, authorization)
                    .await?;
                anyhow::ensure!(
                    matches!(result, ReadyPurchase::Entitlement { .. }),
                    "Film credit not settled"
                );
            }
        }
        let mut ready = self.load()?.context("Film allowance missing")?;
        ready.pending_delivery = Some(index);
        self.save(&ready)?;
        let bytes = transport
            .metered_segment(&a.receipt, &a.manifest, index)
            .await?;
        self.received(index, &bytes)?;
        Ok(bytes)
    }
    /// Called only with fully fetched bytes. Never grant progress from browser
    /// playhead state, HTTP status alone, or an unverified segment hash claim.
    pub(crate) fn received(&self, index: usize, bytes: &[u8]) -> Result<()> {
        let mut ledger = self.load()?.context("Film allowance missing")?;
        anyhow::ensure!(
            ledger
                .pending_delivery
                .is_none_or(|original| original == index),
            "Recover original film segment before another delivery"
        );
        let segment = ledger
            .allowance
            .manifest
            .segments
            .get(index)
            .context("Unknown film segment")?;
        anyhow::ensure!(
            bytes.len() as u64 == segment.size
                && hex::encode(Sha256::digest(bytes)) == segment.sha256,
            "Film segment bytes changed"
        );
        let mut account = ledger.account();
        account.deliver(&ledger.allowance.manifest, index)?;
        ledger.delivered = account.delivered;
        if ledger.pending_delivery == Some(index) {
            ledger.pending_delivery = None;
        }
        self.save(&ledger)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        identity::NodeIdentity,
        streaming::film::{film_key, Policy, Segment},
    };
    use std::sync::atomic::AtomicBool;
    async fn fixture() -> (tempfile::TempDir, Allowance) {
        let root = tempfile::tempdir().unwrap();
        let seller = NodeIdentity::load_or_create(&root.path().join("seller"))
            .await
            .unwrap();
        let buyer = NodeIdentity::load_or_create(&root.path().join("buyer"))
            .await
            .unwrap();
        let source = "ab".repeat(32);
        let producer = "cd".repeat(32);
        let manifest = Manifest {
            film_key: film_key(
                &seller.did_key().unwrap(),
                "indeedhub",
                &producer,
                "film",
                &source,
            )
            .unwrap(),
            source_sha256: source.clone(),
            policy: Policy {
                interval_micros: 60_000_000,
                price_sats: 10,
                ownership_cap_sats: Some(15),
            },
            segments: vec![
                Segment {
                    sha256: hex::encode(Sha256::digest(b"film")),
                    size: 4,
                    duration_micros: 6_000_000
                };
                20
            ],
        };
        let hash = manifest.commitment().unwrap();
        let mut receipt = Receipt {
            version: 1,
            app_audience: "indeedhub".into(),
            node_did: seller.did_key().unwrap(),
            producer,
            project_id: "film".into(),
            content_id: format!("metered_{hash}"),
            manifest_sha256: hash,
            source_sha256: source,
            size_bytes: "80".into(),
            duration_micros: 120_000_000,
            interval_micros: 60_000_000,
            price_sats: 10,
            ownership_cap_sats: Some(15),
            issued_at: 1000,
            signature: String::new(),
        };
        receipt.signature = seller.sign(&receipt.preimage().unwrap());
        (
            root,
            Allowance {
                approval_id: uuid::Uuid::new_v4().to_string(),
                buyer_did: buyer.did_key().unwrap(),
                seller_did: seller.did_key().unwrap(),
                network: EcashNetwork::Testnet,
                mint_url: "https://mint.example.test".into(),
                maximum_wallet_debit: 18,
                receipt,
                manifest,
            },
        )
    }
    fn payment(ledger: &Ledger, index: usize) -> Payment {
        let account = ledger.account();
        let credit = account
            .clone()
            .prepare(&ledger.allowance.manifest, index)
            .unwrap()
            .unwrap();
        let a = &ledger.allowance;
        let offer = Offer {
            id: credit.operation_id.clone(),
            buyer_did: a.buyer_did.clone(),
            seller_did: a.seller_did.clone(),
            content_id: a.receipt.content_id.clone(),
            filename: a.receipt.content_id.clone(),
            mime_type: "video/mp2t".into(),
            content_sha256: a.receipt.source_sha256.clone(),
            content_size: 80,
            viewing_seconds: None,
            terms_sha256: account.credit_terms(&credit).unwrap(),
            network: a.network,
            mint_url: a.mint_url.clone(),
            seller_net_sats: credit.price_sats,
            offered_at: 1000,
            expires_at: 1120,
        };
        Payment {
            segment: index,
            credit,
            offer,
            debit: None,
            envelope: None,
            phase: Phase::Pending,
        }
    }
    #[tokio::test]
    async fn film_buyer_retains_unknown_uuid_and_fee_inclusive_ceiling_across_restart() {
        let (root, a) = fixture().await;
        let cancelled = AtomicBool::new(false);
        let limits = Limits {
            max_bytes: 1024 * 1024,
            cancelled: &cancelled,
        };
        let open = || {
            Store::open(
                root.path(),
                &a.buyer_did,
                &a.seller_did,
                &a.receipt.manifest_sha256,
                &limits,
            )
            .unwrap()
        };
        let id;
        {
            let store = open();
            store.authorize(a.clone()).unwrap();
            let mut ledger = store.load().unwrap().unwrap();
            let mut p = payment(&ledger, 0);
            id = p.credit.operation_id.clone();
            p.debit = Some(12);
            p.envelope = Some("aa".repeat(32));
            ledger.payments.push(p);
            store.save(&ledger).unwrap();
        }
        let store = open();
        let mut ledger = store.load().unwrap().unwrap();
        assert_eq!(ledger.validate().unwrap(), 12);
        assert_eq!(ledger.payments[0].credit.operation_id, id);
        let mut erased = ledger.clone();
        erased.payments.clear();
        assert!(store.save(&erased).is_err());
        let mut changed = a.clone();
        changed.maximum_wallet_debit = 17;
        assert!(store.authorize(changed).is_err());
        let mut changed = ledger.clone();
        changed.payments[0].debit = Some(11);
        assert!(store.save(&changed).is_err());
        ledger.payments[0].phase = Phase::Paid;
        store.save(&ledger).unwrap();
        for index in 0..10 {
            store.received(index, b"film").unwrap();
        }
        ledger = store.load().unwrap().unwrap();
        let mut next = payment(&ledger, 10);
        assert_eq!(next.credit.price_sats, 5); // ownership cap, not full interval charge
        next.debit = Some(7);
        next.envelope = Some("bb".repeat(32));
        ledger.payments.push(next);
        assert!(store.save(&ledger).is_err()); // 12 + 7 exceeds 18, including fees
        ledger.payments.last_mut().unwrap().debit = Some(6);
        store.save(&ledger).unwrap();
        assert_eq!(ledger.validate().unwrap(), 18);
        assert!(store.received(10, b"film").is_err()); // pending/unknown is not settled credit
        ledger.payments.last_mut().unwrap().phase = Phase::Paid;
        store.save(&ledger).unwrap();
        store.received(19, b"film").unwrap();
        store.received(19, b"film").unwrap();
        assert!(store.received(18, b"fake").is_err());
        assert_eq!(store.load().unwrap().unwrap().validate().unwrap(), 18);
        let before = store.load().unwrap().unwrap();
        let mut raised = a.clone();
        raised.maximum_wallet_debit = 25;
        store.authorize(raised.clone()).unwrap();
        store.authorize(raised).unwrap();
        let after = store.load().unwrap().unwrap();
        assert_eq!(after.payments, before.payments);
        assert_eq!(after.delivered, before.delivered);
        assert_eq!(after.ceiling_increases, vec![25]);
        assert_eq!(after.allowance.maximum_wallet_debit, 18);
        assert_eq!(store.current().unwrap().unwrap().maximum_wallet_debit, 25);
        assert!(store.authorize(a.clone()).is_err());
        let mut erased = after;
        erased.ceiling_increases.clear();
        assert!(store.save(&erased).is_err());
    }
    #[tokio::test]
    async fn film_buyer_recovers_lost_segment_before_seek_without_another_credit() {
        let (root, a) = fixture().await;
        let cancelled = AtomicBool::new(false);
        let limits = Limits {
            max_bytes: 1024 * 1024,
            cancelled: &cancelled,
        };
        let open = || {
            Store::open(
                root.path(),
                &a.buyer_did,
                &a.seller_did,
                &a.receipt.manifest_sha256,
                &limits,
            )
            .unwrap()
        };
        {
            let store = open();
            store.authorize(a.clone()).unwrap();
            let mut ledger = store.load().unwrap().unwrap();
            ledger.pending_delivery = Some(0);
            assert!(store.save(&ledger).is_err()); // No segment dispatch before settled credit.
            ledger.pending_delivery = None;
            let mut p = payment(&ledger, 0);
            p.phase = Phase::Paid;
            p.debit = Some(12);
            p.envelope = Some("aa".repeat(32));
            ledger.payments.push(p);
            ledger.pending_delivery = Some(0);
            store.save(&ledger).unwrap();
        }
        let store = open();
        let original = store.load().unwrap().unwrap();
        let mut changed = original.clone();
        changed.pending_delivery = None;
        assert!(store.save(&changed).is_err());
        changed.pending_delivery = Some(1);
        assert!(store.save(&changed).is_err());
        assert!(store.received(1, b"film").is_err());
        assert!(store.received(0, b"fake").is_err());
        assert_eq!(store.load().unwrap().unwrap().pending_delivery, Some(0));
        store.received(0, b"film").unwrap();
        let recovered = store.load().unwrap().unwrap();
        assert_eq!(recovered.pending_delivery, None);
        assert_eq!(recovered.payments, original.payments);
        assert_eq!(recovered.validate().unwrap(), 12);
        assert!(recovered.delivered.contains(&0));
    }
    #[tokio::test]
    async fn film_session_requires_original_owner_installation_and_explicit_activation() {
        use crate::streaming::film_sessions as sessions;
        use std::sync::atomic::Ordering;
        let (_root, a) = fixture().await;
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("fixtures/metered-admission.json")).unwrap();
        let publication =
            serde_json::from_value(fixture["request"]["publication"].clone()).unwrap();
        let context = crate::container::registration_pin::InstalledAppContext {
            app_id: "indeedhub".into(),
            backend_id: "indeedhub-api".into(),
            app_audience: "installed".into(),
            node_did: a.buyer_did.clone(),
            node_public_key: "01".repeat(32),
            app_origins: vec!["http://node:7777".into()],
        };
        let handle = sessions::issue(
            a,
            publication,
            "seller".into(),
            context.clone(),
            "original-session",
        )
        .unwrap();
        assert_eq!(handle.len(), 64);
        assert!(sessions::lookup(&handle, "other-session", &context).is_err());
        let mut changed = context.clone();
        changed.app_origins = vec!["http://foreign:7777".into()];
        assert!(sessions::lookup(&handle, "original-session", &changed).is_err());
        let pending = sessions::lookup(&handle, "original-session", &context).unwrap();
        assert!(!pending.approved && !pending.active.load(Ordering::SeqCst));
        sessions::activate(&handle, "original-session", &context).unwrap();
        let active = sessions::lookup(&handle, "original-session", &context).unwrap();
        assert!(active.approved && active.active.load(Ordering::SeqCst));
        let playlist = sessions::playlist(&active).unwrap();
        assert!(playlist.contains("#EXT-X-ENDLIST"));
        assert!(playlist.contains("0.ts"));
        assert!(!playlist.contains("http"));
        assert!(!playlist.contains("KEY"));
        sessions::stop(&handle, "original-session", &context).unwrap();
        assert!(!active.active.load(Ordering::SeqCst));
        assert!(active.cancelled.load(Ordering::SeqCst));
    }
    #[tokio::test]
    async fn film_buyer_rejects_foreign_scope_and_changed_mint_or_manifest() {
        let (root, a) = fixture().await;
        let cancelled = AtomicBool::new(false);
        let limits = Limits {
            max_bytes: 1024 * 1024,
            cancelled: &cancelled,
        };
        let store = Store::open(
            root.path(),
            &a.buyer_did,
            &a.seller_did,
            &a.receipt.manifest_sha256,
            &limits,
        )
        .unwrap();
        let mut foreign = a.clone();
        foreign.buyer_did = crate::identity::did_key_from_pubkey_hex(&"11".repeat(32)).unwrap();
        assert!(store.authorize(foreign).is_err());
        store.authorize(a.clone()).unwrap();
        let mut ledger = store.load().unwrap().unwrap();
        let mut p = payment(&ledger, 0);
        p.offer.mint_url = "https://other.example.test".into();
        ledger.payments.push(p);
        assert!(store.save(&ledger).is_err());
        let mut changed = a.clone();
        changed.manifest.policy.price_sats = 11;
        assert!(store.authorize(changed).is_err());
    }
}
