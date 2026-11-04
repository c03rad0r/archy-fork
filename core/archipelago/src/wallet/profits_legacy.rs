//! Networking profit tracking.
//!
//! Aggregates earnings from content sales (ecash) and Lightning routing fees.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use tokio::fs;

const PROFITS_FILE: &str = "wallet/profits.json";

/// Earnings breakdown by source.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfitsSummary {
    /// Total earnings in sats from all sources.
    pub total_sats: u64,
    /// Earnings from ecash content sales.
    pub content_sales_sats: u64,
    /// Earnings from Lightning routing fees.
    pub routing_fees_sats: u64,
    /// Earnings from streaming data payments.
    #[serde(default)]
    pub streaming_revenue_sats: u64,
    /// Recent earning entries (newest first).
    pub recent: Vec<ProfitEntry>,
}

/// A single profit event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfitEntry {
    pub source: ProfitSource,
    pub amount_sats: u64,
    pub timestamp: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfitSource {
    ContentSale,
    RoutingFee,
    StreamingRevenue,
}

/// Load profits summary from disk.
pub async fn load_profits(data_dir: &Path) -> Result<ProfitsSummary> {
    let path = data_dir.join(PROFITS_FILE);
    let content = match fs::read_to_string(&path).await {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ProfitsSummary::default()),
        Err(e) => return Err(e).context("Legacy profits unavailable"),
    };
    let summary: ProfitsSummary =
        serde_json::from_str(&content).context("Corrupt legacy profits")?;
    Ok(summary)
}

/// Save profits summary to disk.
#[allow(dead_code)]
pub async fn save_profits(data_dir: &Path, summary: &ProfitsSummary) -> Result<()> {
    let dir = data_dir.join("wallet");
    fs::create_dir_all(&dir)
        .await
        .context("Failed to create wallet directory")?;
    let path = data_dir.join(PROFITS_FILE);
    let content = serde_json::to_string_pretty(summary).context("Failed to serialize profits")?;
    fs::write(&path, content)
        .await
        .context("Failed to write profits file")?;
    Ok(())
}

/// Record a single content sale, updating totals and the recent entries list.
#[allow(dead_code)]
pub async fn record_content_sale(
    data_dir: &Path,
    amount_sats: u64,
    description: &str,
) -> Result<()> {
    let mut summary = load_profits(data_dir).await?;
    let entry = ProfitEntry {
        source: ProfitSource::ContentSale,
        amount_sats,
        timestamp: chrono::Utc::now().to_rfc3339(),
        description: description.to_string(),
    };
    summary.recent.insert(0, entry);
    if summary.recent.len() > 100 {
        summary.recent.truncate(100);
    }
    summary.content_sales_sats = summary
        .content_sales_sats
        .checked_add(amount_sats)
        .context("Legacy profits overflow")?;
    summary.total_sats = summary
        .content_sales_sats
        .checked_add(summary.routing_fees_sats)
        .and_then(|n| n.checked_add(summary.streaming_revenue_sats))
        .context("Legacy profits overflow")?;
    save_profits(data_dir, &summary).await?;
    Ok(())
}
