//! Concrete buyer transport. Never redirects, changes route, or automatically
//! resends after an ambiguous delivery; the durable caller owns all replay.
use crate::{
    content_purchase::Receipt,
    content_purchase_caller::PurchaseTransport,
    content_purchase_protocol::{
        self as protocol, Accepted, Cancelled, Envelope, Offer, SellerStatus, Settlement,
    },
};
use anyhow::{Context, Result};
use serde::{de::DeserializeOwned, Serialize};
use std::{path::PathBuf, time::Duration};
pub(crate) struct FipsPurchaseTransport {
    data_dir: PathBuf,
    onion: String,
    seller_did: String,
    fips_npub: String,
    retry_preparation: bool,
    expected_rental: Option<crate::content_purchase_caller::ExpectedRental>,
}
impl FipsPurchaseTransport {
    pub async fn load(data_dir: PathBuf, onion: String) -> Result<Self> {
        let peer = crate::federation::load_unique_payment_peer(&data_dir, &onion).await?;
        let fips_npub = peer
            .fips_npub
            .context("Purchase seller has no authenticated mesh binding")?;
        anyhow::ensure!(
            !fips_npub.is_empty(),
            "Purchase seller has no authenticated mesh binding"
        );
        Ok(Self {
            data_dir,
            onion,
            seller_did: peer.did,
            fips_npub,
            retry_preparation: false,
            expected_rental: None,
        })
    }
    pub fn retry_preparation(mut self, retry: bool) -> Self {
        self.retry_preparation = retry;
        self
    }
    pub fn expected_rental(
        mut self,
        expected: crate::content_purchase_caller::ExpectedRental,
    ) -> Self {
        self.expected_rental = Some(expected);
        self
    }

    /// Ask the authenticated seller for the original rental window without
    /// starting or extending it. The capability never crosses into the app.
    pub async fn expired_rental_window(
        &self,
        contract: &crate::content_purchase::Contract,
        capability: &str,
        viewing_seconds: u64,
    ) -> Result<(u64, u64)> {
        let value = self
            .inspect_rental_window(contract, capability, viewing_seconds)
            .await?;
        anyhow::ensure!(
            value["state"] == "expired",
            "Original rental viewing period is still available"
        );
        Ok((
            value["started_at"]
                .as_u64()
                .context("Missing rental start")?,
            value["expires_at"]
                .as_u64()
                .context("Missing rental expiry")?,
        ))
    }

    pub async fn inspect_rental_window(
        &self,
        contract: &crate::content_purchase::Contract,
        capability: &str,
        viewing_seconds: u64,
    ) -> Result<serde_json::Value> {
        self.inspect_rental_selection(
            &contract.content_id,
            &contract.id,
            capability,
            viewing_seconds,
        )
        .await
    }

