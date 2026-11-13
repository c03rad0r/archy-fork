use super::*;
use crate::api::rpc::RpcHandler;
use crate::identity_manager::{
    is_node_identity, IdentityManager, IdentityOrigin, IdentityProfile, IdentityPurpose,
    IdentityRecord,
};
use crate::network::did_dht;
use crate::remote_signer::{
    parse_bunker_uri, NostrConnectPairing, NostrConnectSigner, Pairings, MAX_RELAYS,
};
use anyhow::{Context, Result};
use nostr_sdk::ToBech32;
use std::sync::Arc;

impl RpcHandler {
    /// List all identities with their default status.
    pub(in crate::api::rpc) async fn handle_identity_list(
        &self,
        _params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let (identities, default_id) = manager.list().await?;

        // #49: The canonical node Nostr key is the node-level HKDF key
        // (`derive_node_nostr_key`) that Settings and Nostr discovery both use
        // via `node.nostr-pubkey`. The mirrored "Node" identity stores
        // nostr=None, and seed identities use a different BIP-32 NIP-06 key, so
        // the "Node" entry in Web5 > Identities disagreed with Settings. Resolve
        // the node-level key once and override it onto whichever identity record
        // is the node's own (its ed25519 matches `server_info.pubkey`), so both
        // surfaces always show the same npub. Display-only — no key is rewritten.
        let identity_dir = self.config.data_dir.join("identity");
        let node_nostr_hex = crate::nostr_discovery::get_nostr_pubkey(&identity_dir)
            .await
            .ok();
        let node_nostr_npub = node_nostr_hex.as_ref().and_then(|h| {
            nostr_sdk::PublicKey::from_hex(h)
                .ok()
                .and_then(|pk| pk.to_bech32().ok())
        });
        let (snapshot, _) = self.state_manager.get_snapshot().await;
        let node_pubkey_hex = snapshot.server_info.pubkey.clone();

        let items: Vec<serde_json::Value> = identities
            .into_iter()
            .map(|id| {
                let is_default = default_id.as_deref() == Some(&id.id);
                let is_node = is_node_identity(&id, &node_pubkey_hex);
                let (nostr_pubkey, nostr_npub) = if is_node {
                    (
                        node_nostr_hex.clone().or(id.nostr_pubkey),
                        node_nostr_npub.clone().or(id.nostr_npub),
                    )
                } else {
                    (id.nostr_pubkey, id.nostr_npub)
                };
                serde_json::json!({
                    "id": id.id,
                    "name": id.name,
                    "purpose": id.purpose,
                    "pubkey": id.pubkey_hex,
                    "did": id.did,
                    "created_at": id.created_at,
                    "is_default": is_default,
                    // The node's operational Nostr key is intentionally
                    // distinguishable from user profile identities. Clients
                    // must never offer it in app sign-in pickers.
                    "is_node": is_node,
                    "nostr_pubkey": nostr_pubkey,
                    "nostr_npub": nostr_npub,
                    "profile": id.profile,
                    "origin": id.origin,
                    "signer": id.signer,
                })
            })
            .collect();

        Ok(serde_json::json!({ "identities": items }))
    }

    /// Create a new identity.
    pub(in crate::api::rpc) async fn handle_identity_create(
        &self,
        params: Option<serde_json::Value>,
        session_token: &Option<String>,
    ) -> Result<serde_json::Value> {
        // Repeat the gate at the write boundary in case setup completed after
        // the outer RPC classified this as an onboarding request.
        if let Err(error) = crate::api::rpc::onboarding_gate::ensure_onboarding_open(
            &self.config.data_dir,
            &self.auth_manager,
        )
        .await
        {
            let authenticated = match session_token {
                Some(token) => self.session_store.validate(token).await,
                None => false,
            };
            anyhow::ensure!(
                authenticated,
                "Unauthorized: identity creation requires a session: {error}"
            );
        }
        let params = params.unwrap_or_default();
        let name = params
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("Personal");
        if name.len() > 100 {
            anyhow::bail!("Identity name must be 100 characters or fewer");
        }
        let name = name.to_string();

        let purpose_str = params
            .get("purpose")
            .and_then(|v| v.as_str())
            .unwrap_or("personal");

        let purpose = match purpose_str {
            "business" => IdentityPurpose::Business,
            "anonymous" => IdentityPurpose::Anonymous,
            _ => IdentityPurpose::Personal,
        };

        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let record = manager.create(name, purpose).await?;

        Ok(serde_json::json!({
            "id": record.id,
            "name": record.name,
            "purpose": record.purpose,
            "pubkey": record.pubkey_hex,
            "did": record.did,
            "created_at": record.created_at,
            "nostr_pubkey": record.nostr_pubkey,
            "nostr_npub": record.nostr_npub,
        }))
    }

