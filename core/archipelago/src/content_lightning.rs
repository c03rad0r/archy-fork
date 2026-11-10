//! Durable external-invoice operations. Browser storage is supplemental only.
//! An ambiguous AddInvoice is never replayed: lookup the saved hash instead.
#[path = "content_lightning_profits.rs"]
pub(crate) mod profits;

pub(crate) const OPERATION_ROUTE: &str = "/content/lightning/v1/operation";

#[path = "content_rental_checkout.rs"]
pub(crate) mod checkout;
#[path = "content_published_evidence.rs"]
pub(crate) mod published_evidence;
#[path = "content_published_preparation.rs"]
pub(crate) mod published_preparation;
#[path = "content_published_reservation.rs"]
pub(crate) mod published_reservation;

#[path = "content_lightning_renewal.rs"]
mod renewal;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

fn canonical_secret(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pub id: String,
    pub buyer_did: String,
    pub seller_did: String,
    pub content_id: String,
    pub price_sats: u64,
    // Absent for existing permanent-file operations: preserve their wire/journal
    // shape. Presence binds terms; it does not prove payment or authorize media.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rental: Option<RegisteredRentalTerms>,
}

// Shared terms are not settlement authority. Registered rentals remain refused
// by the HTTP handlers until settlement-to-entitlement adapters are qualified.
use crate::registered_rental_terms::RegisteredRentalTerms;
impl Binding {
    pub(crate) fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            uuid::Uuid::parse_str(&self.id)?.to_string() == self.id,
            "Invalid invoice operation"
        );
        crate::identity::pubkey_bytes_from_did_key(&self.buyer_did)?;
        crate::identity::pubkey_bytes_from_did_key(&self.seller_did)?;
        anyhow::ensure!(
            !self.content_id.is_empty()
                && self.content_id.len() <= 128
                && self
                    .content_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
            "Invalid invoice content"
        );
        anyhow::ensure!(
            self.price_sats > 0 && self.price_sats <= i64::MAX as u64,
            "Invalid invoice price"
        );
        if let Some(rental) = &self.rental {
            let registration_id = self
                .content_id
                .strip_prefix("registered_")
                .context("Timed terms require registered media")?;
            anyhow::ensure!(
                uuid::Uuid::parse_str(registration_id)?.to_string() == registration_id,
                "Invalid registered media identifier"
            );
            rental.validate()?;
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Prepared,
    Dispatched,
    Issued,
    CancelRequested,
    CanceledUnpaid,
    Settled,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetainedFile {
    pub sha256: String,
    pub size: u64,
    pub filename: String,
    pub mime_type: String,
}
impl RetainedFile {
    pub(crate) fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            self.sha256.len() == 64
                && self.sha256.bytes().all(|b| b.is_ascii_hexdigit())
                && self.size > 0
                && !self.filename.is_empty()
                && self.filename.len() <= 4096
                && !self.filename.chars().any(char::is_control)
                && !self.mime_type.is_empty()
                && self.mime_type.len() <= 256,
            "Invalid retained invoice source metadata"
        );
        hyper::header::HeaderValue::from_str(&self.mime_type)?;
        Ok(())
    }
}
/// A foreign invoice is explicit authority, never a substitute local preimage.
/// The only supported provider pays this node's configured Cashu receive address.
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CashuDescriptionBinding {
    #[default]
    MetadataHash,
    ProviderVerifiedEmptyDescription,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CashuReceivePin {
    Minibits {
        address_sha256: String,
        metadata_sha256: String,
        #[serde(default)]
        description_binding: CashuDescriptionBinding,
        bolt11: String,
        verification_url: String,
    },
}
impl CashuReceivePin {
    pub(crate) fn invoice(&self) -> &str {
        match self {
            Self::Minibits { bolt11, .. } => bolt11,
        }
    }
    pub(crate) fn verification_url(&self) -> &str {
        match self {
            Self::Minibits {
                verification_url, ..
            } => verification_url,
        }
    }
    pub(crate) fn provider_url(value: &str) -> Result<reqwest::Url> {
        let url = reqwest::Url::parse(value)?;
        anyhow::ensure!(
            url.scheme() == "https"
                && url.host_str() == Some("minibits.cash")
                && url.port().is_none_or(|p| p == 443)
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
                && value.len() <= 4096,
            "Invalid Cashu receive provider URL"
        );
        Ok(url)
    }
    pub(crate) fn validate(&self, binding: &Binding, payment_hash: &str) -> Result<()> {
        binding.validate()?;
        let Self::Minibits {
            address_sha256,
            metadata_sha256,
            description_binding,
            bolt11,
            verification_url,
        } = self;
        anyhow::ensure!(
            canonical_secret(address_sha256)
                && canonical_secret(metadata_sha256)
                && canonical_secret(payment_hash)
                && bolt11.len() <= 16384,
            "Invalid Cashu receive pin"
        );
        Self::provider_url(verification_url)?;
        let invoice: lightning_invoice::Bolt11Invoice = bolt11.parse()?;
        invoice.check_signature()?;
        anyhow::ensure!(
            invoice.currency() == lightning_invoice::Currency::Bitcoin
                && invoice.payment_hash().to_string() == payment_hash
                && invoice.amount_milli_satoshis() == binding.price_sats.checked_mul(1000),
            "Cashu receive invoice amount, network or hash changed"
        );
        anyhow::ensure!(
            match (description_binding, invoice.description()) {
                (
                    CashuDescriptionBinding::MetadataHash,
                    lightning_invoice::Bolt11InvoiceDescriptionRef::Hash(hash),
                ) => hash.0.to_string() == *metadata_sha256,
                (
                    CashuDescriptionBinding::ProviderVerifiedEmptyDescription,
                    lightning_invoice::Bolt11InvoiceDescriptionRef::Direct(description),
                ) => description.to_string().is_empty(),
                _ => false,
            },
            "Cashu receive metadata binding changed"
        );
        Ok(())
    }
    pub(crate) fn has_empty_direct_description(&self) -> Result<bool> {
        let invoice: lightning_invoice::Bolt11Invoice = self.invoice().parse()?;
        Ok(
            matches!(invoice.description(), lightning_invoice::Bolt11InvoiceDescriptionRef::Direct(description) if description.to_string().is_empty()),
        )
    }

    /// Minibits currently returns an empty d-tag rather than LNURL's metadata
    /// h-tag. Permit only that exact shape, after its pinned HTTPS verification
    /// endpoint confirms this exact invoice is still unpaid, before exposure.
    pub(crate) fn bind_verified_empty_description(
        &mut self,
        binding: &Binding,
        response: &serde_json::Value,
    ) -> Result<()> {
        anyhow::ensure!(
            self.has_empty_direct_description()?,
            "Cashu receive description is not empty"
        );
        anyhow::ensure!(
            response["status"] == "OK"
                && response["pr"].as_str() == Some(self.invoice())
                && response["settled"].as_bool() == Some(false)
                && response["preimage"].is_null(),
            "Cashu receive initial verification did not prove the original unpaid invoice"
        );
        let mut candidate = self.clone();
        let Self::Minibits {
            description_binding,
            ..
        } = &mut candidate;
        *description_binding = CashuDescriptionBinding::ProviderVerifiedEmptyDescription;
        let invoice: lightning_invoice::Bolt11Invoice = candidate.invoice().parse()?;
        candidate.validate(binding, &invoice.payment_hash().to_string())?;
        *self = candidate;
        Ok(())
    }

    pub(crate) fn verified_preimage(
        &self,
        binding: &Binding,
        payment_hash: &str,
        response: &serde_json::Value,
    ) -> Result<Option<String>> {
        self.validate(binding, payment_hash)?;
        anyhow::ensure!(
            response["status"] == "OK" && response["pr"].as_str() == Some(self.invoice()),
            "Cashu receive verification changed the invoice"
        );
        match response["settled"].as_bool() {
            Some(false) => Ok(None),
            Some(true) => {
                let preimage = response["preimage"]
                    .as_str()
                    .context("Cashu receive settlement proof missing")?;
                anyhow::ensure!(
                    canonical_secret(preimage)
                        && hex::encode(Sha256::digest(hex::decode(preimage)?)) == payment_hash,
                    "Cashu receive settlement proof does not match invoice"
                );
                Ok(Some(preimage.to_owned()))
            }
            None => anyhow::bail!("Cashu receive verification has no settlement state"),
        }
    }
}

/// Custodial provider attestation, deliberately distinct from a hash preimage.
/// Created only from the original pinned HTTPS verification endpoint. It does
/// not assert wallet credit: the receiver independently redeems tokens.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CashuProviderAttestation {
    binding: Binding,
    pin: CashuReceivePin,
    payment_hash: String,
    response: serde_json::Value,
}
impl CashuProviderAttestation {
    fn validate(&self, binding: &Binding, pin: &CashuReceivePin, hash: &str) -> Result<()> {
        anyhow::ensure!(
            self.binding == *binding && self.pin == *pin && self.payment_hash == hash,
            "Cashu provider attestation binding changed"
        );
        pin.validate(binding, hash)?;
        anyhow::ensure!(
            self.response["status"] == "OK"
                && self.response["settled"].as_bool() == Some(true)
                && self.response["pr"].as_str() == Some(pin.invoice())
                && self.response["preimage"].is_null(),
            "Invalid Cashu provider settlement attestation"
        );
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SellerRecord {
    pub binding: Binding,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revenue_source: Option<crate::wallet::profits::ProfitSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    native_settlement: Option<profits::NativeSettlement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider_settlement: Option<profits::ProviderSettlement>,
    preimage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cashu_receive: Option<CashuReceivePin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cashu_provider_attestation: Option<CashuProviderAttestation>,
    pub payment_hash: String,
    pub phase: Phase,
    pub source: Option<RetainedFile>,
    pub bolt11: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rental_capability: Option<String>,
}
/// Native-only authority material, never part of the permanent-file Status or
/// customer diagnostics. Callers must authenticate the bound buyer and verify
/// registered terms before using it for a protected rental route.
/// Deliberately no Debug/Serialize: the private bearer capability is not a log
/// field or a public payment receipt, and this value does not start a clock.
pub(crate) struct SettledRentalAuthority {
    pub binding: Binding,
    pub payment_hash: String,
    pub capability: String,
}
// Separate private record: never included in public invoice status or buyer
// diagnostics. The rental-buyer prefix cannot be mistaken for buyer-* scans.
#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BuyerRentalAuthority {
    binding: Binding,
    payment_hash: String,
    capability: String,
}
impl BuyerRentalAuthority {
    fn validate(&self, buyer: &BuyerRecord) -> Result<()> {
        self.binding.validate()?;
        let settled = buyer
            .last
            .as_ref()
            .context("Original invoice status missing")?;
        anyhow::ensure!(
            self.binding == buyer.binding
                && self.binding.rental.is_some()
                && !buyer.native_retired
                && settled.binding == self.binding
                && settled.state == Phase::Settled
                && !settled.can_switch_method
                && settled.source.is_none()
                && settled.payment_hash == self.payment_hash
                && canonical_secret(&self.payment_hash)
                && canonical_secret(&self.capability),
            "Original settled rental authority changed"
        );
        Ok(())
    }
    fn into_authority(self) -> SettledRentalAuthority {
        SettledRentalAuthority {
            binding: self.binding,
            payment_hash: self.payment_hash,
            capability: self.capability,
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BuyerRecord {
    pub binding: Binding,
    pub seller_onion: String,
    pub external_exposure: bool,
    #[serde(default)]
    pub native_retired: bool,
    #[serde(default)]
    pub native_replacement: Option<String>,
    #[serde(default)]
    pub native_dispatched: bool,
    #[serde(default)]
    pub native_result: Option<String>,
    pub last: Option<Status>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Status {
    pub binding: Binding,
    pub payment_hash: String,
    pub bolt11: Option<String>,
    pub state: Phase,
    pub can_switch_method: bool,
    pub source: Option<RetainedFile>,
}
#[derive(Clone)]
pub(crate) struct Invoice {
    pub payment_hash: String,
    pub bolt11: String,
    pub price_sats: u64,
    pub state: String,
    pub paid_sats: Option<u64>,
    pub paid_msats: Option<u64>,
    pub settle_date: Option<u64>,
}
pub(crate) trait InvoiceNode {
    async fn prepare_creation(&self) -> Result<()>;
    async fn lookup(&self, hash: &str) -> Result<Option<Invoice>>;
    async fn add(&self, binding: &Binding, preimage_hex: &str) -> Result<()>;
    async fn cancel(&self, hash: &str) -> Result<()>;
}
#[derive(Serialize, Deserialize)]
struct Envelope {
    payload: String,
    checksum: String,
}
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct BuyerRentalNetwork {
    version: u8,
    committed: bool,
    binding: Binding,
    seller_onion: String,
    network: String,
    // Absence is legacy recovery-only history, NEVER permission to create.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    creation: Option<BuyerCreationDispatch>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct BuyerCreationDispatch {
    dispatched: bool,
    prepared_payment_hash: Option<String>,
}

pub(crate) enum BuyerCreationHistory {
    Undispatched,
    Dispatched(String),
    LegacyRecoveryOnly,
}

impl BuyerCreationDispatch {
    fn valid(&self) -> bool {
        match (self.dispatched, self.prepared_payment_hash.as_deref()) {
            (false, None) => true,
            (true, Some(hash)) => {
                hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            }
            _ => false,
        }
    }
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct SellerRentalNetwork {
    version: u8,
    committed: bool,
    binding: Binding,
    network: String,
}

pub(crate) fn native_rental_network(info: &serde_json::Value) -> Result<&str> {
    let chains = info["chains"]
        .as_array()
        .context("Native chain unavailable")?;
    anyhow::ensure!(
        chains.len() == 1 && chains[0]["chain"] == "bitcoin",
        "Ambiguous native chain"
    );
    let network = chains[0]["network"]
        .as_str()
        .context("Native network unavailable")?;
    rental_currency(network)?;
    Ok(network)
}

pub(crate) fn rental_network_name(currency: &lightning_invoice::Currency) -> &'static str {
    use lightning_invoice::Currency;
    match currency {
        Currency::Bitcoin => "mainnet",
        Currency::BitcoinTestnet => "testnet",
        Currency::Regtest => "regtest",
        Currency::Signet => "signet",
        Currency::Simnet => "simnet",
    }
}

fn rental_currency(network: &str) -> Result<lightning_invoice::Currency> {
    use lightning_invoice::Currency;
    Ok(match network {
        "mainnet" => Currency::Bitcoin,
        "testnet" => Currency::BitcoinTestnet,
        "regtest" => Currency::Regtest,
        "signet" => Currency::Signet,
        "simnet" => Currency::Simnet,
        _ => anyhow::bail!("Unsupported original invoice network"),
    })
}

pub(crate) struct Journal {
    directory: PathBuf,
    _lock: fs::File,
}
impl Journal {
    pub(crate) fn data_directory(&self) -> PathBuf {
        self.directory
            .parent()
            .expect("Invoice journal has a data parent")
            .to_path_buf()
    }

    /// Inspect existing invoice state without creating a wallet or journal.
    pub async fn inspect(data_dir: &Path) -> Result<Option<Self>> {
        let data = data_dir.to_path_buf();
        tokio::task::spawn_blocking(move || {
            use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
            let directory = data.join("content-lightning");
            let metadata = match fs::symlink_metadata(&directory) {
                Ok(value) => value,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            anyhow::ensure!(metadata.is_dir(), "Invoice journal is not a directory");
            let lock = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(directory.join(".lock"))?;
            anyhow::ensure!(lock.metadata()?.is_file(), "Invalid invoice lock");
            loop {
                if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_SH) } == 0 {
                    break;
                }
                let error = std::io::Error::last_os_error();
                if error.kind() != std::io::ErrorKind::Interrupted {
                    return Err(error.into());
                }
            }
            Ok(Some(Self {
                directory,
                _lock: lock,
            }))
        })
        .await?
    }
    pub async fn open(data_dir: &Path) -> Result<Self> {
        let data = data_dir.to_path_buf();
        tokio::task::spawn_blocking(move || {
            use std::os::{
                fd::AsRawFd,
                unix::fs::{OpenOptionsExt, PermissionsExt},
            };
            fs::create_dir_all(&data)?;
            let data = fs::canonicalize(data)?;
            let directory = data.join("content-lightning");
            fs::create_dir_all(&directory)?;
            anyhow::ensure!(
                fs::symlink_metadata(&directory)?.is_dir(),
                "Invoice journal is not a directory"
            );
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
            fs::File::open(&data)?.sync_all()?;
            let lock = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(directory.join(".lock"))?;
            anyhow::ensure!(lock.metadata()?.is_file(), "Invalid invoice lock");
            loop {
                if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } == 0 {
                    break;
                }
                let e = std::io::Error::last_os_error();
                if e.kind() != std::io::ErrorKind::Interrupted {
                    return Err(e.into());
                }
            }
            Ok(Self {
                directory,
                _lock: lock,
            })
        })
        .await?
    }
    fn path(&self, role: &str, id: &str) -> Result<PathBuf> {
        anyhow::ensure!(
            matches!(
                role,
                "buyer"
                    | "seller"
                    | "rental-buyer"
                    | "rental-network"
                    | "rental-seller-network"
                    | "published-preparation"
                    | "published-reservation"
                    | "checkout-buyer"
                    | "checkout-payee"
                    | "published-dispatch"
                    | "rental-expiry"
            ) && uuid::Uuid::parse_str(id)?.to_string() == id,
            "Invalid invoice journal key"
        );
        Ok(self.directory.join(format!("{role}-{id}.json")))
    }
    fn read<T: serde::de::DeserializeOwned>(&self, role: &str, id: &str) -> Result<Option<T>> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.path(role, id)?)
        {
            Ok(v) => v,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        anyhow::ensure!(file.metadata()?.is_file(), "Invalid invoice record");
        let mut bytes = Vec::new();
        file.take(65537).read_to_end(&mut bytes)?;
        anyhow::ensure!(bytes.len() <= 65536, "Invoice record too large");
        let envelope: Envelope =
            serde_json::from_slice(&bytes).context("Invoice recovery damaged; do not pay again")?;
        anyhow::ensure!(
            hex::encode(Sha256::digest(envelope.payload.as_bytes())) == envelope.checksum,
            "Invoice recovery checksum changed"
        );
        Ok(Some(serde_json::from_str(&envelope.payload)?))
    }
    fn write<T: Serialize>(&self, role: &str, id: &str, value: &T) -> Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let payload = serde_json::to_string(value)?;
        let bytes = serde_json::to_vec(&Envelope {
            checksum: hex::encode(Sha256::digest(payload.as_bytes())),
            payload,
        })?;
        anyhow::ensure!(bytes.len() <= 65536, "Invoice record too large");
        let temporary = self
            .directory
            .join(format!(".{}.tmp", uuid::Uuid::new_v4()));
        let result = (|| -> Result<()> {
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temporary)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
            fs::rename(&temporary, self.path(role, id)?)?;
            fs::File::open(&self.directory)?.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temporary);
        }
        result
    }
    pub fn seller(&self, binding: &Binding) -> Result<Option<SellerRecord>> {
        binding.validate()?;
        let record: Option<SellerRecord> = self.read("seller", &binding.id)?;
        if let Some(v) = &record {
            anyhow::ensure!(&v.binding == binding, "Invoice operation binding changed");
            profits::validate_record(v)?;
            if let Some(pin) = &v.cashu_receive {
                pin.validate(binding, &v.payment_hash)?;
                anyhow::ensure!(
                    (v.bolt11.as_deref() == Some(pin.invoice())
                        && matches!(
                            v.phase,
                            Phase::Issued | Phase::CancelRequested | Phase::Settled
                        ))
                        || (v.binding.rental.is_some()
                            && v.bolt11.is_none()
                            && matches!(v.phase, Phase::Prepared | Phase::Dispatched)),
                    "Cashu receive journal phase or invoice changed"
                );
                if v.phase == Phase::Settled {
                    if let Some(proof) = &v.cashu_provider_attestation {
                        anyhow::ensure!(v.preimage.is_empty(), "Mixed Cashu settlement authority");
                        proof.validate(binding, pin, &v.payment_hash)?;
                    } else {
                        anyhow::ensure!(
                            canonical_secret(&v.preimage)
                                && hex::encode(Sha256::digest(hex::decode(&v.preimage)?))
                                    == v.payment_hash,
                            "Cashu receive settled proof damaged"
                        );
                    }
                } else {
                    anyhow::ensure!(
                        v.preimage.is_empty() && v.cashu_provider_attestation.is_none(),
                        "Unexpected Cashu receive settlement proof"
                    );
                }
            } else {
                anyhow::ensure!(
                    v.cashu_provider_attestation.is_none(),
                    "Provider proof on native invoice"
                );
                let secret = hex::decode(&v.preimage)?;
                anyhow::ensure!(
                    secret.len() == 32 && hex::encode(Sha256::digest(secret)) == v.payment_hash,
                    "Invoice preimage binding damaged"
                );
            }
            if let Some(capability) = &v.rental_capability {
                anyhow::ensure!(
                    v.phase == Phase::Settled
                        && v.binding.rental.is_some()
                        && capability.len() == 64
                        && capability
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                    "Retained rental capability is invalid"
                );
            }
        }
        Ok(record)
    }
    /// A buyer may cancel after its request was rejected before seller admission.
    /// Commit a terminal record under the same journal lock so a delayed create
    /// can never issue an invoice after the buyer switches payment methods.
    pub fn cancel_uncreated_seller(&self, binding: Binding) -> Result<SellerRecord> {
        binding.validate()?;
        anyhow::ensure!(
            binding.rental.is_none() && !binding.content_id.starts_with("registered_"),
            "Native rentals require their original cancellation protocol"
        );
        if let Some(saved) = self.seller(&binding)? {
            anyhow::ensure!(
                saved.phase == Phase::CanceledUnpaid
                    && saved.source.is_none()
                    && saved.bolt11.is_none(),
                "Original invoice already exists"
            );
            return Ok(saved);
        }
        use rand::RngCore;
        let mut secret = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut secret);
        let record = SellerRecord {
            payment_hash: hex::encode(Sha256::digest(secret)),
            preimage: hex::encode(secret),
            cashu_receive: None,
            cashu_provider_attestation: None,
            revenue_source: None,
            native_settlement: None,
            provider_settlement: None,
            binding,
            phase: Phase::CanceledUnpaid,
            source: None,
            bolt11: None,
            rental_capability: None,
        };
        // One atomic terminal write: never leave a prepared-but-unsourced record
        // if the process stops between cancellation and persistence.
        self.save_seller(&record)?;
        Ok(record)
    }

    pub fn prepare_seller(&self, binding: Binding) -> Result<SellerRecord> {
        self.prepare_seller_source(binding, None)
    }
    pub fn prepare_seller_source(
        &self,
        binding: Binding,
        source: Option<RetainedFile>,
    ) -> Result<SellerRecord> {
        self.prepare_revenue_seller_source(binding, source, None)
    }
    pub(crate) fn prepare_revenue_seller_source(
        &self,
        binding: Binding,
        source: Option<RetainedFile>,
        revenue_source: Option<crate::wallet::profits::ProfitSource>,
    ) -> Result<SellerRecord> {
        if let Some(source) = &source {
            source.validate()?;
        }
        if let Some(saved) = self.seller(&binding)? {
            anyhow::ensure!(saved.source == source, "Original invoice source changed");
            return Ok(saved);
        }
        use rand::RngCore;
        let mut secret = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut secret);
        let record = SellerRecord {
            payment_hash: hex::encode(Sha256::digest(secret)),
            preimage: hex::encode(secret),
            cashu_receive: None,
            cashu_provider_attestation: None,
            revenue_source,
            native_settlement: None,
            provider_settlement: None,
            binding,
            phase: Phase::Prepared,
            source,
            bolt11: None,
            rental_capability: None,
        };
        self.save_seller(&record)?;
        Ok(record)
    }
    /// Allocate once under the journal lock, only for an already settled timed
    /// operation. A lost reply/reopen returns the committed original capability.
    /// Existing HTTP handlers still reject registered rental payment requests.
    pub fn rental_authority(&self, binding: &Binding) -> Result<SettledRentalAuthority> {
        let mut record = self
            .seller(binding)?
            .context("Original rental invoice is missing")?;
        anyhow::ensure!(
            record.phase == Phase::Settled && record.binding.rental.is_some(),
            "Original timed rental invoice is not settled"
        );
        if record.rental_capability.is_none() {
            use rand::RngCore;
            let mut secret = [0u8; 32];
            rand::rngs::OsRng.fill_bytes(&mut secret);
            record.rental_capability = Some(hex::encode(secret));
            self.save_seller(&record)?;
        }
        Ok(SettledRentalAuthority {
            binding: record.binding,
            payment_hash: record.payment_hash,
            capability: record
                .rental_capability
                .context("Original rental capability is missing")?,
        })
    }
    /// Read-only protected-delivery lookup. Never allocate a missing capability
    /// in response to an untrusted media request; callers authenticate all
    /// principals and compare the presented capability before serving anything.
    pub fn retained_rental_authority(
        &self,
        id: &str,
        buyer: &str,
        seller: &str,
        content: &str,
    ) -> Result<Option<SettledRentalAuthority>> {
        let Some(stored) = self.read::<SellerRecord>("seller", id)? else {
            return Ok(None);
        };
        anyhow::ensure!(
            stored.binding.id == id
                && stored.binding.buyer_did == buyer
                && stored.binding.seller_did == seller
                && stored.binding.content_id == content,
            "Original invoice operation changed"
        );
        let record = self
            .seller(&stored.binding)?
            .context("Original invoice disappeared")?;
        anyhow::ensure!(
            record.phase == Phase::Settled && record.binding.rental.is_some(),
            "Original timed rental invoice is not settled"
        );
        Ok(Some(SettledRentalAuthority {
            binding: record.binding,
            payment_hash: record.payment_hash,
            capability: record
                .rental_capability
                .context("Original rental capability was not issued")?,
        }))
    }
    /// Only an undispatched, unpublished permanent-file preparation can choose
    /// this provider. Persist its exact invoice before any caller can expose it.
    pub(crate) fn pin_cashu_receive(
        &self,
        binding: &Binding,
        pin: CashuReceivePin,
    ) -> Result<SellerRecord> {
        let mut record = self
            .seller(binding)?
            .context("Original invoice preparation missing")?;
        anyhow::ensure!(
            binding.rental.is_none()
                && !binding.content_id.starts_with("registered_")
                && record.phase == Phase::Prepared
                && record.cashu_receive.is_none()
                && record.bolt11.is_none()
                && record.source.is_some()
                && !self.has_published_preparation(binding)?,
            "Existing invoice cannot change provider"
        );
        let invoice: lightning_invoice::Bolt11Invoice = pin.invoice().parse()?;
        let hash = invoice.payment_hash().to_string();
        pin.validate(binding, &hash)?;
        anyhow::ensure!(
            !invoice.is_expired(),
            "Cashu receive invoice already expired"
        );
        record.preimage.clear();
        record.payment_hash = hash;
        record.bolt11 = Some(pin.invoice().to_owned());
        record.cashu_receive = Some(pin);
        record.phase = Phase::Issued;
        self.save_seller(&record)?;
        Ok(record)
    }
    pub(crate) fn observe_cashu_receive(
        &self,
        binding: &Binding,
        response: &serde_json::Value,
        cancel: bool,
    ) -> Result<SellerRecord> {
        let mut record = self
            .seller(binding)?
            .context("Original Cashu receive invoice missing")?;
        let pin = record
            .cashu_receive
            .as_ref()
            .context("Original invoice is not Cashu receive")?;
        if binding.rental.is_some() {
            anyhow::ensure!(
                record.phase != Phase::Prepared
                    && self
                        .read::<serde_json::Value>("published-dispatch", &binding.id)?
                        .is_some(),
                "Rental invoice has not passed admission"
            );
            if record.phase == Phase::Dispatched {
                record.bolt11 = Some(pin.invoice().to_owned());
                record.phase = Phase::Issued;
            }
        }
        if response["settled"].as_bool() == Some(true) && response["preimage"].is_null() {
            // Minibits may attest its own custodial invoice without disclosing
            // a preimage. Preserve the full original pin and exact response;
            // never substitute a balance delta or fabricate a hash proof.
            let proof = CashuProviderAttestation {
                binding: binding.clone(),
                pin: pin.clone(),
                payment_hash: record.payment_hash.clone(),
                response: response.clone(),
            };
            proof.validate(binding, pin, &record.payment_hash)?;
            if record.phase != Phase::Settled {
                record.cashu_provider_attestation = Some(proof);
                record.phase = Phase::Settled;
            }
        } else if let Some(preimage) =
            pin.verified_preimage(binding, &record.payment_hash, response)?
        {
            // A supplied preimage must always pass the original hash check.
            record.preimage = preimage;
            record.cashu_provider_attestation = None;
            record.phase = Phase::Settled;
        } else if cancel && record.phase != Phase::Settled {
            // LUD-21's unsettled reply is not proof that an exposed invoice was
            // cancelled. Keep its original liability; no replacement is allowed.
            record.phase = Phase::CancelRequested;
        }
        if record.revenue_source.is_some()
            && record.phase == Phase::Settled
            && record.provider_settlement.is_none()
        {
            if let Ok(proof) = profits::ProviderSettlement::capture(&record) {
                let mut with_proof = record.clone();
                with_proof.provider_settlement = Some(proof);
                if serde_json::to_vec(&with_proof).is_ok_and(|bytes| bytes.len() <= 48_000) {
                    record = with_proof;
                }
            }
        }
        self.save_seller(&record)?;
        Ok(record)
    }
    pub fn save_seller(&self, record: &SellerRecord) -> Result<()> {
        profits::validate_record(record)?;
        if let Some(old) = self.read::<SellerRecord>("seller", &record.binding.id)? {
            anyhow::ensure!(
                old.revenue_source == record.revenue_source
                    && old
                        .native_settlement
                        .as_ref()
                        .is_none_or(|proof| record.native_settlement.as_ref() == Some(proof))
                    && old
                        .provider_settlement
                        .as_ref()
                        .is_none_or(|proof| record.provider_settlement.as_ref() == Some(proof)),
                "Original invoice accounting evidence changed"
            );
        }
        self.write("seller", &record.binding.id, record)
    }
    pub fn buyer(&self, id: &str) -> Result<Option<BuyerRecord>> {
        let record: Option<BuyerRecord> = self.read("buyer", id)?;
        if let Some(v) = &record {
            v.binding.validate()?;
            anyhow::ensure!(v.binding.id == id, "Invoice operation changed");
        }
        Ok(record)
    }
    /// Input must come from the buyer's authenticated local LND getinfo call,
    /// never an app request, returned invoice or ecash setting. This adapter is
    /// not external-wallet network policy or permission to dispatch a payment.
    pub fn prepare_buyer_rental_native_network(
        &self,
        prepared: &BuyerRecord,
        native_info: &serde_json::Value,
    ) -> Result<()> {
        let network = native_rental_network(native_info)?;
        self.prepare_buyer_rental_network(prepared, network)
    }
    /// External payment pins the network of the verified, signed registration;
    /// it grants no local-wallet debit authority.
    pub fn prepare_buyer_rental_external_network(
        &self,
        prepared: &BuyerRecord,
        selection: &checkout::BuyerSelection,
    ) -> Result<()> {
        selection.metadata.verify(&selection.publication)?;
        anyhow::ensure!(
            selection.external
                && selection.binding == prepared.binding
                && selection.payer.is_empty()
                && selection.fee_limit_sats == 0,
            "External checkout terms changed"
        );
        rental_currency(&selection.metadata.network)?;
        self.prepare_buyer_rental_network(prepared, &selection.metadata.network)
    }
    fn prepare_buyer_rental_network(&self, prepared: &BuyerRecord, network: &str) -> Result<()> {
        let binding = &prepared.binding;
        binding.validate()?;
        anyhow::ensure!(
            binding.rental.is_some()
                && !prepared.external_exposure
                && !prepared.native_dispatched
                && !prepared.native_retired
                && prepared.native_replacement.is_none()
                && prepared.native_result.is_none()
                && prepared.last.is_none(),
            "Expected pristine timed buyer intent"
        );
        let buyer = self.buyer(&binding.id)?;
        let mut expected = BuyerRentalNetwork {
            version: 3,
            committed: false,
            binding: binding.clone(),
            seller_onion: prepared.seller_onion.clone(),
            network: network.into(),
            creation: Some(BuyerCreationDispatch {
                dispatched: false,
                prepared_payment_hash: None,
            }),
        };
        if let Some(saved) = self.read::<BuyerRentalNetwork>("rental-network", &binding.id)? {
            anyhow::ensure!(
                !saved.committed || buyer.is_some(),
                "Committed buyer missing; do not reconstruct its dispatch history"
            );
            expected.committed = saved.committed;
            if saved.committed {
                expected.creation = saved.creation.clone();
            }
            // No v2 -> v3 inference or reset of a committed dispatch marker.
            anyhow::ensure!(saved == expected, "Original invoice network cannot change");
            anyhow::ensure!(
                saved
                    .creation
                    .as_ref()
                    .is_some_and(BuyerCreationDispatch::valid),
                "Original creation history unavailable"
            );
            if saved.committed {
                let buyer = buyer
                    .context("Committed buyer missing; do not reconstruct its dispatch history")?;
                anyhow::ensure!(
                    buyer.binding == *binding
                        && buyer.seller_onion == prepared.seller_onion
                        && !buyer.native_retired,
                    "Original timed buyer changed"
                );
                return Ok(());
            }
            if let Some(buyer) = buyer {
                anyhow::ensure!(
                    serde_json::to_vec(&buyer)? == serde_json::to_vec(prepared)?,
                    "Uncommitted buyer history changed"
                );
            }
        } else {
            // An existing unpinned buyer might already have dispatched invoice
            // creation and lost its reply. No last-status does NOT prove safety.
            anyhow::ensure!(
                buyer.is_none(),
                "Cannot infer network for an existing unpinned buyer"
            );
            self.write("rental-network", &binding.id, &expected)?;
        }
        // Only an explicitly uncommitted pin can repair interrupted preparation.
        // A lost committed record must never reset exposure/dispatch history.
        self.save_buyer(prepared)?;
        expected.committed = true;
        self.write("rental-network", &binding.id, &expected)
    }

    /// Authenticated ready-registration validation must precede this primitive.
    /// Pin the requested/native network before generating the original preimage;
    /// never backfill an existing seller whose earlier dispatch may be unknown.
    pub fn prepare_seller_rental_network(
        &self,
        binding: &Binding,
        requested_network: &str,
        native_info: &serde_json::Value,
    ) -> Result<SellerRecord> {
        crate::lightning_rental_protocol::recovery_path(binding)?;
        let network = native_rental_network(native_info)?;
        anyhow::ensure!(
            network == requested_network,
            "Requested invoice network is not offered"
        );
        let mut expected = SellerRentalNetwork {
            version: 1,
            committed: false,
            binding: binding.clone(),
            network: network.into(),
        };
        if let Some(saved) =
            self.read::<SellerRentalNetwork>("rental-seller-network", &binding.id)?
        {
            expected.committed = saved.committed;
            anyhow::ensure!(saved == expected, "Original seller network cannot change");
            if saved.committed {
                return self
                    .seller(binding)?
                    .context("Committed seller missing; no replacement preimage allowed");
            }
            if let Some(seller) = self.seller(binding)? {
                anyhow::ensure!(
                    seller.phase == Phase::Prepared
                        && seller.bolt11.is_none()
                        && seller.source.is_none()
                        && seller.rental_capability.is_none(),
                    "Uncommitted seller history changed"
                );
            }
        } else {
            anyhow::ensure!(
                self.seller(binding)?.is_none(),
                "Existing unpinned seller requires original recovery"
            );
            self.write("rental-seller-network", &binding.id, &expected)?;
        }
        let seller = self.prepare_revenue_seller_source(
            binding.clone(),
            None,
            Some(crate::wallet::profits::ProfitSource::FixedFilmSale),
        )?;
        expected.committed = true;
        self.write("rental-seller-network", &binding.id, &expected)?;
        Ok(seller)
    }

    pub fn seller_rental_currency(
        &self,
        binding: &Binding,
    ) -> Result<Option<lightning_invoice::Currency>> {
        binding.validate()?;
        let seller = self.seller(binding)?.context("Original seller missing")?;
        anyhow::ensure!(
            binding.rental.is_some() && seller.source.is_none(),
            "Not a timed seller"
        );
        let Some(saved) = self.read::<SellerRentalNetwork>("rental-seller-network", &binding.id)?
        else {
            return Ok(None);
        };
        anyhow::ensure!(
            saved.version == 1 && saved.committed && saved.binding == *binding,
            "Original seller network binding changed or uncommitted"
        );
        Ok(Some(rental_currency(&saved.network)?))
    }

    /// Offline read of the original pin; old/missing records stay unqualified.
    pub fn buyer_rental_currency(
        &self,
        binding: &Binding,
    ) -> Result<Option<lightning_invoice::Currency>> {
        binding.validate()?;
        let buyer = self
            .buyer(&binding.id)?
            .context("Original invoice buyer missing")?;
        anyhow::ensure!(
            buyer.binding == *binding && binding.rental.is_some() && !buyer.native_retired,
            "Original timed buyer changed"
        );
        let Some(saved) = self.read::<BuyerRentalNetwork>("rental-network", &binding.id)? else {
            return Ok(None);
        };
        anyhow::ensure!(
            ((saved.version == 2 && saved.creation.is_none())
                || (saved.version == 3
                    && saved
                        .creation
                        .as_ref()
                        .is_some_and(BuyerCreationDispatch::valid)))
                && saved.committed
                && saved.binding == *binding
                && saved.seller_onion == buyer.seller_onion,
            "Original network binding changed"
        );
        if let Some(creation) = saved.creation.as_ref().filter(|entry| entry.dispatched) {
            if let Some(status) = &buyer.last {
                anyhow::ensure!(
                    status.binding == *binding
                        && creation.prepared_payment_hash.as_ref() == Some(&status.payment_hash),
                    "Committed original creation payment hash changed"
                );
            }
        }
        Ok(Some(rental_currency(&saved.network)?))
    }

    pub(crate) fn buyer_rental_creation_history(
        &self,
        binding: &Binding,
    ) -> Result<BuyerCreationHistory> {
        self.buyer_rental_currency(binding)?
            .context("Original trusted rental network missing")?;
        let saved = self
            .read::<BuyerRentalNetwork>("rental-network", &binding.id)?
            .context("Original trusted rental network missing")?;
        match (saved.version, saved.creation) {
            (2, None) => Ok(BuyerCreationHistory::LegacyRecoveryOnly),
            (3, Some(entry)) if !entry.dispatched => Ok(BuyerCreationHistory::Undispatched),
            (3, Some(entry)) => Ok(BuyerCreationHistory::Dispatched(
                entry
                    .prepared_payment_hash
                    .context("Original creation hash missing")?,
            )),
            _ => anyhow::bail!("Original creation history unavailable"),
        }
    }

    /// Persist producer-creation dispatch BEFORE the peer await. This is not
    /// native payer consent, invoice creation, external exposure or lease Start.
    /// Caller holds the existing buyer/seller/content admission lock and must
    /// release/reopen/revalidate the journal around subsequent peer IO.
    pub fn admit_buyer_rental_creation(&self, binding: &Binding) -> Result<String> {
        self.buyer_rental_currency(binding)?
            .context("Original trusted rental network missing")?;
        let buyer = self
            .buyer(&binding.id)?
            .context("Original invoice buyer missing")?;
        anyhow::ensure!(
            !buyer.external_exposure
                && !buyer.native_dispatched
                && !buyer.native_retired
                && buyer.native_replacement.is_none()
                && buyer.native_result.is_none(),
            "Recover the original payment instead of creating an invoice"
        );
        let status = buyer
            .last
            .as_ref()
            .context("Original prepared invoice missing")?;
        anyhow::ensure!(
            status.binding == *binding
                && status.state == Phase::Prepared
                && status.bolt11.is_none()
                && status.source.is_none()
                && !status.can_switch_method,
            "Only the original prepared invoice can be admitted"
        );
        let next = BuyerCreationDispatch {
            dispatched: true,
            prepared_payment_hash: Some(status.payment_hash.clone()),
        };
        anyhow::ensure!(next.valid(), "Invalid original prepared payment hash");
        let mut saved = self
            .read::<BuyerRentalNetwork>("rental-network", &binding.id)?
            .context("Original trusted rental network missing")?;
        anyhow::ensure!(
            saved.version == 3 && saved.committed,
            "Original creation history unavailable"
        );
        let original = saved
            .creation
            .as_ref()
            .context("Original creation history unavailable")?;
        anyhow::ensure!(original.valid(), "Invalid original creation history");
        if original.dispatched {
            anyhow::ensure!(*original == next, "Original creation payment hash changed");
        } else {
            saved.creation = Some(next);
            self.write("rental-network", &binding.id, &saved)?;
        }
        Ok(status.payment_hash.clone())
    }

    /// Called only after receiving the grant over the original authenticated
    /// seller transport. Browser input and a public invoice Status are not
    /// capability authority. Persistence precedes exposing any playback handle.
    pub fn retain_buyer_rental_authority(
        &self,
        binding: &Binding,
        authenticated_seller: &str,
        payment_hash: &str,
        capability: &str,
    ) -> Result<()> {
        anyhow::ensure!(
            binding.seller_did == authenticated_seller,
            "Rental authority seller changed"
        );
        let buyer = self
            .buyer(&binding.id)?
            .context("Original invoice buyer missing")?;
        let authority = BuyerRentalAuthority {
            binding: binding.clone(),
            payment_hash: payment_hash.to_owned(),
            capability: capability.to_owned(),
        };
        authority.validate(&buyer)?;
        if let Some(saved) = self.read::<BuyerRentalAuthority>("rental-buyer", &binding.id)? {
            saved.validate(&buyer)?;
            anyhow::ensure!(
                saved == authority,
                "Original rental authority cannot be replaced"
            );
            return Ok(());
        }
        self.write("rental-buyer", &binding.id, &authority)
    }
    /// Read-only recovery; never fabricate or request a replacement capability.
    pub fn buyer_rental_authority(
        &self,
        binding: &Binding,
    ) -> Result<Option<SettledRentalAuthority>> {
        let buyer = self
            .buyer(&binding.id)?
            .context("Original invoice buyer missing")?;
        anyhow::ensure!(&buyer.binding == binding, "Original invoice buyer changed");
        let Some(saved) = self.read::<BuyerRentalAuthority>("rental-buyer", &binding.id)? else {
            return Ok(None);
        };
        saved.validate(&buyer)?;
        Ok(Some(saved.into_authority()))
    }
    pub fn buyer_for(
        &self,
        buyer: &str,
        seller: &str,
        content: &str,
    ) -> Result<Option<BuyerRecord>> {
        let mut found = None;
        for entry in fs::read_dir(&self.directory)? {
            let name = entry?
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("Invalid invoice record name"))?;
            let Some(id) = name
                .strip_prefix("buyer-")
                .and_then(|s| s.strip_suffix(".json"))
            else {
                continue;
            };
            let record: BuyerRecord = self
                .read("buyer", id)?
                .context("Invoice record disappeared")?;
            record.binding.validate()?;
            let unfinished_replacement = if record.native_retired {
                if let Some(id) = &record.native_replacement {
                    self.buyer(id)?.is_none()
                } else {
                    false
                }
            } else {
                false
            };
            if record.binding.buyer_did == buyer
                && self.rental_expiry(&record.binding)?.is_none()
                && record.binding.seller_did == seller
                && record.binding.content_id == content
                && (!record.native_retired || unfinished_replacement)
                && (unfinished_replacement
                    || record.last.as_ref().is_none_or(|s| !s.can_switch_method))
            {
                anyhow::ensure!(
                    found.is_none(),
                    "Multiple unresolved invoice operations; recover them first"
                );
                found = Some(record)
            }
        }
        Ok(found)
    }
    /// Explicit retry only: retire a proven native-only failure and retain its
    /// replacement UUID before creating anything. Recovery reuses that UUID.
    pub fn retry_native(&self, id: &str) -> Result<BuyerRecord> {
        let mut old = self.buyer(id)?.context("Original native invoice missing")?;
        anyhow::ensure!(
            !old.external_exposure
                && old.native_dispatched
                && old.native_result.as_deref() == Some("failed")
                && old.last.as_ref().is_some_and(|s| s.state != Phase::Settled),
            "Only a confirmed native-only failure can be retried"
        );
        anyhow::ensure!(
            !old.native_retired || old.native_replacement.is_some(),
            "Original invoice was retired for another payment method"
        );
        let replacement = old
            .native_replacement
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let mut binding = old.binding.clone();
        binding.id = replacement.clone();
        if let Some(saved) = self.buyer(&replacement)? {
            anyhow::ensure!(
                saved.binding == binding && saved.seller_onion == old.seller_onion,
                "Native replacement binding changed"
            );
            return Ok(saved);
        }
        let current = self
            .buyer_for(
                &old.binding.buyer_did,
                &old.binding.seller_did,
                &old.binding.content_id,
            )?
            .context("Original native operation no longer owns this purchase")?;
        anyhow::ensure!(
            current.binding.id == old.binding.id,
            "Another operation owns this purchase"
        );
        old.native_retired = true;
        old.native_replacement = Some(replacement);
        self.save_buyer(&old)?;
        let new = BuyerRecord {
            binding,
            seller_onion: old.seller_onion,
            external_exposure: false,
            native_retired: false,
            native_replacement: None,
            native_dispatched: false,
            native_result: None,
            last: None,
        };
        self.save_buyer(&new)?;
        Ok(new)
    }
    pub fn save_buyer(&self, record: &BuyerRecord) -> Result<()> {
        record.binding.validate()?;
        anyhow::ensure!(
            matches!(
                record.native_result.as_deref(),
                None | Some("failed" | "succeeded")
            ),
            "Invalid native invoice outcome"
        );
        anyhow::ensure!(
            !record.native_retired
                || (!record.external_exposure && record.native_result.as_deref() == Some("failed")),
            "Retired native invoice cannot be exposed"
        );
        if let Some(id) = &record.native_replacement {
            anyhow::ensure!(
                record.native_retired
                    && uuid::Uuid::parse_str(id)?.to_string() == *id
                    && *id != record.binding.id,
                "Invalid native replacement identity"
            );
        }
        if let Some(old) = self.read::<BuyerRecord>("buyer", &record.binding.id)? {
            anyhow::ensure!(
                old.binding == record.binding
                    && old.seller_onion == record.seller_onion
                    && (!old.external_exposure || record.external_exposure)
                    && (!old.native_retired || record.native_retired)
                    && old
                        .native_replacement
                        .as_ref()
                        .is_none_or(|id| record.native_replacement.as_ref() == Some(id))
                    && (!old.native_dispatched || record.native_dispatched)
                    && (old.native_result.as_deref() != Some("succeeded")
                        || record.native_result.as_deref() == Some("succeeded")),
                "Invoice buyer binding changed"
            );
            if old.binding.rental.is_some() {
                if let Some(original) = &old.last {
                    anyhow::ensure!(
                        record
                            .last
                            .as_ref()
                            .is_some_and(|s| s.payment_hash == original.payment_hash),
                        "Original rental invoice hash changed"
                    );
                }
            }
            if old.last.as_ref().is_some_and(|s| s.state == Phase::Settled) {
                anyhow::ensure!(
                    record
                        .last
                        .as_ref()
                        .is_some_and(|s| s.state == Phase::Settled),
                    "Settled invoice cannot regress"
                );
            }
        }
        if let Some(status) = &record.last {
            if let Some(source) = &status.source {
                source.validate()?;
            }
            anyhow::ensure!(
                status.binding == record.binding
                    && !(record.native_result.as_deref() == Some("succeeded")
                        && status.can_switch_method)
                    && status.can_switch_method == (status.state == Phase::CanceledUnpaid),
                "Invoice status binding changed"
            );
        }
        if let Some(authority) =
            self.read::<BuyerRentalAuthority>("rental-buyer", &record.binding.id)?
        {
            authority.validate(record)?;
        }
        self.write("buyer", &record.binding.id, record)
    }
}
impl SellerRecord {
    pub fn status(&self) -> Status {
        Status {
            binding: self.binding.clone(),
            payment_hash: self.payment_hash.clone(),
            bolt11: self.bolt11.clone(),
            state: self.phase.clone(),
            can_switch_method: self.phase == Phase::CanceledUnpaid,
            source: self.source.clone(),
        }
    }
    fn observe(&mut self, invoice: Invoice) -> Result<()> {
        anyhow::ensure!(
            invoice.payment_hash == self.payment_hash
                && invoice.price_sats == self.binding.price_sats
                && !invoice.bolt11.is_empty(),
            "LND invoice binding changed"
        );
        if let Some(original) = &self.bolt11 {
            anyhow::ensure!(original == &invoice.bolt11, "Original invoice changed");
        }
        self.bolt11 = Some(invoice.bolt11.clone());
        let settled = invoice.state == "SETTLED"
            && invoice
                .paid_sats
                .is_some_and(|v| v >= self.binding.price_sats)
            && invoice.paid_msats.is_none_or(|v| {
                self.binding
                    .price_sats
                    .checked_mul(1000)
                    .is_some_and(|required| v >= required)
            });
        if settled {
            self.phase = Phase::Settled;
            if self.revenue_source.is_some() && self.native_settlement.is_none() {
                // Missing accounting evidence never withholds paid delivery.
                self.native_settlement =
                    profits::NativeSettlement::from_invoice(self, &invoice).ok();
            }
        } else if self.phase != Phase::Settled
            && invoice.state == "CANCELED"
            && invoice.paid_sats == Some(0)
            && invoice.paid_msats.is_none_or(|v| v == 0)
        {
            self.phase = Phase::CanceledUnpaid
        } else if self.phase != Phase::Settled
            && self.phase != Phase::CanceledUnpaid
            && self.phase != Phase::CancelRequested
        {
            self.phase = Phase::Issued
        }
        Ok(())
    }
}
/// Read-only provider recovery never prepares, adds or cancels an invoice.
/// Prepared intent is not evidence of dispatch, and terminal history needs no
/// available provider. Caller retains this journal's exclusive lock.
pub(crate) async fn recover_invoice<N: InvoiceNode>(
    journal: &Journal,
    binding: &Binding,
    node: &N,
) -> Result<Status> {
    let mut record = journal
        .seller(binding)?
        .context("Unknown invoice operation")?;
    if matches!(
        record.phase,
        Phase::Prepared | Phase::Settled | Phase::CanceledUnpaid
    ) {
        return Ok(record.status());
    }
    if let Some(invoice) = node.lookup(&record.payment_hash).await? {
        record.observe(invoice)?;
        journal.save_seller(&record)?;
    }
    Ok(record.status())
}

