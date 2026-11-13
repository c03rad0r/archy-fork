//! Explicit v2 producer preparation history. No invoice dispatch or app RPC.
use super::{Binding, Journal, Phase, SellerRentalNetwork, Status};
use crate::native_publication_admission::preparation::{
    AuthenticatedPreparation, PublishedPreparationRequest,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

const ROLE: &str = "published-preparation";

#[derive(Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
enum PreparationState {
    Pending {},
    Prepared { payment_hash: String },
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublishedPreparationRecord {
    version: u8,
    request: PublishedPreparationRequest,
    preparation_sha256: String,
    state: PreparationState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cashu_receive: Option<super::CashuReceivePin>,
}
fn hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
impl PublishedPreparationRecord {
    fn validate(&self, binding: &Binding) -> Result<()> {
        anyhow::ensure!(
            self.version == 2
                && self.request.binding() == binding
                && self.request.commitment()? == self.preparation_sha256,
            "Original publication preparation changed"
        );
        if let Some(pin) = &self.cashu_receive {
            let invoice: lightning_invoice::Bolt11Invoice = pin.invoice().parse()?;
            anyhow::ensure!(
                self.request.network() == "mainnet",
                "Cashu receiver network changed"
            );
            pin.validate(binding, &invoice.payment_hash().to_string())?;
            if let PreparationState::Prepared { payment_hash } = &self.state {
                anyhow::ensure!(
                    *payment_hash == invoice.payment_hash().to_string(),
                    "Original provider hash changed"
                );
            }
        }
        if let PreparationState::Prepared { payment_hash } = &self.state {
            anyhow::ensure!(
                hex64(payment_hash),
                "Invalid original publication preparation hash"
            );
        }
        Ok(())
    }
}

impl Journal {
    pub(crate) fn check_published_prepared_original(
        &self,
        original: &crate::native_publication_admission::PublishedCreationRequest,
    ) -> Result<()> {
        let binding = original.binding();
        let record: PublishedPreparationRecord = self
            .read(ROLE, &binding.id)?
            .context("Explicit v2 preparation missing; legacy history cannot reserve creation")?;
        record.validate(binding)?;
        let expected = PublishedPreparationRequest::new(
            binding.clone(),
            original.network().into(),
            original.publication_event_id().into(),
        )?;
        anyhow::ensure!(
            expected.commitment()? == record.preparation_sha256,
            "Creation changed original publication preparation"
        );
        let PreparationState::Prepared { payment_hash } = record.state else {
            anyhow::bail!("Publication preparation is incomplete");
        };
        let seller = self
            .seller(binding)?
            .context("Original prepared seller missing")?;
        let currency = self
            .seller_rental_currency(binding)?
            .context("Original preparation network missing")?;
        anyhow::ensure!(
            payment_hash == original.prepared_payment_hash()
                && seller.payment_hash == payment_hash
                && seller.cashu_receive == record.cashu_receive
                && seller.phase == Phase::Prepared
                && seller.bolt11.is_none()
                && seller.source.is_none()
                && seller.rental_capability.is_none()
                && super::rental_network_name(&currency) == original.network(),
            "Original prepared creation hash, phase or network changed"
        );
        Ok(())
    }

    /// Presence is a legacy-creation refusal, never a permission to dispatch.
    pub(crate) fn has_published_preparation(&self, binding: &Binding) -> Result<bool> {
        binding.validate()?;
        let record: Option<PublishedPreparationRecord> = self.read(ROLE, &binding.id)?;
        if let Some(record) = record {
            record.validate(binding)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// For new preparation the caller must separately hold current registration/
    /// readiness admission and obtain native_info from its pinned local transport,
    /// never an app body. Recovered preparation is not renewed readiness.
    /// This method performs filesystem preparation only, while the existing
    /// global invoice journal flock is held. It returns no creation token.
    // Exclusive borrowing also excludes same-instance aliases: flock alone
    // serializes distinct opens, not concurrent users of one shared Journal.
    pub(crate) fn prepare_published_seller(
        &mut self,
        authenticated: &AuthenticatedPreparation,
        native_info: &serde_json::Value,
    ) -> Result<Status> {
        self.prepare_published_seller_receiver(authenticated, native_info, None)
    }

    pub(crate) fn prepare_published_seller_receiver(
        &mut self,
        authenticated: &AuthenticatedPreparation,
        native_info: &serde_json::Value,
        cashu_receive: Option<super::CashuReceivePin>,
    ) -> Result<Status> {
        let request = authenticated.request();
        let binding = request.binding();
        let commitment = request.commitment()?;
        let existing: Option<PublishedPreparationRecord> = self.read(ROLE, &binding.id)?;
        let mut record = if let Some(record) = existing {
            record.validate(binding)?;
            anyhow::ensure!(
                cashu_receive
                    .as_ref()
                    .is_none_or(|pin| record.cashu_receive.as_ref() == Some(pin)),
                "Original rental receive provider cannot change"
            );
            anyhow::ensure!(
                record.preparation_sha256 == commitment,
                "Original publication preparation cannot change"
            );
            record
        } else {
            anyhow::ensure!(
                self.read::<SellerRentalNetwork>("rental-seller-network", &binding.id)?
                    .is_none()
                    && self.seller(binding)?.is_none(),
                "Legacy seller preparation is recovery-only; no v2 upgrade"
            );
            anyhow::ensure!(
                super::native_rental_network(native_info)? == request.network(),
                "Requested publication network is not offered"
            );
            let record = PublishedPreparationRecord {
                version: 2,
                request: request.clone(),
                preparation_sha256: commitment,
                state: PreparationState::Pending {},
                cashu_receive,
            };
            // Persist v2 identity BEFORE the older two-file network/preimage
            // preparation. An interrupted new flow is distinguishable from v1.
            self.write(ROLE, &binding.id, &record)?;
            record
        };
        if let PreparationState::Prepared { payment_hash } = &record.state {
            // Offline original recovery: missing records never allocate a new
            // secret or adopt the current provider's changed network.
            let seller = self
                .seller(binding)?
                .context("Original prepared seller missing; do not create again")?;
            let currency = self
                .seller_rental_currency(binding)?
                .context("Original publication network missing; do not prepare again")?;
            anyhow::ensure!(
                seller.payment_hash == *payment_hash
                    && seller.cashu_receive == record.cashu_receive
                    && super::rental_network_name(&currency) == request.network(),
                "Original publication hash or network changed"
            );
            return Ok(seller.status());
        }
        let mut seller =
            self.prepare_seller_rental_network(binding, request.network(), native_info)?;
        anyhow::ensure!(
            seller.phase == Phase::Prepared
                && seller.bolt11.is_none()
                && seller.source.is_none()
                && seller.rental_capability.is_none(),
            "Incomplete publication preparation already has financial history"
        );
        if let Some(pin) = &record.cashu_receive {
            anyhow::ensure!(
                request.network() == "mainnet",
                "Cashu rental receive requires mainnet"
            );
            let invoice: lightning_invoice::Bolt11Invoice = pin.invoice().parse()?;
            let hash = invoice.payment_hash().to_string();
            pin.validate(binding, &hash)?;
            anyhow::ensure!(
                !invoice.is_expired(),
                "Original Cashu invoice expired before admission"
            );
            if let Some(original) = &seller.cashu_receive {
                anyhow::ensure!(
                    original == pin && seller.payment_hash == hash,
                    "Original receive pin changed"
                );
            }
            seller.preimage.clear();
            seller.payment_hash = hash;
            seller.cashu_receive = Some(pin.clone());
            // Keep the payable BOLT11 private until the admission reservation
            // and fresh producer evidence have both been committed.
            self.save_seller(&seller)?;
        }
        record.state = PreparationState::Prepared {
            payment_hash: seller.payment_hash.clone(),
        };
        self.write(ROLE, &binding.id, &record)?;
        Ok(seller.status())
    }
}