    /// Explicit owner-key import into a separate native business identity.
    pub(in crate::api::rpc) async fn handle_identity_import_nostr(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();
        let password = params
            .get("password")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !self.auth_manager.verify_password(password).await? {
            anyhow::bail!("Invalid node password");
        }
        let name = params
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("Just Works");
        anyhow::ensure!(
            !name.trim().is_empty() && name.len() <= 100,
            "Invalid identity name"
        );
        let nsec = params
            .get("nsec")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let npub = params
            .get("expected_npub")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let record = manager.import_nostr(name.to_string(), nsec, npub).await?;
        Ok(serde_json::json!({"id":record.id, "name":record.name,
            "nostr_npub":record.nostr_npub, "nostr_pubkey":record.nostr_pubkey}))
    }

    /// Get a single identity by ID.
    pub(in crate::api::rpc) async fn handle_identity_get(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();
        let id = params
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: id"))?;
        validate_identity_id(id)?;

        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let record = manager.get(id).await?;
        let (_, default_id) = manager.list().await?;
        let is_default = default_id.as_deref() == Some(&record.id);

        Ok(serde_json::json!({
            "id": record.id,
            "name": record.name,
            "purpose": record.purpose,
            "pubkey": record.pubkey_hex,
            "did": record.did,
            "created_at": record.created_at,
            "is_default": is_default,
            "nostr_pubkey": record.nostr_pubkey,
            "nostr_npub": record.nostr_npub,
            "origin": record.origin,
            "signer": record.signer,
        }))
    }

    /// Link an identity to a remote NIP-46 signer (`bunker://` URI).
    ///
    /// The Nostr key stays on the signer; the node stores a client key the
    /// signer authorises once, with the URI's one-time secret. Dashboard
    /// only: `api::rpc` refuses this method from app origins.
    pub(in crate::api::rpc) async fn handle_identity_link_nip46(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();
        let bunker_uri = params
            .get("bunker_uri")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: bunker_uri"))?;
        let (name, purpose) = link_name_and_purpose(&params)?;
        let uri = parse_bunker_uri(bunker_uri)?;

        let data_dir = self.config.data_dir.clone();
        let identity_dir = data_dir.join("identity");
        let node_nostr_pubkey =
            crate::nostr_discovery::existing_nostr_pubkey(&identity_dir).await?;
        // Run to completion even if the HTTP request is dropped: the `connect`
        // spends the URI's one-time secret, and an abandoned link would leave
        // the signer authorised with no identity file to show for it.
        let record = tokio::spawn(async move {
            let manager = IdentityManager::new(&data_dir).await?;
            let client_keys = nostr_sdk::Keys::generate();
            let signer = NostrConnectSigner::connect(&uri, client_keys.clone()).await?;
            manager
                .create_linked(
                    name,
                    purpose,
                    &uri,
                    &client_keys,
                    &signer,
                    node_nostr_pubkey.as_deref(),
                )
                .await
        })
        .await
        .context("Link task failed")??;

        Ok(linked_identity_json(&record))
    }

    /// Start linking an identity from a `nostrconnect://` link that the
    /// signer scans: `{ name, purpose?, relays }` gives `{ pairing_id, uri }`.
    /// The relays must be reachable from the signer's device. Dashboard only,
    /// like `identity.link-nip46`.
    pub(in crate::api::rpc) async fn handle_identity_link_nostrconnect_start(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();
        let (name, purpose) = link_name_and_purpose(&params)?;
        let relays = pairing_relays(&params)?;

        let identity_dir = self.config.data_dir.join("identity");
        let node_nostr_pubkey =
            crate::nostr_discovery::existing_nostr_pubkey(&identity_dir).await?;
        let manager = Arc::new(IdentityManager::new(&self.config.data_dir).await?);
        let (pairing_id, uri) = manager.start_nostrconnect_pairing(
            &Pairings::global(),
            Arc::new(NostrConnectPairing),
            name,
            purpose,
            relays,
            node_nostr_pubkey,
        )?;
        Ok(serde_json::json!({ "pairing_id": pairing_id, "uri": uri }))
    }