/// Journal lock is retained through network calls. Persist dispatch BEFORE await.
/// Cancellation of this future leaves a recoverable record, never permission to
/// issue another invoice. A prepared operation can be canceled before dispatch.
pub(crate) async fn drive<N: InvoiceNode>(
    journal: &Journal,
    binding: &Binding,
    node: &N,
    cancel: bool,
) -> Result<Status> {
    drive_with_creation_check(journal, binding, node, cancel, || Ok(())).await
}

/// Registered creation callers recheck their original signed ready/withdrawal
/// admission AFTER asynchronous provider preflight, before durable dispatch.
/// The shared operation lock must cover both this callback and publication
/// writers. Recovery and cancellation never invoke the creation callback.
pub(crate) async fn drive_with_creation_check<N: InvoiceNode, F: FnOnce() -> Result<()>>(
    journal: &Journal,
    binding: &Binding,
    node: &N,
    cancel: bool,
    check_creation: F,
) -> Result<Status> {
    let mut record = journal
        .seller(binding)?
        .context("Unknown invoice operation")?;
    if matches!(record.phase, Phase::Settled | Phase::CanceledUnpaid) {
        return Ok(record.status());
    }
    if cancel && record.phase == Phase::Prepared {
        record.phase = Phase::CanceledUnpaid;
        journal.save_seller(&record)?;
        return Ok(record.status());
    }
    if cancel {
        record.phase = Phase::CancelRequested;
        journal.save_seller(&record)?;
    }
    if record.phase == Phase::Prepared {
        anyhow::ensure!(
            !journal.has_published_preparation(binding)?,
            "Publication-bound dispatch requires a live v2 creation token"
        );
        node.prepare_creation().await?;
        check_creation()?;
        record.phase = Phase::Dispatched;
        journal.save_seller(&record)?;
        // Exactly one AddInvoice attempt. A failed response may still have created
        // it; subsequent operations only look up the saved hash.
        let _ = node.add(binding, &record.preimage).await;
    }
    let Some(invoice) = node.lookup(&record.payment_hash).await? else {
        return Ok(record.status());
    };
    record.observe(invoice)?;
    journal.save_seller(&record)?;
    if cancel && record.phase != Phase::Settled && record.phase != Phase::CanceledUnpaid {
        let _ = node.cancel(&record.payment_hash).await;
        if let Some(invoice) = node.lookup(&record.payment_hash).await? {
            record.observe(invoice)?;
            journal.save_seller(&record)?;
        }
    }
    Ok(record.status())
}

