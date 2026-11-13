//! Seller-side metered segment accounting. No HTTP route is enabled here.
//! A transport caller must authenticate the buyer and obtain fresh publication
//! admission before creating new credit; retained paid segments are recoverable
//! without re-admitting or replacing their original offer.
use super::{
    film::{Account, Credit},
    film_registration::Stored,
    film_store::Store,
};
use crate::{
    content_purchase::{Journal, SellerPhase},
    content_purchase_protocol::{self as protocol, Offer},
    identity::NodeIdentity,
    media_registration::{self as io, Limits},
};
use anyhow::{Context, Result};
use std::{
    fs::File,
    io::{Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::Path,
};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Status {
    pub paid_sats: u64,
    pub credit_micros: u64,
    pub delivered_micros: u64,
    pub owns_film: bool,
}
impl Status {
    fn read(account: &Account, registered: &Stored) -> Result<Self> {
        let (paid_sats, credit_micros, delivered_micros) =
            account.validate(&registered.manifest)?;
        Ok(Self {
            paid_sats,
            credit_micros,
            delivered_micros,
            owns_film: registered.manifest.policy.ownership_cap_sats == Some(paid_sats),
        })
    }
}
pub(crate) enum Prepared {
    Ready(Status),
    Payment {
        credit: Credit,
        offer: Offer,
        status: Status,
    },
}
fn segment(data: &Path, registered: &Stored, index: usize, limits: &Limits<'_>) -> Result<File> {
    let selected = registered
        .manifest
        .segments
        .get(index)
        .context("Unknown film segment")?;
    anyhow::ensure!(
        registered.render_sha256.len() == 64
            && registered
                .render_sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "Invalid original film rendition"
    );
    let root = io::open_directory(data)?;
    let cache = io::open_at(
        &root,
        "metered-film-cache",
        libc::O_RDONLY | libc::O_DIRECTORY,
        0,
    )?;
    let directory = io::open_at(
        &cache,
        &registered.render_sha256,
        libc::O_RDONLY | libc::O_DIRECTORY,
        0,
    )?;
    let mut file = io::open_at(
        &directory,
        &format!("seg_{index:03}.ts"),
        libc::O_RDONLY | libc::O_NONBLOCK,
        0,
    )?;
    let metadata = file.metadata()?;
    anyhow::ensure!(
        metadata.is_file() && metadata.mode() & 0o7777 == 0o400 && metadata.len() == selected.size,
        "Original film segment changed"
    );
    let (hash, size) = io::hash_file(&mut file, None, limits, &mut |_| Ok(()))?;
    anyhow::ensure!(
        hash == selected.sha256 && size == selected.size,
        "Original film segment changed"
    );
    file.seek(SeekFrom::Start(0))?;
    Ok(file)
}
/// Recover only an already durable mint settlement. Browser claims and incoming
/// tokens are never accounting authority. Lock order: film account, then journal;
/// the journal is released before any wallet or remote-mint work.
async fn recover(
    data: &Path,
    store: &Store,
    registered: &Stored,
    account: &mut Account,
) -> Result<()> {
    let Some(pending) = account.pending.as_ref() else {
        return Ok(());
    };
    let journal = Journal::open(data).await?;
    let record = journal.seller(&pending.operation_id).await?;
    match record {
        Some(record) => match record.phase {
            SellerPhase::Settled { .. } => {
                journal.issue_receipt(&record.contract).await?;
                account.settle(&registered.manifest, &journal).await?;
            }
            SellerPhase::ReceiptSaved(_) => account.settle(&registered.manifest, &journal).await?,
            SellerPhase::Cancelled => {
                account
                    .retire_unfunded(&registered.manifest, &journal)
                    .await?
            }
            SellerPhase::Intent => return Ok(()),
        },
        None => {
            if let Some(offer) = journal.protocol_offer(&pending.operation_id).await? {
                verify_offer(&offer, account, pending, registered)?;
                if offer.expires_at <= chrono::Utc::now().timestamp() {
                    journal
                        .retire_unaccepted_offers(chrono::Utc::now().timestamp())
                        .await?;
                }
            }
            if !journal
                .retired_unaccepted_offer(&pending.operation_id, &account.buyer_did)
                .await?
            {
                return Ok(());
            }
            account
                .retire_unfunded(&registered.manifest, &journal)
                .await?;
        }
    }
    store.save(account)?;
    Ok(())
}
fn verify_offer(
    offer: &Offer,
    account: &Account,
    credit: &Credit,
    registered: &Stored,
) -> Result<()> {
    offer.validate()?;
    anyhow::ensure!(
        offer.id == credit.operation_id
            && offer.buyer_did == account.buyer_did
            && offer.seller_did == account.seller_did
            && offer.content_id == registered.receipt.content_id
            && offer.content_sha256 == registered.manifest.source_sha256
            && offer.content_size.to_string() == registered.receipt.size_bytes
            && offer.viewing_seconds.is_none()
            && offer.seller_net_sats == credit.price_sats
            && offer.terms_sha256 == account.credit_terms(credit)?,
        "Original film credit offer changed"
    );
    Ok(())
}
/// `admit_new_credit` is deliberately separate from recovery. The future FIPS
/// adapter must supply a fresh authenticated publication-admission check, never
/// a boolean supplied by the browser. It is called only before a new quote.
pub(crate) async fn prepare<F, Fut>(
    data: &Path,
    identity: &NodeIdentity,
    registered: &Stored,
    authenticated_buyer: &str,
    index: usize,
    limits: &Limits<'_>,
    admit_new_credit: F,
) -> Result<Prepared>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    registered
        .receipt
        .validate(identity, &registered.manifest)?;
    // Missing/corrupt bytes cannot initiate a payment.
    drop(segment(data, registered, index, limits)?);
    let seller = identity.did_key()?;
    let store = Store::open(
        data,
        authenticated_buyer,
        &seller,
        &registered.manifest,
        limits,
    )?;
    let mut account = store.load()?;
    recover(data, &store, registered, &mut account).await?;
    let old_pending = account.pending.clone();
    let Some(credit) = account.prepare(&registered.manifest, index)? else {
        return Ok(Prepared::Ready(Status::read(&account, registered)?));
    };
    let saved = {
        let journal = Journal::open(data).await?;
        let saved = journal.protocol_offer(&credit.operation_id).await?;
        anyhow::ensure!(
            saved.is_some()
                || (journal.seller(&credit.operation_id).await?.is_none()
                    && journal
                        .protocol_envelope("seller", &credit.operation_id)
                        .await?
                        .is_none()),
            "Original accepted film quote is unavailable; preserve the pending payment"
        );
        saved
    };
    let offer = if let Some(saved) = saved {
        verify_offer(&saved, &account, &credit, registered)?;
        saved
    } else {
        admit_new_credit().await?;
        // Retain the credit UUID before saving a quote or exposing it to a buyer.
        // A lost response resumes the same pending credit rather than allocating
        // another payment. Existing unresolved credit is never overwritten.
        if old_pending.is_none() {
            store.save(&account)?;
        }
        let wallet = crate::wallet::ecash::load_wallet(data).await?;
        let now = chrono::Utc::now().timestamp();
        let offered = Offer {
            id: credit.operation_id.clone(),
            buyer_did: authenticated_buyer.into(),
            seller_did: seller,
            content_id: registered.receipt.content_id.clone(),
            filename: registered.receipt.content_id.clone(),
            mime_type: "video/mp2t".into(),
            content_sha256: registered.manifest.source_sha256.clone(),
            content_size: registered.receipt.size_bytes.parse()?,
            viewing_seconds: None,
            terms_sha256: account.credit_terms(&credit)?,
            network: crate::wallet::ecash::load_network(data).await?,
            mint_url: wallet.mint_url.trim_end_matches('/').into(),
            seller_net_sats: credit.price_sats,
            offered_at: now,
            expires_at: now.checked_add(120).context("Film quote clock overflow")?,
        };
        verify_offer(&offered, &account, &credit, registered)?;
        protocol::save_revenue_offer(
            data,
            &offered,
            authenticated_buyer,
            now,
            crate::wallet::profits::ProfitSource::MeteredFilmStream,
        )
        .await?
    };
    Ok(Prepared::Payment {
        credit,
        offer,
        status: Status::read(&account, registered)?,
    })
}
/// Return an immutable, verified segment descriptor only after consumption is
/// durable. If the network reply is lost, that exact segment can be replayed free.
/// No fresh quote or wallet mutation happens on this delivery path.
pub(crate) async fn deliver(
    data: &Path,
    identity: &NodeIdentity,
    registered: &Stored,
    authenticated_buyer: &str,
    index: usize,
    limits: &Limits<'_>,
) -> Result<(File, Status)> {
    registered
        .receipt
        .validate(identity, &registered.manifest)?;
    let file = segment(data, registered, index, limits)?;
    let store = Store::open(
        data,
        authenticated_buyer,
        &identity.did_key()?,
        &registered.manifest,
        limits,
    )?;
    let mut account = store.load()?;
    recover(data, &store, registered, &mut account).await?;
    account.deliver(&registered.manifest, index)?;
    store.save(&account)?;
    Ok((file, Status::read(&account, registered)?))
}