    /// Poll a `nostrconnect://` pairing: `{ pairing_id }` gives
    /// `{ status: "pending" }` (within 10 s) or
    /// `{ status: "linked", identity }`; a failed, expired or unknown pairing
    /// is an error.
    pub(in crate::api::rpc) async fn handle_identity_link_nostrconnect_finish(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();
        let pairing_id = params
            .get("pairing_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: pairing_id"))?;
        Ok(match Pairings::global().finish(pairing_id).await? {
            Some(record) => serde_json::json!({
                "status": "linked",
                "identity": linked_identity_json(&record),
            }),
            None => serde_json::json!({ "status": "pending" }),
        })
    }

    /// Delete an identity.
    pub(in crate::api::rpc) async fn handle_identity_delete(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();
        let id = params
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: id"))?;
        validate_identity_id(id)?;

        let manager = IdentityManager::new(&self.config.data_dir).await?;
        // Its login enrolment goes first, so a delete that fails part-way
        // never leaves an enrolment behind. Password login is unaffected.
        self.signer_logins.cancel_enrolment(id);
        if self.auth_manager.remove_login_signer(id).await? {
            tracing::info!(identity = %id, "Removed the login enrolment of a deleted identity");
        }
        manager.delete(id).await?;

        Ok(serde_json::json!({ "ok": true }))
    }

    /// Set the default identity.
    pub(in crate::api::rpc) async fn handle_identity_set_default(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();
        let id = params
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: id"))?;
        validate_identity_id(id)?;

        let manager = IdentityManager::new(&self.config.data_dir).await?;
        manager.set_default(id).await?;

        Ok(serde_json::json!({ "ok": true }))
    }

    /// Sign a message with a specific identity.
    pub(in crate::api::rpc) async fn handle_identity_sign(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();
        let id = params
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: id"))?;
        let message = params
            .get("message")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: message"))?;

        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let signature = manager.sign(id, message.as_bytes()).await?;
        let record = manager.get(id).await?;

        Ok(serde_json::json!({
            "did": record.did,
            "message": message,
            "signature": signature,
        }))
    }

    /// Dashboard app sign-in uses a server-generated, domain-separated proof.
    /// This never accepts arbitrary messages, transactions or Nostr events.
    pub(in crate::api::rpc) async fn handle_identity_app_login(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct AppLogin {
            id: String,
            app_id: String,
        }
        let request: AppLogin =
            serde_json::from_value(params.context("Missing app login parameters")?)?;
        validate_identity_id(&request.id)?;
        anyhow::ensure!(
            matches!(
                request.app_id.as_str(),
                "indeedhub" | "nostrudel" | "archipelago-source"
            ),
            "This app does not use identity sign-in"
        );
        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let record = manager.get(&request.id).await?;
        let (state, _) = self.state_manager.get_snapshot().await;
        anyhow::ensure!(
            !crate::identity_manager::is_hidden_from_app_signer(&record, &state.server_info.pubkey),
            "Choose a profile identity for app sign-in"
        );
        // Preserve the existing app bridge wire format. The timestamp and
        // message domain are generated here, never supplied by an app.
        let challenge = format!(
            "archipelago-identity:{}",
            chrono::Utc::now().timestamp_millis()
        );
        let signature = manager.sign(&request.id, challenge.as_bytes()).await?;
        Ok(serde_json::json!({
            "app_id": request.app_id,
            "did": record.did,
            "challenge": challenge,
            "signature": signature,
        }))
    }

    /// Verify a signature against a DID.
    pub(in crate::api::rpc) async fn handle_identity_verify(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();
        let did = params
            .get("did")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: did"))?;
        let message = params
            .get("message")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: message"))?;
        let signature = params
            .get("signature")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: signature"))?;

        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let valid = manager.verify(did, message.as_bytes(), signature).await?;

        Ok(serde_json::json!({ "valid": valid }))
    }

    /// Resolve a DID to its W3C DID Document.
    /// If no DID is provided, returns the node's own DID Document.
    pub(in crate::api::rpc) async fn handle_identity_resolve_did(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();

        // If a DID is provided, resolve it; otherwise use the node's DID
        let is_local = params.get("did").and_then(|v| v.as_str()).is_none();
        let pubkey_hex = if let Some(did) = params.get("did").and_then(|v| v.as_str()) {
            let pubkey_bytes = crate::identity::pubkey_bytes_from_did_key(did)?;
            hex::encode(pubkey_bytes)
        } else {
            let (data, _) = self.state_manager.get_snapshot().await;
            data.server_info.pubkey.clone()
        };

        // For local node, include Nostr secp256k1 key in DID Document (paired identity)
        let document = if is_local {
            let identity_dir = self.config.data_dir.join("identity");
            match crate::nostr_discovery::get_nostr_pubkey(&identity_dir).await {
                Ok(nostr_pubkey) => {
                    crate::identity::did_document_with_nostr(&pubkey_hex, &nostr_pubkey)?
                }
                Err(_) => crate::identity::did_document_from_pubkey_hex(&pubkey_hex)?,
            }
        } else {
            crate::identity::did_document_from_pubkey_hex(&pubkey_hex)?
        };
        Ok(document)
    }

    /// Verify a DID Document: validate structure, check key material matches DID.
    pub(in crate::api::rpc) async fn handle_identity_verify_did_document(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.ok_or_else(|| anyhow::anyhow!("Missing params"))?;
        let document = params
            .get("document")
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: document"))?;

        // Validate required fields
        let did = document["id"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("DID Document missing 'id' field"))?;

        let context = document["@context"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("DID Document missing '@context' array"))?;

        let has_did_context = context
            .iter()
            .any(|c| c.as_str() == Some("https://www.w3.org/ns/did/v1"));
        if !has_did_context {
            return Ok(serde_json::json!({
                "valid": false,
                "errors": ["Missing required @context: https://www.w3.org/ns/did/v1"]
            }));
        }

        let verification_methods = document["verificationMethod"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("DID Document missing 'verificationMethod' array"))?;

        if verification_methods.is_empty() {
            return Ok(serde_json::json!({
                "valid": false,
                "errors": ["verificationMethod array is empty"]
            }));
        }

        // Verify the DID matches the key material (for did:key method)
        let mut errors: Vec<String> = Vec::new();

        if did.starts_with("did:key:") {
            match crate::identity::pubkey_bytes_from_did_key(did) {
                Ok(pubkey_bytes) => {
                    // Check that at least one verification method has matching key
                    let pubkey_multibase =
                        format!("z{}", bs58::encode(&pubkey_bytes).into_string());
                    let has_matching_key = verification_methods
                        .iter()
                        .any(|vm| vm["publicKeyMultibase"].as_str() == Some(&pubkey_multibase));
                    if !has_matching_key {
                        errors
                            .push("No verificationMethod matches the DID's public key".to_string());
                    }
                }
                Err(e) => {
                    errors.push(format!("Failed to extract pubkey from DID: {}", e));
                }
            }
        }

        // Check authentication is present
        if document["authentication"]
            .as_array()
            .is_none_or(|a| a.is_empty())
        {
            errors.push("Missing or empty 'authentication' field".to_string());
        }

        Ok(serde_json::json!({
            "valid": errors.is_empty(),
            "did": did,
            "errors": errors,
            "verification_methods": verification_methods.len(),
        }))
    }

    /// Create a Nostr keypair linked to an identity.
    pub(in crate::api::rpc) async fn handle_identity_create_nostr_key(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();
        let id = params
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: id"))?;

        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let pubkey_hex = manager.create_nostr_key(id).await?;

        // Derive npub (bech32 NIP-19) from hex
        let npub = nostr_sdk::PublicKey::from_hex(&pubkey_hex)
            .ok()
            .and_then(|pk| pk.to_bech32().ok());

        Ok(serde_json::json!({
            "nostr_pubkey": pubkey_hex,
            "nostr_npub": npub,
        }))
    }

    /// Sign a Nostr event with an identity's Nostr key.
    ///
    /// Accepts either:
    ///   - `event_hash` (hex) + `id` — sign a pre-computed hash
    ///   - `event` (full event object) — compute NIP-01 hash, fill pubkey, sign
    /// If `id` is omitted, uses the default identity. Linked identities take
    /// only `event`: their remote signer signs it and the result is verified.
    pub(in crate::api::rpc) async fn handle_identity_nostr_sign(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();
        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let (records, _) = manager.list().await?;

        // Resolve identity: prefer explicit id, then default, then any with Nostr key
        let id = if let Some(id) = params.get("id").and_then(|v| v.as_str()) {
            id.to_string()
        } else {
            // Prefer an identity with a Nostr key
            records
                .iter()
                .find(|r| r.nostr_pubkey.is_some())
                .map(|r| r.id.clone())
                .ok_or_else(|| anyhow::anyhow!("No identity with Nostr key found"))?
        };

        let identity = records
            .iter()
            .find(|r| r.id == id)
            .ok_or_else(|| anyhow::anyhow!("Identity not found: {}", id))?;
        let pubkey_hex = identity
            .nostr_pubkey
            .clone()
            .ok_or_else(|| anyhow::anyhow!("Identity has no Nostr key"))?;

        let linked = identity.origin == IdentityOrigin::Linked;
        if linked && params.get("event_hash").is_some() {
            anyhow::bail!("linked identities sign full events only");
        }

        if let Some(event_hash) = params.get("event_hash").and_then(|v| v.as_str()) {
            // Direct hash signing
            let signature = manager.nostr_sign(&id, event_hash).await?;
            return Ok(serde_json::json!({ "signature": signature }));
        }

        // Full event signing: compute NIP-01 event hash
        let event = params
            .get("event")
            .ok_or_else(|| anyhow::anyhow!("Missing 'event' or 'event_hash' parameter"))?;

        let kind = event.get("kind").and_then(|v| v.as_u64()).unwrap_or(1);
        let content = event.get("content").and_then(|v| v.as_str()).unwrap_or("");
        let given_created_at = event.get("created_at").and_then(|v| v.as_u64());
        let created_at = given_created_at.unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
        });
        let tags = event
            .get("tags")
            .cloned()
            .unwrap_or_else(|| serde_json::json!([]));

        if linked {
            let pubkey = nostr_sdk::PublicKey::from_hex(&pubkey_hex)
                .context("Invalid Nostr key on identity")?;
            let kind = u16::try_from(kind).map_err(|_| anyhow::anyhow!("Invalid event kind"))?;
            let tag_list: Vec<Vec<String>> = serde_json::from_value(tags.clone())
                .map_err(|_| anyhow::anyhow!("Invalid event tags: expected arrays of strings"))?;
            let tag_list = tag_list
                .into_iter()
                .map(nostr_sdk::Tag::parse)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| anyhow::anyhow!("Invalid event tags: a tag is empty"))?;
            // Without a created_at, the timestamp is fixed by the first
            // attempt, so the dashboard's retries share one signer prompt.
            let signed = match given_created_at {
                Some(created_at) => {
                    let unsigned = nostr_sdk::UnsignedEvent::new(
                        pubkey,
                        nostr_sdk::Timestamp::from(created_at),
                        nostr_sdk::Kind::from(kind),
                        tag_list,
                        content,
                    );
                    manager.sign_linked_event(&id, unsigned).await?
                }
                None => {
                    manager
                        .sign_linked_event_now(
                            &id,
                            nostr_sdk::Kind::from(kind),
                            tag_list,
                            content.to_string(),
                        )
                        .await?
                }
            };
            return Ok(serde_json::json!({
                "id": signed.id.to_hex(),
                "pubkey": pubkey_hex,
                "created_at": signed.created_at.as_secs(),
                "kind": kind,
                "tags": tags,
                "content": content,
                "sig": signed.sig.to_string(),
            }));
        }

        // NIP-01 serialization: [0, pubkey, created_at, kind, tags, content]
        let serialized = serde_json::json!([0, pubkey_hex, created_at, kind, tags, content]);
        let serialized_str = serde_json::to_string(&serialized)?;

        // SHA-256 hash
        use sha2::{Digest, Sha256};
        let hash = Sha256::digest(serialized_str.as_bytes());
        let event_hash_hex = hex::encode(hash);

        let signature = manager.nostr_sign(&id, &event_hash_hex).await?;

        // Return the complete signed event
        Ok(serde_json::json!({
            "id": event_hash_hex,
            "pubkey": pubkey_hex,
            "created_at": created_at,
            "kind": kind,
            "tags": tags,
            "content": content,
            "sig": signature,
        }))
    }

    /// Resolve the identity ID from params, falling back to the default identity.
    async fn resolve_identity_id(&self, params: &serde_json::Value) -> Result<String> {
        if let Some(id) = params.get("id").and_then(|v| v.as_str()) {
            return Ok(id.to_string());
        }
        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let (records, default_id) = manager.list().await?;
        // Prefer the default identity
        if let Some(default_id) = default_id {
            return Ok(default_id);
        }
        // Fall back to first identity with a Nostr key, or just the first identity
        records
            .iter()
            .find(|i| i.nostr_pubkey.is_some())
            .or(records.first())
            .map(|i| i.id.clone())
            .ok_or_else(|| anyhow::anyhow!("No identity found"))
    }

    /// NIP-04 encrypt plaintext for a peer.
    pub(in crate::api::rpc) async fn handle_identity_nostr_encrypt_nip04(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();
        let id = self.resolve_identity_id(&params).await?;
        let pubkey = params
            .get("pubkey")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: pubkey"))?;
        let plaintext = params
            .get("plaintext")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: plaintext"))?;

        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let ciphertext = manager.nostr_encrypt_nip04(&id, pubkey, plaintext).await?;

        Ok(serde_json::json!({ "ciphertext": ciphertext }))
    }

    /// NIP-04 decrypt ciphertext from a peer.
    pub(in crate::api::rpc) async fn handle_identity_nostr_decrypt_nip04(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();
        let id = self.resolve_identity_id(&params).await?;
        let pubkey = params
            .get("pubkey")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: pubkey"))?;
        let ciphertext = params
            .get("ciphertext")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: ciphertext"))?;

        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let plaintext = manager.nostr_decrypt_nip04(&id, pubkey, ciphertext).await?;

        Ok(serde_json::json!({ "plaintext": plaintext }))
    }

    /// NIP-44 encrypt plaintext for a peer.
    pub(in crate::api::rpc) async fn handle_identity_nostr_encrypt_nip44(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();
        let id = self.resolve_identity_id(&params).await?;
        let pubkey = params
            .get("pubkey")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: pubkey"))?;
        let plaintext = params
            .get("plaintext")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: plaintext"))?;

        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let ciphertext = manager.nostr_encrypt_nip44(&id, pubkey, plaintext).await?;

        Ok(serde_json::json!({ "ciphertext": ciphertext }))
    }

    /// NIP-44 decrypt ciphertext from a peer.
    pub(in crate::api::rpc) async fn handle_identity_nostr_decrypt_nip44(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();
        let id = self.resolve_identity_id(&params).await?;
        let pubkey = params
            .get("pubkey")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: pubkey"))?;
        let ciphertext = params
            .get("ciphertext")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: ciphertext"))?;

        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let plaintext = manager.nostr_decrypt_nip44(&id, pubkey, ciphertext).await?;

        Ok(serde_json::json!({ "plaintext": plaintext }))
    }

    /// Resolve a remote peer's DID Document over Tor.
    /// Queries the peer's /rpc/ endpoint for identity.resolve-did.
    pub(in crate::api::rpc) async fn handle_identity_resolve_remote_did(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.ok_or_else(|| anyhow::anyhow!("Missing params"))?;
        let onion = params
            .get("onion")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: onion"))?;

        // Build URL for peer's RPC endpoint over Tor
        let host = if onion.ends_with(".onion") {
            onion.to_string()
        } else {
            format!("{}.onion", onion)
        };
        let url = format!("http://{}/rpc/", host);

        // Use SOCKS5 proxy to reach .onion address
        let proxy = reqwest::Proxy::all(crate::constants::TOR_SOCKS_PROXY)
            .context("Failed to create Tor proxy")?;
        let client = reqwest::Client::builder()
            .proxy(proxy)
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .context("Failed to build HTTP client")?;

        let rpc_body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "identity.resolve-did",
            "params": {}
        });

        let resp = client
            .post(&url)
            .json(&rpc_body)
            .send()
            .await
            .context("Failed to connect to peer over Tor")?;

        let body: serde_json::Value = resp.json().await.context("Failed to parse peer response")?;

        // Extract the DID Document from the RPC response
        let document = body
            .get("result")
            .ok_or_else(|| anyhow::anyhow!("Peer returned error or missing result"))?;

        // Cache the resolved DID locally
        let did = document["id"].as_str().unwrap_or("unknown");
        let cache_dir = self.config.data_dir.join("did-cache");
        tokio::fs::create_dir_all(&cache_dir).await.ok();
        let cache_file = cache_dir.join(format!("{}.json", onion.replace('.', "_")));
        let cache_entry = serde_json::json!({
            "document": document,
            "resolved_at": chrono::Utc::now().to_rfc3339(),
            "onion": onion,
        });
        tokio::fs::write(
            &cache_file,
            serde_json::to_string_pretty(&cache_entry).unwrap_or_default(),
        )
        .await
        .ok();

        Ok(serde_json::json!({
            "document": document,
            "did": did,
            "resolved_from": onion,
            "cached": true,
        }))
    }

    /// identity.create-dht-did — Publish an identity's DID to the Mainline DHT.
    pub(in crate::api::rpc) async fn handle_identity_create_dht_did(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.ok_or_else(|| anyhow::anyhow!("Missing params"))?;
        let identity_id = params
            .get("identity_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing identity_id"))?;
        validate_identity_id(identity_id)?;

        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let signing_key = manager.get_signing_key(identity_id).await?;

        let dht_did = did_dht::create_and_publish(&signing_key, &[]).await?;

        // Save the dht_did back to the identity record
        did_dht::save_dht_did(&self.config.data_dir, identity_id, &dht_did).await?;

        Ok(serde_json::json!({
            "dht_did": dht_did,
            "published": true,
        }))
    }

    /// identity.resolve-dht-did — Resolve a did:dht from the DHT.
    pub(in crate::api::rpc) async fn handle_identity_resolve_dht_did(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.ok_or_else(|| anyhow::anyhow!("Missing params"))?;
        let did = params
            .get("did")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing did"))?;

        if !did.starts_with("did:dht:") {
            anyhow::bail!("Not a did:dht identifier");
        }

        let doc = did_dht::resolve(did, None).await?;

        Ok(serde_json::json!({
            "did": did,
            "document": doc,
        }))
    }

    /// identity.refresh-dht-did — Re-publish an identity's did:dht to keep it alive in the DHT.
    pub(in crate::api::rpc) async fn handle_identity_refresh_dht_did(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.ok_or_else(|| anyhow::anyhow!("Missing params"))?;
        let identity_id = params
            .get("identity_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing identity_id"))?;
        validate_identity_id(identity_id)?;

        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let record = manager.get(identity_id).await?;

        if record.dht_did.is_none() {
            anyhow::bail!(
                "Identity has no did:dht — create one first with identity.create-dht-did"
            );
        }

        let signing_key = manager.get_signing_key(identity_id).await?;
        let dht_did = did_dht::create_and_publish(&signing_key, &[]).await?;

        Ok(serde_json::json!({
            "dht_did": dht_did,
            "refreshed": true,
        }))
    }

    /// Update profile metadata for an identity.
    pub(in crate::api::rpc) async fn handle_identity_update_profile(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();
        let id = params
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: id"))?;
        validate_identity_id(id)?;

        let profile = IdentityProfile {
            display_name: params
                .get("display_name")
                .and_then(|v| v.as_str())
                .map(String::from),
            about: params
                .get("about")
                .and_then(|v| v.as_str())
                .map(String::from),
            picture: params
                .get("picture")
                .and_then(|v| v.as_str())
                .map(String::from),
            banner: params
                .get("banner")
                .and_then(|v| v.as_str())
                .map(String::from),
            website: params
                .get("website")
                .and_then(|v| v.as_str())
                .map(String::from),
            nip05: params
                .get("nip05")
                .and_then(|v| v.as_str())
                .map(String::from),
            lud16: params
                .get("lud16")
                .and_then(|v| v.as_str())
                .map(String::from),
        };

        let manager = IdentityManager::new(&self.config.data_dir).await?;
        manager.update_profile(id, profile).await?;

        Ok(serde_json::json!({ "ok": true }))
    }

    /// Publish kind 0 (metadata) profile to every enabled Nostr relay
    /// configured in Manage Relays. Callers can override the default
    /// list by passing `relays: [..]` in params (e.g. to publish to a
    /// single relay for testing).
    pub(in crate::api::rpc) async fn handle_identity_publish_profile(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();
        let id = params
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: id"))?;
        validate_identity_id(id)?;

        let relay_urls: Vec<String> =
            if let Some(arr) = params.get("relays").and_then(|v| v.as_array()) {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .map(|s| s.to_string())
                    .collect()
            } else if let Some(single) = params.get("relay").and_then(|v| v.as_str()) {
                vec![single.to_string()]
            } else {
                // Default: every enabled relay in the user's Manage Relays list.
                let statuses = crate::nostr_relays::list_relays(&self.config.data_dir)
                    .await
                    .unwrap_or_default();
                statuses
                    .into_iter()
                    .filter(|s| s.enabled)
                    .map(|s| s.url)
                    .collect()
            };

        if relay_urls.is_empty() {
            anyhow::bail!("No enabled relays configured; add one under Manage Relays");
        }

        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let outcome = manager.publish_profile(id, &relay_urls).await?;

        Ok(serde_json::json!({
            "event_id": outcome.event_id,
            "accepted": outcome.accepted,
            "rejected": outcome.rejected,
            "relays_attempted": relay_urls.len(),
            "published": !outcome.accepted.is_empty(),
        }))
    }

    /// Export private keys for an identity — REQUIRES password verification.
    pub(in crate::api::rpc) async fn handle_identity_export_keys(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();
        let id = params
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: id"))?;
        let password = params
            .get("password")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: password"))?;
        validate_identity_id(id)?;

        // Verify password against auth system
        if !self.auth_manager.verify_password(password).await? {
            anyhow::bail!("Invalid password");
        }

        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let keys = manager.export_keys(id).await?;
        let record = manager.get(id).await?;

        Ok(serde_json::json!({
            "id": record.id,
            "name": record.name,
            "pubkey": record.pubkey_hex,
            "did": record.did,
            "nostr_pubkey": record.nostr_pubkey,
            "nostr_npub": record.nostr_npub,
            "ed25519_secret_hex": keys["ed25519_secret_hex"],
            "nostr_secret_hex": keys["nostr_secret_hex"],
            "nostr_nsec": keys["nostr_nsec"],
        }))
    }

    /// identity.dht-status — Check if an identity's did:dht is published and resolvable.
    pub(in crate::api::rpc) async fn handle_identity_dht_status(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.ok_or_else(|| anyhow::anyhow!("Missing params"))?;
        let identity_id = params
            .get("identity_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing identity_id"))?;
        validate_identity_id(identity_id)?;

        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let record = manager.get(identity_id).await?;

        let (published, resolvable) = match &record.dht_did {
            Some(dht_did) => {
                let resolvable = did_dht::resolve(dht_did, None).await.is_ok();
                (true, resolvable)
            }
            None => (false, false),
        };

        Ok(serde_json::json!({
            "identity_id": identity_id,
            "did_key": record.did,
            "dht_did": record.dht_did,
            "published": published,
            "resolvable": resolvable,
        }))
    }
}

