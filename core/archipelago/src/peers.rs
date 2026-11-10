//! Known peer nodes for P2P discovery and connection.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use tokio::fs;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnownPeer {
    pub onion: String,
    pub pubkey: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub added_at: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct PeersFile {
    pub peers: Vec<KnownPeer>,
}

const PEERS_FILE: &str = "peers.json";
static PEERS_WRITE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub async fn load_peers(data_dir: &Path) -> Result<Vec<KnownPeer>> {
    let path = data_dir.join(PEERS_FILE);
    match fs::symlink_metadata(&path).await {
        Ok(meta) => anyhow::ensure!(
            meta.is_file(),
            "Peer store is not a regular file; preserved"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).context("Failed to inspect peers file"),
    }
    let content = fs::read(&path).await.context("Failed to read peers file")?;
    let file: PeersFile =
        serde_json::from_slice(&content).context("Invalid peers file; existing data preserved")?;
    Ok(file.peers)
}

pub async fn save_peers(data_dir: &Path, peers: &[KnownPeer]) -> Result<()> {
    let _guard = PEERS_WRITE.lock().await;
    // Even an explicit replacement must not silently erase a damaged store.
    load_peers(data_dir).await?;
    save_peers_locked(data_dir, peers).await
}

async fn save_peers_locked(data_dir: &Path, peers: &[KnownPeer]) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    fs::create_dir_all(data_dir)
        .await
        .context("Failed to create data dir")?;
    let path = data_dir.join(PEERS_FILE);
    let temporary = data_dir.join(format!(".peers-{}", uuid::Uuid::new_v4()));
    let content = serde_json::to_vec_pretty(&PeersFile {
        peers: peers.to_vec(),
    })?;
    let result = async {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .await?;
        file.write_all(&content).await?;
        file.sync_all().await?;
        fs::rename(&temporary, &path).await?;
        fs::File::open(data_dir).await?.sync_all().await?;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if result.is_err() {
        let _ = fs::remove_file(&temporary).await;
    }
    result.context("Failed to atomically save peers")
}

pub async fn add_peer(data_dir: &Path, peer: KnownPeer) -> Result<Vec<KnownPeer>> {
    // Self-add guard: skip if the candidate pubkey matches our own identity.
    // Auto-peering paths (e.g., node-message receive handler) can otherwise
    // echo-back our own pubkey when messages bounce through federation, which
    // ended up in users' peer lists as a phantom "self-peer" entry.
    if is_own_pubkey(data_dir, &peer.pubkey).await {
        return load_peers(data_dir).await;
    }
    let _guard = PEERS_WRITE.lock().await;
    let mut peers = load_peers(data_dir).await?;
    let exists = peers.iter().any(|p| p.pubkey == peer.pubkey);
    if !exists {
        peers.push(peer);
        save_peers_locked(data_dir, &peers).await?;
    }
    Ok(peers)
}

/// Reads `data_dir/identity/node_key.pub` and compares to `candidate` (hex).
/// Returns false on any I/O or format issue — guard is best-effort; a real
/// peer with a colliding pubkey is impossible, so a false negative just
/// means the entry is added normally.
async fn is_own_pubkey(data_dir: &Path, candidate: &str) -> bool {
    let path = data_dir.join("identity/node_key.pub");
    let bytes = match tokio::fs::read(&path).await {
        Ok(b) => b,
        Err(_) => return false,
    };
    let own_hex = hex::encode(&bytes);
    own_hex.eq_ignore_ascii_case(candidate.trim())
}

