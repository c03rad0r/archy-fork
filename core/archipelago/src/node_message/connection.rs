//! Signed connection requests and one-use outbound approval correlations.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

const MAX_REQUESTS: usize = 128;
const REQUEST_TTL_SECS: i64 = 7 * 24 * 60 * 60;
const MAX_RECORD_BYTES: u64 = 16 * 1024;
const MAX_EXPIRED_ARCHIVE: usize = 256;
const EXPIRED_RETENTION_SECS: i64 = 30 * 24 * 60 * 60;
const MAX_EVIDENCE_ARCHIVE: usize = 128;
static REQUEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ConnectionRequest {
    pub id: String,
    pub from_did: String,
    pub from_onion: String,
    pub from_pubkey: String,
    pub message: Option<String>,
    pub created_at: String,
    #[serde(default)]
    pub authenticated: bool,
    /// Hash of the complete canonical request payload, including extension fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_hash: Option<String>,
}

fn validate_id(id: &str) -> Result<()> {
    ensure!(
        uuid::Uuid::parse_str(id).is_ok() && id.len() == 36,
        "Invalid connection request ID"
    );
    Ok(())
}

fn validate_peer(pubkey: &str, onion: &str) -> Result<()> {
    ensure!(
        pubkey.len() == 64 && hex::decode(pubkey)?.len() == 32,
        "Invalid peer public key"
    );
    super::validate_onion(onion)
}

async fn archive_inactive(data_dir: &Path, directory: &str) -> Result<()> {
    let root = data_dir.join(directory);
    let mut entries = match tokio::fs::read_dir(&root).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let record = if path.extension().and_then(|s| s.to_str()) == Some("json") {
            match read_request(&path).await {
                Ok(req) if name == format!("{}.json", req.id) => {
                    chrono::DateTime::parse_from_rfc3339(&req.created_at).ok()
                }
                Ok(_) => None,
                Err(_) => None,
            }
        } else {
            None
        };
        let class = match record {
            Some(created) => {
                let age = chrono::Utc::now()
                    .signed_duration_since(created)
                    .num_seconds();
                if (0..=REQUEST_TTL_SECS).contains(&age) {
                    continue;
                }
                if age > REQUEST_TTL_SECS {
                    "expired"
                } else {
                    "evidence"
                }
            }
            None => "evidence",
        };
        // Bounded quarantine preserves malformed files and interrupted claims.
        // Oversize/non-file inputs remain untouched and require operator repair.
        let metadata = tokio::fs::symlink_metadata(&path).await?;
        ensure!(
            metadata.is_file() && metadata.len() <= MAX_RECORD_BYTES,
            "Rate limit: connection evidence needs operator maintenance; original preserved"
        );
        let archive = data_dir
            .join("connection_request_archive")
            .join(directory)
            .join(class);
        tokio::fs::create_dir_all(&archive).await?;
        if class == "expired" {
            compact_expired(&archive, true).await?;
        } else {
            let (count, bytes) = archive_usage(&archive).await?;
            ensure!(count < MAX_EVIDENCE_ARCHIVE
                && bytes + metadata.len() <= MAX_EVIDENCE_ARCHIVE as u64 * MAX_RECORD_BYTES,
                "Rate limit: connection evidence archive is full; operator maintenance required; original preserved");
        }
        tokio::fs::rename(
            &path,
            archive.join(format!("{name}.{}", uuid::Uuid::new_v4())),
        )
        .await?;
        sync_directory_chain(data_dir, &archive).await?;
        tokio::fs::File::open(&root).await?.sync_all().await?;
    }
    let expired = data_dir
        .join("connection_request_archive")
        .join(directory)
        .join("expired");
    if tokio::fs::try_exists(&expired).await? {
        compact_expired(&expired, false).await?;
    }
    Ok(())
}

async fn sync_directory_chain(data_dir: &Path, leaf: &Path) -> Result<()> {
    let mut path = leaf;
    loop {
        tokio::fs::File::open(path).await?.sync_all().await?;
        if path == data_dir {
            return Ok(());
        }
        path = path
            .parent()
            .context("Archive directory escaped data directory")?;
    }
}

