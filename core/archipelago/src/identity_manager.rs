//! Multi-identity manager: multiple Ed25519 identities with DID support.
//! Each identity has a keypair, display name, purpose tag, and DID:key.
//! Identities are stored as JSON files encrypted with the node's master key.

use anyhow::{Context, Result};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::fs;

use crate::identity::did_key_from_pubkey_hex;
use crate::remote_signer::{verify_remote_event, BunkerUri, RemoteSigner};
use nostr_sdk::ToBech32;

const IDENTITIES_DIR: &str = "identities";
const DEFAULT_MARKER: &str = ".default";
/// Held across the last duplicate check and the write of a linked identity,
/// so two links of the same signer cannot both pass the check.
static LINK_WRITE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// Kind of the throwaway event a signer signs to prove it holds the key at
/// link time (the NIP-98 HTTP-auth kind; it is never published).
const LINK_CHALLENGE_KIND: u16 = 27235;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum IdentityPurpose {
    Personal,
    Business,
    Anonymous,
}

impl std::fmt::Display for IdentityPurpose {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IdentityPurpose::Personal => write!(f, "personal"),
            IdentityPurpose::Business => write!(f, "business"),
            IdentityPurpose::Anonymous => write!(f, "anonymous"),
        }
    }
}

/// Where an identity's Nostr key comes from.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum IdentityOrigin {
    /// Derived from the node's BIP-39 seed.
    Seed,
    /// Generated at random on this node.
    #[default]
    Generated,
    /// Held by a remote NIP-46 signer; the node has no Nostr secret.
    Linked,
}

/// The public half of a linked signer, safe to show to clients.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LinkedSignerInfo {
    pub remote_signer_pubkey: String,
    pub relays: Vec<String>,
}

/// A remote NIP-46 signer that holds an identity's Nostr key. Stored in the
/// identity file; `client_secret_hex` is the node's key for talking to the
/// signer and never leaves the file.
#[derive(Clone, Serialize, Deserialize)]
pub struct LinkedSigner {
    /// The key requests are addressed to (from the bunker URI).
    pub remote_signer_pubkey: String,
    /// The identity's Nostr key, from `get_public_key`. NIP-46 lets it differ
    /// from `remote_signer_pubkey`.
    pub user_pubkey: String,
    pub relays: Vec<String>,
    pub client_secret_hex: String,
    /// The bunker URI's connection secret, re-sent with `connect` when a new
    /// session opens. `None` when the URI had none. Never leaves the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bunker_secret: Option<String>,
    pub linked_at: String,
}

impl std::fmt::Debug for LinkedSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkedSigner")
            .field("remote_signer_pubkey", &self.remote_signer_pubkey)
            .field("user_pubkey", &self.user_pubkey)
            .field("relays", &self.relays)
            .field("client_secret_hex", &"<redacted>")
            .field(
                "bunker_secret",
                &self.bunker_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("linked_at", &self.linked_at)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdentityRecord {
    pub id: String,
    pub name: String,
    pub purpose: IdentityPurpose,
    pub pubkey_hex: String,
    pub did: String,
    /// did:dht identifier (published to Mainline DHT for discoverability)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dht_did: Option<String>,
    pub created_at: String,
    /// Nostr secp256k1 public key in hex format
    pub nostr_pubkey: Option<String>,
    /// Nostr public key in bech32 npub format (NIP-19)
    pub nostr_npub: Option<String>,
    /// Nostr profile metadata (NIP-01 kind 0)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<IdentityProfile>,
    #[serde(default)]
    pub origin: IdentityOrigin,
    /// Set only for linked identities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signer: Option<LinkedSignerInfo>,
}

/// Nostr profile metadata fields (NIP-01 kind 0 + NIP-24 extra fields).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IdentityProfile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub website: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nip05: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lud16: Option<String>,
}

/// On-disk format for identity storage (includes secret key bytes).
#[derive(Serialize, Deserialize)]
struct IdentityFile {
    id: String,
    name: String,
    purpose: IdentityPurpose,
    secret_key: Vec<u8>,
    pubkey_hex: String,
    did: String,
    created_at: String,
    #[serde(default)]
    nostr_secret_hex: Option<String>,
    #[serde(default)]
    nostr_pubkey_hex: Option<String>,
    /// Nostr profile metadata
    #[serde(default)]
    profile: Option<IdentityProfile>,
    /// BIP-39 seed derivation index (if created from seed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    derivation_index: Option<u32>,
    /// Remote signer holding the Nostr key (linked identities only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    linked_signer: Option<LinkedSigner>,
}

pub struct IdentityManager {
    identities_dir: PathBuf,
}

/// Result of a multi-relay profile broadcast.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ProfilePublishOutcome {
    pub event_id: String,
    pub accepted: Vec<String>,
    pub rejected: Vec<(String, String)>,
}

/// Relay URL equality that tolerates minor normalization differences
/// (trailing slash, case). nostr-sdk canonicalises URLs internally and
/// we compare on the surface strings, so be liberal about what matches.
fn relay_url_matches(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.trim_end_matches('/').trim().to_ascii_lowercase();
    norm(a) == norm(b)
}

/// True when `record` is the node's own identity: the one whose ed25519 key
/// is the node key (`server_info.pubkey`). `identity.list` reports this as
/// `is_node`, and clients must never offer it as an app signer.
pub fn is_node_identity(record: &IdentityRecord, node_pubkey_hex: &str) -> bool {
    !node_pubkey_hex.is_empty() && record.pubkey_hex == node_pubkey_hex
}

/// True when the app identity picker hides `record`, mirroring
/// `NostrIdentityPicker.vue`'s filter exactly: the node identity
/// (`is_node`), any `node-*` id and any identity named "Node".
pub(crate) fn is_hidden_from_app_signer(record: &IdentityRecord, node_pubkey_hex: &str) -> bool {
    // Match ECMAScript trim exactly: Rust includes U+0085 and excludes U+FEFF.
    let trim_js = |value: &str| value.trim_matches(is_js_whitespace).to_lowercase();
    is_node_identity(record, node_pubkey_hex)
        || trim_js(&record.id).starts_with("node-")
        || trim_js(&record.name) == "node"
}

fn is_js_whitespace(c: char) -> bool {
    matches!(c, '\u{0009}'..='\u{000D}' | '\u{0020}' | '\u{00A0}' | '\u{1680}'
        | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}'
        | '\u{205F}' | '\u{3000}' | '\u{FEFF}')
}

impl IdentityManager {
    pub async fn new(data_dir: &Path) -> Result<Self> {
        let identities_dir = data_dir.join(IDENTITIES_DIR);
        fs::create_dir_all(&identities_dir)
            .await
            .context("Failed to create identities directory")?;
        Ok(Self { identities_dir })
    }

    /// List all identities (without secret keys).
    pub async fn list(&self) -> Result<(Vec<IdentityRecord>, Option<String>)> {
        let default_id = self.get_default_id().await;
        let mut identities = Vec::new();

        let mut entries = fs::read_dir(&self.identities_dir)
            .await
            .context("Failed to read identities directory")?;

        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            match self.load_record(&path).await {
                Ok(record) => identities.push(record),
                Err(e) => {
                    tracing::warn!("Skipping corrupt identity file {:?}: {}", path, e);
                }
            }
        }

