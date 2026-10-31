//! Explicit buyer-authenticated v2 preparation, not invoice dispatch authority.
//! No route, journal or provider call is installed by this codec.
use super::{hex64, uuid4, MAX_REQUEST_BYTES, MAX_SAFE_INTEGER};
use crate::content_lightning::Binding;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const PREPARATION_DOMAIN: &str = "archipelago.indeehub.publication-preparation.v2";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublishedPreparationRequest {
    version: u8,
    binding: Binding,
    network: String,
    publication_event_id: String,
}

/// Opaque authentication result; cannot be deserialized from a saved record.
pub(crate) struct AuthenticatedPreparation(PublishedPreparationRequest);
impl AuthenticatedPreparation {
    pub(crate) fn request(&self) -> &PublishedPreparationRequest {
        &self.0
    }
}
impl PublishedPreparationRequest {
    pub(crate) fn new(
        binding: Binding,
        network: String,
        publication_event_id: String,
    ) -> Result<Self> {
        let value = Self {
            version: 2,
            binding,
            network,
            publication_event_id,
        };
        value.validate()?;
        Ok(value)
    }
    fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            self.version == 2,
            "Publication-bound preparation version required"
        );
        self.binding.validate()?;
        uuid4(&self.binding.id)?;
        anyhow::ensure!(
            self.binding.rental.is_some()
                && self.binding.price_sats <= MAX_SAFE_INTEGER
                && hex64(&self.publication_event_id),
            "Invalid publication-bound preparation"
        );
        anyhow::ensure!(
            [
                lightning_invoice::Currency::Bitcoin,
                lightning_invoice::Currency::BitcoinTestnet,
                lightning_invoice::Currency::Regtest,
                lightning_invoice::Currency::Signet,
                lightning_invoice::Currency::Simnet,
            ]
            .iter()
            .any(
                |currency| crate::content_lightning::rental_network_name(currency) == self.network
            ),
            "Unsupported preparation network"
        );
        Ok(())
    }
    pub(crate) fn binding(&self) -> &Binding {
        &self.binding
    }
    pub(crate) fn network(&self) -> &str {
        &self.network
    }
    pub(crate) fn publication_event_id(&self) -> &str {
        &self.publication_event_id
    }
    /// A preparation commitment cannot stand in for the later complete v2
    /// creation commitment, which also binds the producer's prepared hash.
    pub(crate) fn commitment(&self) -> Result<String> {
        self.validate()?;
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(&(
            PREPARATION_DOMAIN,
            self,
        ))?)))
    }
}

pub(crate) fn preparation_path(binding: &Binding) -> Result<String> {
    let path = crate::lightning_rental_protocol::creation_path(binding)?;
    let prefix = path
        .strip_suffix("/lightning-create")
        .context("Invalid preparation path")?;
    Ok(format!("{prefix}/lightning-prepare"))
}

/// Authentication only. Local registration/readiness, trusted native network,
/// new-v2-versus-legacy journal discrimination and producer preparation remain
/// separate checks. In particular this result cannot construct an app intent.
pub(crate) fn authenticate_preparation(
    headers: &hyper::HeaderMap,
    method: &hyper::Method,
    path: &str,
    bytes: &[u8],
    seller: &str,
    now: i64,
) -> Result<AuthenticatedPreparation> {
    anyhow::ensure!(
        method == hyper::Method::POST && bytes.len() <= MAX_REQUEST_BYTES,
        "Invalid publication preparation request"
    );
    let request: PublishedPreparationRequest = serde_json::from_slice(bytes)?;
    request.validate()?;
    anyhow::ensure!(
        preparation_path(&request.binding)? == path,
        "Publication preparation path changed"
    );
    let buyer =
        crate::content_auth::authenticate_request(headers, seller, method, path, bytes, now)?;
    anyhow::ensure!(
        request.binding.buyer_did == buyer && request.binding.seller_did == seller,
        "Publication preparation principal changed"
    );
    Ok(AuthenticatedPreparation(request))
}
