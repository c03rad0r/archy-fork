//! Bounded collector retention shared with the local periodic writer.
//! Unverified remote records may expire; local reports and damaged/legacy
//! evidence are protected from that cleanup.
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

pub(crate) const MAX_REPORT_BYTES: usize = 16 * 1024;
const MAX_HISTORY: usize = 16;
const MAX_HISTORY_BYTES: usize = MAX_REPORT_BYTES * MAX_HISTORY + 1024;
const MAX_LEGACY_HISTORY_BYTES: usize = 4 * 1024 * 1024;
const MAX_NODES: usize = 128;
const MAX_TOTAL_BYTES: u64 = 32 * 1024 * 1024;
const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const MAX_EVIDENCE_FILES: usize = 128;
const MAX_EVIDENCE_BYTES: u64 = 32 * 1024 * 1024;
static WRITE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static RATE: std::sync::Mutex<Option<(Instant, u32)>> = std::sync::Mutex::new(None);

fn admit_rate(rate: &std::sync::Mutex<Option<(Instant, u32)>>) -> Result<()> {
    let mut rate = rate.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let (start, count) = rate.get_or_insert((now, 0));
    if now.duration_since(*start) >= Duration::from_secs(60) {
        *start = now;
        *count = 0;
    }
    ensure!(
        *count < 60,
        "Rate limit: collector accepts at most 60 reports per minute"
    );
    *count += 1;
    Ok(())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.ends_with("-history")
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

async fn read_bounded(path: &Path, limit: usize) -> Result<Option<Vec<u8>>> {
    use tokio::io::AsyncReadExt;
    let meta = match tokio::fs::symlink_metadata(path).await {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        meta.is_file() && meta.len() <= limit as u64,
        "Invalid telemetry storage: operator maintenance required; original preserved"
    );
    let mut bytes = Vec::new();
    tokio::fs::File::open(path)
        .await?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    ensure!(
        bytes.len() <= limit,
        "Invalid telemetry storage: exceeds size limit; original preserved"
    );
    Ok(Some(bytes))
}

async fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let root = path
        .parent()
        .context("Missing telemetry parent directory")?;
    tokio::fs::create_dir_all(root).await?;
    let tmp = root.join(format!(".telemetry-{}", uuid::Uuid::new_v4()));
    let result = async {
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .await?;
        file.write_all(bytes).await?;
        file.sync_all().await?;
        tokio::fs::rename(&tmp, path).await?;
        tokio::fs::File::open(root).await?.sync_all().await?;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&tmp).await;
    }
    result
}

/// Idempotent evidence copies: a failed migration retry cannot create more
/// copies of the same original. Evidence exhaustion stops mutation explicitly.
async fn preserve(data_dir: &Path, original: &Path, bytes: &[u8]) -> Result<()> {
    let root = data_dir.join("telemetry-evidence");
    tokio::fs::create_dir_all(&root).await?;
    let name = original
        .file_name()
        .context("Missing telemetry evidence name")?
        .to_string_lossy();
    let target = root.join(format!("{name}.{}", blake3::hash(bytes).to_hex()));
    if let Some(existing) = read_bounded(&target, MAX_LEGACY_HISTORY_BYTES).await? {
        ensure!(
            existing == bytes,
            "Invalid telemetry evidence: original preserved"
        );
        return Ok(());
    }
    let mut entries = tokio::fs::read_dir(&root).await?;
    let (mut count, mut size) = (0, 0u64);
    while let Some(entry) = entries.next_entry().await? {
        let meta = tokio::fs::symlink_metadata(entry.path()).await?;
        ensure!(
            meta.is_file(),
            "Invalid telemetry evidence: operator maintenance required"
        );
        count += 1;
        size = size
            .checked_add(meta.len())
            .context("Invalid evidence size")?;
    }
    ensure!(
        count < MAX_EVIDENCE_FILES && size + bytes.len() as u64 <= MAX_EVIDENCE_BYTES,
        "Rate limit: telemetry evidence full; operator maintenance required; original preserved"
    );
    write_atomic(&target, bytes).await?;
    tokio::fs::File::open(data_dir).await?.sync_all().await?;
    Ok(())
}