async fn archive_usage(root: &Path) -> Result<(usize, u64)> {
    let mut entries = tokio::fs::read_dir(root).await?;
    let (mut count, mut bytes) = (0, 0);
    while let Some(entry) = entries.next_entry().await? {
        let meta = tokio::fs::symlink_metadata(entry.path()).await?;
        ensure!(
            meta.is_file() && meta.len() <= MAX_RECORD_BYTES,
            "Rate limit: connection archive needs operator maintenance; existing evidence preserved"
        );
        count += 1;
        bytes += meta.len();
    }
    Ok((count, bytes))
}

/// Only validated expired requests are compacted. Crash/corrupt evidence is
/// never automatically deleted. All archives are outside acceptance lookup.
async fn compact_expired(root: &Path, reserve_one: bool) -> Result<()> {
    let mut entries = tokio::fs::read_dir(root).await?;
    let mut records = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        let req = read_request(&path).await?;
        let created = chrono::DateTime::parse_from_rfc3339(&req.created_at)?;
        let age = chrono::Utc::now()
            .signed_duration_since(created)
            .num_seconds();
        ensure!(
            age > REQUEST_TTL_SECS,
            "Invalid unexpected active archived request; operator maintenance required"
        );
        records.push((created, path, age));
    }
    records.sort_by_key(|(created, _, _)| *created);
    let excess = records
        .len()
        .saturating_sub(MAX_EXPIRED_ARCHIVE - usize::from(reserve_one));
    let mut removed = false;
    for (index, (_, path, age)) in records.into_iter().enumerate() {
        if index < excess || age > REQUEST_TTL_SECS + EXPIRED_RETENTION_SECS {
            tokio::fs::remove_file(path).await?;
            removed = true;
        }
    }
    if removed {
        tokio::fs::File::open(root).await?.sync_all().await?;
    }
    Ok(())
}

async fn read_request(path: &Path) -> Result<ConnectionRequest> {
    use tokio::io::AsyncReadExt;
    ensure!(
        tokio::fs::symlink_metadata(path).await?.is_file(),
        "Connection record is not a regular file; preserved"
    );
    let file = tokio::fs::File::open(path).await?;
    ensure!(
        file.metadata().await?.len() <= MAX_RECORD_BYTES,
        "Invalid connection record: too large"
    );
    let mut bytes = Vec::new();
    file.take(MAX_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)
        .await?;
    ensure!(
        bytes.len() <= MAX_RECORD_BYTES as usize,
        "Invalid connection record: too large"
    );
    let req: ConnectionRequest = serde_json::from_slice(&bytes)
        .context("Invalid connection record; existing data preserved")?;
    validate_id(&req.id)?;
    validate_peer(&req.from_pubkey, &req.from_onion)?;
    ensure!(
        req.from_did == crate::identity::did_key_from_pubkey_hex(&req.from_pubkey)?,
        "Invalid stored connection identity; original preserved"
    );
    Ok(req)
}

fn payload_hash(value: &serde_json::Value) -> Result<String> {
    Ok(
        blake3::hash(&crate::trust::canonical::to_canonical_bytes(value))
            .to_hex()
            .to_string(),
    )
}

fn ensure_current(req: &ConnectionRequest) -> Result<()> {
    let age = chrono::Utc::now()
        .signed_duration_since(chrono::DateTime::parse_from_rfc3339(&req.created_at)?)
        .num_seconds();
    ensure!(
        (0..=REQUEST_TTL_SECS).contains(&age),
        "Connection request expired or has an invalid creation time"
    );
    Ok(())
}

pub(crate) async fn list_pending_requests(data_dir: &Path) -> Result<Vec<ConnectionRequest>> {
    let _guard = REQUEST_LOCK.lock().await;
    archive_inactive(data_dir, "connection_requests").await?;
    let root = data_dir.join("connection_requests");
    tokio::fs::create_dir_all(&root).await?;
    let mut entries = tokio::fs::read_dir(root).await?;
    let mut requests = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        requests.push(read_request(&entry.path()).await?);
        ensure!(
            requests.len() <= MAX_REQUESTS,
            "Invalid pending request store needs operator maintenance"
        );
    }
    requests.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    Ok(requests)
}