#[cfg(test)]
mod tests {
    use super::super::{
        film::{film_key, Manifest, Policy, Segment},
        film_registration::Receipt,
    };
    use super::*;
    use crate::{
        content_purchase::Contract,
        wallet::ecash::{self, AcceptedMints, EcashNetwork, WalletState},
    };
    use sha2::{Digest, Sha256};
    use std::{
        io::{Read, Write},
        os::unix::fs::PermissionsExt,
        sync::atomic::AtomicBool,
    };
    struct Fixture {
        root: tempfile::TempDir,
        identity: NodeIdentity,
        registered: Stored,
        buyer: String,
        cancelled: AtomicBool,
    }
    impl Fixture {
        async fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let identity = NodeIdentity::load_or_create(&root.path().join("identity"))
                .await
                .unwrap();
            let seller = identity.did_key().unwrap();
            let buyer = crate::identity::did_key_from_pubkey_hex(&"01".repeat(32)).unwrap();
            let render = "12".repeat(32);
            let dir = io::open_directory(root.path()).unwrap();
            let cache = io::private_directory(&dir, "metered-film-cache").unwrap();
            let cache = io::private_directory(&cache, &render).unwrap();
            let mut segments = Vec::new();
            for index in 0..20 {
                let bytes = format!("fixture-segment-{index:03}").into_bytes();
                let mut file = io::open_at(
                    &cache,
                    &format!("seg_{index:03}.ts"),
                    libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY,
                    0o600,
                )
                .unwrap();
                file.write_all(&bytes).unwrap();
                file.set_permissions(std::fs::Permissions::from_mode(0o400))
                    .unwrap();
                file.sync_all().unwrap();
                segments.push(Segment {
                    sha256: hex::encode(Sha256::digest(&bytes)),
                    size: bytes.len() as u64,
                    duration_micros: 6_000_000,
                });
            }
            let manifest = Manifest {
                film_key: film_key(
                    &seller,
                    "indeedhub",
                    &"aa".repeat(32),
                    "film-one",
                    &"bb".repeat(32),
                )
                .unwrap(),
                source_sha256: "bb".repeat(32),
                policy: Policy {
                    interval_micros: 60_000_000,
                    price_sats: 10,
                    ownership_cap_sats: Some(15),
                },
                segments,
            };
            let hash = manifest.commitment().unwrap();
            let mut receipt = Receipt {
                version: 1,
                app_audience: "indeedhub".into(),
                node_did: seller,
                producer: "aa".repeat(32),
                project_id: "film-one".into(),
                content_id: format!("metered_{hash}"),
                manifest_sha256: hash,
                source_sha256: manifest.source_sha256.clone(),
                size_bytes: manifest
                    .segments
                    .iter()
                    .map(|s| s.size)
                    .sum::<u64>()
                    .to_string(),
                duration_micros: 120_000_000,
                interval_micros: 60_000_000,
                price_sats: 10,
                ownership_cap_sats: Some(15),
                issued_at: 1000,
                signature: String::new(),
            };
            receipt.signature = identity.sign(&receipt.preimage().unwrap());
            ecash::save_network(root.path(), EcashNetwork::Testnet)
                .await
                .unwrap();
            ecash::save_accepted_mints(
                root.path(),
                &AcceptedMints {
                    mints: vec!["https://mint.invalid".into()],
                },
            )
            .await
            .unwrap();
            let mut wallet = WalletState::default();
            wallet.mint_url = "https://mint.invalid".into();
            tokio::fs::write(
                root.path().join("wallet/ecash.testnet.json"),
                serde_json::to_vec(&wallet).unwrap(),
            )
            .await
            .unwrap();
            Self {
                root,
                identity,
                registered: Stored {
                    receipt,
                    manifest,
                    render_sha256: render,
                },
                buyer,
                cancelled: AtomicBool::new(false),
            }
        }
        fn limits(&self) -> Limits<'_> {
            Limits {
                max_bytes: 1024 * 1024,
                cancelled: &self.cancelled,
            }
        }
        async fn quote(&self, index: usize) -> Prepared {
            prepare(
                self.root.path(),
                &self.identity,
                &self.registered,
                &self.buyer,
                index,
                &self.limits(),
                || async { Ok(()) },
            )
            .await
            .unwrap()
        }
        async fn bytes(&self, index: usize) -> (Vec<u8>, Status) {
            let (mut file, status) = deliver(
                self.root.path(),
                &self.identity,
                &self.registered,
                &self.buyer,
                index,
                &self.limits(),
            )
            .await
            .unwrap();
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).unwrap();
            (bytes, status)
        }
        /// Isolated settlement-journal fixture only: no mint, transport or wallet
        /// payment. Exercise crash recovery using the same durable state shape.
        fn contract(offer: &Offer) -> Contract {
            Contract {
                version: 1,
                id: offer.id.clone(),
                buyer_did: offer.buyer_did.clone(),
                seller_did: offer.seller_did.clone(),
                content_id: offer.content_id.clone(),
                content_sha256: offer.content_sha256.clone(),
                content_size: offer.content_size,
                terms_sha256: offer.terms_sha256.clone(),
                network: offer.network,
                mint_url: offer.mint_url.clone(),
                gross_token_sats: offer.seller_net_sats,
                minimum_net_sats: offer.seller_net_sats,
                offered_at: offer.offered_at,
                expires_at: offer.expires_at,
            }
        }
        async fn settled(&self, offer: &Offer, save_receipt: bool) {
            let contract = Self::contract(offer);
            let journal = Journal::open(self.root.path()).await.unwrap();
            journal
                .prepare_seller(&contract, offer.offered_at)
                .await
                .unwrap();
            let secret = bitcoin::secp256k1::SecretKey::from_slice(&[7; 32]).unwrap();
            let point = bitcoin::secp256k1::PublicKey::from_secret_key(
                &bitcoin::secp256k1::Secp256k1::new(),
                &secret,
            )
            .to_string();
            let proofs = (0..53)
                .filter(|bit| offer.seller_net_sats & (1u64 << bit) != 0)
                .map(|bit| crate::wallet::cashu::Proof {
                    id: "0011223344556677".into(),
                    amount: 1u64 << bit,
                    secret: format!("{}-{bit}", offer.id),
                    c: point.clone(),
                })
                .collect();
            let token = crate::wallet::cashu::CashuToken::new(&offer.mint_url, proofs)
                .serialize()
                .unwrap();
            journal
                .record_incoming_token(&contract, &token)
                .await
                .unwrap();
            journal
                .record_settlement(&contract, offer.seller_net_sats)
                .await
                .unwrap();
            if save_receipt {
                journal.issue_receipt(&contract).await.unwrap();
            }
        }
    }
    #[tokio::test]
    async fn film_seller_recovers_lost_settlement_and_caps_exact_final_credit() {
        let f = Fixture::new().await;
        let Prepared::Payment {
            offer: first,
            credit,
            ..
        } = f.quote(0).await
        else {
            panic!("expected quote")
        };
        assert_eq!(first.seller_net_sats, 10);
        assert_eq!(credit.credit_micros, 60_000_000);
        assert!(deliver(
            f.root.path(),
            &f.identity,
            &f.registered,
            &f.buyer,
            0,
            &f.limits()
        )
        .await
        .is_err());
        let retry = prepare(
            f.root.path(),
            &f.identity,
            &f.registered,
            &f.buyer,
            19,
            &f.limits(),
            || async { anyhow::bail!("fresh admission must not run for original quote") },
        )
        .await
        .unwrap();
        let Prepared::Payment { offer: retry, .. } = retry else {
            panic!("expected original")
        };
        assert_eq!(first, retry);
        f.settled(&first, false).await; // crash after mint result, before receipt/account write
        let (bytes, status) = f.bytes(0).await;
        assert_eq!(bytes, b"fixture-segment-000");
        assert_eq!(status.paid_sats, 10);
        for _ in 0..5 {
            assert_eq!(f.bytes(0).await.1.delivered_micros, 6_000_000);
        }
        for index in 1..10 {
            f.bytes(index).await;
        }
        let Prepared::Payment { offer: last, .. } = f.quote(19).await else {
            panic!("expected final quote")
        };
        assert_eq!(last.seller_net_sats, 5);
        assert_ne!(last.id, first.id);
        f.settled(&last, true).await;
        for index in 0..20 {
            let (_, status) = f.bytes(index).await;
            assert!(status.owns_film);
            assert_eq!(status.paid_sats, 15);
        }
        let ready = prepare(
            f.root.path(),
            &f.identity,
            &f.registered,
            &f.buyer,
            19,
            &f.limits(),
            || async { anyhow::bail!("withdrawal must not revoke settled ownership") },
        )
        .await
        .unwrap();
        let Prepared::Ready(status) = ready else {
            panic!("expected ownership")
        };
        assert_eq!(status.delivered_micros, 120_000_000);
    }
    #[tokio::test]
    async fn film_seller_only_rotates_terminal_unfunded_credit_and_retains_audit() {
        for cancelled in [false, true] {
            let f = Fixture::new().await;
            let Prepared::Payment { offer: first, .. } = f.quote(0).await else {
                panic!("expected quote")
            };
            {
                let journal = Journal::open(f.root.path()).await.unwrap();
                if cancelled {
                    journal
                        .cancel_seller(&Fixture::contract(&first))
                        .await
                        .unwrap();
                } else {
                    journal
                        .retire_unaccepted_offers(first.expires_at + 1)
                        .await
                        .unwrap();
                    assert!(journal
                        .retired_unaccepted_offer(&first.id, &f.buyer)
                        .await
                        .unwrap());
                }
            }
            let Prepared::Payment {
                offer: next,
                status,
                ..
            } = f.quote(0).await
            else {
                panic!("expected replacement")
            };
            assert_ne!(next.id, first.id);
            assert_eq!(status.paid_sats, 0);
            assert_eq!(next.seller_net_sats, 10);
            {
                let store = Store::open(
                    f.root.path(),
                    &f.buyer,
                    &f.identity.did_key().unwrap(),
                    &f.registered.manifest,
                    &f.limits(),
                )
                .unwrap();
                let original = store.load().unwrap();
                assert_eq!(original.retired.len(), 1);
                assert_eq!(original.retired[0].operation_id, first.id);
                assert_eq!(original.pending.as_ref().unwrap().operation_id, next.id);
                let mut erased = original.clone();
                erased.retired.clear();
                assert!(store.save(&erased).is_err());
            }
            f.settled(&next, true).await;
            let store = Store::open(
                f.root.path(),
                &f.buyer,
                &f.identity.did_key().unwrap(),
                &f.registered.manifest,
                &f.limits(),
            )
            .unwrap();
            let mut account = store.load().unwrap();
            let journal = Journal::open(f.root.path()).await.unwrap();
            assert!(account
                .retire_unfunded(&f.registered.manifest, &journal)
                .await
                .is_err());
            assert!(journal
                .cancel_seller(&Fixture::contract(&next))
                .await
                .is_err());
            assert_eq!(account.pending.as_ref().unwrap().operation_id, next.id);
        }
    }
    #[tokio::test]
    async fn film_seller_missing_or_tampered_bytes_never_create_credit() {
        let f = Fixture::new().await;
        let path = f
            .root
            .path()
            .join("metered-film-cache")
            .join(&f.registered.render_sha256)
            .join("seg_000.ts");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(&path, b"changed-segment-0000").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
        assert!(prepare(
            f.root.path(),
            &f.identity,
            &f.registered,
            &f.buyer,
            0,
            &f.limits(),
            || async { panic!("corrupt source must not be admitted") }
        )
        .await
        .is_err());
        assert!(!f.root.path().join("metered-film-accounts").exists());
    }
    #[tokio::test]
    async fn film_seller_refuses_new_credit_without_admission_and_isolates_buyers() {
        let f = Fixture::new().await;
        assert!(prepare(
            f.root.path(),
            &f.identity,
            &f.registered,
            &f.buyer,
            0,
            &f.limits(),
            || async { anyhow::bail!("withdrawn") }
        )
        .await
        .is_err());
        let Prepared::Payment { offer, .. } = f.quote(0).await else {
            panic!("expected quote")
        };
        f.settled(&offer, true).await;
        f.bytes(0).await;
        let other = crate::identity::did_key_from_pubkey_hex(&"02".repeat(32)).unwrap();
        assert!(deliver(
            f.root.path(),
            &f.identity,
            &f.registered,
            &other,
            0,
            &f.limits()
        )
        .await
        .is_err());
        assert!(prepare(
            f.root.path(),
            &f.identity,
            &f.registered,
            &other,
            0,
            &f.limits(),
            || async { anyhow::bail!("withdrawn") }
        )
        .await
        .is_err());
        assert!(matches!(
            prepare(
                f.root.path(),
                &f.identity,
                &f.registered,
                &f.buyer,
                1,
                &f.limits(),
                || async { anyhow::bail!("withdrawn") }
            )
            .await
            .unwrap(),
            Prepared::Ready(_)
        ));
    }
}
