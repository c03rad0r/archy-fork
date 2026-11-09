//! Signed connection requests and one-use outbound approval correlations.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

const MAX_REQUESTS: usize = 128;
const REQUEST_TTL_SECS: i64 = 7 * 24 * 60 * 60;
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

async fn save_request(data_dir: &Path, directory: &str, req: &ConnectionRequest) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    validate_id(&req.id)?;
    validate_peer(&req.from_pubkey, &req.from_onion)?;
    let root = data_dir.join(directory);
    tokio::fs::create_dir_all(&root).await?;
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
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(root.join(format!("{}.json", req.id)))
        .await
        .context("Connection request already exists or is unavailable")?;
    file.write_all(&bytes).await?;
    file.sync_all().await?;
    Ok(())
}

/// Persist before sending, so a quick valid reply cannot race request creation.
pub(crate) async fn begin_connection(data_dir: &Path, pubkey: &str, onion: &str) -> Result<String> {
    let _guard = REQUEST_LOCK.lock().await;
    validate_peer(pubkey, onion)?;
    let request = ConnectionRequest {
        id: uuid::Uuid::new_v4().to_string(),
        from_did: crate::identity::did_key_from_pubkey_hex(pubkey)?,
        from_pubkey: pubkey.to_owned(),
        from_onion: onion.to_owned(),
        message: None,
        created_at: chrono::Utc::now().to_rfc3339(),
        authenticated: true,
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
            },
        )
        .await?;
        return Ok(true);
    }
    let path = data_dir
        .join("outbound_connection_requests")
        .join(format!("{id}.json"));
    let bytes = tokio::fs::read(&path)
        .await
        .context("No outstanding connection request")?;
    let request: ConnectionRequest = serde_json::from_slice(&bytes)?;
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
    // Claim before changing trust. A crash preserves this evidence but never
    // makes the same authorization replayable after restart.
    let claimed = path.with_extension("accepted");
    tokio::fs::rename(&path, &claimed).await?;
    let peer = crate::peers::KnownPeer {
        onion: request.from_onion,
        pubkey: request.from_pubkey,
        name: value
            .get("from_name")
            .and_then(|v| v.as_str())
            .map(str::to_owned),
        added_at: Some(chrono::Utc::now().to_rfc3339()),
    };
    if let Err(error) = crate::peers::add_peer(data_dir, peer).await {
        tokio::fs::rename(&claimed, &path)
            .await
            .context("Failed to preserve pending connection after peer write failure")?;
        return Err(error);
    }
    tokio::fs::remove_file(claimed).await?;
    Ok(true)
}