async fn local_id(data_dir: &Path) -> Result<Option<String>> {
    if let Some(bytes) = read_bounded(&data_dir.join("telemetry-local-node"), 64).await? {
        let id = String::from_utf8(bytes)?;
        ensure!(
            valid_id(&id),
            "Invalid local telemetry marker; original preserved"
        );
        return Ok(Some(id));
    }
    // Protect the real local node before the first post-upgrade local write.
    if let Some(public) = read_bounded(&data_dir.join("identity/node_key.pub"), 32).await? {
        ensure!(
            public.len() == 32,
            "Invalid local node key; telemetry cleanup refused"
        );
        use sha2::{Digest, Sha256};
        return Ok(Some(
            hex::encode(Sha256::digest(hex::encode(public).as_bytes()))[..16].to_owned(),
        ));
    }
    Ok(None)
}

fn parse_history(bytes: &[u8], id: &str) -> Result<Vec<Value>> {
    let history: Vec<Value> = serde_json::from_slice(bytes)
        .context("Invalid telemetry history: existing records preserved")?;
    ensure!(
        history.len() <= 200
            && history
                .iter()
                .all(|entry| entry.get("node_id").and_then(Value::as_str) == Some(id)),
        "Invalid telemetry history: existing records preserved"
    );
    Ok(history)
}

fn needs_migration(bytes: &[u8], history: &[Value]) -> bool {
    bytes.len() > MAX_HISTORY_BYTES
        || history.len() > MAX_HISTORY
        || history.iter().any(|entry| {
            serde_json::to_vec(entry).map_or(true, |bytes| bytes.len() > MAX_REPORT_BYTES)
        })
}

#[derive(Default)]
struct StoredNode {
    files: Vec<PathBuf>,
    bytes: u64,
    modified: Option<SystemTime>,
}

/// Remove only unverified remote records. Valid legacy histories and malformed
/// inputs are copied to the bounded evidence store before any removal.
async fn retire(data_dir: &Path, id: &str, stored: &StoredNode) -> Result<()> {
    let mut contents = Vec::new();
    let mut damaged = false;
    for path in &stored.files {
        let bytes = read_bounded(path, MAX_LEGACY_HISTORY_BYTES)
            .await?
            .context("Telemetry record disappeared")?;
        let history = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with("-history.json"));
        let (valid, legacy) = if history {
            match parse_history(&bytes, id) {
                Ok(entries) => (true, needs_migration(&bytes, &entries)),
                Err(_) => (false, false),
            }
        } else {
            let value = serde_json::from_slice::<Value>(&bytes).ok();
            (
                value
                    .as_ref()
                    .and_then(|v| v.get("node_id"))
                    .and_then(Value::as_str)
                    == Some(id),
                bytes.len() > MAX_REPORT_BYTES,
            )
        };
        damaged |= !valid;
        contents.push((path, bytes, legacy));
    }
    for (path, bytes, legacy) in &contents {
        if damaged || *legacy {
            preserve(data_dir, path, bytes).await?;
        }
    }
    for (path, _, _) in contents {
        tokio::fs::remove_file(path).await?;
    }
    tokio::fs::File::open(data_dir.join("telemetry-fleet"))
        .await?
        .sync_all()
        .await?;
    Ok(())
}