        identities.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        Ok((identities, default_id))
    }

    /// Nostr public keys of the identities an app may sign with through the
    /// NIP-07 bridge, as sorted, de-duplicated, comma-joined lowercase hex.
    ///
    /// Leaves out what the identity picker hides (`is_hidden_from_app_signer`)
    /// and identities without a Nostr key (they cannot sign). Empty when no
    /// identity qualifies.
    pub async fn app_signable_nostr_pubkeys(&self, node_pubkey_hex: &str) -> Result<String> {
        let (identities, _) = self.list().await?;
        let mut pubkeys: Vec<String> = identities
            .iter()
            .filter(|r| !is_hidden_from_app_signer(r, node_pubkey_hex))
            .filter_map(|r| r.nostr_pubkey.as_deref())
            .map(|key| {
                anyhow::ensure!(key.len() == 64, "invalid app owner Nostr public key");
                nostr_sdk::PublicKey::from_hex(key)
                    .map(|key| key.to_hex())
                    .context("invalid app owner Nostr public key")
            })
            .collect::<Result<Vec<_>>>()?;
        pubkeys.sort();
        pubkeys.dedup();
        Ok(pubkeys.join(","))
    }

    /// Import a business key without modifying any existing identity or default.
    pub async fn import_nostr(
        &self,
        name: String,
        nsec: &str,
        expected_npub: &str,
    ) -> Result<IdentityRecord> {
        anyhow::ensure!(
            !name.trim().is_empty() && name.len() <= 100,
            "Invalid identity name"
        );
        anyhow::ensure!(
            nsec.starts_with("nsec1") && nsec.len() == 63,
            "Enter a plain nsec owner key"
        );
        let secret =
            nostr_sdk::SecretKey::parse(nsec).map_err(|_| anyhow::anyhow!("Invalid owner key"))?;
        let keys = nostr_sdk::Keys::new(secret);
        let nostr_pubkey = keys.public_key().to_hex();
        anyhow::ensure!(
            keys.public_key().to_bech32()? == expected_npub,
            "Owner key does not match this website"
        );

        // Serializes imports only; mature creation/signing paths are untouched.
        static IMPORT_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _guard = IMPORT_LOCK.lock().await;
        let (existing, _) = self.list().await?;
        if let Some(record) = existing.into_iter().find(|record| {
            record.purpose == IdentityPurpose::Business
                && record.nostr_pubkey.as_deref() == Some(nostr_pubkey.as_str())
        }) {
            return Ok(record);
        }

        let signing_key = SigningKey::generate(&mut OsRng);
        let pubkey_hex = hex::encode(signing_key.verifying_key().as_bytes());
        let id = uuid::Uuid::new_v4().to_string();
        let record = IdentityFile {
            id: id.clone(),
            name,
            purpose: IdentityPurpose::Business,
            secret_key: signing_key.to_bytes().to_vec(),
            did: did_key_from_pubkey_hex(&pubkey_hex)?,
            profile: Some(IdentityProfile {
                picture: Some(crate::avatar::identicon(&pubkey_hex)),
                ..Default::default()
            }),
            pubkey_hex,
            created_at: chrono::Utc::now().to_rfc3339(),
            nostr_secret_hex: Some(keys.secret_key().display_secret().to_string()),
            nostr_pubkey_hex: Some(nostr_pubkey),
            derivation_index: None,
            linked_signer: None,
        };
        let encoded = serde_json::to_vec_pretty(&record)?;
        // Hidden staging file is never visible as an incomplete identity to readers.
        let staging = self.identities_dir.join(format!(".import-{id}.tmp"));
        let destination = self.identities_dir.join(format!("{id}.json"));
        let write_result: Result<()> = async {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            options.mode(0o600);
            let mut file = options.open(&staging).await?;
            tokio::io::AsyncWriteExt::write_all(&mut file, &encoded).await?;
            tokio::io::AsyncWriteExt::flush(&mut file).await?;
            file.sync_all().await?;
            // Atomic publication, and unlike rename this cannot replace a file.
            fs::hard_link(&staging, &destination).await?;
            Ok(())
        }
        .await;
        let _ = fs::remove_file(&staging).await;
        write_result.context("Could not save imported identity")?;
        self.get(&id).await
    }

    /// Create a new identity.
    pub async fn create(&self, name: String, purpose: IdentityPurpose) -> Result<IdentityRecord> {
        let signing_key = SigningKey::generate(&mut OsRng);
        let pubkey_hex = hex::encode(signing_key.verifying_key().as_bytes());
        let did = did_key_from_pubkey_hex(&pubkey_hex)?;
        let id = uuid::Uuid::new_v4().to_string();
        let created_at = chrono::Utc::now().to_rfc3339();

        // Every new identity gets a deterministic default avatar derived from
        // its pubkey. Non-seed identities aren't the master node, so they use
        // the 5×5 identicon (never the hexagonal node silhouette).
        let default_profile = IdentityProfile {
            picture: Some(crate::avatar::identicon(&pubkey_hex)),
            ..Default::default()
        };

        let identity_file = IdentityFile {
            id: id.clone(),
            name: name.clone(),
            purpose: purpose.clone(),
            secret_key: signing_key.to_bytes().to_vec(),
            pubkey_hex: pubkey_hex.clone(),
            did: did.clone(),
            created_at: created_at.clone(),
            nostr_secret_hex: None,
            nostr_pubkey_hex: None,
            profile: Some(default_profile),
            derivation_index: None,
            linked_signer: None,
        };

        let file_path = self.identities_dir.join(format!("{}.json", id));
        let json =
            serde_json::to_string_pretty(&identity_file).context("Failed to serialize identity")?;
        fs::write(&file_path, json.as_bytes())
            .await
            .context("Failed to write identity file")?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&file_path, std::fs::Permissions::from_mode(0o600))
                .await
                .context("Failed to set identity file permissions")?;
        }

        // If this is the first identity, make it the default
        let (existing, _) = self.list().await?;
        if existing.len() <= 1 {
            self.set_default(&id).await?;
        }

        // Auto-generate Nostr keypair so every identity has both key types (legacy path)
        let _ = self.create_nostr_key(&id).await;

        // Re-read to pick up the Nostr keys
        let record = self.get(&id).await?;

        tracing::info!("Created identity '{}' ({})", name, purpose);

        Ok(record)
    }

    /// Mirror an existing Ed25519 signing key as a manager-level identity.
    ///
    /// Used at boot to expose the node's own seed-derived key (the one that
    /// backs `server_info.pubkey` and peer-to-peer connections) as an
    /// entry in the Identities page, so all three surfaces — DID Status,
    /// "Node" entry on Identities, and peer-connect DID — resolve to the
    /// same DID. The id is deterministic (`node-<pubkey16>`), so repeated
    /// calls on the same key are idempotent: if the file already exists
    /// we return the existing record untouched.
    pub async fn create_from_signing_key(
        &self,
        name: String,
        purpose: IdentityPurpose,
        signing_key: SigningKey,
    ) -> Result<IdentityRecord> {
        let pubkey_hex = hex::encode(signing_key.verifying_key().as_bytes());
        let did = did_key_from_pubkey_hex(&pubkey_hex)?;
        let id = format!("node-{}", &pubkey_hex[..16]);

        // Idempotent: if we already mirrored this key, just return it.
        let file_path = self.identities_dir.join(format!("{}.json", id));
        if file_path.exists() {
            return self.get(&id).await;
        }

        let created_at = chrono::Utc::now().to_rfc3339();
        // Mark as the node (master) identity so it gets the hex SVG.
        let default_profile = IdentityProfile {
            picture: Some(crate::avatar::default_picture(&pubkey_hex, true)),
            ..Default::default()
        };

        let identity_file = IdentityFile {
            id: id.clone(),
            name: name.clone(),
            purpose: purpose.clone(),
            secret_key: signing_key.to_bytes().to_vec(),
            pubkey_hex: pubkey_hex.clone(),
            did: did.clone(),
            created_at,
            nostr_secret_hex: None,
            nostr_pubkey_hex: None,
            profile: Some(default_profile),
            derivation_index: Some(0),
            linked_signer: None,
        };

        let json =
            serde_json::to_string_pretty(&identity_file).context("Failed to serialize identity")?;
        fs::write(&file_path, json.as_bytes())
            .await
            .context("Failed to write identity file")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&file_path, std::fs::Permissions::from_mode(0o600))
                .await
                .context("Failed to set identity file permissions")?;
        }

        // First identity becomes the default.
        let (existing, _) = self.list().await?;
        if existing.len() <= 1 {
            self.set_default(&id).await?;
        }

        tracing::info!(
            "Mirrored node signing key as Node identity '{}' ({})",
            name,
            purpose
        );

        self.get(&id).await
    }

    /// Create a new identity with keys derived from a BIP-39 master seed.
    /// The derivation index is auto-incremented and persisted.
    pub async fn create_from_seed(
        &self,
        name: String,
        purpose: IdentityPurpose,
        seed: &crate::seed::MasterSeed,
        data_dir: &std::path::Path,
    ) -> Result<IdentityRecord> {
        let index = crate::seed::load_identity_index(data_dir).await?;

        let signing_key = crate::seed::derive_identity_ed25519(seed, index)?;
        let pubkey_hex = hex::encode(signing_key.verifying_key().as_bytes());
        let did = did_key_from_pubkey_hex(&pubkey_hex)?;
        let id = uuid::Uuid::new_v4().to_string();
        let created_at = chrono::Utc::now().to_rfc3339();

        // Derive Nostr key from the same seed via BIP-32.
        let nostr_keys = crate::seed::derive_nostr_identity_key(seed, index)?;
        let nostr_secret_hex = nostr_keys.secret_key().display_secret().to_string();
        let nostr_pubkey_hex = nostr_keys.public_key().to_hex();

        // Derivation index 0 is the primary seed-derived identity — the
        // "master" node identity — and gets the distinctive hexagonal SVG.
        // Later indices get the standard identicon.
        let default_profile = IdentityProfile {
            picture: Some(crate::avatar::default_picture(&pubkey_hex, index == 0)),
            ..Default::default()
        };

        let identity_file = IdentityFile {
            id: id.clone(),
            name: name.clone(),
            purpose: purpose.clone(),
            secret_key: signing_key.to_bytes().to_vec(),
            pubkey_hex: pubkey_hex.clone(),
            did: did.clone(),
            created_at: created_at.clone(),
            nostr_secret_hex: Some(nostr_secret_hex),
            nostr_pubkey_hex: Some(nostr_pubkey_hex),
            profile: Some(default_profile),
            derivation_index: Some(index),
            linked_signer: None,
        };

        let file_path = self.identities_dir.join(format!("{}.json", id));
        let json =
            serde_json::to_string_pretty(&identity_file).context("Failed to serialize identity")?;
        fs::write(&file_path, json.as_bytes())
            .await
            .context("Failed to write identity file")?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&file_path, std::fs::Permissions::from_mode(0o600))
                .await
                .context("Failed to set identity file permissions")?;
        }

        // Increment the derivation index for next identity.
        crate::seed::save_identity_index(data_dir, index + 1).await?;

        // If first identity, make it the default.
        let (existing, _) = self.list().await?;
        if existing.len() <= 1 {
            self.set_default(&id).await?;
        }

        let record = self.get(&id).await?;
        tracing::info!(
            "Created seed-derived identity '{}' ({}) at index {}",
            name,
            purpose,
            index
        );

        Ok(record)
    }

    /// Create an identity whose Nostr key lives in a remote NIP-46 signer.
    ///
    /// `signer` must already be connected as `client_keys` (see
    /// `NostrConnectSigner::connect`); `uri` names the signer, its relays and
    /// the connection secret to keep for later sessions (`None` if there was
    /// none). The key is checked with [`Self::prove_link_candidate`]. The
    /// identity gets its own fresh Ed25519 key, so its DID works as for any
    /// other identity; only the Nostr key is remote.
    pub async fn create_linked(
        &self,
        name: String,
        purpose: IdentityPurpose,
        uri: &BunkerUri,
        client_keys: &nostr_sdk::Keys,
        signer: &dyn RemoteSigner,
        node_nostr_pubkey: Option<&str>,
    ) -> Result<IdentityRecord> {
        let user_pubkey = self.prove_link_candidate(signer, node_nostr_pubkey).await?;
        // The proof can take a minute (a person approving on the device), so
        // check again under the lock before writing.
        let _link_write = LINK_WRITE.lock().await;
        self.ensure_new_nostr_key(&user_pubkey.to_hex(), node_nostr_pubkey)
            .await?;

        let signing_key = SigningKey::generate(&mut OsRng);
        let pubkey_hex = hex::encode(signing_key.verifying_key().as_bytes());
        let did = did_key_from_pubkey_hex(&pubkey_hex)?;
        let id = uuid::Uuid::new_v4().to_string();
        let created_at = chrono::Utc::now().to_rfc3339();
        let default_profile = IdentityProfile {
            picture: Some(crate::avatar::identicon(&pubkey_hex)),
            ..Default::default()
        };

        let identity_file = IdentityFile {
            id: id.clone(),
            name: name.clone(),
            purpose: purpose.clone(),
            secret_key: signing_key.to_bytes().to_vec(),
            pubkey_hex,
            did,
            created_at: created_at.clone(),
            nostr_secret_hex: None,
            nostr_pubkey_hex: Some(user_pubkey.to_hex()),
            profile: Some(default_profile),
            derivation_index: None,
            linked_signer: Some(LinkedSigner {
                remote_signer_pubkey: uri.remote_signer_pubkey.to_hex(),
                user_pubkey: user_pubkey.to_hex(),
                relays: uri.relays.iter().map(|r| r.to_string()).collect(),
                client_secret_hex: client_keys.secret_key().to_secret_hex(),
                bunker_secret: uri.secret.clone(),
                linked_at: created_at,
            }),
        };

        let file_path = self.identities_dir.join(format!("{}.json", id));
        let json =
            serde_json::to_string_pretty(&identity_file).context("Failed to serialize identity")?;
        fs::write(&file_path, json.as_bytes())
            .await
            .context("Failed to write identity file")?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&file_path, std::fs::Permissions::from_mode(0o600))
                .await
                .context("Failed to set identity file permissions")?;
        }

        // If this is the first identity, make it the default
        let (existing, _) = self.list().await?;
        if existing.len() <= 1 {
            self.set_default(&id).await?;
        }

        tracing::info!(
            "Linked identity '{}' ({}) to a remote signer",
            name,
            purpose
        );

        self.get(&id).await
    }

    /// Refuse `user_pubkey_hex` if the node already has it: the node discovery
    /// key `node_nostr_pubkey` or any identity's Nostr key.
    async fn ensure_new_nostr_key(
        &self,
        user_pubkey_hex: &str,
        node_nostr_pubkey: Option<&str>,
    ) -> Result<()> {
        if node_nostr_pubkey.is_some_and(|pk| pk.eq_ignore_ascii_case(user_pubkey_hex)) {
            anyhow::bail!("linked signer's key is this node's own Nostr key");
        }
        let (existing, _) = self.list().await?;
        if let Some(other) = existing.iter().find(|r| {
            r.nostr_pubkey
                .as_deref()
                .is_some_and(|pk| pk.eq_ignore_ascii_case(user_pubkey_hex))
        }) {
            anyhow::bail!(
                "linked signer's key already belongs to identity '{}'",
                other.name
            );
        }
        Ok(())
    }

    /// Ask a connected remote signer for the user's key, refuse a key the
    /// node already has (any identity's, or the node discovery key
    /// `node_nostr_pubkey`), then have it sign a throwaway challenge to prove
    /// it holds that key. Returns the proven key. Shared by every way of
    /// linking a signer.
    pub async fn prove_link_candidate(
        &self,
        signer: &dyn RemoteSigner,
        node_nostr_pubkey: Option<&str>,
    ) -> Result<nostr_sdk::PublicKey> {
        let user_pubkey = signer.get_public_key().await?;
        // Check before the challenge, so a refused link costs no prompt.
        self.ensure_new_nostr_key(&user_pubkey.to_hex(), node_nostr_pubkey)
            .await?;

        let mut nonce = [0u8; 16];
        rand::RngCore::fill_bytes(&mut OsRng, &mut nonce);
        let nonce = hex::encode(nonce);
        let challenge = nostr_sdk::UnsignedEvent::new(
            user_pubkey,
            nostr_sdk::Timestamp::now(),
            nostr_sdk::Kind::from(LINK_CHALLENGE_KIND),
            [nostr_sdk::Tag::parse(["challenge", nonce.as_str()])?],
            format!("archipelago link {}", nonce),
        );
        let signed = signer.sign_event(challenge.clone()).await?;
        verify_remote_event(&user_pubkey, &challenge, &signed)?;
        Ok(user_pubkey)
    }

    /// Get a single identity by ID (without secret key).
    pub async fn get(&self, id: &str) -> Result<IdentityRecord> {
        let file_path = self.identities_dir.join(format!("{}.json", id));
        if !file_path.exists() {
            return Err(anyhow::anyhow!("Identity not found: {}", id));
        }
        self.load_record(&file_path).await
    }

    /// Delete an identity.
    pub async fn delete(&self, id: &str) -> Result<()> {
        let file_path = self.identities_dir.join(format!("{}.json", id));
        if !file_path.exists() {
            return Err(anyhow::anyhow!("Identity not found: {}", id));
        }

        fs::remove_file(&file_path)
            .await
            .context("Failed to delete identity file")?;

        // If this was the default, clear the marker
        if let Some(default_id) = self.get_default_id().await {
            if default_id == id {
                let marker = self.identities_dir.join(DEFAULT_MARKER);
                let _ = fs::remove_file(marker).await;

                // Set a new default if other identities exist
                let (remaining, _) = self.list().await?;
                if let Some(first) = remaining.first() {
                    self.set_default(&first.id).await?;
                }
            }
        }

        tracing::info!("Deleted identity {}", id);
        Ok(())
    }

    /// Set the default identity.
    pub async fn set_default(&self, id: &str) -> Result<()> {
        // Verify it exists
        let file_path = self.identities_dir.join(format!("{}.json", id));
        if !file_path.exists() {
            return Err(anyhow::anyhow!("Identity not found: {}", id));
        }

        let marker = self.identities_dir.join(DEFAULT_MARKER);
        fs::write(&marker, id.as_bytes())
            .await
            .context("Failed to write default identity marker")?;
        Ok(())
    }

    /// Get the Ed25519 signing key for an identity (for DHT publication).
    pub async fn get_signing_key(&self, id: &str) -> Result<SigningKey> {
        self.load_signing_key(id).await
    }

    /// Sign data with a specific identity.
    pub async fn sign(&self, id: &str, data: &[u8]) -> Result<String> {
        let signing_key = self.load_signing_key(id).await?;
        Ok(hex::encode(signing_key.sign(data).to_bytes()))
    }

    /// Verify a signature against a DID's public key.
    /// Works for any valid did:key (not just local identities).
    pub async fn verify(&self, did: &str, data: &[u8], sig_hex: &str) -> Result<bool> {
        // Extract pubkey from did:key directly — no local lookup needed
        let pubkey_bytes = pubkey_bytes_from_did_key(did)?;
        let verifying_key = VerifyingKey::from_bytes(
            pubkey_bytes
                .as_slice()
                .try_into()
                .map_err(|_| anyhow::anyhow!("Invalid pubkey length"))?,
        )?;
        let sig_bytes = hex::decode(sig_hex).context("Invalid signature hex")?;
        let sig = Signature::from_bytes(
            sig_bytes
                .as_slice()
                .try_into()
                .map_err(|_| anyhow::anyhow!("Invalid signature length"))?,
        );
        Ok(verifying_key.verify(data, &sig).is_ok())
    }

    /// Create a Nostr keypair for an identity.
    pub async fn create_nostr_key(&self, id: &str) -> Result<String> {
        let file_path = self.identities_dir.join(format!("{}.json", id));
        if !file_path.exists() {
            return Err(anyhow::anyhow!("Identity not found: {}", id));
        }
        let data = fs::read(&file_path)
            .await
            .context("Failed to read identity file")?;
        let mut file: IdentityFile =
            serde_json::from_slice(&data).context("Failed to parse identity file")?;

        if file.nostr_secret_hex.is_some() {
            return Err(anyhow::anyhow!(
                "Nostr key already exists for this identity"
            ));
        }

        let keys = nostr_sdk::Keys::generate();
        let secret_hex = keys.secret_key().display_secret().to_string();
        let pubkey_hex = keys.public_key().to_hex();
        let npub = keys.public_key().to_bech32().unwrap_or_default();

        file.nostr_secret_hex = Some(secret_hex);
        file.nostr_pubkey_hex = Some(pubkey_hex.clone());

        let json = serde_json::to_string_pretty(&file).context("Failed to serialize identity")?;
        fs::write(&file_path, json.as_bytes())
            .await
            .context("Failed to write identity file")?;

        tracing::info!(
            "Created Nostr key for identity {} (npub: {})",
            id,
            &npub[..20.min(npub.len())]
        );
        Ok(pubkey_hex)
    }

    /// Sign a Nostr event (NIP-01) with an identity's Nostr key.
    /// Returns the signature hex string.
    pub async fn nostr_sign(&self, id: &str, event_hash_hex: &str) -> Result<String> {
        let file_path = self.identities_dir.join(format!("{}.json", id));
        if !file_path.exists() {
            return Err(anyhow::anyhow!("Identity not found: {}", id));
        }
        let data = fs::read(&file_path)
            .await
            .context("Failed to read identity file")?;
        let file: IdentityFile =
            serde_json::from_slice(&data).context("Failed to parse identity file")?;

        let secret_hex = file
            .nostr_secret_hex
            .ok_or_else(|| anyhow::anyhow!("No Nostr key for this identity"))?;
        let keys = nostr_sdk::Keys::parse(&secret_hex).context("Invalid Nostr secret key")?;

        let hash_bytes = hex::decode(event_hash_hex).context("Invalid event hash hex")?;
        if hash_bytes.len() != 32 {
            return Err(anyhow::anyhow!("Event hash must be 32 bytes"));
        }

        let message = nostr_sdk::secp256k1::Message::from_digest(
            hash_bytes
                .try_into()
                .map_err(|_| anyhow::anyhow!("Invalid hash length"))?,
        );
        let sig = keys.sign_schnorr(&message);
        Ok(sig.to_string())
    }

    /// Load the Nostr secret key for an identity, returning the parsed Keys.
    async fn load_nostr_keys(&self, id: &str) -> Result<nostr_sdk::Keys> {
        let file_path = self.identities_dir.join(format!("{}.json", id));
        if !file_path.exists() {
            return Err(anyhow::anyhow!("Identity not found: {}", id));
        }
        let data = fs::read(&file_path)
            .await
            .context("Failed to read identity file")?;
        let file: IdentityFile =
            serde_json::from_slice(&data).context("Failed to parse identity file")?;
        let secret_hex = file
            .nostr_secret_hex
            .ok_or_else(|| anyhow::anyhow!("No Nostr key for this identity"))?;
        nostr_sdk::Keys::parse(&secret_hex).context("Invalid Nostr secret key")
    }

    /// NIP-04 encrypt plaintext for a peer pubkey.
    pub async fn nostr_encrypt_nip04(
        &self,
        id: &str,
        peer_pubkey_hex: &str,
        plaintext: &str,
    ) -> Result<String> {
        let keys = self.load_nostr_keys(id).await?;
        let peer_pk =
            nostr_sdk::PublicKey::from_hex(peer_pubkey_hex).context("Invalid peer pubkey hex")?;
        nostr_sdk::nips::nip04::encrypt(keys.secret_key(), &peer_pk, plaintext)
            .context("NIP-04 encryption failed")
    }

    /// NIP-04 decrypt ciphertext from a peer pubkey.
    pub async fn nostr_decrypt_nip04(
        &self,
        id: &str,
        peer_pubkey_hex: &str,
        ciphertext: &str,
    ) -> Result<String> {
        let keys = self.load_nostr_keys(id).await?;
        let peer_pk =
            nostr_sdk::PublicKey::from_hex(peer_pubkey_hex).context("Invalid peer pubkey hex")?;
        nostr_sdk::nips::nip04::decrypt(keys.secret_key(), &peer_pk, ciphertext)
            .context("NIP-04 decryption failed")
    }

    /// NIP-44 encrypt plaintext for a peer pubkey.
    pub async fn nostr_encrypt_nip44(
        &self,
        id: &str,
        peer_pubkey_hex: &str,
        plaintext: &str,
    ) -> Result<String> {
        let keys = self.load_nostr_keys(id).await?;
        let peer_pk =
            nostr_sdk::PublicKey::from_hex(peer_pubkey_hex).context("Invalid peer pubkey hex")?;
        nostr_sdk::nips::nip44::encrypt(
            keys.secret_key(),
            &peer_pk,
            plaintext,
            nostr_sdk::nips::nip44::Version::V2,
        )
        .context("NIP-44 encryption failed")
    }

    /// NIP-44 decrypt ciphertext from a peer pubkey.
    pub async fn nostr_decrypt_nip44(
        &self,
        id: &str,
        peer_pubkey_hex: &str,
        ciphertext: &str,
    ) -> Result<String> {
        let keys = self.load_nostr_keys(id).await?;
        let peer_pk =
            nostr_sdk::PublicKey::from_hex(peer_pubkey_hex).context("Invalid peer pubkey hex")?;
        nostr_sdk::nips::nip44::decrypt(keys.secret_key(), &peer_pk, ciphertext)
            .context("NIP-44 decryption failed")
    }

    /// Update the profile metadata for an identity.
    pub async fn update_profile(&self, id: &str, profile: IdentityProfile) -> Result<()> {
        let file_path = self.identities_dir.join(format!("{}.json", id));
        if !file_path.exists() {
            return Err(anyhow::anyhow!("Identity not found: {}", id));
        }
        let data = fs::read(&file_path)
            .await
            .context("Failed to read identity file")?;
        let mut file: IdentityFile =
            serde_json::from_slice(&data).context("Failed to parse identity file")?;
        file.profile = Some(profile);
        let json = serde_json::to_string_pretty(&file).context("Failed to serialize identity")?;
        fs::write(&file_path, json.as_bytes())
            .await
            .context("Failed to write identity file")?;
        Ok(())
    }

    /// Publish kind 0 (metadata) event to one or more Nostr relays.
    ///
    /// Connects all relays in parallel, broadcasts the signed event to
    /// every one of them, and reports back the event id plus per-relay
    /// acceptance status. At least one successful relay is required —
    /// if every relay rejects the event, this returns an error so the
    /// UI can surface "publish failed" instead of silently succeeding.
    pub async fn publish_profile(
        &self,
        id: &str,
        relay_urls: &[String],
    ) -> Result<ProfilePublishOutcome> {
        let record = self.get(id).await?;
        let keys = self.load_nostr_keys(id).await?;
        let profile = record.profile.unwrap_or_default();

        if relay_urls.is_empty() {
            anyhow::bail!("No relays configured — add a relay under Manage Relays first");
        }

        // Build kind 0 content JSON (NIP-01 + NIP-24)
        let mut content = serde_json::Map::new();
        content.insert("name".to_string(), serde_json::json!(record.name));
        if let Some(v) = &profile.display_name {
            content.insert("display_name".to_string(), serde_json::json!(v));
        }
        if let Some(v) = &profile.about {
            content.insert("about".to_string(), serde_json::json!(v));
        }
        if let Some(v) = &profile.picture {
            content.insert("picture".to_string(), serde_json::json!(v));
        }
        if let Some(v) = &profile.banner {
            content.insert("banner".to_string(), serde_json::json!(v));
        }
        if let Some(v) = &profile.website {
            content.insert("website".to_string(), serde_json::json!(v));
        }
        if let Some(v) = &profile.nip05 {
            content.insert("nip05".to_string(), serde_json::json!(v));
        }
        if let Some(v) = &profile.lud16 {
            content.insert("lud16".to_string(), serde_json::json!(v));
        }

        let content_str =
            serde_json::to_string(&content).context("Failed to serialize profile content")?;

        let client = nostr_sdk::Client::new(keys);
        for url in relay_urls {
            if let Err(e) = client.add_relay(url).await {
                tracing::warn!(relay = %url, error = %e, "Failed to add relay; continuing");
            }
        }
        // 15s gives each relay a reasonable chance to hand-shake before we
        // fire the publish. nostr-sdk's send_event_builder to "all relays"
        // will only reach relays that have connected by then — some slow
        // relays can miss the first publish but subsequent publishes hit
        // them once the connection has settled.
        if tokio::time::timeout(Duration::from_secs(15), client.connect())
            .await
            .is_err()
        {
            tracing::warn!("Nostr relay connection timed out after 15s, continuing anyway");
        }

        let builder =
            nostr_sdk::prelude::EventBuilder::new(nostr_sdk::prelude::Kind::Metadata, &content_str);
        let output = match client.send_event_builder(builder).await {
            Ok(o) => o,
            Err(e) => {
                client.disconnect().await;
                return Err(anyhow::anyhow!("Publish failed on every relay: {}", e));
            }
        };

        let event_id = output.id().to_hex();
        // `Output` has `success: HashSet<RelayUrl>` + `failed: HashMap<RelayUrl, String>`.
        // Normalise to string comparisons (RelayUrl trims trailing slashes etc.).
        let success_strs: std::collections::HashSet<String> =
            output.success.iter().map(|u| u.to_string()).collect();
        let failed_strs: std::collections::HashMap<String, String> = output
            .failed
            .iter()
            .map(|(u, msg)| (u.to_string(), msg.clone()))
            .collect();
        let mut accepted: Vec<String> = Vec::new();
        let mut rejected: Vec<(String, String)> = Vec::new();
        for url in relay_urls {
            let match_url = success_strs.iter().any(|s| relay_url_matches(s, url));
            if match_url {
                accepted.push(url.clone());
            } else if let Some((_, reason)) =
                failed_strs.iter().find(|(s, _)| relay_url_matches(s, url))
            {
                rejected.push((url.clone(), reason.clone()));
            } else {
                rejected.push((url.clone(), "(no ack from relay)".to_string()));
            }
        }
        client.disconnect().await;

        if accepted.is_empty() {
            anyhow::bail!(
                "Profile published on 0 relays — {} attempted. Failures: {:?}",
                relay_urls.len(),
                rejected
            );
        }

        Ok(ProfilePublishOutcome {
            event_id,
            accepted,
            rejected,
        })
    }

    /// Export all keys for an identity (SENSITIVE — only call after password verification).
    pub async fn export_keys(&self, id: &str) -> Result<serde_json::Value> {
        let file_path = self.identities_dir.join(format!("{}.json", id));
        if !file_path.exists() {
            return Err(anyhow::anyhow!("Identity not found: {}", id));
        }
        let data = fs::read(&file_path)
            .await
            .context("Failed to read identity file")?;
        let file: IdentityFile =
            serde_json::from_slice(&data).context("Failed to parse identity file")?;

        let ed25519_secret_hex = hex::encode(&file.secret_key);

        let nostr_nsec = file.nostr_secret_hex.as_ref().and_then(|h| {
            nostr_sdk::SecretKey::from_hex(h)
                .ok()
                .and_then(|sk| sk.to_bech32().ok())
        });

        Ok(serde_json::json!({
            "ed25519_secret_hex": ed25519_secret_hex,
            "nostr_secret_hex": file.nostr_secret_hex,
            "nostr_nsec": nostr_nsec,
        }))
    }

    // --- internal helpers ---
}

