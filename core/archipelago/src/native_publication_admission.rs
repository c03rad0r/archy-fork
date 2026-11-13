//! Publication-bound private request codec. No route or financial authority.
//!
//! The buyer signs the complete v2 envelope, including the selected publication.
//! A v1 request must not be silently upgraded by appending an event chosen by the
//! producer. Existing v1 lookup-only recovery remains in its existing module.
//! Journal preparation/dispatch, trusted installed-app response transport, payer
//! consent and Start are separate prerequisites, not consequences of this codec.
use crate::media_registration::{InstallationPin, Receipt};
use crate::{content_lightning::Binding, identity::NodeIdentity};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const INTENT_DOMAIN: &str = "archipelago.indeehub.native-lightning-admission.v1";
const PROOF_DOMAIN: &str = "archipelago.indeehub.native-lightning-admission.request.v1";
const CREATION_DOMAIN: &str = "archipelago.indeehub.publication-creation.v2";
const MAX_REQUEST_BYTES: usize = 16_384;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublishedCreationRequest {
    version: u8,
    binding: Binding,
    network: String,
    prepared_payment_hash: String,
    publication_event_id: String,
}

/// Only the authenticated constructor below produces this type. Authentication
/// proves the requested envelope, not current readiness or permission to Add.
pub(crate) struct AuthenticatedCreation(PublishedCreationRequest);
impl AuthenticatedCreation {
    pub(crate) fn request(&self) -> &PublishedCreationRequest {
        &self.0
    }
}

fn hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
fn uuid4(value: &str) -> Result<()> {
    let id = uuid::Uuid::parse_str(value)?;
    anyhow::ensure!(
        id.to_string() == value && id.get_version() == Some(uuid::Version::Random),
        "Canonical v4 operation required"
    );
    Ok(())
}
fn ascii_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
impl PublishedCreationRequest {
    pub(crate) fn binding(&self) -> &Binding {
        &self.binding
    }
    pub(crate) fn network(&self) -> &str {
        &self.network
    }
    pub(crate) fn publication_event_id(&self) -> &str {
        &self.publication_event_id
    }
    pub(crate) fn prepared_payment_hash(&self) -> &str {
        &self.prepared_payment_hash
    }
    fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            self.version == 2,
            "Publication-bound creation version required"
        );
        self.binding.validate()?;
        uuid4(&self.binding.id)?;
        anyhow::ensure!(
            self.binding.rental.is_some() && self.binding.price_sats <= MAX_SAFE_INTEGER,
            "Publication-bound rental required"
        );
        anyhow::ensure!(
            hex64(&self.prepared_payment_hash) && hex64(&self.publication_event_id),
            "Invalid publication or prepared hash"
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
            "Unsupported requested network"
        );
        Ok(())
    }
    /// This builder is for a future buyer journal composition. Callers must
    /// retain these exact fields before marking dispatch; it creates no journal.
    pub(crate) fn new(
        binding: Binding,
        network: String,
        prepared_payment_hash: String,
        publication_event_id: String,
    ) -> Result<Self> {
        let request = Self {
            version: 2,
            binding,
            network,
            prepared_payment_hash,
            publication_event_id,
        };
        request.validate()?;
        Ok(request)
    }
    pub(crate) fn commitment(&self) -> Result<String> {
        self.validate()?;
        // Ordered outer domain + typed full envelope: never a content/terms-only digest.
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(&(
            CREATION_DOMAIN,
            self,
        ))?)))
    }
}