async fn reserve_capacity(
    data_dir: &Path,
    id: &str,
    local: Option<&str>,
    new_bytes: u64,
) -> Result<()> {
    let root = data_dir.join("telemetry-fleet");
    tokio::fs::create_dir_all(&root).await?;
    let mut entries = tokio::fs::read_dir(&root).await?;
    let mut nodes: BTreeMap<String, StoredNode> = BTreeMap::new();
    let mut scanned = 0;
    while let Some(entry) = entries.next_entry().await? {
        scanned += 1;
        ensure!(
            scanned <= 1024,
            "Rate limit: legacy telemetry inventory needs operator maintenance"
        );
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let node = name
            .strip_suffix("-history.json")
            .or_else(|| name.strip_suffix(".json"));
        let Some(node) = node.filter(|id| valid_id(id)) else {
            let bytes = read_bounded(&path, MAX_LEGACY_HISTORY_BYTES)
                .await?
                .context("Missing telemetry evidence")?;
            preserve(data_dir, &path, &bytes).await?;
            tokio::fs::remove_file(&path).await?;
            continue;
        };
        let meta = tokio::fs::symlink_metadata(&path).await?;
        ensure!(
            meta.is_file(),
            "Invalid telemetry inventory: operator maintenance required; original preserved"
        );
        let record = nodes.entry(node.to_owned()).or_default();
        record.files.push(path);
        record.bytes = record
            .bytes
            .checked_add(meta.len())
            .context("Invalid telemetry storage size")?;
        record.modified = Some(
            record
                .modified
                .unwrap_or(SystemTime::UNIX_EPOCH)
                .max(meta.modified()?),
        );
    }
    let mut total = nodes.values().try_fold(0u64, |sum, record| {
        sum.checked_add(record.bytes)
            .context("Invalid telemetry storage size")
    })?;
    let old = nodes.get(id).map_or(0, |record| record.bytes);
    let mut count = nodes.len() + usize::from(!nodes.contains_key(id));
    let mut remote_count = nodes
        .keys()
        .filter(|node| Some(node.as_str()) != local)
        .count()
        + usize::from(!nodes.contains_key(id) && Some(id) != local);
    let mut candidates: Vec<_> = nodes
        .iter()
        .filter(|(node, _)| node.as_str() != id && Some(node.as_str()) != local)
        .collect();
    candidates.sort_by_key(|(_, record)| record.modified);
    for (node, record) in candidates {
        let stale = record
            .modified
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age > RETENTION);
        if stale
            || count > MAX_NODES
            || remote_count > MAX_NODES - 1
            || total - old + new_bytes > MAX_TOTAL_BYTES
        {
            retire(data_dir, node, record).await?;
            total -= record.bytes;
            count -= 1;
            remote_count -= 1;
        }
    }
    ensure!(
        count <= MAX_NODES
            && remote_count <= MAX_NODES - 1
            && total - old + new_bytes <= MAX_TOTAL_BYTES,
        "Rate limit: telemetry storage needs operator maintenance; local records preserved"
    );
    tokio::fs::File::open(&root).await?.sync_all().await?;
    Ok(())
}

pub(crate) async fn save_report(data_dir: &Path, report: &Value, remote: bool) -> Result<()> {
    save_with_rate(data_dir, report, remote, &RATE).await
}