/// Runtime adapters prepare a request without dispatching it, then consume it once.
pub(crate) trait PreparedPayment {
    async fn execute(self) -> Result<serde_json::Value>;
}
pub(crate) trait NativeInvoiceNode {
    type Prepared: PreparedPayment;
    async fn prepare(&self, invoice: &str, hash: &str, amount: u64) -> Result<Self::Prepared>;
    async fn lookup_payment(&self, hash: &str) -> Result<serde_json::Value>;
}
/// Caller retains the per-buyer/seller/item admission lock across this operation.
/// The journal lock is released during actual payment, so unrelated invoices can recover.
pub(crate) async fn drive_native<N: NativeInvoiceNode>(
    data_dir: &Path,
    journal: Journal,
    id: &str,
    node: &N,
) -> Result<serde_json::Value> {
    let mut record = journal
        .buyer(id)?
        .context("Original invoice operation missing")?;
    anyhow::ensure!(
        !record.native_retired,
        "Original native invoice was retired before changing methods"
    );
    let status = record
        .last
        .as_ref()
        .context("Original invoice has not been created")?;
    anyhow::ensure!(!status.can_switch_method, "Original invoice was canceled");
    if status.state == Phase::Settled || record.native_result.as_deref() == Some("succeeded") {
        return Ok(serde_json::json!({"status":"succeeded","payment_hash":status.payment_hash}));
    }
    anyhow::ensure!(
        status.source.is_some(),
        "Original invoice snapshot is not confirmed; no payment dispatched"
    );
    if record.native_dispatched {
        if record.native_result.as_deref() == Some("failed") {
            return Ok(serde_json::json!({"status":"failed","payment_hash":status.payment_hash}));
        }
        let payment = node.lookup_payment(&status.payment_hash).await?;
        if matches!(payment["status"].as_str(), Some("succeeded" | "failed")) {
            record.native_result = payment["status"].as_str().map(str::to_owned);
            journal.save_buyer(&record)?;
        }
        return Ok(payment);
    }
    let invoice = status
        .bolt11
        .as_ref()
        .context("Original invoice is unavailable")?;
    // Preparation validates identity/amount/network/expiry and builds the request;
    // deterministic preparation failures leave this same operation undispatched.
    let prepared = node
        .prepare(invoice, &status.payment_hash, record.binding.price_sats)
        .await?;
    record.native_dispatched = true;
    journal.save_buyer(&record)?;
    drop(journal);
    let payment = prepared.execute().await?;
    if matches!(payment["status"].as_str(), Some("succeeded" | "failed")) {
        record.native_result = payment["status"].as_str().map(str::to_owned);
        Journal::open(data_dir).await?.save_buyer(&record)?;
    }
    Ok(payment)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    };
    #[tokio::test]
    async fn inspection_does_not_create_missing_journals_or_repair_damaged_ones() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("absent");
        assert!(Journal::inspect(&data).await.unwrap().is_none());
        assert!(!data.exists());
        drop(Journal::open(&data).await.unwrap());
        let lock = data.join("content-lightning/.lock");
        let before = fs::metadata(&lock).unwrap().modified().unwrap();
        drop(Journal::inspect(&data).await.unwrap().unwrap());
        assert_eq!(before, fs::metadata(&lock).unwrap().modified().unwrap());
        fs::remove_file(&lock).unwrap();
        assert!(Journal::inspect(&data).await.is_err());
        assert!(!lock.exists());
    }
    struct Node {
        invoice: Mutex<Option<Invoice>>,
        adds: AtomicUsize,
        lost_reply: bool,
        settle_on_cancel: bool,
        reject_preflight: std::sync::atomic::AtomicBool,
    }
    impl Node {
        fn new() -> Self {
            Self {
                invoice: Mutex::new(None),
                adds: AtomicUsize::new(0),
                lost_reply: true,
                settle_on_cancel: false,
                reject_preflight: std::sync::atomic::AtomicBool::new(false),
            }
        }
    }
    impl InvoiceNode for Node {
        async fn prepare_creation(&self) -> Result<()> {
            anyhow::ensure!(
                !self.reject_preflight.load(Ordering::SeqCst),
                "LND unavailable before invoice dispatch"
            );
            Ok(())
        }
        async fn lookup(&self, _: &str) -> Result<Option<Invoice>> {
            Ok(self.invoice.lock().unwrap().clone())
        }
        async fn add(&self, b: &Binding, p: &str) -> Result<()> {
            self.adds.fetch_add(1, Ordering::SeqCst);
            *self.invoice.lock().unwrap() = Some(Invoice {
                payment_hash: hex::encode(Sha256::digest(hex::decode(p)?)),
                bolt11: "ln-original".into(),
                price_sats: b.price_sats,
                state: "OPEN".into(),
                paid_sats: Some(0),
                paid_msats: Some(0),
                settle_date: None,
            });
            if self.lost_reply {
                anyhow::bail!("reply lost after LND stored invoice")
            }
            Ok(())
        }
        async fn cancel(&self, _: &str) -> Result<()> {
            let mut guard = self.invoice.lock().unwrap();
            let v = guard.as_mut().unwrap();
            if self.settle_on_cancel {
                v.state = "SETTLED".into();
                v.paid_sats = Some(v.price_sats);
                v.paid_msats = Some(v.price_sats * 1000)
            } else {
                v.state = "CANCELED".into()
            };
            anyhow::bail!("cancel reply lost")
        }
    }
    fn binding() -> Binding {
        Binding {
            id: uuid::Uuid::new_v4().to_string(),
            buyer_did: crate::identity::did_key_from_pubkey_hex(&hex::encode([7; 32])).unwrap(),
            seller_did: crate::identity::did_key_from_pubkey_hex(&hex::encode([8; 32])).unwrap(),
            content_id: "file".into(),
            price_sats: 8,
            rental: None,
        }
    }
    fn rental_binding() -> Binding {
        Binding {
            content_id: format!("registered_{}", uuid::Uuid::new_v4()),
            rental: Some(RegisteredRentalTerms {
                version: 1,
                content_sha256: "b".repeat(64),
                content_size: 123,
                terms_sha256: "c".repeat(64),
                viewing_seconds: 172_800,
            }),
            ..binding()
        }
    }
    pub(super) fn cashu_pin(
        binding: &Binding,
        currency: lightning_invoice::Currency,
    ) -> CashuReceivePin {
        cashu_pin_description(binding, currency, None)
    }
    fn cashu_pin_description(
        binding: &Binding,
        currency: lightning_invoice::Currency,
        direct: Option<&str>,
    ) -> CashuReceivePin {
        use std::str::FromStr;
        let key = bitcoin::secp256k1::SecretKey::from_slice(&[7; 32]).unwrap();
        let hash = hex::encode(Sha256::digest([9; 32]));
        let metadata = hex::encode(Sha256::digest(b"fixture metadata"));
        let builder = lightning_invoice::InvoiceBuilder::new(currency);
        let builder = match direct {
            Some(description) => builder.description(description.to_owned()),
            None => builder
                .description_hash(bitcoin::hashes::sha256::Hash::from_str(&metadata).unwrap()),
        };
        let invoice = builder
            .payment_hash(bitcoin::hashes::sha256::Hash::from_str(&hash).unwrap())
            .payment_secret(lightning_invoice::PaymentSecret([42; 32]))
            .amount_milli_satoshis(binding.price_sats * 1000)
            .duration_since_epoch(std::time::Duration::from_secs(
                chrono::Utc::now().timestamp() as u64,
            ))
            .min_final_cltv_expiry_delta(144)
            .build_signed(|message| {
                bitcoin::secp256k1::Secp256k1::new().sign_ecdsa_recoverable(message, &key)
            })
            .unwrap()
            .to_string();
        CashuReceivePin::Minibits {
            address_sha256: "a".repeat(64),
            metadata_sha256: metadata,
            description_binding: CashuDescriptionBinding::MetadataHash,
            bolt11: invoice,
            verification_url: "https://minibits.cash/fixture/verify".into(),
        }
    }
    fn source_fixture() -> RetainedFile {
        RetainedFile {
            sha256: "b".repeat(64),
            size: 12,
            filename: "fixture.txt".into(),
            mime_type: "text/plain".into(),
        }
    }
    #[test]
    fn cashu_empty_description_requires_exact_initial_unpaid_provider_proof() {
        let binding = binding();
        let hash = hex::encode(Sha256::digest([9; 32]));
        let pin = cashu_pin_description(&binding, lightning_invoice::Currency::Bitcoin, Some(""));
        assert!(pin.validate(&binding, &hash).is_err());
        let unpaid =
            serde_json::json!({"status":"OK","pr":pin.invoice(),"settled":false,"preimage":null});
        for (key, value) in [
            ("pr", serde_json::json!("another invoice")),
            ("status", serde_json::json!("ERROR")),
            ("settled", serde_json::json!(true)),
            ("settled", serde_json::Value::Null),
            ("preimage", serde_json::json!(hex::encode([9; 32]))),
        ] {
            let mut changed = unpaid.clone();
            changed[key] = value;
            let mut rejected = pin.clone();
            assert!(
                rejected
                    .bind_verified_empty_description(&binding, &changed)
                    .is_err(),
                "{key}"
            );
            assert!(
                rejected.validate(&binding, &hash).is_err(),
                "failed proof must not change binding mode"
            );
        }
        let mut verified = pin.clone();
        verified
            .bind_verified_empty_description(&binding, &unpaid)
            .unwrap();
        verified.validate(&binding, &hash).unwrap();
        let stored = serde_json::to_value(&verified).unwrap();
        assert_eq!(
            stored["description_binding"],
            "provider_verified_empty_description"
        );
        let reopened: CashuReceivePin = serde_json::from_value(stored.clone()).unwrap();
        reopened.validate(&binding, &hash).unwrap();
        let paid = serde_json::json!({"status":"OK","pr":pin.invoice(),"settled":true,"preimage":hex::encode([9;32])});
        assert_eq!(
            reopened.verified_preimage(&binding, &hash, &paid).unwrap(),
            Some(hex::encode([9; 32]))
        );
        let mut bad_payment = paid;
        bad_payment["preimage"] = serde_json::json!(hex::encode([8; 32]));
        assert!(reopened
            .verified_preimage(&binding, &hash, &bad_payment)
            .is_err());
        let mut unbound = stored;
        unbound
            .as_object_mut()
            .unwrap()
            .remove("description_binding");
        assert!(serde_json::from_value::<CashuReceivePin>(unbound)
            .unwrap()
            .validate(&binding, &hash)
            .is_err());
        let mut nonempty = cashu_pin_description(
            &binding,
            lightning_invoice::Currency::Bitcoin,
            Some("untrusted description"),
        );
        let reply = serde_json::json!({"status":"OK","pr":nonempty.invoice(),"settled":false,"preimage":null});
        assert!(nonempty
            .bind_verified_empty_description(&binding, &reply)
            .is_err());
        let hashed = cashu_pin(&binding, lightning_invoice::Currency::Bitcoin);
        let mut old = serde_json::to_value(&hashed).unwrap();
        old.as_object_mut().unwrap().remove("description_binding");
        serde_json::from_value::<CashuReceivePin>(old)
            .unwrap()
            .validate(&binding, &hash)
            .unwrap();
        let mut mismatched = hashed.clone();
        let CashuReceivePin::Minibits {
            metadata_sha256, ..
        } = &mut mismatched;
        *metadata_sha256 = "c".repeat(64);
        let reply = serde_json::json!({"status":"OK","pr":mismatched.invoice(),"settled":false,"preimage":null});
        assert!(mismatched.validate(&binding, &hash).is_err());
        assert!(mismatched
            .bind_verified_empty_description(&binding, &reply)
            .is_err());
    }

    #[test]
    fn cashu_receive_requires_exact_invoice_amount_network_metadata_and_preimage() {
        let binding = binding();
        let pin = cashu_pin(&binding, lightning_invoice::Currency::Bitcoin);
        let hash = hex::encode(Sha256::digest([9; 32]));
        pin.validate(&binding, &hash).unwrap();
        assert!(pin
            .validate(
                &Binding {
                    price_sats: binding.price_sats + 1,
                    ..binding.clone()
                },
                &hash
            )
            .is_err());
        assert!(pin.validate(&binding, &"c".repeat(64)).is_err());
        assert!(
            cashu_pin(&binding, lightning_invoice::Currency::BitcoinTestnet)
                .validate(&binding, &hash)
                .is_err()
        );
        let mut changed = pin.clone();
        let CashuReceivePin::Minibits {
            metadata_sha256, ..
        } = &mut changed;
        *metadata_sha256 = "c".repeat(64);
        assert!(changed.validate(&binding, &hash).is_err());
        let valid = serde_json::json!({"status":"OK","pr":pin.invoice(),"settled":true,"preimage":hex::encode([9;32])});
        assert_eq!(
            pin.verified_preimage(&binding, &hash, &valid).unwrap(),
            Some(hex::encode([9; 32]))
        );
        for (key, value) in [
            ("pr", serde_json::json!("another invoice")),
            ("preimage", serde_json::json!(hex::encode([8; 32]))),
            ("preimage", serde_json::Value::Null),
            ("status", serde_json::json!("ERROR")),
        ] {
            let mut bad = valid.clone();
            bad[key] = value;
            assert!(
                pin.verified_preimage(&binding, &hash, &bad).is_err(),
                "{key}"
            );
        }
        for url in [
            "http://minibits.cash/verify",
            "https://other.example/verify",
            "https://minibits.cash.evil.example/verify",
            "https://user@minibits.cash/verify",
            "https://minibits.cash:444/verify",
            "https://minibits.cash/verify#fragment",
        ] {
            assert!(CashuReceivePin::provider_url(url).is_err());
        }
    }
    #[tokio::test]
    async fn cashu_receive_persists_provider_and_recovers_only_original_receipt() {
        let directory = tempfile::tempdir().unwrap();
        let binding = binding();
        let journal = Journal::open(directory.path()).await.unwrap();
        journal
            .prepare_seller_source(binding.clone(), Some(source_fixture()))
            .unwrap();
        let pin = cashu_pin(&binding, lightning_invoice::Currency::Bitcoin);
        let saved = journal.pin_cashu_receive(&binding, pin.clone()).unwrap();
        assert_eq!(saved.phase, Phase::Issued);
        assert!(saved.preimage.is_empty());
        assert!(journal.pin_cashu_receive(&binding, pin.clone()).is_err());
        let unpaid =
            serde_json::json!({"status":"OK","pr":pin.invoice(),"settled":false,"preimage":null});
        let canceled = journal
            .observe_cashu_receive(&binding, &unpaid, true)
            .unwrap();
        assert_eq!(canceled.phase, Phase::CancelRequested);
        assert!(!canceled.status().can_switch_method);
        drop(journal);
        let journal = Journal::open(directory.path()).await.unwrap();
        let reopened = journal.seller(&binding).unwrap().unwrap();
        assert_eq!(reopened.payment_hash, saved.payment_hash);
        assert_eq!(reopened.bolt11.as_deref(), Some(pin.invoice()));
        let paid = serde_json::json!({"status":"OK","pr":pin.invoice(),"settled":true,"preimage":hex::encode([9;32])});
        assert_eq!(
            journal
                .observe_cashu_receive(&binding, &paid, false)
                .unwrap()
                .phase,
            Phase::Settled
        );
        assert_eq!(
            journal.seller(&binding).unwrap().unwrap().phase,
            Phase::Settled
        );
        // Later stale unpaid provider replies cannot undo settlement.
        assert_eq!(
            journal
                .observe_cashu_receive(&binding, &unpaid, true)
                .unwrap()
                .phase,
            Phase::Settled
        );
    }
    #[tokio::test]
    async fn cashu_provider_attestation_reloads_exact_original_and_replay_never_credits_wallet() {
        let directory = tempfile::tempdir().unwrap();
        let binding = binding();
        let journal = Journal::open(directory.path()).await.unwrap();
        journal
            .prepare_seller_source(binding.clone(), Some(source_fixture()))
            .unwrap();
        let pin = cashu_pin(&binding, lightning_invoice::Currency::Bitcoin);
        journal.pin_cashu_receive(&binding, pin.clone()).unwrap();
        let paid =
            serde_json::json!({"status":"OK","pr":pin.invoice(),"settled":true,"preimage":null});
        let settled = journal
            .observe_cashu_receive(&binding, &paid, false)
            .unwrap();
        assert_eq!(settled.phase, Phase::Settled);
        assert!(settled.preimage.is_empty());
        assert!(settled.cashu_provider_attestation.is_some());
        let first = fs::read(journal.path("seller", &binding.id).unwrap()).unwrap();
        for _ in 0..3 {
            journal
                .observe_cashu_receive(&binding, &paid, false)
                .unwrap();
        }
        assert_eq!(
            first,
            fs::read(journal.path("seller", &binding.id).unwrap()).unwrap()
        );
        // Settlement itself has no wallet/claim side effects. Existing serialized
        // receiver owns token redemption, never this replayable state transition.
        assert!(!directory.path().join("wallet").exists());
        drop(journal);
        let journal = Journal::open(directory.path()).await.unwrap();
        assert_eq!(
            journal.seller(&binding).unwrap().unwrap().phase,
            Phase::Settled
        );
        let mut missing = paid.clone();
        missing.as_object_mut().unwrap().remove("preimage");
        journal
            .observe_cashu_receive(&binding, &missing, false)
            .unwrap();
        let mut unpaid = paid.clone();
        unpaid["settled"] = serde_json::json!(false);
        assert_eq!(
            journal
                .observe_cashu_receive(&binding, &unpaid, true)
                .unwrap()
                .phase,
            Phase::Settled
        );
        // Wrong supplied proofs must not silently take the provider fallback.
        for value in [
            serde_json::json!(hex::encode([8; 32])),
            serde_json::json!(true),
            serde_json::json!(""),
            serde_json::json!(7),
        ] {
            let mut wrong = paid.clone();
            wrong["preimage"] = value;
            assert!(journal
                .observe_cashu_receive(&binding, &wrong, false)
                .is_err());
        }
        // A later real preimage retains the original cryptographic proof path.
        let mut proven = paid.clone();
        proven["preimage"] = serde_json::json!(hex::encode([9; 32]));
        let proven = journal
            .observe_cashu_receive(&binding, &proven, false)
            .unwrap();
        assert!(proven.cashu_provider_attestation.is_none());
        assert_eq!(proven.preimage, hex::encode([9; 32]));
        assert!(journal.seller(&binding).is_ok());
    }

    #[tokio::test]
    async fn cashu_provider_attestation_rejects_changed_receipts_and_durable_bindings() {
        let directory = tempfile::tempdir().unwrap();
        let binding = binding();
        let journal = Journal::open(directory.path()).await.unwrap();
        journal
            .prepare_seller_source(binding.clone(), Some(source_fixture()))
            .unwrap();
        let pin = cashu_pin(&binding, lightning_invoice::Currency::Bitcoin);
        journal.pin_cashu_receive(&binding, pin.clone()).unwrap();
        let paid =
            serde_json::json!({"status":"OK","pr":pin.invoice(),"settled":true,"preimage":null});
        for (key, value) in [
            ("status", serde_json::json!("ERROR")),
            ("pr", serde_json::json!("other")),
            ("settled", serde_json::json!("true")),
        ] {
            let mut bad = paid.clone();
            bad[key] = value;
            assert!(journal
                .observe_cashu_receive(&binding, &bad, false)
                .is_err());
            assert_eq!(
                journal.seller(&binding).unwrap().unwrap().phase,
                Phase::Issued
            );
        }
        let mut missing = paid.clone();
        missing.as_object_mut().unwrap().remove("settled");
        assert!(journal
            .observe_cashu_receive(&binding, &missing, false)
            .is_err());
        let mut unpaid = paid.clone();
        unpaid["settled"] = serde_json::json!(false);
        assert_eq!(
            journal
                .observe_cashu_receive(&binding, &unpaid, false)
                .unwrap()
                .phase,
            Phase::Issued
        );
        let settled = journal
            .observe_cashu_receive(&binding, &paid, false)
            .unwrap();
        for field in ["address_sha256", "metadata_sha256", "verification_url"] {
            let mut bad = serde_json::to_value(&settled).unwrap();
            bad["cashu_receive"][field] = serde_json::json!(if field == "verification_url" {
                "https://minibits.cash/different-original".to_owned()
            } else {
                hex::encode([7; 32])
            });
            let bad: SellerRecord = serde_json::from_value(bad).unwrap();
            journal.save_seller(&bad).unwrap();
            assert!(journal.seller(&binding).is_err(), "changed {field}");
        }
        for field in ["payment_hash", "response", "binding", "pin"] {
            let mut bad = serde_json::to_value(&settled).unwrap();
            match field {
                "payment_hash" => {
                    bad["cashu_provider_attestation"][field] =
                        serde_json::json!(hex::encode([7; 32]))
                }
                "response" => {
                    bad["cashu_provider_attestation"][field]["settled"] = serde_json::json!(false)
                }
                "binding" => {
                    bad["cashu_provider_attestation"][field]["price_sats"] =
                        serde_json::json!(binding.price_sats + 1)
                }
                _ => {
                    bad["cashu_provider_attestation"][field]["address_sha256"] =
                        serde_json::json!(hex::encode([7; 32]))
                }
            }
            let bad: SellerRecord = serde_json::from_value(bad).unwrap();
            journal.save_seller(&bad).unwrap();
            assert!(journal.seller(&binding).is_err(), "changed proof {field}");
        }
        let mut absent = settled.clone();
        absent.cashu_provider_attestation = None;
        journal.save_seller(&absent).unwrap();
        assert!(journal.seller(&binding).is_err());
        let mut mixed = settled.clone();
        mixed.preimage = hex::encode([9; 32]);
        journal.save_seller(&mixed).unwrap();
        assert!(journal.seller(&binding).is_err());
        journal.save_seller(&settled).unwrap();
        assert!(journal.seller(&binding).is_ok());
    }

    #[tokio::test]
    async fn cashu_receive_never_replaces_dispatched_native_or_registered_invoice() {
        let directory = tempfile::tempdir().unwrap();
        let journal = Journal::open(directory.path()).await.unwrap();
        let binding = binding();
        let mut native = journal
            .prepare_seller_source(binding.clone(), Some(source_fixture()))
            .unwrap();
        native.phase = Phase::Dispatched;
        journal.save_seller(&native).unwrap();
        assert!(journal
            .pin_cashu_receive(
                &binding,
                cashu_pin(&binding, lightning_invoice::Currency::Bitcoin)
            )
            .is_err());
        let preserved = journal.seller(&binding).unwrap().unwrap();
        assert_eq!(preserved.payment_hash, native.payment_hash);
        assert_eq!(preserved.preimage, native.preimage);
        let rental = rental_binding();
        journal
            .prepare_seller_source(rental.clone(), Some(source_fixture()))
            .unwrap();
        assert!(journal
            .pin_cashu_receive(
                &rental,
                cashu_pin(&rental, lightning_invoice::Currency::Bitcoin)
            )
            .is_err());
    }
    #[tokio::test]
    async fn cancel_uncreated_invoice_never_replaces_an_existing_invoice_or_rental() {
        let directory = tempfile::tempdir().unwrap();
        let journal = Journal::open(directory.path()).await.unwrap();
        let original = binding();
        let prepared = journal.prepare_seller(original.clone()).unwrap();
        assert!(journal.cancel_uncreated_seller(original.clone()).is_err());
        let after = journal.seller(&original).unwrap().unwrap();
        assert_eq!(after.payment_hash, prepared.payment_hash);
        assert_eq!(after.phase, Phase::Prepared);
        assert!(journal.cancel_uncreated_seller(rental_binding()).is_err());
        let canceled = binding();
        let first = journal.cancel_uncreated_seller(canceled.clone()).unwrap();
        drop(journal);
        let reopened = Journal::open(directory.path()).await.unwrap();
        let repeated = reopened.cancel_uncreated_seller(canceled).unwrap();
        assert_eq!(repeated.payment_hash, first.payment_hash);
        assert_eq!(repeated.phase, Phase::CanceledUnpaid);
    }

    #[tokio::test]
    async fn creation_commit_check_runs_after_preflight_and_never_replays_dispatched_add() {
        struct BoundaryNode<'a> {
            node: &'a Node,
            prepared: &'a std::sync::atomic::AtomicBool,
        }
        impl InvoiceNode for BoundaryNode<'_> {
            async fn prepare_creation(&self) -> Result<()> {
                self.node.prepare_creation().await?;
                self.prepared.store(true, Ordering::SeqCst);
                Ok(())
            }
            async fn lookup(&self, hash: &str) -> Result<Option<Invoice>> {
                self.node.lookup(hash).await
            }
            async fn add(&self, binding: &Binding, preimage: &str) -> Result<()> {
                self.node.add(binding, preimage).await
            }
            async fn cancel(&self, hash: &str) -> Result<()> {
                self.node.cancel(hash).await
            }
        }
        let root = tempfile::tempdir().unwrap();
        let b = rental_binding();
        let journal = Journal::open(root.path()).await.unwrap();
        journal.prepare_seller(b.clone()).unwrap();
        let node = Node::new();
        let prepared = std::sync::atomic::AtomicBool::new(false);
        let boundary = BoundaryNode {
            node: &node,
            prepared: &prepared,
        };
        let result = drive_with_creation_check(&journal, &b, &boundary, false, || {
            assert!(prepared.load(Ordering::SeqCst));
            anyhow::bail!("withdrawn during asynchronous preflight")
        })
        .await;
        assert!(result.is_err());
        assert_eq!(journal.seller(&b).unwrap().unwrap().phase, Phase::Prepared);
        assert_eq!(node.adds.load(Ordering::SeqCst), 0);
        drive_with_creation_check(&journal, &b, &boundary, false, || Ok(()))
            .await
            .unwrap();
        assert_eq!(node.adds.load(Ordering::SeqCst), 1);
        drive_with_creation_check(&journal, &b, &boundary, false, || {
            panic!("recovery must not re-admit creation")
        })
        .await
        .unwrap();
        assert_eq!(node.adds.load(Ordering::SeqCst), 1);
    }

    struct LookupOnly<'a> {
        node: &'a Node,
        calls: AtomicUsize,
    }
    impl InvoiceNode for LookupOnly<'_> {
        async fn prepare_creation(&self) -> Result<()> {
            panic!("recovery prepared creation")
        }
        async fn add(&self, _: &Binding, _: &str) -> Result<()> {
            panic!("recovery added invoice")
        }
        async fn cancel(&self, _: &str) -> Result<()> {
            panic!("recovery canceled invoice")
        }
        async fn lookup(&self, hash: &str) -> Result<Option<Invoice>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.node.lookup(hash).await
        }
    }
    #[tokio::test]
    async fn read_only_recovery_never_dispatches_prepared_or_reissues_original() {
        let root = tempfile::tempdir().unwrap();
        let journal = Journal::open(root.path()).await.unwrap();
        let binding = rental_binding();
        let node = Node::new();
        let lookup = LookupOnly {
            node: &node,
            calls: AtomicUsize::new(0),
        };
        journal.prepare_seller(binding.clone()).unwrap();
        assert_eq!(
            recover_invoice(&journal, &binding, &lookup)
                .await
                .unwrap()
                .state,
            Phase::Prepared
        );
        assert_eq!(lookup.calls.load(Ordering::SeqCst), 0);
        drive(&journal, &binding, &node, false).await.unwrap();
        assert_eq!(node.adds.load(Ordering::SeqCst), 1);
        let mut cancel_requested = journal.seller(&binding).unwrap().unwrap();
        cancel_requested.phase = Phase::CancelRequested;
        journal.save_seller(&cancel_requested).unwrap();
        assert_eq!(
            recover_invoice(&journal, &binding, &lookup)
                .await
                .unwrap()
                .state,
            Phase::CancelRequested
        );
        {
            let mut invoice = node.invoice.lock().unwrap();
            let invoice = invoice.as_mut().unwrap();
            invoice.state = "SETTLED".into();
            invoice.paid_sats = Some(8);
            invoice.paid_msats = Some(8000);
        }
        assert_eq!(
            recover_invoice(&journal, &binding, &lookup)
                .await
                .unwrap()
                .state,
            Phase::Settled
        );
        let calls = lookup.calls.load(Ordering::SeqCst);
        assert_eq!(
            recover_invoice(&journal, &binding, &lookup)
                .await
                .unwrap()
                .state,
            Phase::Settled
        );
        assert_eq!(lookup.calls.load(Ordering::SeqCst), calls);
        assert_eq!(node.adds.load(Ordering::SeqCst), 1);
        assert!(recover_invoice(&journal, &rental_binding(), &lookup)
            .await
            .is_err());
        assert_eq!(lookup.calls.load(Ordering::SeqCst), calls);
    }

    #[test]
    fn legacy_binding_keeps_exact_wire_shape_and_timed_terms_roundtrip() {
        let original = binding();
        let wire = serde_json::to_value(&original).unwrap();
        assert!(wire.get("rental").is_none());
        assert_eq!(wire.as_object().unwrap().len(), 5);
        assert_eq!(serde_json::from_value::<Binding>(wire).unwrap(), original);
        let timed = rental_binding();
        timed.validate().unwrap();
        assert_eq!(
            serde_json::from_slice::<Binding>(&serde_json::to_vec(&timed).unwrap()).unwrap(),
            timed
        );
    }
    #[test]
    fn timed_binding_rejects_invalid_terms_and_permanent_file_namespace() {
        let original = rental_binding();
        let mut changed = original.clone();
        for content_id in ["file", "registered_", "registered_invalid"] {
            changed.content_id = content_id.into();
            assert!(changed.validate().is_err());
        }
        for duration in [0, 31_536_001, u64::MAX] {
            let mut changed = original.clone();
            changed.rental.as_mut().unwrap().viewing_seconds = duration;
            assert!(changed.validate().is_err());
        }
        let terms = original.rental.unwrap();
        assert!(RegisteredRentalTerms {
            version: 2,
            ..terms.clone()
        }
        .validate()
        .is_err());
        assert!(RegisteredRentalTerms {
            content_size: 0,
            ..terms.clone()
        }
        .validate()
        .is_err());
        for hash in ["b".repeat(63), "B".repeat(64), "z".repeat(64)] {
            assert!(RegisteredRentalTerms {
                content_sha256: hash.clone(),
                ..terms.clone()
            }
            .validate()
            .is_err());
            assert!(RegisteredRentalTerms {
                terms_sha256: hash,
                ..terms.clone()
            }
            .validate()
            .is_err());
        }
    }
    #[tokio::test]
    async fn retained_invoice_rejects_changed_or_removed_rental_terms() {
        let root = tempfile::tempdir().unwrap();
        let original = rental_binding();
        let journal = Journal::open(root.path()).await.unwrap();
        let saved = journal.prepare_seller(original.clone()).unwrap();
        drop(journal);
        let journal = Journal::open(root.path()).await.unwrap();
        assert_eq!(
            journal
                .prepare_seller(original.clone())
                .unwrap()
                .payment_hash,
            saved.payment_hash
        );
        let mut changed = original.clone();
        changed.rental.as_mut().unwrap().viewing_seconds += 1;
        assert!(journal.prepare_seller(changed).is_err());
        let mut changed = original.clone();
        changed.rental = None;
        assert!(journal.prepare_seller(changed).is_err());
        assert_eq!(
            journal.prepare_seller(original).unwrap().payment_hash,
            saved.payment_hash
        );
    }
    #[tokio::test]
    async fn timed_settlement_capability_survives_reply_loss_without_new_invoice() {
        let root = tempfile::tempdir().unwrap();
        let binding = rental_binding();
        let mut node = Node::new();
        node.settle_on_cancel = true;
        let journal = Journal::open(root.path()).await.unwrap();
        let prepared = journal.prepare_seller(binding.clone()).unwrap();
        let legacy_wire = serde_json::to_value(&prepared).unwrap();
        assert!(legacy_wire.get("rental_capability").is_none());
        let restored: SellerRecord = serde_json::from_value(legacy_wire).unwrap();
        assert!(restored.rental_capability.is_none());
        assert!(journal.rental_authority(&binding).is_err());
        drive(&journal, &binding, &node, false).await.unwrap();
        assert!(journal.rental_authority(&binding).is_err());
        let settled = drive(&journal, &binding, &node, true).await.unwrap();
        assert_eq!(settled.state, Phase::Settled);
        assert!(journal
            .retained_rental_authority(
                &binding.id,
                &binding.buyer_did,
                &binding.seller_did,
                &binding.content_id
            )
            .is_err());
        assert!(journal
            .seller(&binding)
            .unwrap()
            .unwrap()
            .rental_capability
            .is_none());
        let original = journal.rental_authority(&binding).unwrap();
        assert_eq!(original.binding, binding);
        assert_eq!(original.payment_hash, settled.payment_hash);
        assert_eq!(original.capability.len(), 64);
        assert!(serde_json::to_value(&settled)
            .unwrap()
            .get("rental_capability")
            .is_none());
        *node.invoice.lock().unwrap() = None;
        drop(journal);
        let journal = Journal::open(root.path()).await.unwrap();
        let recovered = journal.rental_authority(&binding).unwrap();
        assert_eq!(recovered.capability, original.capability);
        assert_eq!(recovered.payment_hash, original.payment_hash);
        let retained = journal
            .retained_rental_authority(
                &binding.id,
                &binding.buyer_did,
                &binding.seller_did,
                &binding.content_id,
            )
            .unwrap()
            .unwrap();
        assert_eq!(retained.capability, original.capability);
        assert!(journal
            .retained_rental_authority(
                &uuid::Uuid::new_v4().to_string(),
                &binding.buyer_did,
                &binding.seller_did,
                &binding.content_id
            )
            .unwrap()
            .is_none());
        assert_eq!(node.adds.load(Ordering::SeqCst), 1);
    }
    #[tokio::test]
    async fn unsettled_or_permanent_operations_cannot_issue_rental_capabilities() {
        let root = tempfile::tempdir().unwrap();
        let journal = Journal::open(root.path()).await.unwrap();
        for phase in [
            Phase::Prepared,
            Phase::Dispatched,
            Phase::Issued,
            Phase::CancelRequested,
            Phase::CanceledUnpaid,
        ] {
            let binding = rental_binding();
            let mut record = journal.prepare_seller(binding.clone()).unwrap();
            record.phase = phase;
            journal.save_seller(&record).unwrap();
            assert!(journal.rental_authority(&binding).is_err());
            assert!(journal
                .seller(&binding)
                .unwrap()
                .unwrap()
                .rental_capability
                .is_none());
        }
        let binding = binding();
        let mut record = journal.prepare_seller(binding.clone()).unwrap();
        record.phase = Phase::Settled;
        journal.save_seller(&record).unwrap();
        assert!(journal.rental_authority(&binding).is_err());
    }
    #[tokio::test]
    async fn damaged_retained_capability_is_not_silently_replaced() {
        let root = tempfile::tempdir().unwrap();
        let binding = rental_binding();
        let journal = Journal::open(root.path()).await.unwrap();
        let mut record = journal.prepare_seller(binding.clone()).unwrap();
        record.phase = Phase::Settled;
        record.rental_capability = Some("damaged".into());
        journal.save_seller(&record).unwrap();
        assert!(journal.rental_authority(&binding).is_err());
        let retained: SellerRecord = journal.read("seller", &binding.id).unwrap().unwrap();
        assert_eq!(retained.rental_capability.as_deref(), Some("damaged"));
    }
    #[tokio::test]
    async fn lost_add_reply_and_process_restart_recover_original_invoice_once() {
        let root = tempfile::tempdir().unwrap();
        let b = binding();
        let node = Node::new();
        let j = Journal::open(root.path()).await.unwrap();
        j.prepare_seller(b.clone()).unwrap();
        let first = drive(&j, &b, &node, false).await.unwrap();
        drop(j);
        let j = Journal::open(root.path()).await.unwrap();
        let second = drive(&j, &b, &node, false).await.unwrap();
        assert_eq!(first, second);
        assert_eq!(node.adds.load(Ordering::SeqCst), 1);
        assert_eq!(second.state, Phase::Issued);
    }
    #[tokio::test]
    async fn ambiguous_dispatch_missing_lookup_cannot_reissue_or_cancel_as_unpaid() {
        let root = tempfile::tempdir().unwrap();
        let b = binding();
        let node = Node::new();
        let j = Journal::open(root.path()).await.unwrap();
        let mut r = j.prepare_seller(b.clone()).unwrap();
        r.phase = Phase::Dispatched;
        j.save_seller(&r).unwrap();
        drop(j);
        let j = Journal::open(root.path()).await.unwrap();
        let unknown = drive(&j, &b, &node, true).await.unwrap();
        assert_eq!(unknown.state, Phase::CancelRequested);
        assert!(!unknown.can_switch_method);
        assert_eq!(node.adds.load(Ordering::SeqCst), 0);
        // Original delayed AddInvoice arrives after the first cancel lookup.
        node.add(&b, &r.preimage).await.unwrap_err();
        let resolved = drive(&j, &b, &node, true).await.unwrap();
        assert_eq!(resolved.state, Phase::CanceledUnpaid);
        assert!(resolved.can_switch_method);
        assert_eq!(node.adds.load(Ordering::SeqCst), 1);
    }
    #[tokio::test]
    async fn prepared_cancel_has_no_remote_creation_and_cannot_be_reopened() {
        let root = tempfile::tempdir().unwrap();
        let b = binding();
        let node = Node::new();
        let j = Journal::open(root.path()).await.unwrap();
        j.prepare_seller(b.clone()).unwrap();
        assert!(drive(&j, &b, &node, true).await.unwrap().can_switch_method);
        assert!(drive(&j, &b, &node, false).await.unwrap().can_switch_method);
        assert_eq!(node.adds.load(Ordering::SeqCst), 0);
    }
    #[tokio::test]
    async fn settlement_wins_lost_cancel_response_and_survives_missing_lnd_record() {
        let root = tempfile::tempdir().unwrap();
        let b = binding();
        let mut node = Node::new();
        node.settle_on_cancel = true;
        let j = Journal::open(root.path()).await.unwrap();
        j.prepare_seller(b.clone()).unwrap();
        drive(&j, &b, &node, false).await.unwrap();
        let paid = drive(&j, &b, &node, true).await.unwrap();
        assert_eq!(paid.state, Phase::Settled);
        assert!(!paid.can_switch_method);
        *node.invoice.lock().unwrap() = None;
        assert_eq!(drive(&j, &b, &node, true).await.unwrap(), paid);
    }
    #[tokio::test]
    async fn browser_loss_finds_original_buyer_operation_and_exposure_is_monotonic() {
        let root = tempfile::tempdir().unwrap();
        let b = binding();
        let j = Journal::open(root.path()).await.unwrap();
        let mut record = BuyerRecord {
            binding: b.clone(),
            seller_onion: "original.onion".into(),
            external_exposure: true,
            native_retired: false,
            native_replacement: None,
            native_dispatched: false,
            native_result: None,
            last: None,
        };
        j.save_buyer(&record).unwrap();
        drop(j);
        let j = Journal::open(root.path()).await.unwrap();
        assert_eq!(
            j.buyer_for(&b.buyer_did, &b.seller_did, &b.content_id)
                .unwrap()
                .unwrap()
                .binding,
            b
        );
        record.external_exposure = false;
        assert!(j.save_buyer(&record).is_err());
        let mut changed = b.clone();
        changed.price_sats += 1;
        j.prepare_seller(b).unwrap();
        assert!(j.prepare_seller(changed).is_err());
    }
    #[tokio::test]
    async fn checksum_damage_blocks_replacement() {
        let root = tempfile::tempdir().unwrap();
        let b = binding();
        let j = Journal::open(root.path()).await.unwrap();
        j.prepare_seller(b.clone()).unwrap();
        let p = j.path("seller", &b.id).unwrap();
        fs::write(p, b"{}").unwrap();
        assert!(j.prepare_seller(b).is_err());
    }
    #[tokio::test]
    async fn native_success_cannot_be_replaced_by_contradictory_canceled_status() {
        let root = tempfile::tempdir().unwrap();
        let b = binding();
        let j = Journal::open(root.path()).await.unwrap();
        let mut last = j.prepare_seller(b.clone()).unwrap().status();
        last.state = Phase::Issued;
        let mut record = BuyerRecord {
            binding: b.clone(),
            seller_onion: "original.onion".into(),
            external_exposure: false,
            native_retired: false,
            native_replacement: None,
            native_dispatched: true,
            native_result: Some("succeeded".into()),
            last: Some(last),
        };
        j.save_buyer(&record).unwrap();
        record.last.as_mut().unwrap().state = Phase::CanceledUnpaid;
        record.last.as_mut().unwrap().can_switch_method = true;
        assert!(j.save_buyer(&record).is_err());
        drop(j);
        let j = Journal::open(root.path()).await.unwrap();
        assert_eq!(
            j.buyer_for(&b.buyer_did, &b.seller_did, &b.content_id)
                .unwrap()
                .unwrap()
                .native_result
                .as_deref(),
            Some("succeeded")
        );
    }
    #[tokio::test]
    async fn retired_native_failure_stays_retired_and_cannot_later_expose_invoice() {
        let root = tempfile::tempdir().unwrap();
        let b = binding();
        let j = Journal::open(root.path()).await.unwrap();
        let mut record = BuyerRecord {
            binding: b.clone(),
            seller_onion: "original.onion".into(),
            external_exposure: false,
            native_retired: false,
            native_replacement: None,
            native_dispatched: true,
            native_result: Some("failed".into()),
            last: None,
        };
        j.save_buyer(&record).unwrap();
        record.native_retired = true;
        j.save_buyer(&record).unwrap();
        drop(j);
        let j = Journal::open(root.path()).await.unwrap();
        assert!(j
            .buyer_for(&b.buyer_did, &b.seller_did, &b.content_id)
            .unwrap()
            .is_none());
        assert!(j.buyer(&b.id).unwrap().unwrap().native_retired);
        record.external_exposure = true;
        assert!(j.save_buyer(&record).is_err());
        record.external_exposure = false;
        record.native_retired = false;
        assert!(j.save_buyer(&record).is_err());
    }
    #[tokio::test]
    async fn inconsistent_paid_units_cannot_create_settlement_or_cancellation() {
        let root = tempfile::tempdir().unwrap();
        let b = binding();
        let node = Node::new();
        let j = Journal::open(root.path()).await.unwrap();
        j.prepare_seller(b.clone()).unwrap();
        drive(&j, &b, &node, false).await.unwrap();
        {
            let mut held = node.invoice.lock().unwrap();
            let invoice = held.as_mut().unwrap();
            invoice.state = "SETTLED".into();
            invoice.paid_sats = Some(b.price_sats);
            invoice.paid_msats = Some(0);
        }
        let result = drive(&j, &b, &node, false).await.unwrap();
        assert_ne!(result.state, Phase::Settled);
        assert!(!result.can_switch_method);
        {
            let mut held = node.invoice.lock().unwrap();
            let invoice = held.as_mut().unwrap();
            invoice.state = "CANCELED".into();
            invoice.paid_sats = Some(0);
            invoice.paid_msats = Some(1);
        }
        assert!(!drive(&j, &b, &node, false).await.unwrap().can_switch_method);
    }
    #[tokio::test]
    async fn snapshot_commit_rechecks_changed_terms_and_unshare_before_invoice_exists() {
        use crate::content_server::{
            self as catalog, AccessControl, Availability, ContentCatalog, ContentItem,
        };
        let root = tempfile::tempdir().unwrap();
        let b = binding();
        let original = ContentItem {
            id: b.content_id.clone(),
            filename: "file.txt".into(),
            mime_type: "text/plain".into(),
            size_bytes: 4,
            description: String::new(),
            access: AccessControl::Paid {
                price_sats: b.price_sats,
                accepted: vec!["lightning".into()],
            },
            availability: Availability::AllPeers,
            added_at: String::new(),
        };
        let retained = RetainedFile {
            sha256: "ab".repeat(32),
            size: 4,
            filename: original.filename.clone(),
            mime_type: original.mime_type.clone(),
        };
        let j = Journal::open(root.path()).await.unwrap();
        let mut changed = original.clone();
        changed.access = AccessControl::Paid {
            price_sats: b.price_sats + 1,
            accepted: vec![],
        };
        catalog::save_catalog(
            root.path(),
            &ContentCatalog {
                items: vec![changed],
            },
        )
        .await
        .unwrap();
        assert!(catalog::publish_snapshot_invoice(
            root.path(),
            &original,
            &j,
            b.clone(),
            retained.clone()
        )
        .await
        .is_err());
        assert!(j.seller(&b).unwrap().is_none());
        catalog::save_catalog(root.path(), &ContentCatalog { items: vec![] })
            .await
            .unwrap();
        assert!(catalog::publish_snapshot_invoice(
            root.path(),
            &original,
            &j,
            b.clone(),
            retained.clone()
        )
        .await
        .is_err());
        assert!(j.seller(&b).unwrap().is_none());
        catalog::save_catalog(
            root.path(),
            &ContentCatalog {
                items: vec![original.clone()],
            },
        )
        .await
        .unwrap();
        let prepared = catalog::publish_snapshot_invoice(
            root.path(),
            &original,
            &j,
            b.clone(),
            retained.clone(),
        )
        .await
        .unwrap();
        assert_eq!(prepared.phase, Phase::Prepared);
        assert_eq!(prepared.source, Some(retained));
    }
    struct Native {
        prepares: AtomicUsize,
        executions: std::sync::Arc<AtomicUsize>,
        lookups: AtomicUsize,
        reject_preflight: std::sync::atomic::AtomicBool,
        lose_reply: bool,
    }
    struct PreparedNative {
        executions: std::sync::Arc<AtomicUsize>,
        hash: String,
        lose_reply: bool,
    }
    impl PreparedPayment for PreparedNative {
        async fn execute(self) -> Result<serde_json::Value> {
            self.executions.fetch_add(1, Ordering::SeqCst);
            anyhow::ensure!(!self.lose_reply, "Response lost after dispatch");
            Ok(serde_json::json!({"status":"succeeded","payment_hash":self.hash}))
        }
    }
    impl NativeInvoiceNode for Native {
        type Prepared = PreparedNative;
        async fn prepare(&self, _: &str, hash: &str, _: u64) -> Result<Self::Prepared> {
            self.prepares.fetch_add(1, Ordering::SeqCst);
            anyhow::ensure!(
                !self.reject_preflight.load(Ordering::SeqCst),
                "Wrong configured network before dispatch"
            );
            Ok(PreparedNative {
                executions: self.executions.clone(),
                hash: hash.into(),
                lose_reply: self.lose_reply,
            })
        }
        async fn lookup_payment(&self, hash: &str) -> Result<serde_json::Value> {
            self.lookups.fetch_add(1, Ordering::SeqCst);
            Ok(serde_json::json!({"status":"succeeded","payment_hash":hash}))
        }
    }
    impl Native {
        fn new(lose_reply: bool) -> Self {
            Self {
                prepares: AtomicUsize::new(0),
                executions: std::sync::Arc::new(AtomicUsize::new(0)),
                lookups: AtomicUsize::new(0),
                reject_preflight: std::sync::atomic::AtomicBool::new(false),
                lose_reply,
            }
        }
    }
    fn pristine_creation_buyer(b: &Binding) -> BuyerRecord {
        BuyerRecord {
            binding: b.clone(),
            seller_onion: "original.onion".into(),
            external_exposure: false,
            native_retired: false,
            native_replacement: None,
            native_dispatched: false,
            native_result: None,
            last: None,
        }
    }

    fn retain_prepared_creation_status(journal: &Journal, buyer: &mut BuyerRecord) {
        buyer.last = Some(Status {
            binding: buyer.binding.clone(),
            payment_hash: "ab".repeat(32),
            bolt11: None,
            state: Phase::Prepared,
            can_switch_method: false,
            source: None,
        });
        journal.save_buyer(buyer).unwrap();
    }

    #[tokio::test]
    async fn creation_dispatch_is_durable_separate_and_never_reset_by_preparation() {
        let root = tempfile::tempdir().unwrap();
        let b = rental_binding();
        let pristine = pristine_creation_buyer(&b);
        let info = serde_json::json!({"chains":[{"chain":"bitcoin","network":"regtest"}]});
        let journal = Journal::open(root.path()).await.unwrap();
        journal
            .prepare_buyer_rental_native_network(&pristine, &info)
            .unwrap();
        assert!(journal.admit_buyer_rental_creation(&b).is_err());
        let mut buyer = pristine.clone();
        retain_prepared_creation_status(&journal, &mut buyer);
        assert_eq!(
            journal.admit_buyer_rental_creation(&b).unwrap(),
            "ab".repeat(32)
        );
        drop(journal);
        let journal = Journal::open(root.path()).await.unwrap();
        journal
            .prepare_buyer_rental_native_network(&pristine, &info)
            .unwrap();
        let pin = journal
            .read::<BuyerRentalNetwork>("rental-network", &b.id)
            .unwrap()
            .unwrap();
        assert_eq!(pin.version, 3);
        assert!(pin.creation.unwrap().dispatched);
        assert_eq!(
            journal.admit_buyer_rental_creation(&b).unwrap(),
            "ab".repeat(32)
        );
        let buyer = journal.buyer(&b.id).unwrap().unwrap();
        assert!(!buyer.native_dispatched && !buyer.external_exposure);
        assert!(buyer.native_result.is_none());
        assert!(journal.buyer_rental_authority(&b).unwrap().is_none());
        assert_eq!(buyer.last.unwrap().state, Phase::Prepared);
    }

    #[tokio::test]
    async fn legacy_network_remains_recovery_only_without_creation_history_upgrade() {
        let root = tempfile::tempdir().unwrap();
        let b = rental_binding();
        let pristine = pristine_creation_buyer(&b);
        let info = serde_json::json!({"chains":[{"chain":"bitcoin","network":"regtest"}]});
        let journal = Journal::open(root.path()).await.unwrap();
        journal
            .prepare_buyer_rental_native_network(&pristine, &info)
            .unwrap();
        let mut buyer = pristine.clone();
        retain_prepared_creation_status(&journal, &mut buyer);
        let mut legacy = journal
            .read::<BuyerRentalNetwork>("rental-network", &b.id)
            .unwrap()
            .unwrap();
        legacy.version = 2;
        legacy.creation = None;
        journal.write("rental-network", &b.id, &legacy).unwrap();
        assert_eq!(
            journal.buyer_rental_currency(&b).unwrap(),
            Some(lightning_invoice::Currency::Regtest)
        );
        assert!(journal
            .admit_buyer_rental_creation(&b)
            .unwrap_err()
            .to_string()
            .contains("creation history unavailable"));
        assert!(journal
            .prepare_buyer_rental_native_network(&pristine, &info)
            .is_err());
        assert_eq!(
            journal
                .read::<BuyerRentalNetwork>("rental-network", &b.id)
                .unwrap()
                .unwrap()
                .version,
            2
        );
    }

    #[tokio::test]
    async fn creation_dispatch_refuses_missing_committed_and_changed_hash_history() {
        let root = tempfile::tempdir().unwrap();
        let b = rental_binding();
        let mut buyer = pristine_creation_buyer(&b);
        let info = serde_json::json!({"chains":[{"chain":"bitcoin","network":"regtest"}]});
        let journal = Journal::open(root.path()).await.unwrap();
        journal
            .prepare_buyer_rental_native_network(&buyer, &info)
            .unwrap();
        retain_prepared_creation_status(&journal, &mut buyer);
        journal.admit_buyer_rental_creation(&b).unwrap();
        let original_hash = buyer.last.as_ref().unwrap().payment_hash.clone();
        buyer.last.as_mut().unwrap().payment_hash = "cd".repeat(32);
        // Model checksum-valid but inconsistent retained records, not normal save.
        journal.write("buyer", &b.id, &buyer).unwrap();
        assert_eq!(
            journal.buyer_rental_currency(&b).unwrap_err().to_string(),
            "Committed original creation payment hash changed"
        );
        assert!(journal
            .admit_buyer_rental_creation(&b)
            .unwrap_err()
            .to_string()
            .contains("payment hash changed"));
        let mut pin = journal
            .read::<BuyerRentalNetwork>("rental-network", &b.id)
            .unwrap()
            .unwrap();
        let creation = pin.creation.as_ref().unwrap();
        assert!(creation.dispatched);
        assert_eq!(
            creation.prepared_payment_hash.as_deref(),
            Some(original_hash.as_str())
        );
        let unchanged = journal.buyer(&b.id).unwrap().unwrap();
        assert_eq!(
            unchanged.last.as_ref().unwrap().payment_hash,
            "cd".repeat(32)
        );
        assert!(!unchanged.native_dispatched && !unchanged.external_exposure);
        assert!(unchanged.native_result.is_none() && unchanged.native_replacement.is_none());
        pin.creation = None;
        journal.write("rental-network", &b.id, &pin).unwrap();
        assert!(journal.admit_buyer_rental_creation(&b).is_err());
    }

    #[tokio::test]
    async fn creation_admission_cannot_replace_native_payer_dispatch() {
        let root = tempfile::tempdir().unwrap();
        let b = rental_binding();
        let mut buyer = pristine_creation_buyer(&b);
        let info = serde_json::json!({"chains":[{"chain":"bitcoin","network":"regtest"}]});
        let journal = Journal::open(root.path()).await.unwrap();
        journal
            .prepare_buyer_rental_native_network(&buyer, &info)
            .unwrap();
        retain_prepared_creation_status(&journal, &mut buyer);
        buyer.native_dispatched = true;
        journal.save_buyer(&buyer).unwrap();
        assert!(journal.admit_buyer_rental_creation(&b).is_err());
        let pin = journal
            .read::<BuyerRentalNetwork>("rental-network", &b.id)
            .unwrap()
            .unwrap();
        assert!(!pin.creation.unwrap().dispatched);
        assert!(journal.buyer(&b.id).unwrap().unwrap().native_dispatched);
    }

    fn prepared_native_buyer(journal: &Journal, b: &Binding) -> BuyerRecord {
        let mut seller = journal
            .prepare_seller_source(
                b.clone(),
                Some(RetainedFile {
                    sha256: "ab".repeat(32),
                    size: 4,
                    filename: "file.txt".into(),
                    mime_type: "text/plain".into(),
                }),
            )
            .unwrap();
        seller.phase = Phase::Issued;
        seller.bolt11 = Some("ln-fixture".into());
        journal.save_seller(&seller).unwrap();
        let record = BuyerRecord {
            binding: b.clone(),
            seller_onion: "original.onion".into(),
            external_exposure: false,
            native_retired: false,
            native_replacement: None,
            native_dispatched: false,
            native_result: None,
            last: Some(seller.status()),
        };
        journal.save_buyer(&record).unwrap();
        record
    }
    fn settled_rental_buyer(journal: &Journal, b: &Binding) -> BuyerRecord {
        let mut buyer = prepared_native_buyer(journal, b);
        let status = buyer.last.as_mut().unwrap();
        status.state = Phase::Settled;
        status.source = None;
        journal.save_buyer(&buyer).unwrap();
        buyer
    }
    #[tokio::test]
    async fn buyer_rental_authority_recovers_without_exposing_or_replacing_secret() {
        let root = tempfile::tempdir().unwrap();
        let b = rental_binding();
        let journal = Journal::open(root.path()).await.unwrap();
        let buyer = settled_rental_buyer(&journal, &b);
        let hash = buyer.last.as_ref().unwrap().payment_hash.clone();
        let cap = "ef".repeat(32);
        assert!(journal.buyer_rental_authority(&b).unwrap().is_none());
        journal
            .retain_buyer_rental_authority(&b, &b.seller_did, &hash, &cap)
            .unwrap();
        journal
            .retain_buyer_rental_authority(&b, &b.seller_did, &hash, &cap)
            .unwrap();
        assert!(journal
            .retain_buyer_rental_authority(&b, &b.seller_did, &hash, &"ab".repeat(32))
            .is_err());
        assert!(!serde_json::to_string(&journal.buyer(&b.id).unwrap())
            .unwrap()
            .contains(&cap));
        assert!(!format!("{buyer:?}").contains(&cap));
        assert!(journal
            .buyer_for(&b.buyer_did, &b.seller_did, &b.content_id)
            .unwrap()
            .is_some());
        drop(journal);
        let journal = Journal::open(root.path()).await.unwrap();
        let saved = journal.buyer_rental_authority(&b).unwrap().unwrap();
        assert_eq!(saved.binding, b);
        assert_eq!(saved.payment_hash, hash);
        assert_eq!(saved.capability, cap);
        let mut changed = buyer.clone();
        changed.last.as_mut().unwrap().payment_hash = "cd".repeat(32);
        assert!(journal.save_buyer(&changed).is_err());
        changed.last = None;
        assert!(journal.save_buyer(&changed).is_err());
        let mut foreign = b.clone();
        foreign.buyer_did = b.seller_did.clone();
        assert!(journal.buyer_rental_authority(&foreign).is_err());
        assert_eq!(
            journal
                .buyer_rental_authority(&b)
                .unwrap()
                .unwrap()
                .capability,
            cap
        );
    }
    #[tokio::test]
    async fn buyer_rental_authority_refuses_unsettled_foreign_and_permanent_grants() {
        let root = tempfile::tempdir().unwrap();
        let journal = Journal::open(root.path()).await.unwrap();
        let b = rental_binding();
        let buyer = prepared_native_buyer(&journal, &b);
        let hash = buyer.last.as_ref().unwrap().payment_hash.clone();
        let cap = "ef".repeat(32);
        assert!(journal
            .retain_buyer_rental_authority(&b, &b.seller_did, &hash, &cap)
            .is_err());
        let mut changed_hash = buyer.clone();
        changed_hash.last.as_mut().unwrap().payment_hash = "cd".repeat(32);
        assert!(journal.save_buyer(&changed_hash).is_err());
        let mut buyer = buyer;
        buyer.last.as_mut().unwrap().state = Phase::Settled;
        buyer.last.as_mut().unwrap().source = None;
        journal.save_buyer(&buyer).unwrap();
        assert!(journal
            .retain_buyer_rental_authority(&b, &b.buyer_did, &hash, &cap)
            .is_err());
        assert!(journal
            .retain_buyer_rental_authority(&b, &b.seller_did, &"ab".repeat(32), &cap)
            .is_err());
        assert!(journal
            .retain_buyer_rental_authority(&b, &b.seller_did, &hash, "invalid")
            .is_err());
        let mut changed = b.clone();
        changed.rental.as_mut().unwrap().viewing_seconds += 1;
        assert!(journal
            .retain_buyer_rental_authority(&changed, &b.seller_did, &hash, &cap)
            .is_err());
        assert!(journal.buyer_rental_authority(&b).unwrap().is_none());
        let permanent = binding();
        let buyer = settled_rental_buyer(&journal, &permanent);
        assert!(journal
            .retain_buyer_rental_authority(
                &permanent,
                &permanent.seller_did,
                &buyer.last.unwrap().payment_hash,
                &cap
            )
            .is_err());
    }
    #[tokio::test]
    async fn corrupted_buyer_rental_authority_is_not_repaired_by_replacement() {
        let root = tempfile::tempdir().unwrap();
        let journal = Journal::open(root.path()).await.unwrap();
        let b = rental_binding();
        let buyer = settled_rental_buyer(&journal, &b);
        let hash = buyer.last.as_ref().unwrap().payment_hash.clone();
        let cap = "ef".repeat(32);
        journal
            .retain_buyer_rental_authority(&b, &b.seller_did, &hash, &cap)
            .unwrap();
        let mut saved: BuyerRentalAuthority = journal.read("rental-buyer", &b.id).unwrap().unwrap();
        saved.capability = "damaged".into();
        journal.write("rental-buyer", &b.id, &saved).unwrap();
        assert!(journal.buyer_rental_authority(&b).is_err());
        assert!(journal
            .retain_buyer_rental_authority(&b, &b.seller_did, &hash, &cap)
            .is_err());
        assert!(journal.save_buyer(&buyer).is_err());
        assert_eq!(
            journal
                .read::<BuyerRentalAuthority>("rental-buyer", &b.id)
                .unwrap()
                .unwrap()
                .capability,
            "damaged"
        );
    }
    #[tokio::test]
    async fn native_preflight_failure_can_retry_original_operation_before_single_dispatch() {
        let root = tempfile::tempdir().unwrap();
        let b = binding();
        let node = Native::new(false);
        let journal = Journal::open(root.path()).await.unwrap();
        prepared_native_buyer(&journal, &b);
        node.reject_preflight.store(true, Ordering::SeqCst);
        assert!(drive_native(root.path(), journal, &b.id, &node)
            .await
            .is_err());
        let journal = Journal::open(root.path()).await.unwrap();
        assert!(!journal.buyer(&b.id).unwrap().unwrap().native_dispatched);
        node.reject_preflight.store(false, Ordering::SeqCst);
        assert_eq!(
            drive_native(root.path(), journal, &b.id, &node)
                .await
                .unwrap()["status"],
            "succeeded"
        );
        let journal = Journal::open(root.path()).await.unwrap();
        assert_eq!(
            drive_native(root.path(), journal, &b.id, &node)
                .await
                .unwrap()["status"],
            "succeeded"
        );
        assert_eq!(node.prepares.load(Ordering::SeqCst), 2);
        assert_eq!(node.executions.load(Ordering::SeqCst), 1);
        assert_eq!(node.lookups.load(Ordering::SeqCst), 0);
    }
    #[tokio::test]
    async fn native_lost_reply_restarts_with_original_hash_lookup_and_never_dispatches_twice() {
        let root = tempfile::tempdir().unwrap();
        let b = binding();
        let node = Native::new(true);
        let journal = Journal::open(root.path()).await.unwrap();
        let original = prepared_native_buyer(&journal, &b);
        assert!(drive_native(root.path(), journal, &b.id, &node)
            .await
            .is_err());
        let journal = Journal::open(root.path()).await.unwrap();
        assert!(journal.buyer(&b.id).unwrap().unwrap().native_dispatched);
        let recovered = drive_native(root.path(), journal, &b.id, &node)
            .await
            .unwrap();
        assert_eq!(
            recovered["payment_hash"],
            original.last.unwrap().payment_hash
        );
        assert_eq!(recovered["status"], "succeeded");
        let journal = Journal::open(root.path()).await.unwrap();
        assert_eq!(
            journal
                .buyer(&b.id)
                .unwrap()
                .unwrap()
                .native_result
                .as_deref(),
            Some("succeeded")
        );
        drive_native(root.path(), journal, &b.id, &node)
            .await
            .unwrap();
        assert_eq!(node.prepares.load(Ordering::SeqCst), 1);
        assert_eq!(node.executions.load(Ordering::SeqCst), 1);
        assert_eq!(node.lookups.load(Ordering::SeqCst), 1);
    }
    #[tokio::test]
    async fn retired_invoice_rejects_delayed_native_callback_without_preflight_or_payment() {
        let root = tempfile::tempdir().unwrap();
        let b = binding();
        let node = Native::new(false);
        let journal = Journal::open(root.path()).await.unwrap();
        let mut original = prepared_native_buyer(&journal, &b);
        original.native_dispatched = true;
        original.native_result = Some("failed".into());
        original.native_retired = true;
        journal.save_buyer(&original).unwrap();
        assert!(drive_native(root.path(), journal, &b.id, &node)
            .await
            .is_err());
        assert_eq!(node.prepares.load(Ordering::SeqCst), 0);
        assert_eq!(node.executions.load(Ordering::SeqCst), 0);
        assert_eq!(node.lookups.load(Ordering::SeqCst), 0);
    }
    #[tokio::test]
    async fn explicit_retry_links_one_fresh_uuid_and_rejects_old_callbacks() {
        let root = tempfile::tempdir().unwrap();
        let b = binding();
        let node = Native::new(false);
        let j = Journal::open(root.path()).await.unwrap();
        let mut old = prepared_native_buyer(&j, &b);
        old.native_dispatched = true;
        old.native_result = Some("failed".into());
        j.save_buyer(&old).unwrap();
        let new = j.retry_native(&b.id).unwrap();
        assert_ne!(new.binding.id, b.id);
        assert!(!new.native_dispatched);
        assert!(!new.external_exposure);
        assert_eq!(j.retry_native(&b.id).unwrap().binding, new.binding);
        assert_eq!(
            j.buyer_for(&b.buyer_did, &b.seller_did, &b.content_id)
                .unwrap()
                .unwrap()
                .binding,
            new.binding
        );
        assert!(j.save_buyer(&old).is_err());
        assert!(drive_native(root.path(), j, &b.id, &node).await.is_err());
        assert_eq!(node.executions.load(Ordering::SeqCst), 0);
        let j = Journal::open(root.path()).await.unwrap();
        assert_eq!(
            j.buyer(&new.binding.id).unwrap().unwrap().binding,
            new.binding
        );
    }
    #[tokio::test]
    async fn interrupted_retry_retirement_blocks_other_rails_and_recovers_same_uuid() {
        let root = tempfile::tempdir().unwrap();
        let b = binding();
        let replacement = uuid::Uuid::new_v4().to_string();
        let j = Journal::open(root.path()).await.unwrap();
        let mut old = prepared_native_buyer(&j, &b);
        old.native_dispatched = true;
        old.native_result = Some("failed".into());
        old.native_retired = true;
        old.native_replacement = Some(replacement.clone());
        j.save_buyer(&old).unwrap();
        drop(j);
        let j = Journal::open(root.path()).await.unwrap();
        assert_eq!(
            j.buyer_for(&b.buyer_did, &b.seller_did, &b.content_id)
                .unwrap()
                .unwrap()
                .native_replacement,
            Some(replacement.clone())
        );
        old.last.as_mut().unwrap().state = Phase::CanceledUnpaid;
        old.last.as_mut().unwrap().can_switch_method = true;
        j.save_buyer(&old).unwrap();
        assert!(j
            .buyer_for(&b.buyer_did, &b.seller_did, &b.content_id)
            .unwrap()
            .is_some());
        assert_eq!(j.retry_native(&b.id).unwrap().binding.id, replacement);
        assert_eq!(j.retry_native(&b.id).unwrap().binding.id, replacement);
    }
    #[tokio::test]
    async fn explicit_retry_never_replaces_success_pending_or_externally_exposed_invoice() {
        for (outcome, exposed) in [
            (Some("succeeded"), false),
            (None, false),
            (Some("failed"), true),
        ] {
            let root = tempfile::tempdir().unwrap();
            let b = binding();
            let j = Journal::open(root.path()).await.unwrap();
            let mut old = prepared_native_buyer(&j, &b);
            old.native_dispatched = true;
            old.native_result = outcome.map(str::to_owned);
            old.external_exposure = exposed;
            j.save_buyer(&old).unwrap();
            assert!(j.retry_native(&b.id).is_err());
            assert!(!j.buyer(&b.id).unwrap().unwrap().native_retired);
        }
    }
    #[tokio::test]
    async fn unavailable_seller_preflight_preserves_prepared_operation_for_retry() {
        let root = tempfile::tempdir().unwrap();
        let b = binding();
        let node = Node::new();
        let j = Journal::open(root.path()).await.unwrap();
        let original = j.prepare_seller(b.clone()).unwrap();
        node.reject_preflight.store(true, Ordering::SeqCst);
        assert!(drive(&j, &b, &node, false).await.is_err());
        assert_eq!(j.seller(&b).unwrap().unwrap().phase, Phase::Prepared);
        assert_eq!(node.adds.load(Ordering::SeqCst), 0);
        node.reject_preflight.store(false, Ordering::SeqCst);
        assert_eq!(
            drive(&j, &b, &node, false).await.unwrap().payment_hash,
            original.payment_hash
        );
        assert_eq!(node.adds.load(Ordering::SeqCst), 1);
    }
}