    pub async fn inspect_rental_selection(
        &self,
        content_id: &str,
        purchase_id: &str,
        capability: &str,
        viewing_seconds: u64,
    ) -> Result<serde_json::Value> {
        let route = format!("/content/{content_id}/rental/{purchase_id}/inspect");
        let body = serde_json::json!({"capability":capability,"ready_id":null,"retry":false});
        let (mut response, _) =
            crate::fips::dial::PeerRequest::new(Some(&self.fips_npub), &self.onion, &route)
                .require_fips()
                .single_delivery()
                .timeout(Duration::from_secs(20))
                .send_rental_control_json(&self.data_dir, &self.seller_did, &body)
                .await?;
        anyhow::ensure!(
            response.status().is_success(),
            "Original rental status is unavailable"
        );
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            anyhow::ensure!(
                bytes
                    .len()
                    .checked_add(chunk.len())
                    .is_some_and(|n| n <= 16 * 1024),
                "Rental status response is too large"
            );
            bytes.extend_from_slice(&chunk);
        }
        let value: serde_json::Value = serde_json::from_slice(&bytes)?;
        anyhow::ensure!(
            value["state"] == "expired" || value["state"] == "active",
            "Unknown original rental state"
        );
        anyhow::ensure!(
            value["viewing_seconds"].as_u64() == Some(viewing_seconds),
            "Original rental duration changed"
        );
        if value["state"] == "active"
            && value["started_at"].is_null()
            && value["expires_at"].is_null()
        {
            return Ok(serde_json::json!({"state":"active","started_at":null,"expires_at":null}));
        }
        let started = value["started_at"]
            .as_u64()
            .context("Missing rental start")?;
        let expires = value["expires_at"]
            .as_u64()
            .context("Missing rental expiry")?;
        anyhow::ensure!(
            value["viewing_seconds"].as_u64() == Some(viewing_seconds)
                && started > 0
                && started.checked_add(viewing_seconds) == Some(expires),
            "Seller changed the original rental window"
        );
        Ok(serde_json::json!({"state":value["state"],"started_at":started,"expires_at":expires}))
    }
    pub(crate) async fn metered_manifest(
        &self,
        content_id: &str,
    ) -> Result<crate::streaming::film_publication::Descriptor> {
        let value: crate::streaming::film_publication::Descriptor = self
            .post_limited(
                crate::streaming::film_publication::MANIFEST_ROUTE,
                &serde_json::json!({"content_id":content_id}),
                32 * 1024 * 1024,
            )
            .await?;
        anyhow::ensure!(
            value.version == 1 && value.receipt.content_id == content_id,
            "Original film descriptor changed"
        );
        value.receipt.verify(&self.seller_did, &value.manifest)?;
        Ok(value)
    }
    pub(crate) async fn metered_quote(
        &self,
        content_id: &str,
        segment: usize,
        publication: &crate::streaming::film_publication::Publication,
    ) -> Result<crate::streaming::film_publication::Quote> {
        self.post(crate::streaming::film_publication::PREPARE_ROUTE,&serde_json::json!({"content_id":content_id,"segment":segment,"publication":publication})).await
    }
    pub(crate) async fn metered_segment(
        &self,
        receipt: &crate::streaming::film_registration::Receipt,
        manifest: &crate::streaming::film::Manifest,
        index: usize,
    ) -> Result<Vec<u8>> {
        use sha2::{Digest, Sha256};
        receipt.verify(&self.seller_did, manifest)?;
        let segment = manifest
            .segments
            .get(index)
            .context("Unknown film segment")?;
        let body = serde_json::json!({"content_id":receipt.content_id,"segment":index});
        let (mut response, _) = crate::fips::dial::PeerRequest::new(
            Some(&self.fips_npub),
            &self.onion,
            crate::streaming::film_publication::SEGMENT_ROUTE,
        )
        .require_fips()
        .single_delivery()
        .timeout(Duration::from_secs(120))
        .send_metered_json(&self.data_dir, &self.seller_did, &body)
        .await?;
        anyhow::ensure!(
            response.status() == reqwest::StatusCode::OK
                && response
                    .headers()
                    .get("content-length")
                    .and_then(|h| h.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                    == Some(segment.size)
                && response
                    .headers()
                    .get("x-content-sha256")
                    .and_then(|h| h.to_str().ok())
                    == Some(segment.sha256.as_str()),
            "Original film segment response changed"
        );
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            anyhow::ensure!(
                (bytes.len() as u64).saturating_add(chunk.len() as u64) <= segment.size,
                "Film segment too large"
            );
            bytes.extend_from_slice(&chunk);
        }
        anyhow::ensure!(
            bytes.len() as u64 == segment.size
                && hex::encode(Sha256::digest(&bytes)) == segment.sha256,
            "Film segment hash changed"
        );
        Ok(bytes)
    }
    async fn post<B: Serialize + Sync, R: DeserializeOwned>(
        &self,
        route: &str,
        body: &B,
    ) -> Result<R> {
        self.post_limited(route, body, 65536).await
    }
    async fn post_limited<B: Serialize + Sync, R: DeserializeOwned>(
        &self,
        route: &str,
        body: &B,
        maximum: usize,
    ) -> Result<R> {
        let request =
            crate::fips::dial::PeerRequest::new(Some(&self.fips_npub), &self.onion, route)
                .require_fips()
                .single_delivery()
                .timeout(Duration::from_secs(45));
        let (mut response, _) = if crate::streaming::film_publication::is_route(route) {
            request
                .send_metered_json(&self.data_dir, &self.seller_did, body)
                .await?
        } else {
            request
                .send_content_json(&self.data_dir, &self.seller_did, body)
                .await?
        };
        let status = response.status();
        anyhow::ensure!(
            status.is_success(),
            "Purchase endpoint returned {}; recover the original operation",
            status.as_u16()
        );
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            anyhow::ensure!(
                bytes
                    .len()
                    .checked_add(chunk.len())
                    .is_some_and(|n| n <= maximum),
                "Purchase response is too large"
            );
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes)
            .context("Invalid purchase response; original operation remains recoverable")
    }
}
impl PurchaseTransport for FipsPurchaseTransport {
    fn seller_onion(&self) -> &str {
        &self.onion
    }
    fn seller_did(&self) -> &str {
        &self.seller_did
    }
    async fn prepare_offer(
        &self,
        content_id: &str,
        expected: Option<&crate::content_purchase_caller::ExpectedRental>,
    ) -> Result<Option<(u64, u64)>> {
        let state: crate::rental_readiness::Status = self
            .post(
                protocol::PREPARE_OFFER_ROUTE,
                &serde_json::json!({"content_id":content_id,"retry":self.retry_preparation,"expected":expected}),
            )
            .await?;
        match state {
            crate::rental_readiness::Status::Ready { .. } => Ok(None),
            crate::rental_readiness::Status::Preparing {
                completed_bytes,
                total_bytes,
            } => {
                anyhow::ensure!(
                    completed_bytes <= total_bytes && total_bytes > 0,
                    "Invalid media preparation progress"
                );
                Ok(Some((completed_bytes, total_bytes)))
            }
            crate::rental_readiness::Status::Unavailable => anyhow::bail!(
                "Media verification failed; no payment started. Retry media preparation."
            ),
        }
    }
    async fn offer(&self, id: &str, content_id: &str) -> Result<Offer> {
        #[derive(Serialize)]
        struct Request<'a> {
            id: &'a str,
            content_id: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            expected: Option<&'a crate::content_purchase_caller::ExpectedRental>,
        }
        self.post(
            protocol::OFFER_ROUTE,
            &Request {
                id,
                content_id,
                expected: self.expected_rental.as_ref(),
            },
        )
        .await
    }
    async fn accept(&self, envelope: &Envelope) -> Result<Accepted> {
        self.post(protocol::ACCEPT_ROUTE, envelope).await
    }
    async fn status(&self, envelope: &Envelope) -> Result<SellerStatus> {
        self.post(protocol::STATUS_ROUTE, envelope).await
    }
    async fn cancel(&self, envelope: &Envelope) -> Result<Cancelled> {
        self.post(protocol::CANCEL_ROUTE, envelope).await
    }
    async fn settle(&self, request: &Settlement) -> Result<Receipt> {
        self.post(protocol::SETTLE_ROUTE, request).await
    }
}

pub(crate) async fn seller_onion_for_did(data_dir: &std::path::Path, did: &str) -> Result<String> {
    Ok(
        crate::federation::load_unique_payment_peer_by_did(data_dir, did)
            .await?
            .onion,
    )
}
