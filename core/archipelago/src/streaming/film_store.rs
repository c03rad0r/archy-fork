//! One durable account per buyer and immutable film offer. The account lock
//! serializes credit settlement, segment consumption, and cap completion.
use super::film::{Account, Manifest};
use crate::media_registration::{self as io, Limits};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    fs::File,
    io::{Read, Write},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::Path,
    time::{Duration, Instant},
};
const MAX_BYTES: u64 = 32 * 1024 * 1024;
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    payload: String,
    sha256: String,
}
pub(crate) struct Store {
    directory: File,
    manifest: Manifest,
    buyer: String,
    seller: String,
}
impl Store {
    pub(crate) fn open(
        data: &Path,
        buyer: &str,
        seller: &str,
        manifest: &Manifest,
        limits: &Limits<'_>,
    ) -> Result<Self> {
        crate::identity::pubkey_bytes_from_did_key(buyer)?;
        crate::identity::pubkey_bytes_from_did_key(seller)?;
        anyhow::ensure!(buyer != seller, "Cannot purchase own node film");
        let commitment = manifest.commitment()?;
        let name = hex::encode(Sha256::digest(serde_json::to_vec(&(
            "archipelago-metered-film-account-v1",
            buyer,
            seller,
            commitment,
        ))?));
        let root = io::open_directory(data)?;
        let accounts = io::private_directory(&root, "metered-film-accounts")?;
        let directory = io::private_directory(&accounts, &name)?;
        io::lock_operation(&directory, limits, Instant::now() + Duration::from_secs(30))?;
        Ok(Self {
            directory,
            manifest: manifest.clone(),
            buyer: buyer.into(),
            seller: seller.into(),
        })
    }
    pub fn load(&self) -> Result<Account> {
        let file = match io::open_at(
            &self.directory,
            "account.json",
            libc::O_RDONLY | libc::O_NONBLOCK,
            0,
        ) {
            Ok(v) => v,
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Ok(Account {
                    buyer_did: self.buyer.clone(),
                    seller_did: self.seller.clone(),
                    manifest_sha256: self.manifest.commitment()?,
                    credits: vec![],
                    retired: vec![],
                    delivered: Default::default(),
                    pending: None,
                })
            }
            Err(e) => return Err(e),
        };
        let metadata = file.metadata()?;
        anyhow::ensure!(
            metadata.is_file() && metadata.mode() & 0o077 == 0 && metadata.len() <= MAX_BYTES,
            "Invalid metered film recovery record"
        );
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        anyhow::ensure!(
            bytes.len() as u64 <= MAX_BYTES,
            "Film history exceeds supported size"
        );
        let envelope: Envelope = serde_json::from_slice(&bytes)
            .context("Film history damaged; preserve original payment")?;
        anyhow::ensure!(
            hex::encode(Sha256::digest(envelope.payload.as_bytes())) == envelope.sha256,
            "Film history checksum changed"
        );
        let account: Account = serde_json::from_str(&envelope.payload)?;
        anyhow::ensure!(
            account.buyer_did == self.buyer && account.seller_did == self.seller,
            "Original film account changed"
        );
        account.validate(&self.manifest)?;
        Ok(account)
    }
    pub fn save(&self, account: &Account) -> Result<()> {
        account.validate(&self.manifest)?;
        let old = self.load()?;
        anyhow::ensure!(
            account.buyer_did == old.buyer_did
                && account.seller_did == old.seller_did
                && account.manifest_sha256 == old.manifest_sha256
                && account.credits.starts_with(&old.credits)
                && account.credits.len() <= old.credits.len() + 1
                && account.retired.starts_with(&old.retired)
                && account.retired.len() <= old.retired.len() + 1
                && old.delivered.is_subset(&account.delivered),
            "Original film history cannot be replaced"
        );
        if account.credits.len() > old.credits.len() {
            anyhow::ensure!(
                old.pending.as_ref() == account.credits.last()
                    && account.pending.is_none()
                    && account.retired == old.retired,
                "Film credit is not the original pending payment"
            );
        } else if account.retired.len() > old.retired.len() {
            anyhow::ensure!(
                old.pending.as_ref() == account.retired.last() && account.pending.is_none(),
                "Film cancellation is not the original pending payment"
            );
        } else if let Some(pending) = &old.pending {
            anyhow::ensure!(
                account.pending.as_ref() == Some(pending),
                "Unresolved film payment cannot be discarded"
            );
        }
        let payload = serde_json::to_string(account)?;
        let bytes = serde_json::to_vec(&Envelope {
            sha256: hex::encode(Sha256::digest(payload.as_bytes())),
            payload,
        })?;
        anyhow::ensure!(
            bytes.len() as u64 <= MAX_BYTES,
            "Film history exceeds supported size"
        );
        let (temporary, mut file) = io::temporary(&self.directory)?;
        let source = CString::new(temporary)?;
        let destination = CString::new("account.json")?;
        let result = (|| -> Result<()> {
            file.write_all(&bytes)?;
            file.sync_all()?;
            // Both names are local to this locked, private account directory.
            if unsafe {
                libc::renameat(
                    self.directory.as_raw_fd(),
                    source.as_ptr(),
                    self.directory.as_raw_fd(),
                    destination.as_ptr(),
                )
            } < 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            self.directory.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            unsafe { libc::unlinkat(self.directory.as_raw_fd(), source.as_ptr(), 0) };
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::streaming::film::{Policy, Segment};
    use std::sync::atomic::AtomicBool;
    #[test]
    fn metered_store_reopens_pending_payment_and_refuses_stale_replacement() {
        let root = tempfile::tempdir().unwrap();
        let cancelled = AtomicBool::new(false);
        let limits = Limits {
            max_bytes: 1024 * 1024,
            cancelled: &cancelled,
        };
        let manifest = Manifest {
            film_key: "12".repeat(32),
            source_sha256: "ab".repeat(32),
            policy: Policy {
                interval_micros: 6_000_000,
                price_sats: 1,
                ownership_cap_sats: Some(2),
            },
            segments: vec![
                Segment {
                    sha256: "cd".repeat(32),
                    size: 1024,
                    duration_micros: 6_000_000
                };
                2
            ],
        };
        let buyer = crate::identity::did_key_from_pubkey_hex(&"01".repeat(32)).unwrap();
        let seller = crate::identity::did_key_from_pubkey_hex(&"02".repeat(32)).unwrap();
        let store = Store::open(root.path(), &buyer, &seller, &manifest, &limits).unwrap();
        let stale = store.load().unwrap();
        let mut account = stale.clone();
        let original = account.prepare(&manifest, 0).unwrap().unwrap();
        store.save(&account).unwrap();
        drop(store);
        let store = Store::open(root.path(), &buyer, &seller, &manifest, &limits).unwrap();
        let mut reopened = store.load().unwrap();
        assert_eq!(reopened.prepare(&manifest, 1).unwrap(), Some(original));
        assert!(store.save(&stale).is_err());
        reopened.pending.as_mut().unwrap().operation_id = uuid::Uuid::new_v4().to_string();
        assert!(store.save(&reopened).is_err());
        assert_eq!(store.load().unwrap(), account);
        assert!(account.deliver(&manifest, 0).is_err());
    }
    #[test]
    fn damaged_metered_record_never_becomes_a_new_account() {
        let root = tempfile::tempdir().unwrap();
        let cancelled = AtomicBool::new(false);
        let limits = Limits {
            max_bytes: 1024 * 1024,
            cancelled: &cancelled,
        };
        let manifest = Manifest {
            film_key: "12".repeat(32),
            source_sha256: "ab".repeat(32),
            policy: Policy {
                interval_micros: 6_000_000,
                price_sats: 1,
                ownership_cap_sats: None,
            },
            segments: vec![Segment {
                sha256: "cd".repeat(32),
                size: 1024,
                duration_micros: 6_000_000,
            }],
        };
        let buyer = crate::identity::did_key_from_pubkey_hex(&"01".repeat(32)).unwrap();
        let seller = crate::identity::did_key_from_pubkey_hex(&"02".repeat(32)).unwrap();
        let store = Store::open(root.path(), &buyer, &seller, &manifest, &limits).unwrap();
        store.save(&store.load().unwrap()).unwrap();
        let mut file = io::open_at(
            &store.directory,
            "account.json",
            libc::O_WRONLY | libc::O_TRUNC,
            0,
        )
        .unwrap();
        file.write_all(b"torn").unwrap();
        file.sync_all().unwrap();
        assert!(store.load().is_err());
    }
}
