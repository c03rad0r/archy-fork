//! Retirement follows authenticated expiry of a settled rental. Original
//! invoice and playback authority are retained; this never extends a lease.
use super::{Binding, Journal};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Expiry {
    binding: Binding,
    started_at: u64,
    expires_at: u64,
}
impl Expiry {
    fn validate(&self, binding: &Binding) -> Result<()> {
        let terms = binding.rental.as_ref().context("Timed rental required")?;
        anyhow::ensure!(
            &self.binding == binding
                && self.started_at > 0
                && terms.viewing_seconds > 0
                && self.started_at.checked_add(terms.viewing_seconds) == Some(self.expires_at),
            "Original rental expiry changed"
        );
        Ok(())
    }
}
impl Journal {
    pub(crate) fn rental_history(&self, buyer: &str) -> Result<Vec<crate::rental_history::Entry>> {
        crate::identity::pubkey_bytes_from_did_key(buyer)?;
        let mut result = Vec::new();
        let mut count = 0;
        for entry in std::fs::read_dir(&self.directory)? {
            let name = entry?.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|s| s.strip_prefix("buyer-"))
                .and_then(|s| s.strip_suffix(".json"))
            else {
                continue;
            };
            count += 1;
            anyhow::ensure!(count <= 10000, "Rental history requires maintenance");
            let record = self.buyer(id)?.context("Original rental disappeared")?;
            if record.binding.buyer_did != buyer
                || record.binding.rental.is_none()
                || !record
                    .last
                    .as_ref()
                    .is_some_and(|s| s.state == super::Phase::Settled)
            {
                continue;
            }
            let Some(selected) = self.checkout_buyer(id)? else {
                continue;
            };
            self.buyer_rental_authority(&record.binding)?
                .context("Original settlement grant missing")?;
            anyhow::ensure!(
                selected.binding == record.binding,
                "Original selection changed"
            );
            selected.metadata.verify(&selected.publication)?;
            super::checkout::validate_invoice(&selected, &record, None)?;
            let invoice: lightning_invoice::Bolt11Invoice = record
                .last
                .as_ref()
                .and_then(|s| s.bolt11.as_ref())
                .context("Original invoice missing")?
                .parse()?;
            result.push(crate::rental_history::Entry {
                operation_id: id.into(),
                publication: selected.publication,
                rented_at: invoice.duration_since_epoch().as_secs(),
                ended: self.rental_expiry(&record.binding)?.is_some(),
                payment_method: "lightning",
            });
        }
        Ok(result)
    }
    pub(crate) fn rental_expiry(&self, binding: &Binding) -> Result<Option<(u64, u64)>> {
        let Some(saved) = self.read::<Expiry>("rental-expiry", &binding.id)? else {
            return Ok(None);
        };
        saved.validate(binding)?;
        self.buyer_rental_authority(binding)?
            .context("Expired rental settlement missing")?;
        Ok(Some((saved.started_at, saved.expires_at)))
    }
    /// Caller must authenticate the seller's original inspect response while
    /// holding the cross-rail purchase lock. A browser date is never accepted.
    pub(crate) fn record_rental_expiry(
        &self,
        binding: &Binding,
        started_at: u64,
        expires_at: u64,
        now: u64,
    ) -> Result<()> {
        let saved = Expiry {
            binding: binding.clone(),
            started_at,
            expires_at,
        };
        saved.validate(binding)?;
        anyhow::ensure!(expires_at <= now, "Original rental is still available");
        self.buyer_rental_authority(binding)?
            .context("Original rental is not settled")?;
        if let Some(old) = self.read::<Expiry>("rental-expiry", &binding.id)? {
            anyhow::ensure!(old == saved, "Original rental expiry changed");
            return Ok(());
        }
        self.write("rental-expiry", &binding.id, &saved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content_lightning::{BuyerRecord, Phase};
    fn binding() -> Binding {
        Binding {
            id: uuid::Uuid::new_v4().to_string(),
            buyer_did: crate::identity::did_key_from_pubkey_hex(&"01".repeat(32)).unwrap(),
            seller_did: crate::identity::did_key_from_pubkey_hex(&"02".repeat(32)).unwrap(),
            content_id: format!("registered_{}", uuid::Uuid::new_v4()),
            price_sats: 8,
            rental: Some(crate::registered_rental_terms::RegisteredRentalTerms {
                version: 1,
                content_sha256: "ab".repeat(32),
                content_size: 1024,
                terms_sha256: "cd".repeat(32),
                viewing_seconds: 3600,
            }),
        }
    }
    fn settled(j: &Journal, b: &Binding) {
        let mut seller = j.prepare_seller(b.clone()).unwrap();
        seller.phase = Phase::Settled;
        j.save_seller(&seller).unwrap();
        j.save_buyer(&BuyerRecord {
            binding: b.clone(),
            seller_onion: "original.onion".into(),
            external_exposure: false,
            native_retired: false,
            native_replacement: None,
            native_dispatched: false,
            native_result: None,
            last: Some(seller.status()),
        })
        .unwrap();
        let authority = j.rental_authority(b).unwrap();
        j.retain_buyer_rental_authority(
            b,
            &b.seller_did,
            &authority.payment_hash,
            &authority.capability,
        )
        .unwrap();
    }
    #[tokio::test]
    async fn renewal_requires_settled_expired_original_and_preserves_old_authority() {
        let data = tempfile::tempdir().unwrap();
        let b = binding();
        {
            let j = Journal::open(data.path()).await.unwrap();
            assert!(j.record_rental_expiry(&b, 100, 3700, 4000).is_err());
            settled(&j, &b);
            assert!(j.record_rental_expiry(&b, 100, 3700, 3699).is_err());
            assert!(j.record_rental_expiry(&b, 100, 3701, 4000).is_err());
            assert!(j
                .buyer_for(&b.buyer_did, &b.seller_did, &b.content_id)
                .unwrap()
                .is_some());
            j.record_rental_expiry(&b, 100, 3700, 4000).unwrap();
            j.record_rental_expiry(&b, 100, 3700, 4001).unwrap();
            assert!(j.record_rental_expiry(&b, 200, 3800, 4000).is_err());
        }
        let j = Journal::open(data.path()).await.unwrap();
        assert_eq!(j.rental_expiry(&b).unwrap(), Some((100, 3700)));
        assert!(j
            .buyer_for(&b.buyer_did, &b.seller_did, &b.content_id)
            .unwrap()
            .is_none());
        assert!(j.buyer_rental_authority(&b).unwrap().is_some());
        assert!(j.buyer(&b.id).unwrap().is_some());
        let mut next = b.clone();
        next.id = uuid::Uuid::new_v4().to_string();
        settled(&j, &next);
        assert_eq!(
            j.buyer_for(&b.buyer_did, &b.seller_did, &b.content_id)
                .unwrap()
                .unwrap()
                .binding
                .id,
            next.id
        );
        assert!(j.buyer_rental_authority(&b).unwrap().is_some());
    }
}