/// Extract Ed25519 pubkey bytes from a did:key string.
/// Format: did:key:z<base58btc(0xed01 + 32-byte-pubkey)>
fn pubkey_bytes_from_did_key(did: &str) -> Result<Vec<u8>> {
    let z_part = did
        .strip_prefix("did:key:z")
        .ok_or_else(|| anyhow::anyhow!("Invalid did:key format: {}", did))?;
    let decoded = bs58::decode(z_part)
        .into_vec()
        .context("Invalid base58 in did:key")?;
    if decoded.len() != 34 || decoded[0] != 0xed || decoded[1] != 0x01 {
        return Err(anyhow::anyhow!("Invalid Ed25519 did:key multicodec prefix"));
    }
    Ok(decoded[2..].to_vec())
}

impl IdentityManager {
    async fn get_default_id(&self) -> Option<String> {
        let marker = self.identities_dir.join(DEFAULT_MARKER);
        fs::read_to_string(&marker)
            .await
            .ok()
            .map(|s| s.trim().to_string())
    }

    async fn load_record(&self, path: &Path) -> Result<IdentityRecord> {
        let data = fs::read(path)
            .await
            .context("Failed to read identity file")?;
        let file: IdentityFile =
            serde_json::from_slice(&data).context("Failed to parse identity file")?;

        // Derive npub (bech32) from hex pubkey if available
        let nostr_npub = file.nostr_pubkey_hex.as_ref().and_then(|hex| {
            nostr_sdk::PublicKey::from_hex(hex)
                .ok()
                .and_then(|pk| pk.to_bech32().ok())
        });

        // Backfill a default avatar for identities created before the
        // default-avatar feature shipped. The synthetic profile lives only
        // in the returned record — we don't rewrite the file on disk,
        // since a later explicit save will persist whatever the user
        // actually chose. Master identities (seed index 0) get the hex
        // node SVG; all other pre-existing identities get the identicon.
        let profile = file.profile.or_else(|| {
            let is_master = file.derivation_index == Some(0);
            Some(IdentityProfile {
                picture: Some(crate::avatar::default_picture(&file.pubkey_hex, is_master)),
                ..Default::default()
            })
        });

        let origin = if file.linked_signer.is_some() {
            IdentityOrigin::Linked
        } else if file.derivation_index.is_some() {
            IdentityOrigin::Seed
        } else {
            IdentityOrigin::Generated
        };
        let signer = file.linked_signer.map(|l| LinkedSignerInfo {
            remote_signer_pubkey: l.remote_signer_pubkey,
            relays: l.relays,
        });

        Ok(IdentityRecord {
            id: file.id,
            name: file.name,
            purpose: file.purpose,
            pubkey_hex: file.pubkey_hex,
            did: file.did,
            dht_did: None,
            created_at: file.created_at,
            nostr_pubkey: file.nostr_pubkey_hex,
            nostr_npub,
            profile,
            origin,
            signer,
        })
    }