/// `name` (required, at most 100 characters) and `purpose` (default
/// personal) for the link methods.
fn link_name_and_purpose(params: &serde_json::Value) -> Result<(String, IdentityPurpose)> {
    let name = params
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Missing required parameter: name"))?;
    if name.len() > 100 {
        anyhow::bail!("Identity name must be 100 characters or fewer");
    }
    let purpose = match params.get("purpose").and_then(|v| v.as_str()) {
        Some("business") => IdentityPurpose::Business,
        Some("anonymous") => IdentityPurpose::Anonymous,
        _ => IdentityPurpose::Personal,
    };
    Ok((name.to_string(), purpose))
}

/// A newly linked identity, in the shape `identity.get` uses.
fn linked_identity_json(record: &IdentityRecord) -> serde_json::Value {
    serde_json::json!({
        "id": record.id,
        "name": record.name,
        "purpose": record.purpose,
        "pubkey": record.pubkey_hex,
        "did": record.did,
        "created_at": record.created_at,
        "nostr_pubkey": record.nostr_pubkey,
        "nostr_npub": record.nostr_npub,
        "profile": record.profile,
        "origin": record.origin,
        "signer": record.signer,
    })
}

/// The `relays` for a `nostrconnect://` pairing: one to [`MAX_RELAYS`]
/// `ws(s)://` URLs.
fn pairing_relays(params: &serde_json::Value) -> Result<Vec<nostr_sdk::RelayUrl>> {
    let relays = params
        .get("relays")
        .and_then(|v| v.as_array())
        .filter(|r| !r.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Missing required parameter: relays"))?;
    if relays.len() > MAX_RELAYS {
        anyhow::bail!("Invalid relays: at most {MAX_RELAYS}");
    }
    relays
        .iter()
        .map(|r| {
            r.as_str()
                .and_then(|r| nostr_sdk::RelayUrl::parse(r).ok())
                .ok_or_else(|| {
                    anyhow::anyhow!("Invalid relay {}: expected a ws:// or wss:// URL", r)
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn deleting_an_identity_drops_its_login_enrolment() {
        let handler = crate::api::rpc::tests_support::test_rpc_handler().await;
        let (handler, dir) = (handler.0, handler.1);
        let auth = crate::auth::AuthManager::new(dir.path().to_path_buf());
        auth.setup_user("password123").await.unwrap();
        let manager = IdentityManager::new(dir.path()).await.unwrap();
        let record = manager
            .create("Signer".to_string(), IdentityPurpose::Personal)
            .await
            .unwrap();
        auth.add_login_signer(crate::auth::LoginSigner {
            identity_id: record.id.clone(),
            pubkey: "ab".repeat(32),
            added_at: "2026-10-03T00:00:00Z".to_string(),
        })
        .await
        .unwrap();

        handler
            .handle_identity_delete(Some(serde_json::json!({ "id": record.id })))
            .await
            .unwrap();
        assert!(auth.login_signers().await.unwrap().is_empty());
        assert!(manager.get(&record.id).await.is_err());
        assert!(auth.verify_password("password123").await.unwrap());
    }

    #[test]
    fn pairing_relays_are_one_to_eight_websocket_urls() {
        let relays = |n: usize| {
            let list: Vec<String> = (0..n)
                .map(|i| format!("wss://relay{i}.example.com"))
                .collect();
            serde_json::json!({ "relays": list })
        };
        assert_eq!(pairing_relays(&relays(1)).unwrap().len(), 1);
        assert_eq!(
            pairing_relays(&relays(MAX_RELAYS)).unwrap().len(),
            MAX_RELAYS
        );
        assert_eq!(
            pairing_relays(&relays(MAX_RELAYS + 1))
                .unwrap_err()
                .to_string(),
            "Invalid relays: at most 8"
        );
        assert_eq!(
            pairing_relays(&relays(0)).unwrap_err().to_string(),
            "Missing required parameter: relays"
        );
        assert!(
            pairing_relays(&serde_json::json!({ "relays": ["https://relay.example.com"] }))
                .unwrap_err()
                .to_string()
                .starts_with("Invalid relay")
        );
    }
}