pub(crate) async fn reject_pending_request(data_dir: &Path, id: &str) -> Result<()> {
    let _guard = REQUEST_LOCK.lock().await;
    validate_id(id)?;
    let root = data_dir.join("connection_requests");
    let path = root.join(format!("{id}.json"));
    if !tokio::fs::try_exists(&path).await? {
        return Ok(());
    }
    read_request(&path).await?;
    match tokio::fs::remove_file(path).await {
        Ok(()) => tokio::fs::File::open(root).await?.sync_all().await?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

/// Owner approval and rejection share the ingress lock. A previously listed,
/// expired or already rejected record cannot be used later to change trust.
pub(crate) async fn accept_pending_request(data_dir: &Path, id: &str) -> Result<ConnectionRequest> {
    let _guard = REQUEST_LOCK.lock().await;
    validate_id(id)?;
    archive_inactive(data_dir, "connection_requests").await?;
    let path = data_dir
        .join("connection_requests")
        .join(format!("{id}.json"));
    let req = read_request(&path)
        .await
        .context("No outstanding connection request")?;
    ensure!(
        req.id == id && req.authenticated,
        "Unauthorized: legacy request must be sent again with a signature"
    );
    validate_peer(&req.from_pubkey, &req.from_onion)?;
    ensure!(
        req.from_did == crate::identity::did_key_from_pubkey_hex(&req.from_pubkey)?,
        "Connection DID differs from authenticated sender"
    );
    ensure_current(&req)?;
    let peer = crate::peers::KnownPeer {
        onion: req.from_onion.clone(),
        pubkey: req.from_pubkey.clone(),
        name: None,
        added_at: Some(chrono::Utc::now().to_rfc3339()),
    };
    commit_peer(data_dir, &path, peer).await?;
    Ok(req)
}

async fn save_request(data_dir: &Path, directory: &str, req: &ConnectionRequest) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    validate_id(&req.id)?;
    validate_peer(&req.from_pubkey, &req.from_onion)?;
    archive_inactive(data_dir, directory).await?;
    let root = data_dir.join(directory);
    tokio::fs::create_dir_all(&root).await?;
    let path = root.join(format!("{}.json", req.id));
    if tokio::fs::try_exists(&path).await? {
        let existing = read_request(&path).await?;
        // Exact authenticated redelivery is acknowledged without extending its
        // lifetime or changing bytes. Legacy records cannot establish this proof.
        ensure!(
            existing.authenticated
                && req.authenticated
                && existing.id == req.id
                && existing.from_pubkey == req.from_pubkey
                && existing.from_onion == req.from_onion
                && existing.from_did == req.from_did
                && req.payload_hash.is_some()
                && existing.payload_hash == req.payload_hash,
            "Connection request ID already belongs to a different payload"
        );
        return Ok(());
    }
    let mut entries = tokio::fs::read_dir(&root).await?;
    let mut count = 0;
    while entries.next_entry().await?.is_some() {
        count += 1;
    }
    ensure!(
        count < MAX_REQUESTS,
        "Rate limit: too many pending connection requests"
    );
    let bytes = serde_json::to_vec(req)?;
    ensure!(
        bytes.len() <= MAX_RECORD_BYTES as usize,
        "Connection request record exceeds size limit"
    );
    let temporary = root.join(format!(".pending-{}", uuid::Uuid::new_v4()));
    let result = async {
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .await?;
        file.write_all(&bytes).await?;
        file.sync_all().await?;
        // Publish without replacing a concurrently created record.
        tokio::fs::hard_link(&temporary, &path).await?;
        tokio::fs::remove_file(&temporary).await?;
        sync_directory_chain(data_dir, &root).await?;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&temporary).await;
    }
    result
}

/// Persist before sending, so a quick valid reply cannot race request creation.
pub(crate) async fn begin_connection(data_dir: &Path, pubkey: &str, onion: &str) -> Result<String> {
    begin_connection_with_payload(data_dir, pubkey, onion, None).await
}