pub(crate) fn authenticate_creation(
    headers: &hyper::HeaderMap,
    method: &hyper::Method,
    path: &str,
    bytes: &[u8],
    seller: &str,
    now: i64,
) -> Result<AuthenticatedCreation> {
    anyhow::ensure!(
        method == hyper::Method::POST && bytes.len() <= MAX_REQUEST_BYTES,
        "Invalid publication creation request"
    );
    let request: PublishedCreationRequest = serde_json::from_slice(bytes)?;
    request.validate()?;
    anyhow::ensure!(
        crate::lightning_rental_protocol::creation_path(&request.binding)? == path,
        "Publication creation path changed"
    );
    let buyer =
        crate::content_auth::authenticate_request(headers, seller, method, path, bytes, now)?;
    anyhow::ensure!(
        request.binding.buyer_did == buyer && request.binding.seller_did == seller,
        "Publication creation principal changed"
    );
    Ok(AuthenticatedCreation(request))
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Action {
    Admit,
    Lookup,
}
impl Action {
    pub(crate) fn path(self) -> &'static str {
        match self {
            Self::Admit => "/archipelago/native/lightning-admissions/admit",
            Self::Lookup => "/archipelago/native/lightning-admissions/lookup",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AdmissionIntent {
    version: u8,
    operation_id: String,
    buyer_public_key: String,
    binding_sha256: String,
    publication_event_id: String,
    receipt: Receipt,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SignedAdmissionRequest {
    version: u8,
    action: Action,
    issued_at: u64,
    nonce: String,
    intent: AdmissionIntent,
    signature: String,
}

impl SignedAdmissionRequest {
    /// Parsed requests remain data. Historical checks here never mint a token.
    pub(crate) fn check_creation_binding(
        &self,
        original: &AuthenticatedCreation,
        pin: &InstallationPin,
        identity: &NodeIdentity,
    ) -> Result<String> {
        anyhow::ensure!(
            matches!(self.action, Action::Admit)
                && self.intent.version == 1
                && hex64(&self.nonce)
                && self.issued_at <= MAX_SAFE_INTEGER,
            "Invalid original admission request"
        );
        let expected = AdmissionIntent::from_authenticated(
            original,
            self.intent.receipt.clone(),
            pin,
            identity,
        )?;
        anyhow::ensure!(
            self.intent.canonical(pin, identity)? == expected.canonical(pin, identity)?,
            "Admission request does not bind complete original"
        );
        self.request_commitment(pin, identity)
    }
    pub(crate) fn check_fresh_time(&self, now: u64) -> Result<()> {
        anyhow::ensure!(
            now <= MAX_SAFE_INTEGER
                && self.issued_at <= now.saturating_add(30)
                && now <= self.issued_at.saturating_add(60),
            "Stale admission reservation request"
        );
        Ok(())
    }
    pub(crate) fn request_commitment(
        &self,
        pin: &InstallationPin,
        identity: &NodeIdentity,
    ) -> Result<String> {
        anyhow::ensure!(
            self.version == 1
                && self.intent.version == 1
                && self.issued_at <= MAX_SAFE_INTEGER
                && hex64(&self.nonce)
                && hex64(&self.intent.buyer_public_key)
                && hex64(&self.intent.binding_sha256)
                && hex64(&self.intent.publication_event_id)
                && self.signature.len() == 128
                && self
                    .signature
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
            "Invalid request proof version or canonical fields"
        );
        let preimage = serde_json::to_string(&serde_json::json!([
            PROOF_DOMAIN,
            self.action,
            self.issued_at,
            self.nonce,
            self.intent.canonical(pin, identity)?
        ]))?;
        anyhow::ensure!(
            NodeIdentity::verify(&identity.pubkey_hex(), preimage.as_bytes(), &self.signature)?,
            "Request proof signature changed"
        );
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(
            &serde_json::json!([
                "archipelago.indeehub.native-lightning-admission.request-binding.v1",
                preimage,
                self.signature
            ]),
        )?)))
    }
}

fn canonical_receipt(
    receipt: &Receipt,
    pin: &InstallationPin,
    identity: &NodeIdentity,
) -> Result<String> {
    anyhow::ensure!(
        pin.node_did == identity.did_key()?
            && ascii_id(&pin.app_audience)
            && receipt.node_did == pin.node_did
            && receipt.app_audience == pin.app_audience,
        "Installation receipt pin changed"
    );
    uuid4(&receipt.request_id)?;
    anyhow::ensure!(
        receipt.version == 1
            && receipt.content_id == format!("registered_{}", receipt.request_id)
            && hex64(&receipt.nonce)
            && hex64(&receipt.producer)
            && hex64(&receipt.sha256)
            && ascii_id(&receipt.project_id)
            && receipt.price_sats > 0
            && receipt.price_sats <= MAX_SAFE_INTEGER
            && (1..=31_536_000).contains(&receipt.viewing_seconds)
            && receipt.issued_at <= MAX_SAFE_INTEGER
            && receipt.expires_at <= MAX_SAFE_INTEGER
            && receipt.issued_at <= receipt.expires_at,
        "Invalid original registration receipt"
    );
    let size: u64 = receipt.size_bytes.parse()?;
    anyhow::ensure!(
        size > 0 && size.to_string() == receipt.size_bytes,
        "Invalid original size"
    );
    anyhow::ensure!(
        !receipt.payment_methods.is_empty()
            && receipt.payment_methods.iter().any(|m| m == "lightning")
            && receipt.payment_methods.iter().all(|m| matches!(
                m.as_str(),
                "cashu" | "fedimint" | "lightning" | "lightning-cashu" | "onchain"
            ))
            && receipt
                .payment_methods
                .windows(2)
                .all(|pair| pair[0] < pair[1]),
        "Invalid original payment methods"
    );
    anyhow::ensure!(
        receipt.signature.len() == 128
            && receipt
                .signature
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            && NodeIdentity::verify(
                &identity.pubkey_hex(),
                &receipt.preimage()?,
                &receipt.signature
            )?,
        "Invalid original registration signature"
    );
    // Match TypeScript's ordered preimage array with the signature appended,
    // not JSON serialization order of the receipt object.
    let mut wire: serde_json::Value = serde_json::from_slice(&receipt.preimage()?)?;
    wire.as_array_mut()
        .context("Invalid registration preimage")?
        .push(serde_json::Value::String(receipt.signature.clone()));
    Ok(serde_json::to_string(&wire)?)
}

impl AdmissionIntent {
    /// Receipt must come from the retained native registration, not a browser.
    /// This validates immutable matching, but does not assert current ready state,
    /// a producer journal phase, current publication, or a trusted app response.
    pub(crate) fn from_authenticated(
        request: &AuthenticatedCreation,
        receipt: Receipt,
        pin: &InstallationPin,
        identity: &NodeIdentity,
    ) -> Result<Self> {
        canonical_receipt(&receipt, pin, identity)?;
        let creation = &request.0;
        creation.validate()?;
        let binding = &creation.binding;
        let rental = binding.rental.as_ref().context("Timed terms missing")?;
        anyhow::ensure!(
            binding.seller_did == pin.node_did
                && binding.content_id == receipt.content_id
                && binding.price_sats == receipt.price_sats
                && rental.content_sha256 == receipt.sha256
                && rental.content_size.to_string() == receipt.size_bytes
                && rental.viewing_seconds == receipt.viewing_seconds
                && rental.terms_sha256 == crate::registered_media::terms(&receipt)?,
            "Original creation and registration changed"
        );
        Ok(Self {
            version: 1,
            operation_id: binding.id.clone(),
            buyer_public_key: hex::encode(crate::identity::pubkey_bytes_from_did_key(
                &binding.buyer_did,
            )?),
            binding_sha256: creation.commitment()?,
            publication_event_id: creation.publication_event_id.clone(),
            receipt,
        })
    }
    fn canonical(&self, pin: &InstallationPin, identity: &NodeIdentity) -> Result<String> {
        let receipt = canonical_receipt(&self.receipt, pin, identity)?;
        let buyer = crate::identity::did_key_from_pubkey_hex(&self.buyer_public_key)?;
        Ok(serde_json::to_string(&serde_json::json!([
            INTENT_DOMAIN,
            pin.node_did,
            pin.app_audience,
            self.operation_id,
            buyer,
            self.binding_sha256,
            self.publication_event_id,
            receipt
        ]))?)
    }
    /// Fresh proof over the same original intent; nonce is never a new operation.
    pub(crate) fn sign(
        &self,
        action: Action,
        issued_at: u64,
        nonce: [u8; 32],
        pin: &InstallationPin,
        identity: &NodeIdentity,
    ) -> Result<SignedAdmissionRequest> {
        anyhow::ensure!(issued_at <= MAX_SAFE_INTEGER, "Invalid proof time");
        let nonce = hex::encode(nonce);
        let preimage = serde_json::to_vec(&serde_json::json!([
            PROOF_DOMAIN,
            action,
            issued_at,
            nonce,
            self.canonical(pin, identity)?
        ]))?;
        Ok(SignedAdmissionRequest {
            version: 1,
            action,
            issued_at,
            nonce,
            intent: self.clone(),
            signature: identity.sign(&preimage),
        })
    }
}

#[path = "native_publication_admission_response.rs"]
pub(crate) mod response;

#[path = "native_publication_preparation.rs"]
pub(crate) mod preparation;

#[cfg(test)]
#[path = "native_publication_admission_tests.rs"]
mod tests;