pub async fn remove_peer(data_dir: &Path, pubkey: &str) -> Result<Vec<KnownPeer>> {
    let _guard = PEERS_WRITE.lock().await;
    let mut peers = load_peers(data_dir).await?;
    peers.retain(|p| p.pubkey != pubkey);
    save_peers_locked(data_dir, &peers).await?;
    Ok(peers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn security_concurrent_peer_additions_and_removals_preserve_unrelated_records() {
        let dir = tempfile::tempdir().unwrap();
        let mut initial = vec![make_peer("keep", "keep.onion")];
        for n in 0..16 {
            initial.push(make_peer(&format!("remove-{n}"), "old.onion"));
        }
        save_peers(dir.path(), &initial).await.unwrap();
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(33));
        let mut tasks = tokio::task::JoinSet::new();
        for n in 0..16 {
            for removing in [false, true] {
                let root = dir.path().to_owned();
                let barrier = barrier.clone();
                tasks.spawn(async move {
                    barrier.wait().await;
                    if removing {
                        remove_peer(&root, &format!("remove-{n}")).await
                    } else {
                        add_peer(&root, make_peer(&format!("new-{n}"), "new.onion")).await
                    }
                });
            }
        }
        barrier.wait().await;
        while let Some(result) = tasks.join_next().await {
            result.unwrap().unwrap();
        }
        let peers = load_peers(dir.path()).await.unwrap();
        assert_eq!(peers.len(), 17);
        assert!(peers.iter().any(|p| p.pubkey == "keep"));
        assert!(peers.iter().all(|p| !p.pubkey.starts_with("remove-")));
        for n in 0..16 {
            assert!(peers.iter().any(|p| p.pubkey == format!("new-{n}")));
        }
    }

    #[tokio::test]
    async fn security_corrupt_peer_inventory_is_never_replaced_by_mutation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PEERS_FILE);
        std::fs::write(&path, b"damaged peer inventory").unwrap();
        assert!(load_peers(dir.path()).await.is_err());
        assert!(add_peer(dir.path(), make_peer("new", "new.onion"))
            .await
            .is_err());
        assert!(remove_peer(dir.path(), "old").await.is_err());
        assert!(save_peers(dir.path(), &[]).await.is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"damaged peer inventory");
    }

    #[tokio::test]
    async fn security_peer_replacement_keeps_existing_readers_on_complete_old_bytes() {
        use std::io::Read;
        let dir = tempfile::tempdir().unwrap();
        save_peers(dir.path(), &[make_peer("keep", "keep.onion")])
            .await
            .unwrap();
        let path = dir.path().join(PEERS_FILE);
        let original = std::fs::read(&path).unwrap();
        let mut retained = std::fs::File::open(&path).unwrap();
        add_peer(dir.path(), make_peer("new", "new.onion"))
            .await
            .unwrap();
        let mut observed = Vec::new();
        retained.read_to_end(&mut observed).unwrap();
        assert_eq!(observed, original);
        assert_eq!(load_peers(dir.path()).await.unwrap().len(), 2);
    }

    fn make_peer(pubkey: &str, onion: &str) -> KnownPeer {
        KnownPeer {
            onion: onion.to_string(),
            pubkey: pubkey.to_string(),
            name: None,
            added_at: None,
        }
    }

    #[test]
    fn test_peers_file_default_is_empty() {
        let pf = PeersFile::default();
        assert!(pf.peers.is_empty());
    }

    #[test]
    fn test_known_peer_serialization_roundtrip() {
        let peer = KnownPeer {
            onion: "abc123.onion".to_string(),
            pubkey: "02aabbcc".to_string(),
            name: Some("My Node".to_string()),
            added_at: Some("2025-01-01T00:00:00Z".to_string()),
        };
        let json = serde_json::to_string(&peer).unwrap();
        let parsed: KnownPeer = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.onion, "abc123.onion");
        assert_eq!(parsed.pubkey, "02aabbcc");
        assert_eq!(parsed.name, Some("My Node".to_string()));
    }

    #[test]
    fn test_known_peer_optional_fields_default() {
        // name and added_at should default to None when missing
        let json = r#"{"onion": "test.onion", "pubkey": "deadbeef"}"#;
        let peer: KnownPeer = serde_json::from_str(json).unwrap();
        assert!(peer.name.is_none());
        assert!(peer.added_at.is_none());
    }

    #[tokio::test]
    async fn test_load_peers_returns_empty_when_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let peers = load_peers(dir.path()).await.unwrap();
        assert!(peers.is_empty());
    }

    #[tokio::test]
    async fn test_save_and_load_peers_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let peers = vec![
            make_peer("pub1", "onion1.onion"),
            make_peer("pub2", "onion2.onion"),
        ];
        save_peers(dir.path(), &peers).await.unwrap();
        let loaded = load_peers(dir.path()).await.unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].pubkey, "pub1");
        assert_eq!(loaded[1].onion, "onion2.onion");
    }

    #[tokio::test]
    async fn test_add_peer_appends_new() {
        let dir = tempfile::tempdir().unwrap();
        let peer = make_peer("pubkey-a", "a.onion");
        let result = add_peer(dir.path(), peer).await.unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].pubkey, "pubkey-a");

        // Add a second peer
        let peer2 = make_peer("pubkey-b", "b.onion");
        let result = add_peer(dir.path(), peer2).await.unwrap();
        assert_eq!(result.len(), 2);
    }

    #[tokio::test]
    async fn test_add_peer_deduplicates_by_pubkey() {
        let dir = tempfile::tempdir().unwrap();
        let peer = make_peer("same-key", "first.onion");
        add_peer(dir.path(), peer).await.unwrap();

        // Adding a peer with the same pubkey should not duplicate
        let peer_dup = make_peer("same-key", "second.onion");
        let result = add_peer(dir.path(), peer_dup).await.unwrap();
        assert_eq!(result.len(), 1);
        // Original should be kept (not replaced)
        assert_eq!(result[0].onion, "first.onion");
    }

    #[tokio::test]
    async fn test_remove_peer_by_pubkey() {
        let dir = tempfile::tempdir().unwrap();
        add_peer(dir.path(), make_peer("key-1", "a.onion"))
            .await
            .unwrap();
        add_peer(dir.path(), make_peer("key-2", "b.onion"))
            .await
            .unwrap();
        add_peer(dir.path(), make_peer("key-3", "c.onion"))
            .await
            .unwrap();

        let result = remove_peer(dir.path(), "key-2").await.unwrap();
        assert_eq!(result.len(), 2);
        assert!(result.iter().all(|p| p.pubkey != "key-2"));
    }

    #[tokio::test]
    async fn test_remove_nonexistent_peer_is_noop() {
        let dir = tempfile::tempdir().unwrap();
        add_peer(dir.path(), make_peer("key-1", "a.onion"))
            .await
            .unwrap();

        // Removing a pubkey that doesn't exist should succeed but not change the list
        let result = remove_peer(dir.path(), "nonexistent").await.unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].pubkey, "key-1");
    }
}