/// Retry an identical owner request using its still-live correlation. A lost
/// response must not fill the queue with new authorizations for the same action.
pub(crate) async fn begin_connection_with_payload(
    data_dir: &Path,
    pubkey: &str,
    onion: &str,
    payload: Option<&serde_json::Value>,
) -> Result<String> {
    let _guard = REQUEST_LOCK.lock().await;
    validate_peer(pubkey, onion)?;
    archive_inactive(data_dir, "outbound_connection_requests").await?;
    let fingerprint = payload.map(payload_hash).transpose()?;
    if let Some(expected) = fingerprint.as_ref() {
        let root = data_dir.join("outbound_connection_requests");
        if tokio::fs::try_exists(&root).await? {
            let mut entries = tokio::fs::read_dir(&root).await?;
            while let Some(entry) = entries.next_entry().await? {
                if entry.path().extension().and_then(|s| s.to_str()) != Some("json") {
                    continue;
                }
                let pending = read_request(&entry.path()).await?;
                if pending.authenticated
                    && pending.from_pubkey == pubkey
                    && pending.from_onion == onion
                    && pending.payload_hash.as_ref() == Some(expected)
                {
                    validate_id(&pending.id)?;
                    ensure_current(&pending)?;
                    return Ok(pending.id);
                }
            }
        }
    }
    let request = ConnectionRequest {
        id: uuid::Uuid::new_v4().to_string(),
        from_did: crate::identity::did_key_from_pubkey_hex(pubkey)?,
        from_pubkey: pubkey.to_owned(),
        from_onion: onion.to_owned(),
        message: None,
        created_at: chrono::Utc::now().to_rfc3339(),
        authenticated: true,
        payload_hash: fingerprint,
    };
    save_request(data_dir, "outbound_connection_requests", &request).await?;
    Ok(request.id)
}

/// Called only after verifying the signed envelope, including its destination.
/// Returns false for ordinary chat/relay messages.
pub(crate) async fn handle_connection(
    data_dir: &Path,
    sender: &str,
    value: &serde_json::Value,
) -> Result<bool> {
    let kind = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if !matches!(kind, "connection_request" | "connection_accepted") {
        return Ok(false);
    }
    let _guard = REQUEST_LOCK.lock().await;
    let text = |key| {
        value
            .get(key)
            .and_then(|v| v.as_str())
            .context("Missing connection field")
    };
    let id = text("request_id")?;
    validate_id(id)?;
    let onion = text("from_onion")?;
    let pubkey = text("from_pubkey")?;
    ensure!(
        pubkey == sender,
        "Connection identity differs from authenticated sender"
    );
    validate_peer(pubkey, onion)?;
    ensure!(
        value
            .get("from_name")
            .and_then(|v| v.as_str())
            .is_none_or(|s| s.len() <= 256),
        "Connection name too long"
    );
    let did = crate::identity::did_key_from_pubkey_hex(pubkey)?;
    if kind == "connection_request" {
        ensure!(
            text("from_did")? == did,
            "Connection DID differs from authenticated sender"
        );
        let message = value.get("message").and_then(|v| v.as_str());
        ensure!(
            message.is_none_or(|s| s.len() <= 4096),
            "Connection message too long"
        );
        save_request(
            data_dir,
            "connection_requests",
            &ConnectionRequest {
                id: id.to_owned(),
                from_did: did,
                from_onion: onion.to_owned(),
                from_pubkey: pubkey.to_owned(),
                message: message.map(str::to_owned),
                created_at: chrono::Utc::now().to_rfc3339(),
                authenticated: true,
                payload_hash: Some(payload_hash(value)?),
            },
        )
        .await?;
        return Ok(true);
    }
    let path = data_dir
        .join("outbound_connection_requests")
        .join(format!("{id}.json"));
    let request = read_request(&path)
        .await
        .context("No outstanding connection request")?;
    let age = chrono::Utc::now()
        .signed_duration_since(chrono::DateTime::parse_from_rfc3339(&request.created_at)?)
        .num_seconds();
    ensure!(
        request.authenticated
            && request.id == id
            && request.from_pubkey == sender
            && request.from_onion.trim_end_matches(".onion") == onion.trim_end_matches(".onion")
            && (0..=REQUEST_TTL_SECS).contains(&age),
        "Connection acceptance does not match an outstanding request"
    );
    let peer = crate::peers::KnownPeer {
        onion: request.from_onion,
        pubkey: request.from_pubkey,
        name: value
            .get("from_name")
            .and_then(|v| v.as_str())
            .map(str::to_owned),
        added_at: Some(chrono::Utc::now().to_rfc3339()),
    };
    commit_peer(data_dir, &path, peer).await?;
    Ok(true)
}

