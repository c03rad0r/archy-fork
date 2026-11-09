//! Shared bounds for remote collector ingestion and the local periodic writer.
//! Existing over-limit or malformed files are preserved and refused, never reset.
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{
    path::Path,
    time::{Duration, Instant},
};

pub(crate) const MAX_REPORT_BYTES: usize = 16 * 1024;
const MAX_HISTORY: usize = 16;
const MAX_HISTORY_BYTES: usize = MAX_REPORT_BYTES * MAX_HISTORY + 1024;
const MAX_NODES: usize = 128;
const MAX_TOTAL_BYTES: u64 = 32 * 1024 * 1024;
static WRITE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static RATE: std::sync::Mutex<Option<(Instant, u32)>> = std::sync::Mutex::new(None);

fn admit_rate() -> Result<()> {
    let mut rate = RATE.lock().unwrap_or_else(|e| e.into_inner());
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

pub(crate) async fn save_report(data_dir: &Path, report: &Value, remote: bool) -> Result<()> {
    let bytes = serde_json::to_vec(report)?;
    ensure!(
        bytes.len() <= MAX_REPORT_BYTES,
        "Invalid telemetry report: exceeds 16 KiB"
    );
    let id = report
        .get("node_id")
        .and_then(Value::as_str)
        .context("Missing collector identity")?;
    ensure!(
        !id.is_empty()
            && id.len() <= 64
            && !id.ends_with("-history")
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')),
        "Invalid collector identity"
    );
    let _guard = WRITE_LOCK.lock().await;
    let root = data_dir.join("telemetry-fleet");
    let latest = root.join(format!("{id}.json"));
    let history_path = root.join(format!("{id}-history.json"));
    let mut total = 0u64;
    let mut count = 0usize;
    let mut old_latest = 0u64;
    let mut old_history = 0u64;
    if root.exists() {
        let mut entries = tokio::fs::read_dir(&root).await?;
        while let Some(entry) = entries.next_entry().await? {
            count += 1;
            ensure!(
                count <= MAX_NODES * 2,
                "Rate limit: collector node quota exhausted"
            );
            let metadata = entry.metadata().await?;
            total = total
                .checked_add(metadata.len())
                .context("Invalid collector storage size")?;
            ensure!(
                total <= MAX_TOTAL_BYTES,
                "Rate limit: collector storage quota exhausted"
            );
            if entry.path() == latest {
                old_latest = metadata.len();
                if remote {
                    let age = metadata.modified()?.elapsed().unwrap_or_default();
                    ensure!(
                        age >= Duration::from_secs(60),
                        "Rate limit: one report per node per minute"
                    );
                }
            }
            if entry.path() == history_path {
                old_history = metadata.len();
            }
        }
    }
    let added_files = usize::from(!latest.exists()) + usize::from(!history_path.exists());
    ensure!(
        count + added_files <= MAX_NODES * 2,
        "Rate limit: collector node quota exhausted"
    );
    ensure!(
        old_history <= MAX_HISTORY_BYTES as u64,
        "Invalid telemetry history: exceeds size limit"
    );
    let mut history: Vec<Value> = if history_path.exists() {
        let data = tokio::fs::read(&history_path).await?;
        ensure!(
            data.len() <= MAX_HISTORY_BYTES,
            "Invalid telemetry history: exceeds size limit"
        );
        serde_json::from_slice(&data)
            .context("Invalid telemetry history: existing records preserved")?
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
    ensure!(
        total - old_latest - old_history + bytes.len() as u64 + history_bytes.len() as u64
            <= MAX_TOTAL_BYTES,
        "Rate limit: collector storage quota exhausted"
    );
    if remote {
        admit_rate()?;
    }
    tokio::fs::create_dir_all(&root).await?;
    let latest_tmp = latest.with_extension("json.tmp");
    let history_tmp = history_path.with_extension("json.tmp");
    tokio::fs::write(&latest_tmp, &bytes).await?;
    tokio::fs::write(&history_tmp, &history_bytes).await?;
    tokio::fs::rename(&history_tmp, &history_path).await?;
    tokio::fs::rename(&latest_tmp, &latest).await?;
    Ok(())
}

#[cfg(test)]
mod security_telemetry_limits_tests {
    use super::*;
    use serde_json::json;
    #[tokio::test]
    async fn security_telemetry_flood_and_oversize_leave_existing_reports_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let report = json!({"node_id":"node", "version":"fixture", "reported_at":"now"});
        save_report(dir.path(), &report, true).await.unwrap();
        let path = dir.path().join("telemetry-fleet/node.json");
        let before = std::fs::read(&path).unwrap();
        for _ in 0..100 {
            assert!(save_report(
                dir.path(),
                &json!({"node_id":"node", "flood":"replace"}),
                true
            )
            .await
            .is_err());
        }
        assert!(save_report(
            dir.path(),
            &json!({"node_id":"new", "oversize":"x".repeat(MAX_REPORT_BYTES)}),
            true
        )
        .await
        .is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            2
        );
    }
    #[tokio::test]
    async fn security_telemetry_global_node_quota_and_history_are_bounded() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..MAX_NODES {
            save_report(dir.path(), &json!({"node_id":format!("node-{n}")}), false)
                .await
                .unwrap();
        }
        assert!(
            save_report(dir.path(), &json!({"node_id":"overflow"}), false)
                .await
                .is_err()
        );
        let path = dir.path().join("telemetry-fleet/node-0-history.json");
        for n in 0..MAX_HISTORY * 2 {
            save_report(dir.path(), &json!({"node_id":"node-0", "n":n}), false)
                .await
                .unwrap();
        }
        let history: Vec<Value> = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(history.len(), MAX_HISTORY);
        assert_eq!(history.last().unwrap()["n"], MAX_HISTORY * 2 - 1);
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            MAX_NODES * 2
        );
        std::fs::write(&path, b"broken history").unwrap();
        assert!(save_report(dir.path(), &json!({"node_id":"node-0"}), false)
            .await
            .is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"broken history");
    }
}
