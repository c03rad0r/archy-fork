//! Narrow authenticated FIPS checkout transport. No automatic delivery retry.
use anyhow::{Context, Result};
pub(crate) const METADATA: &str = "/content/purchase/v2/rental-metadata";
pub(crate) const ONCHAIN_METADATA: &str = "/content/purchase/v2/onchain-rental-metadata";
pub(crate) fn is_path(path: &str) -> bool {
    if path == METADATA || path == ONCHAIN_METADATA {
        return true;
    }
    for suffix in ["lightning-prepare", "lightning-create"] {
        if let Some(prefix) = path.strip_suffix(suffix) {
            if crate::lightning_rental_protocol::is_recovery_path(&format!(
                "{prefix}lightning-status"
            )) {
                return true;
            }
        }
    }
    false
}
pub(crate) async fn exchange<T: serde::Serialize + Sync, R: serde::de::DeserializeOwned>(
    data: &std::path::Path,
    seller: &str,
    onion: &str,
    path: &str,
    body: &T,
) -> Result<R> {
    let peer = crate::federation::load_unique_payment_peer(data, onion).await?;
    anyhow::ensure!(peer.did == seller, "Original seller changed");
    let fips = peer.fips_npub.context("Not offered")?;
    let (mut response, _) = crate::fips::dial::PeerRequest::new(Some(&fips), onion, path)
        .require_fips()
        .single_delivery()
        .timeout(std::time::Duration::from_secs(45))
        .send_content_json(data, seller, body)
        .await?;
    anyhow::ensure!(response.status() == reqwest::StatusCode::OK, "Not offered");
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(
            bytes.len().saturating_add(chunk.len()) <= 64 * 1024,
            "Rental response too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&bytes)?)
}