async fn save_with_rate(
    data_dir: &Path,
    report: &Value,
    remote: bool,
    rate: &std::sync::Mutex<Option<(Instant, u32)>>,
) -> Result<()> {
    let bytes = serde_json::to_vec(report)?;
    ensure!(
        bytes.len() <= MAX_REPORT_BYTES,
        "Invalid telemetry report: exceeds 16 KiB"
    );
    let id = report
        .get("node_id")
        .and_then(Value::as_str)
        .context("Missing collector identity")?;
    ensure!(valid_id(id), "Invalid collector identity");
    // Reject floods before scanning disk or waiting for the writer lock.
    if remote {
        admit_rate(rate)?;
    }
    let _guard = WRITE_LOCK.lock().await;
    let local = if remote {
        local_id(data_dir).await?
    } else {
        Some(id.to_owned())
    };
    ensure!(
        !remote || local.as_deref() != Some(id),
        "Unsigned collector report conflicts with the local node"
    );
    let root = data_dir.join("telemetry-fleet");
    let latest = root.join(format!("{id}.json"));
    let history_path = root.join(format!("{id}-history.json"));
    if remote {
        match tokio::fs::symlink_metadata(&latest).await {
            Ok(meta) => ensure!(
                meta.modified()?.elapsed().unwrap_or_default() >= Duration::from_secs(60),
                "Rate limit: one report per node per minute"
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    if let Some(old) = read_bounded(&latest, MAX_LEGACY_HISTORY_BYTES).await? {
        let valid = serde_json::from_slice::<Value>(&old)
            .ok()
            .and_then(|value| {
                value
                    .get("node_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            });
        if valid.as_deref() != Some(id) || old.len() > MAX_REPORT_BYTES {
            preserve(data_dir, &latest, &old).await?;
        }
    }
    let mut history =
        if let Some(data) = read_bounded(&history_path, MAX_LEGACY_HISTORY_BYTES).await? {
            let mut history = parse_history(&data, id)?;
            if needs_migration(&data, &history) {
                preserve(data_dir, &history_path, &data).await?;
                // Old individual reports may predate the 16 KiB cap. Their bytes
                // remain in evidence even when they cannot fit the active history.
                history.retain(|entry| {
                    serde_json::to_vec(entry).is_ok_and(|bytes| bytes.len() <= MAX_REPORT_BYTES)
                });
            }
            history
        } else {
            Vec::new()
        };
    history.push(report.clone());
    if history.len() > MAX_HISTORY {
        history.drain(..history.len() - MAX_HISTORY);
    }
    let history_bytes = serde_json::to_vec(&history)?;
    ensure!(
        history_bytes.len() <= MAX_HISTORY_BYTES,
        "Invalid telemetry history: exceeds size limit"
    );
    reserve_capacity(
        data_dir,
        id,
        local.as_deref(),
        bytes.len() as u64 + history_bytes.len() as u64,
    )
    .await?;
    write_atomic(&history_path, &history_bytes).await?;
    write_atomic(&latest, &bytes).await?;
    if !remote {
        write_atomic(&data_dir.join("telemetry-local-node"), id.as_bytes()).await?;
    }
    tokio::fs::File::open(data_dir).await?.sync_all().await?;
    Ok(())
}

#[cfg(test)]
mod security_telemetry_limits_tests {
    use super::*;
    use serde_json::json;
    #[tokio::test]
    async fn security_telemetry_flood_and_oversize_leave_existing_reports_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let rate = std::sync::Mutex::new(None);
        let report = json!({"node_id":"node", "version":"fixture", "reported_at":"now"});
        save_with_rate(dir.path(), &report, true, &rate)
            .await
            .unwrap();
        let path = dir.path().join("telemetry-fleet/node.json");
        let before = std::fs::read(&path).unwrap();
        for _ in 0..100 {
            assert!(save_with_rate(
                dir.path(),
                &json!({"node_id":"node", "flood":"replace"}),
                true,
                &rate
            )
            .await
            .is_err());
        }
        assert!(save_with_rate(
            dir.path(),
            &json!({"node_id":"new", "oversize":"x".repeat(MAX_REPORT_BYTES)}),
            true,
            &rate
        )
        .await
        .is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            2
        );
    }
    fn seed_remote(root: &Path, id: &str) {
        std::fs::create_dir_all(root).unwrap();
        let report = json!({"node_id":id, "source":"collector", "trust_level":"unverified"});
        std::fs::write(root.join(format!("{id}.json")), report.to_string()).unwrap();
        std::fs::write(
            root.join(format!("{id}-history.json")),
            json!([report]).to_string(),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn security_telemetry_filled_remote_inventory_recovers_and_reserves_local_slot() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("telemetry-fleet");
        for n in 0..MAX_NODES - 1 {
            seed_remote(&root, &format!("remote-{n}"));
        }
        let rate = std::sync::Mutex::new(None);
        save_with_rate(dir.path(), &json!({"node_id":"new-remote"}), true, &rate)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_dir(&root).unwrap().count(),
            (MAX_NODES - 1) * 2
        );
        save_with_rate(
            dir.path(),
            &json!({"node_id":"local", "local":true}),
            false,
            &rate,
        )
        .await
        .unwrap();
        let local = std::fs::read(root.join("local.json")).unwrap();
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), MAX_NODES * 2);
        save_with_rate(dir.path(), &json!({"node_id":"later-remote"}), true, &rate)
            .await
            .unwrap();
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), MAX_NODES * 2);
        assert_eq!(std::fs::read(root.join("local.json")).unwrap(), local);
        assert!(save_with_rate(
            dir.path(),
            &json!({"node_id":"local", "spoof":true}),
            true,
            &rate
        )
        .await
        .is_err());
        assert_eq!(std::fs::read(root.join("local.json")).unwrap(), local);
        assert!(root.join("later-remote.json").exists());
    }

    #[tokio::test]
    async fn security_telemetry_legacy_history_is_preserved_once_and_active_history_recovers() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("telemetry-fleet");
        seed_remote(&root, "local");
        let path = root.join("local-history.json");
        let old: Vec<_> = (0..200)
            .map(|n| json!({"node_id":"local", "n":n, "payload":"x".repeat(2048)}))
            .collect();
        let original = serde_json::to_vec(&old).unwrap();
        assert!(original.len() > MAX_HISTORY_BYTES);
        std::fs::write(&path, &original).unwrap();
        save_report(dir.path(), &json!({"node_id":"local", "n":200}), false)
            .await
            .unwrap();
        let active: Vec<Value> = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(active.len(), MAX_HISTORY);
        assert_eq!(active.first().unwrap()["n"], 185);
        assert_eq!(active.last().unwrap()["n"], 200);
        let archive = dir.path().join("telemetry-evidence");
        let preserved = std::fs::read_dir(&archive)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(std::fs::read(preserved).unwrap(), original);
        save_report(dir.path(), &json!({"node_id":"local", "n":201}), false)
            .await
            .unwrap();
        assert_eq!(std::fs::read_dir(&archive).unwrap().count(), 1);
        std::fs::write(&path, b"broken history").unwrap();
        assert!(save_report(dir.path(), &json!({"node_id":"local"}), false)
            .await
            .is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"broken history");
    }

    #[tokio::test]
    async fn security_telemetry_evidence_exhaustion_preserves_legacy_original_and_refuses_migration(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("telemetry-fleet");
        seed_remote(&root, "local");
        let evidence = dir.path().join("telemetry-evidence");
        std::fs::create_dir_all(&evidence).unwrap();
        for n in 0..MAX_EVIDENCE_FILES {
            std::fs::write(evidence.join(n.to_string()), b"original").unwrap();
        }
        let path = root.join("local-history.json");
        let original = serde_json::to_vec(&vec![json!({"node_id":"local"}); 200]).unwrap();
        std::fs::write(&path, &original).unwrap();
        assert!(save_report(dir.path(), &json!({"node_id":"local"}), false)
            .await
            .unwrap_err()
            .to_string()
            .contains("operator maintenance"));
        assert_eq!(std::fs::read(path).unwrap(), original);
        assert_eq!(
            std::fs::read_dir(evidence).unwrap().count(),
            MAX_EVIDENCE_FILES
        );
    }

    #[tokio::test]
    async fn security_telemetry_rejected_remote_flood_cannot_block_local_write() {
        let dir = tempfile::tempdir().unwrap();
        let rate = std::sync::Mutex::new(Some((Instant::now(), 60)));
        assert!(
            save_with_rate(dir.path(), &json!({"node_id":"remote"}), true, &rate)
                .await
                .is_err()
        );
        save_with_rate(dir.path(), &json!({"node_id":"local"}), false, &rate)
            .await
            .unwrap();
        assert!(dir.path().join("telemetry-fleet/local.json").exists());
    }
}