async fn commit_peer(data_dir: &Path, path: &Path, peer: crate::peers::KnownPeer) -> Result<()> {
    // Detect existing store damage before consuming the authorization.
    crate::peers::load_peers(data_dir).await?;
    // Claim before changing trust. A crash preserves this evidence but never
    // makes the same authorization replayable after restart.
    let claimed = path.with_extension("accepted");
    ensure!(
        !tokio::fs::try_exists(&claimed).await?,
        "Existing claimed evidence preserved"
    );
    tokio::fs::rename(path, &claimed).await?;
    tokio::fs::File::open(path.parent().expect("request parent"))
        .await?
        .sync_all()
        .await?;
    if let Err(error) = crate::peers::add_peer(data_dir, peer).await {
        // A post-rename durability failure can mean trust was already visible.
        // Never reopen an ambiguously consumed authorization.
        return Err(error).context(
            "Peer mutation failed; claimed evidence preserved, send a new request to retry",
        );
    }
    tokio::fs::remove_file(claimed).await?;
    tokio::fs::File::open(path.parent().expect("request parent"))
        .await?
        .sync_all()
        .await?;
    Ok(())
}

#[cfg(test)]
mod security_connection_retry_tests {
    use super::*;
    use serde_json::json;

    fn peer() -> (String, String) {
        ("42".repeat(32), format!("{}.onion", "a".repeat(56)))
    }

    #[tokio::test]
    async fn security_failed_transport_retries_reuse_exact_request_and_acceptance_stays_one_use() {
        let dir = tempfile::tempdir().unwrap();
        let (key, onion) = peer();
        let payload = json!({"type":"connection_request", "message":"original"});
        let id = begin_connection_with_payload(dir.path(), &key, &onion, Some(&payload))
            .await
            .unwrap();
        let root = dir.path().join("outbound_connection_requests");
        let path = root.join(format!("{id}.json"));
        let original = std::fs::read(&path).unwrap();
        // No response, as with an offline peer or an ambiguous lost reply.
        for _ in 0..MAX_REQUESTS + 2 {
            assert_eq!(
                begin_connection_with_payload(dir.path(), &key, &onion, Some(&payload))
                    .await
                    .unwrap(),
                id
            );
        }
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        assert_eq!(std::fs::read(&path).unwrap(), original);
        let changed = json!({"type":"connection_request", "message":"changed"});
        let other = begin_connection_with_payload(dir.path(), &key, &onion, Some(&changed))
            .await
            .unwrap();
        assert_ne!(id, other);
        let acceptance = json!({"type":"connection_accepted", "request_id":id, "from_pubkey":key, "from_onion":onion});
        assert!(handle_connection(dir.path(), &key, &acceptance)
            .await
            .unwrap());
        let trusted = std::fs::read(dir.path().join("peers.json")).unwrap();
        assert!(handle_connection(dir.path(), &key, &acceptance)
            .await
            .is_err());
        assert_eq!(
            std::fs::read(dir.path().join("peers.json")).unwrap(),
            trusted
        );
        assert!(root.join(format!("{other}.json")).exists());
    }

