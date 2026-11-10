//! DWN (Decentralized Web Node) sync protocol.
//!
//! Manages syncing DWN data between the local node and connected peers.
//! Communicates with the DWN server container via its HTTP API.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use tokio::fs;

const DWN_SYNC_FILE: &str = "dwn/sync_state.json";

/// DWN sync status.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum SyncStatus {
    #[default]
    Idle,
    Syncing,
    Synced,
    Error,
}

/// DWN sync state persisted to disk.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DwnSyncState {
    pub status: SyncStatus,
    pub last_sync: Option<String>,
    pub messages_synced: u64,
    pub storage_bytes: u64,
    pub registered_protocols: Vec<String>,
    pub peer_sync_targets: Vec<String>,
}

/// Load DWN sync state from disk.
pub async fn load_sync_state(data_dir: &Path) -> Result<DwnSyncState> {
    let path = data_dir.join(DWN_SYNC_FILE);
    if !path.exists() {
        return Ok(DwnSyncState::default());
    }
    let content = fs::read_to_string(&path)
        .await
        .context("Failed to read DWN sync state")?;
    let state: DwnSyncState = serde_json::from_str(&content).unwrap_or_default();
    Ok(state)
}

/// Save DWN sync state to disk.
pub async fn save_sync_state(data_dir: &Path, state: &DwnSyncState) -> Result<()> {
    let dir = data_dir.join("dwn");
    fs::create_dir_all(&dir)
        .await
        .context("Failed to create dwn dir")?;
    let path = data_dir.join(DWN_SYNC_FILE);
    let content = serde_json::to_string_pretty(state).context("Failed to serialize DWN state")?;
    fs::write(&path, content)
        .await
        .context("Failed to write DWN state")?;
    Ok(())
}

/// Query the local DWN server for status information.
pub async fn get_dwn_status() -> Result<DwnStatusResponse> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .context("Failed to build HTTP client")?;

    let res = client
        .get(crate::constants::DWN_HEALTH_URL)
        .send()
        .await
        .context("DWN server not reachable")?;

    if res.status().is_success() {
        Ok(DwnStatusResponse {
            running: true,
            version: "0.4.0".to_string(),
        })
    } else {
        Ok(DwnStatusResponse {
            running: false,
            version: String::new(),
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DwnStatusResponse {
    pub running: bool,
    pub version: String,
}