    async fn load_signing_key(&self, id: &str) -> Result<SigningKey> {
        let file_path = self.identities_dir.join(format!("{}.json", id));
        if !file_path.exists() {
            return Err(anyhow::anyhow!("Identity not found: {}", id));
        }
        let data = fs::read(&file_path)
            .await
            .context("Failed to read identity file")?;
        let file: IdentityFile =
            serde_json::from_slice(&data).context("Failed to parse identity file")?;
        let arr: [u8; 32] = file
            .secret_key
            .try_into()
            .map_err(|_| anyhow::anyhow!("Invalid secret key length"))?;
        Ok(SigningKey::from_bytes(&arr))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_signer::tests::{FakeMode, FakeSigner};
    use tempfile::tempdir;

    #[tokio::test]
    async fn import_nostr_preserves_identities_and_rejects_mismatches() {
        let dir = tempdir().unwrap();
        let manager = IdentityManager::new(dir.path()).await.unwrap();
        let original = manager
            .create("Personal".into(), IdentityPurpose::Personal)
            .await
            .unwrap();
        let keys = nostr_sdk::Keys::generate();
        let nsec = keys.secret_key().to_bech32().unwrap();
        let npub = keys.public_key().to_bech32().unwrap();
        assert!(manager
            .import_nostr("Wrong".into(), &nsec, "npub1wrong")
            .await
            .is_err());
        assert_eq!(manager.list().await.unwrap().0.len(), 1);
        let imported = manager
            .import_nostr("Website".into(), &nsec, &npub)
            .await
            .unwrap();
        assert_eq!(imported.nostr_npub.as_deref(), Some(npub.as_str()));
        assert_eq!(
            manager
                .import_nostr("Again".into(), &nsec, &npub)
                .await
                .unwrap()
                .id,
            imported.id
        );
        let (records, default) = manager.list().await.unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(default.as_deref(), Some(original.id.as_str()));
        assert_eq!(
            manager.get(&original.id).await.unwrap().nostr_pubkey,
            original.nostr_pubkey
        );
        assert_eq!(
            manager.export_keys(&imported.id).await.unwrap()["nostr_nsec"],
            nsec
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(
                dir.path()
                    .join("identities")
                    .join(format!("{}.json", imported.id)),
            )
            .unwrap()
            .permissions()
            .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[tokio::test]
    async fn concurrent_nostr_imports_reuse_one_identity_and_sign_correctly() {
        let dir = tempdir().unwrap();
        let manager = IdentityManager::new(dir.path()).await.unwrap();
        let keys = nostr_sdk::Keys::generate();
        let nsec = keys.secret_key().to_bech32().unwrap();
        let npub = keys.public_key().to_bech32().unwrap();
        let (first, second) = tokio::join!(
            manager.import_nostr("Website".into(), &nsec, &npub),
            manager.import_nostr("Website again".into(), &nsec, &npub),
        );
        let first = first.unwrap();
        assert_eq!(first.id, second.unwrap().id);
        let (records, default) = manager.list().await.unwrap();
        assert_eq!(records.len(), 1);
        assert!(default.is_none());
        let hash = [7u8; 32];
        let signature = manager
            .nostr_sign(&first.id, &hex::encode(hash))
            .await
            .unwrap();
        let signature: nostr_sdk::secp256k1::schnorr::Signature = signature.parse().unwrap();
        let pubkey: nostr_sdk::secp256k1::XOnlyPublicKey =
            keys.public_key().to_hex().parse().unwrap();
        nostr_sdk::secp256k1::Secp256k1::verification_only()
            .verify_schnorr(
                &signature,
                &nostr_sdk::secp256k1::Message::from_digest(hash),
                &pubkey,
            )
            .unwrap();
        let entries = std::fs::read_dir(dir.path().join("identities")).unwrap();
        assert!(entries
            .map(|entry| entry.unwrap().file_name())
            .all(|name| !name.to_string_lossy().ends_with(".tmp")));
    }

    #[tokio::test]
    async fn test_create_identity_did_key_format() {
        let dir = tempdir().unwrap();
        let mgr = IdentityManager::new(dir.path()).await.unwrap();
        let record = mgr
            .create("Test".to_string(), IdentityPurpose::Personal)
            .await
            .unwrap();
        assert!(
            record.did.starts_with("did:key:z6Mk"),
            "DID should be did:key:z6Mk..., got {}",
            record.did
        );
        assert!(!record.id.is_empty());
        assert_eq!(record.name, "Test");
    }

    #[tokio::test]
    async fn test_create_nostr_key_npub_format() {
        let dir = tempdir().unwrap();
        let mgr = IdentityManager::new(dir.path()).await.unwrap();
        // `create()` auto-provisions a Nostr key for every identity, so the
        // returned record should already have a valid bech32 npub.
        let record = mgr
            .create("Personal".to_string(), IdentityPurpose::Personal)
            .await
            .unwrap();
        let npub = record.nostr_npub.expect("nostr npub should be populated");
        assert!(
            npub.starts_with("npub1"),
            "npub should start with npub1, got {}",
            npub
        );
    }

    #[tokio::test]
    async fn test_sign_and_verify() {
        let dir = tempdir().unwrap();
        let mgr = IdentityManager::new(dir.path()).await.unwrap();
        let record = mgr
            .create("Signer".to_string(), IdentityPurpose::Personal)
            .await
            .unwrap();
        let data = b"hello archipelago";
        let sig = mgr.sign(&record.id, data).await.unwrap();
        let valid = mgr.verify(&record.did, data, &sig).await.unwrap();
        assert!(valid, "Signature should verify");
    }

    #[tokio::test]
    async fn test_sign_verify_wrong_data() {
        let dir = tempdir().unwrap();
        let mgr = IdentityManager::new(dir.path()).await.unwrap();
        let record = mgr
            .create("Signer".to_string(), IdentityPurpose::Personal)
            .await
            .unwrap();
        let sig = mgr.sign(&record.id, b"correct").await.unwrap();
        let valid = mgr.verify(&record.did, b"wrong", &sig).await.unwrap();
        assert!(!valid, "Signature should not verify with wrong data");
    }

    #[tokio::test]
    async fn test_list_identities() {
        let dir = tempdir().unwrap();
        let mgr = IdentityManager::new(dir.path()).await.unwrap();
        mgr.create("One".to_string(), IdentityPurpose::Personal)
            .await
            .unwrap();
        mgr.create("Two".to_string(), IdentityPurpose::Business)
            .await
            .unwrap();
        let (list, _) = mgr.list().await.unwrap();
        assert_eq!(list.len(), 2);
    }

    #[tokio::test]
    async fn test_delete_identity() {
        let dir = tempdir().unwrap();
        let mgr = IdentityManager::new(dir.path()).await.unwrap();
        let r1 = mgr
            .create("First".to_string(), IdentityPurpose::Personal)
            .await
            .unwrap();
        let r2 = mgr
            .create("Second".to_string(), IdentityPurpose::Business)
            .await
            .unwrap();
        mgr.delete(&r1.id).await.unwrap();
        let (list, _) = mgr.list().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, r2.id);
    }

    #[tokio::test]
    async fn test_set_and_get_default() {
        let dir = tempdir().unwrap();
        let mgr = IdentityManager::new(dir.path()).await.unwrap();
        let r1 = mgr
            .create("First".to_string(), IdentityPurpose::Personal)
            .await
            .unwrap();
        let r2 = mgr
            .create("Second".to_string(), IdentityPurpose::Business)
            .await
            .unwrap();
        mgr.set_default(&r2.id).await.unwrap();
        let (_, default_id) = mgr.list().await.unwrap();
        assert_eq!(default_id, Some(r2.id.clone()));
        assert_ne!(default_id, Some(r1.id));
    }

    fn record(id: &str, name: &str, pubkey_hex: &str) -> IdentityRecord {
        IdentityRecord {
            id: id.to_string(),
            name: name.to_string(),
            purpose: IdentityPurpose::Personal,
            pubkey_hex: pubkey_hex.to_string(),
            did: String::new(),
            dht_did: None,
            created_at: String::new(),
            nostr_pubkey: None,
            nostr_npub: None,
            profile: None,
            origin: IdentityOrigin::Generated,
            signer: None,
        }
    }

    #[test]
    fn is_node_identity_matches_only_the_node_pubkey() {
        let node = "ab".repeat(32);
        let other = "cd".repeat(32);
        assert!(is_node_identity(&record("uuid-1", "Laptop", &node), &node));
        assert!(!is_node_identity(
            &record("uuid-1", "Laptop", &other),
            &node
        ));
        // An unknown node key matches nothing, not the records without a key.
        assert!(!is_node_identity(&record("uuid-1", "Laptop", ""), ""));
        // The id and name rules belong to the picker filter, not to `is_node`.
        assert!(!is_node_identity(
            &record("node-abc", "Node", &other),
            &node
        ));
    }

    #[test]
    fn is_hidden_from_app_signer_mirrors_the_picker_rules() {
        let node = "ab".repeat(32);
        let other = "cd".repeat(32);
        let hidden = |id: &str, name: &str, pk: &str| {
            is_hidden_from_app_signer(&record(id, name, pk), &node)
        };
        // is_node: matched by key alone, whatever the id and name.
        assert!(hidden("uuid-1", "Laptop", &node));
        // node-* id, any case, surrounding whitespace ignored.
        assert!(hidden("node-0123456789abcdef", "Laptop", &other));
        assert!(hidden("  NODE-x ", "Laptop", &other));
        assert!(hidden("Node-x", "Laptop", &other));
        // The name "Node", any case, surrounding whitespace ignored.
        assert!(hidden("uuid-1", "Node", &other));
        assert!(hidden("uuid-1", " nODe\t", &other));
        assert!(hidden("\u{FEFF}NODE-x\u{FEFF}", "Laptop", &other));
        assert!(hidden("uuid-1", "\u{FEFF}Node\u{FEFF}", &other));
        // ECMAScript keeps U+0085; do not add owners that the picker hides,
        // or hide identities that it offers.
        assert!(!hidden("uuid-1", "\u{0085}Node\u{0085}", &other));
        // Near misses stay visible.
        assert!(!hidden("uuid-1", "Laptop", &other));
        assert!(!hidden("my-node-1", "Node 2", &other));
        assert!(!hidden("nodes", "Nodes", &other));
    }

    #[tokio::test]
    async fn app_signable_nostr_pubkeys_mirror_the_identity_picker() {
        let dir = tempdir().unwrap();
        let mgr = IdentityManager::new(dir.path()).await.unwrap();
        let personal = mgr
            .create("Personal".to_string(), IdentityPurpose::Personal)
            .await
            .unwrap();
        let business = mgr
            .create("Business".to_string(), IdentityPurpose::Business)
            .await
            .unwrap();
        // The node identity as mirrored at startup: a `node-` id named
        // "Node", given a Nostr key so only the id and name rules hide it.
        let mirrored_key = SigningKey::generate(&mut OsRng);
        let mirrored = mgr
            .create_from_signing_key("Node".to_string(), IdentityPurpose::Personal, mirrored_key)
            .await
            .unwrap();
        assert!(mirrored.id.starts_with("node-"));
        mgr.create_nostr_key(&mirrored.id).await.unwrap();
        // A user-created identity named "Node" is hidden by the picker too.
        let named_node = mgr
            .create(" node ".to_string(), IdentityPurpose::Anonymous)
            .await
            .unwrap();
        // The node key belongs to an identity with a uuid id and an ordinary
        // name, so only the `is_node` match can hide it.
        let laptop = mgr
            .create("Laptop".to_string(), IdentityPurpose::Personal)
            .await
            .unwrap();
        assert!(!laptop.id.starts_with("node-"));

        let (all, _) = mgr.list().await.unwrap();
        assert!(all
            .iter()
            .any(|r| r.id == mirrored.id && r.nostr_pubkey.is_some()));
        assert!(all.iter().any(|r| r.id == named_node.id));
        assert!(all
            .iter()
            .any(|r| r.id == laptop.id && r.nostr_pubkey.is_some()));

        let mut expected = vec![
            personal.nostr_pubkey.unwrap().to_ascii_lowercase(),
            business.nostr_pubkey.unwrap().to_ascii_lowercase(),
        ];
        expected.sort();
        assert_eq!(
            mgr.app_signable_nostr_pubkeys(&laptop.pubkey_hex)
                .await
                .unwrap(),
            expected.join(",")
        );
        // Without the node key, the same identity is offered like any other.
        let mut with_laptop = expected.clone();
        with_laptop.push(laptop.nostr_pubkey.unwrap().to_ascii_lowercase());
        with_laptop.sort();
        assert_eq!(
            mgr.app_signable_nostr_pubkeys("").await.unwrap(),
            with_laptop.join(",")
        );
    }

    #[tokio::test]
    async fn app_owner_pubkeys_reject_malformed_key_material() {
        let dir = tempdir().unwrap();
        let mgr = IdentityManager::new(dir.path()).await.unwrap();
        let identity = mgr
            .create("Owner".into(), IdentityPurpose::Personal)
            .await
            .unwrap();
        let path = mgr.identities_dir.join(format!("{}.json", identity.id));
        let original = fs::read(&path).await.unwrap();
        for invalid in ["", "not-a-key", "owner,another-owner", "\nINJECTED=true"] {
            let mut data: serde_json::Value = serde_json::from_slice(&original).unwrap();
            data["nostr_pubkey_hex"] = serde_json::json!(invalid);
            fs::write(&path, serde_json::to_vec(&data).unwrap())
                .await
                .unwrap();
            assert!(mgr.app_signable_nostr_pubkeys("").await.is_err());
        }
    }

    #[tokio::test]
    async fn app_signable_nostr_pubkeys_is_empty_with_only_the_node_identity() {
        let dir = tempdir().unwrap();
        let mgr = IdentityManager::new(dir.path()).await.unwrap();
        let node_key = SigningKey::generate(&mut OsRng);
        let node_pubkey_hex = hex::encode(node_key.verifying_key().as_bytes());
        mgr.create_from_signing_key("Node".to_string(), IdentityPurpose::Personal, node_key)
            .await
            .unwrap();
        assert_eq!(
            mgr.app_signable_nostr_pubkeys(&node_pubkey_hex)
                .await
                .unwrap(),
            ""
        );
    }

    fn bunker_uri() -> BunkerUri {
        crate::remote_signer::parse_bunker_uri(&format!(
            "bunker://{}?relay=wss://relay.example.com&secret=one-time",
            nostr_sdk::Keys::generate().public_key().to_hex()
        ))
        .unwrap()
    }

    async fn link(
        mgr: &IdentityManager,
        signer: &FakeSigner,
        node_nostr_pubkey: Option<&str>,
    ) -> Result<(IdentityRecord, nostr_sdk::Keys)> {
        let client_keys = nostr_sdk::Keys::generate();
        let record = mgr
            .create_linked(
                "Signer".to_string(),
                IdentityPurpose::Personal,
                &bunker_uri(),
                &client_keys,
                signer,
                node_nostr_pubkey,
            )
            .await?;
        Ok((record, client_keys))
    }

    #[tokio::test]
    async fn linking_stores_both_signer_keys_and_no_nostr_secret() {
        let dir = tempdir().unwrap();
        let mgr = IdentityManager::new(dir.path()).await.unwrap();
        let user_keys = nostr_sdk::Keys::generate();
        let signer = FakeSigner::new(user_keys.clone(), FakeMode::Honest);
        let uri = bunker_uri();
        let client_keys = nostr_sdk::Keys::generate();
        let record = mgr
            .create_linked(
                "Signer".to_string(),
                IdentityPurpose::Business,
                &uri,
                &client_keys,
                &signer,
                None,
            )
            .await
            .unwrap();

        // The challenge was the only signature asked for.
        assert_eq!(signer.calls(), 1);
        assert_eq!(record.origin, IdentityOrigin::Linked);
        assert_eq!(record.purpose, IdentityPurpose::Business);
        assert_eq!(record.nostr_pubkey, Some(user_keys.public_key().to_hex()));
        assert!(record.nostr_npub.as_deref().unwrap().starts_with("npub1"));
        assert!(record.did.starts_with("did:key:z6Mk"));
        let info = record.signer.clone().unwrap();
        assert_eq!(info.remote_signer_pubkey, uri.remote_signer_pubkey.to_hex());
        assert_eq!(info.relays, vec!["wss://relay.example.com".to_string()]);

        let file: IdentityFile = serde_json::from_slice(
            &std::fs::read(
                dir.path()
                    .join(IDENTITIES_DIR)
                    .join(format!("{}.json", record.id)),
            )
            .unwrap(),
        )
        .unwrap();
        let linked = file.linked_signer.unwrap();
        assert_eq!(linked.user_pubkey, user_keys.public_key().to_hex());
        assert_eq!(
            linked.remote_signer_pubkey,
            uri.remote_signer_pubkey.to_hex()
        );
        assert_ne!(linked.user_pubkey, linked.remote_signer_pubkey);
        assert_eq!(
            linked.client_secret_hex,
            client_keys.secret_key().to_secret_hex()
        );
        assert_eq!(linked.bunker_secret.as_deref(), Some("one-time"));
        assert!(file.nostr_secret_hex.is_none());
        // The Ed25519 key is node-local and usable as for any identity.
        let sig = mgr.sign(&record.id, b"did works").await.unwrap();
        assert!(mgr.verify(&record.did, b"did works", &sig).await.unwrap());
    }

    #[tokio::test]
    async fn linking_without_a_secret_stores_none() {
        let dir = tempdir().unwrap();
        let mgr = IdentityManager::new(dir.path()).await.unwrap();
        let signer = FakeSigner::new(nostr_sdk::Keys::generate(), FakeMode::Honest);
        let uri = crate::remote_signer::parse_bunker_uri(&format!(
            "bunker://{}?relay=wss://relay.example.com",
            nostr_sdk::Keys::generate().public_key().to_hex()
        ))
        .unwrap();
        let record = mgr
            .create_linked(
                "No secret".to_string(),
                IdentityPurpose::Personal,
                &uri,
                &nostr_sdk::Keys::generate(),
                &signer,
                None,
            )
            .await
            .unwrap();
        let raw = std::fs::read_to_string(
            dir.path()
                .join(IDENTITIES_DIR)
                .join(format!("{}.json", record.id)),
        )
        .unwrap();
        let file: IdentityFile = serde_json::from_str(&raw).unwrap();
        assert!(file.linked_signer.unwrap().bunker_secret.is_none());
        assert!(!raw.contains("bunker_secret"));
    }

    #[tokio::test]
    async fn linking_fails_when_the_challenge_is_signed_by_another_key() {
        let dir = tempdir().unwrap();
        let mgr = IdentityManager::new(dir.path()).await.unwrap();
        let signer = FakeSigner::new(nostr_sdk::Keys::generate(), FakeMode::WrongKey);
        let err = link(&mgr, &signer, None).await.unwrap_err();
        assert!(
            err.to_string()
                .starts_with("linked signer sent a bad response"),
            "{err}"
        );
        assert!(mgr.list().await.unwrap().0.is_empty());

        let signer = FakeSigner::new(nostr_sdk::Keys::generate(), FakeMode::Tamper);
        assert!(link(&mgr, &signer, None).await.is_err());
        assert!(mgr.list().await.unwrap().0.is_empty());
    }

    #[tokio::test]
    async fn linking_rejects_a_key_the_node_already_has() {
        let dir = tempdir().unwrap();
        let mgr = IdentityManager::new(dir.path()).await.unwrap();
        let local = mgr
            .create("Local".to_string(), IdentityPurpose::Personal)
            .await
            .unwrap();
        let local_keys = mgr.load_nostr_keys(&local.id).await.unwrap();

        // Another identity's key: refused before any prompt.
        let signer = FakeSigner::new(local_keys, FakeMode::Honest);
        let err = link(&mgr, &signer, None).await.unwrap_err();
        assert!(
            err.to_string()
                .contains("already belongs to identity 'Local'"),
            "{err}"
        );
        assert_eq!(signer.calls(), 0);

        // The node discovery key, compared case-insensitively.
        let node_keys = nostr_sdk::Keys::generate();
        let node_hex = node_keys.public_key().to_hex().to_ascii_uppercase();
        let signer = FakeSigner::new(node_keys, FakeMode::Honest);
        let err = link(&mgr, &signer, Some(&node_hex)).await.unwrap_err();
        assert!(
            err.to_string().contains("this node's own Nostr key"),
            "{err}"
        );
        assert_eq!(signer.calls(), 0);

        // The same signer twice.
        let signer = FakeSigner::new(nostr_sdk::Keys::generate(), FakeMode::Honest);
        link(&mgr, &signer, None).await.unwrap();
        assert!(link(&mgr, &signer, None).await.is_err());
        assert_eq!(mgr.list().await.unwrap().0.len(), 2);
    }

    #[tokio::test]
    async fn concurrent_links_of_one_signer_create_one_identity() {
        let dir = tempdir().unwrap();
        let mgr = std::sync::Arc::new(IdentityManager::new(dir.path()).await.unwrap());
        let signer = std::sync::Arc::new(FakeSigner::gated(
            nostr_sdk::Keys::generate(),
            FakeMode::Honest,
        ));
        let attempt = || {
            let (mgr, signer) = (mgr.clone(), signer.clone());
            tokio::spawn(async move { link(&mgr, &signer, None).await.map(|_| ()) })
        };
        let (first, second) = (attempt(), attempt());
        // Both have passed the first duplicate check and wait on the device.
        while signer.calls() < 2 {
            tokio::task::yield_now().await;
        }
        signer.release();
        signer.release();
        let results = [first.await.unwrap(), second.await.unwrap()];
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        let err = results.iter().find_map(|r| r.as_ref().err()).unwrap();
        assert!(
            err.to_string().contains("already belongs to identity"),
            "{err}"
        );
        assert_eq!(mgr.list().await.unwrap().0.len(), 1);
    }

    #[tokio::test]
    async fn identity_files_without_the_new_fields_still_parse() {
        let dir = tempdir().unwrap();
        let mgr = IdentityManager::new(dir.path()).await.unwrap();
        let ids = dir.path().join(IDENTITIES_DIR);
        let old = |id: &str, extra: &str| {
            format!(
                r#"{{"id":"{id}","name":"Old","purpose":"personal","secret_key":[{key}],
                "pubkey_hex":"{pk}","did":"did:key:z6Mkold","created_at":"2025-01-01T00:00:00Z",
                "nostr_secret_hex":null,"nostr_pubkey_hex":null{extra}}}"#,
                key = ["1"; 32].join(","),
                pk = "ab".repeat(32),
            )
        };
        std::fs::write(ids.join("generated.json"), old("generated", "")).unwrap();
        std::fs::write(
            ids.join("seeded.json"),
            old("seeded", r#","derivation_index":3"#),
        )
        .unwrap();

        let generated = mgr.get("generated").await.unwrap();
        assert_eq!(generated.origin, IdentityOrigin::Generated);
        assert!(generated.signer.is_none());
        assert_eq!(
            mgr.get("seeded").await.unwrap().origin,
            IdentityOrigin::Seed
        );
        let json = serde_json::to_value(&generated).unwrap();
        assert_eq!(json["origin"], "generated");
        assert!(json.get("signer").is_none());
    }

    #[tokio::test]
    async fn app_signable_nostr_pubkeys_include_linked_identities() {
        let dir = tempdir().unwrap();
        let mgr = IdentityManager::new(dir.path()).await.unwrap();
        let user_keys = nostr_sdk::Keys::generate();
        let signer = FakeSigner::new(user_keys.clone(), FakeMode::Honest);
        let (linked, _) = link(&mgr, &signer, None).await.unwrap();
        assert_eq!(
            mgr.app_signable_nostr_pubkeys("").await.unwrap(),
            user_keys.public_key().to_hex()
        );
        assert_eq!(linked.nostr_pubkey, Some(user_keys.public_key().to_hex()));
    }

    #[tokio::test]
    async fn linked_records_never_serialise_the_client_secret() {
        let dir = tempdir().unwrap();
        let mgr = IdentityManager::new(dir.path()).await.unwrap();
        let signer = FakeSigner::new(nostr_sdk::Keys::generate(), FakeMode::Honest);
        let (record, client_keys) = link(&mgr, &signer, None).await.unwrap();
        let secret = client_keys.secret_key().to_secret_hex();

        let (listed, _) = mgr.list().await.unwrap();
        for json in [
            serde_json::to_string(&record).unwrap(),
            serde_json::to_string(&listed).unwrap(),
            format!("{:?}", record),
        ] {
            assert!(!json.contains(&secret));
            assert!(!json.contains("client_secret_hex"));
            // Nor the bunker URI's connection secret.
            assert!(!json.contains("one-time"));
            assert!(!json.contains("bunker_secret"));
        }
        assert_eq!(serde_json::to_value(&record).unwrap()["origin"], "linked");
        let file: IdentityFile = serde_json::from_slice(
            &std::fs::read(
                dir.path()
                    .join(IDENTITIES_DIR)
                    .join(format!("{}.json", record.id)),
            )
            .unwrap(),
        )
        .unwrap();
        let debug = format!("{:?}", file.linked_signer.unwrap());
        assert!(!debug.contains(&secret));
        assert!(!debug.contains("one-time"));
    }

    #[tokio::test]
    async fn test_delete_default_shifts() {
        let dir = tempdir().unwrap();
        let mgr = IdentityManager::new(dir.path()).await.unwrap();
        let r1 = mgr
            .create("First".to_string(), IdentityPurpose::Personal)
            .await
            .unwrap();
        mgr.create("Second".to_string(), IdentityPurpose::Business)
            .await
            .unwrap();
        mgr.set_default(&r1.id).await.unwrap();
        mgr.delete(&r1.id).await.unwrap();
        let (list, _) = mgr.list().await.unwrap();
        assert_eq!(list.len(), 1);
    }
}