    #[tokio::test]
    async fn security_expired_and_claimed_requests_are_preserved_outside_active_quota() {
        let dir = tempfile::tempdir().unwrap();
        let (key, onion) = peer();
        let root = dir.path().join("outbound_connection_requests");
        std::fs::create_dir_all(&root).unwrap();
        let mut evidence = Vec::new();
        for index in 0..MAX_REQUESTS {
            let id = uuid::Uuid::new_v4().to_string();
            let request = ConnectionRequest {
                id: id.clone(),
                from_pubkey: key.clone(),
                from_onion: onion.clone(),
                from_did: crate::identity::did_key_from_pubkey_hex(&key).unwrap(),
                message: None,
                created_at: (chrono::Utc::now() - chrono::Duration::seconds(REQUEST_TTL_SECS + 1))
                    .to_rfc3339(),
                authenticated: true,
                payload_hash: None,
            };
            let bytes = serde_json::to_vec(&request).unwrap();
            std::fs::write(
                root.join(format!(
                    "{id}.{}",
                    if index == 0 { "accepted" } else { "json" }
                )),
                &bytes,
            )
            .unwrap();
            evidence.push(bytes);
        }
        begin_connection(dir.path(), &key, &onion).await.unwrap();
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        let archive = dir
            .path()
            .join("connection_request_archive/outbound_connection_requests");
        let mut preserved: Vec<Vec<u8>> = std::fs::read_dir(archive)
            .unwrap()
            .flat_map(|entry| std::fs::read_dir(entry.unwrap().path()).unwrap())
            .map(|entry| std::fs::read(entry.unwrap().path()).unwrap())
            .collect();
        evidence.sort();
        preserved.sort();
        assert_eq!(preserved, evidence);
        assert!(!dir.path().join("peers.json").exists());
    }

    #[tokio::test]
    async fn security_expired_archive_compacts_only_expired_records_and_never_reactivates_them() {
        let dir = tempfile::tempdir().unwrap();
        let (key, onion) = peer();
        let active = dir.path().join("outbound_connection_requests");
        let archive = dir
            .path()
            .join("connection_request_archive/outbound_connection_requests");
        std::fs::create_dir_all(&active).unwrap();
        std::fs::create_dir_all(archive.join("expired")).unwrap();
        std::fs::create_dir_all(archive.join("evidence")).unwrap();
        let evidence = archive.join("evidence/claim.accepted");
        std::fs::write(&evidence, b"interrupted claim evidence").unwrap();
        let mut last_id = String::new();
        for n in 0..MAX_EXPIRED_ARCHIVE + 3 {
            let id = uuid::Uuid::new_v4().to_string();
            let req = ConnectionRequest {
                id: id.clone(),
                from_pubkey: key.clone(),
                from_onion: onion.clone(),
                from_did: crate::identity::did_key_from_pubkey_hex(&key).unwrap(),
                message: None,
                authenticated: true,
                payload_hash: None,
                created_at: (chrono::Utc::now()
                    - chrono::Duration::seconds(REQUEST_TTL_SECS + 1 + n as i64))
                .to_rfc3339(),
            };
            std::fs::write(
                archive.join("expired").join(&id),
                serde_json::to_vec(&req).unwrap(),
            )
            .unwrap();
            last_id = id;
        }
        let too_old = archive.join("expired/retention-elapsed");
        let mut old: ConnectionRequest =
            serde_json::from_slice(&std::fs::read(archive.join("expired").join(&last_id)).unwrap())
                .unwrap();
        old.created_at = (chrono::Utc::now()
            - chrono::Duration::seconds(REQUEST_TTL_SECS + EXPIRED_RETENTION_SECS + 1))
        .to_rfc3339();
        std::fs::write(&too_old, serde_json::to_vec(&old).unwrap()).unwrap();
        begin_connection(dir.path(), &key, &onion).await.unwrap();
        assert_eq!(
            std::fs::read_dir(archive.join("expired")).unwrap().count(),
            MAX_EXPIRED_ARCHIVE
        );
        assert!(!too_old.exists());
        assert_eq!(
            std::fs::read(evidence).unwrap(),
            b"interrupted claim evidence"
        );
        let accepted = json!({"type":"connection_accepted", "request_id":last_id, "from_pubkey":key, "from_onion":onion});
        assert!(handle_connection(dir.path(), &key, &accepted)
            .await
            .is_err());
        assert!(!dir.path().join("peers.json").exists());
    }

    #[tokio::test]
    async fn security_evidence_quota_preserves_every_byte_and_requires_operator_maintenance() {
        let dir = tempfile::tempdir().unwrap();
        let (key, onion) = peer();
        let active = dir.path().join("outbound_connection_requests");
        let archive = dir
            .path()
            .join("connection_request_archive/outbound_connection_requests/evidence");
        std::fs::create_dir_all(&active).unwrap();
        std::fs::create_dir_all(&archive).unwrap();
        for n in 0..MAX_EVIDENCE_ARCHIVE {
            std::fs::write(archive.join(n.to_string()), format!("evidence-{n}")).unwrap();
        }
        let corrupt = active.join("corrupt.json");
        std::fs::write(&corrupt, b"corrupt original").unwrap();
        let error = begin_connection(dir.path(), &key, &onion)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("operator maintenance"));
        assert_eq!(std::fs::read(&corrupt).unwrap(), b"corrupt original");
        assert_eq!(std::fs::read_dir(&active).unwrap().count(), 1);
        assert_eq!(
            std::fs::read_dir(&archive).unwrap().count(),
            MAX_EVIDENCE_ARCHIVE
        );
        for n in 0..MAX_EVIDENCE_ARCHIVE {
            assert_eq!(
                std::fs::read(archive.join(n.to_string())).unwrap(),
                format!("evidence-{n}").into_bytes()
            );
        }
    }

    #[tokio::test]
    async fn security_owner_acceptance_requires_current_unrejected_one_use_request() {
        let dir = tempfile::tempdir().unwrap();
        let (key, onion) = peer();
        let id = uuid::Uuid::new_v4().to_string();
        let incoming = json!({"type":"connection_request", "request_id":id,
            "from_pubkey":key, "from_onion":onion,
            "from_did":crate::identity::did_key_from_pubkey_hex(&key).unwrap()});
        handle_connection(dir.path(), &key, &incoming)
            .await
            .unwrap();
        assert_eq!(list_pending_requests(dir.path()).await.unwrap().len(), 1);
        reject_pending_request(dir.path(), &id).await.unwrap();
        assert!(accept_pending_request(dir.path(), &id).await.is_err());
        assert!(!dir.path().join("peers.json").exists());

        handle_connection(dir.path(), &key, &incoming)
            .await
            .unwrap();
        let path = dir
            .path()
            .join("connection_requests")
            .join(format!("{id}.json"));
        let mut stale = read_request(&path).await.unwrap();
        stale.created_at =
            (chrono::Utc::now() - chrono::Duration::seconds(REQUEST_TTL_SECS + 1)).to_rfc3339();
        std::fs::write(&path, serde_json::to_vec(&stale).unwrap()).unwrap();
        assert!(accept_pending_request(dir.path(), &id).await.is_err());
        assert!(!dir.path().join("peers.json").exists());
        assert!(list_pending_requests(dir.path()).await.unwrap().is_empty());

        handle_connection(dir.path(), &key, &incoming)
            .await
            .unwrap();
        accept_pending_request(dir.path(), &id).await.unwrap();
        let trusted = std::fs::read(dir.path().join("peers.json")).unwrap();
        assert!(accept_pending_request(dir.path(), &id).await.is_err());
        assert_eq!(
            std::fs::read(dir.path().join("peers.json")).unwrap(),
            trusted
        );
    }

    #[tokio::test]
    async fn security_peer_store_failure_keeps_correlation_and_original_store_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let (key, onion) = peer();
        let id = begin_connection(dir.path(), &key, &onion).await.unwrap();
        let pending = dir
            .path()
            .join("outbound_connection_requests")
            .join(format!("{id}.json"));
        let original = std::fs::read(&pending).unwrap();
        std::fs::write(dir.path().join("peers.json"), b"damaged peer inventory").unwrap();
        let acceptance = json!({"type":"connection_accepted", "request_id":id, "from_pubkey":key, "from_onion":onion});
        assert!(handle_connection(dir.path(), &key, &acceptance)
            .await
            .is_err());
        assert_eq!(std::fs::read(&pending).unwrap(), original);
        assert_eq!(
            std::fs::read(dir.path().join("peers.json")).unwrap(),
            b"damaged peer inventory"
        );
    }
}
