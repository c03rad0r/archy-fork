//! Prepaid Routstr API-key accounts, shared by both Routstr clients (AIUI's
//! `api/handler/routstr_proxy.rs` and the assistant's
//! `assistant/backends/routstr.rs`).
//!
//! Routstr's recommended payment mode: the node holds one `sk-` API key per
//! provider, funded with Cashu, and sends `Authorization: Bearer sk-…` on
//! every request. The provider debits the real cost from the key's balance,
//! so the unspent part of an overquoted request simply stays as credit for
//! the next one — no change token per request, and nothing in flight is
//! lost if the provider restarts mid-request (the per-request `X-Cashu`
//! flow keeps a payment it was serving when it stopped).
//!
//! Exposure stays bounded: before each request the key is topped up only by
//! the shortfall between its available balance and that request's quote.
//! Every deposit leaves the node wallet through `auto_pay_token` (the ONE
//! budget-capped payment primitive, T-13-89) and is recorded against the
//! D-05 allowance; [`refund_all`] pulls the prepaid credit back into the
//! wallet and credits the allowance (called when the operator turns the
//! Routstr allowance off).
//!
//! Endpoints are routstr-core's `/v1/balance/{create,info,topup,refund}`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::swarm::payment::PaymentPolicy;

/// `<data_dir>/assistant/routstr-keys.json`: provider base URL → `sk-` key.
/// The keys are bearer credentials for prepaid sats, so the file is 0600.
const KEYS_FILE: &str = "assistant/routstr-keys.json";
const ACCOUNT_HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// Serialises funding and paid requests node-wide, so two concurrent
/// requests cannot both top up for the same shortfall or spend the balance
/// the other just checked.
static ACCOUNT_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

/// Hold this across [`fund`] and the request it funds.
pub(crate) async fn lock() -> tokio::sync::MutexGuard<'static, ()> {
    ACCOUNT_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

/// The outcome of funding one request.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Funding {
    /// The key's balance covers the quote. `deposited_sats` left the wallet
    /// for this request (0 when existing credit already covered it).
    Ready {
        api_key: String,
        deposited_sats: u64,
    },
    /// The allowance or the wallet declined the top-up the quote needed.
    Declined { deposit_sats: u64 },
}

fn base(base_url: &str) -> &str {
    base_url.trim_end_matches('/')
}

/// routstr-core names a Cashu-funded key `sk-` + hex(sha256(token)), so the
/// key is known even if the create response is lost.
fn key_for_token(token: &str) -> String {
    format!("sk-{}", hex::encode(Sha256::digest(token.as_bytes())))
}

async fn load_keys(data_dir: &Path) -> Result<BTreeMap<String, String>> {
    match tokio::fs::read(data_dir.join(KEYS_FILE)).await {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .context("Unreadable Routstr account records; existing credit must be recovered"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e).context("Cannot read Routstr account records"),
    }
}

async fn save_keys(data_dir: &Path, keys: &BTreeMap<String, String>) -> Result<()> {
    let path = data_dir.join(KEYS_FILE);
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    let tmp = path.with_extension("json.tmp");
    let content = serde_json::to_vec_pretty(keys)?;
    let mut opts = tokio::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut file = opts.open(&tmp).await?;
    tokio::io::AsyncWriteExt::write_all(&mut file, &content).await?;
    file.sync_all().await?;
    tokio::fs::rename(&tmp, &path).await?;
    Ok(())
}

async fn remember_key(data_dir: &Path, base_url: &str, api_key: &str) -> Result<()> {
    let mut keys = load_keys(data_dir).await?;
    keys.insert(base(base_url).to_string(), api_key.to_string());
    save_keys(data_dir, &keys).await
}

async fn forget_key(data_dir: &Path, base_url: &str) -> Result<()> {
    let mut keys = load_keys(data_dir).await?;
    if keys.remove(base(base_url)).is_some() {
        save_keys(data_dir, &keys).await?;
    }
    Ok(())
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(ACCOUNT_HTTP_TIMEOUT)
        .build()?)
}

/// Available (unreserved) msats on `api_key`, or `None` if the provider no
/// longer knows the key.
async fn available_msats(base_url: &str, api_key: &str) -> Result<Option<u64>> {
    let resp = client()?
        .get(format!("{}/v1/balance/info", base(base_url)))
        .bearer_auth(api_key)
        .send()
        .await
        .context("Routstr balance check failed")?;
    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        anyhow::bail!("Routstr balance check returned HTTP {status}");
    }
    let info: Value = resp.json().await?;
    let balance = info
        .get("balance")
        .and_then(|v| v.as_i64())
        .context("Routstr balance info had no balance")?;
    Ok(Some(balance.max(0) as u64))
}

/// Make sure this provider's key can cover `price_sats`, topping it up by
/// the shortfall if needed. Call with [`lock`] held. A deposit is recorded
/// against the allowance as soon as the provider may have it.
pub(crate) async fn fund(
    data_dir: &Path,
    base_url: &str,
    policy: &PaymentPolicy,
    accepted_mints: &[String],
    price_sats: u64,
) -> Result<Funding> {
    let api_key = load_keys(data_dir).await?.remove(base(base_url));
    let mut available = 0u64;
    if let Some(key) = api_key.as_deref() {
        match available_msats(base_url, key).await? {
            Some(msats) => available = msats,
            None => {
                anyhow::bail!("Routstr provider did not recognize the saved account; refusing another deposit until its credit is reconciled");
            }
        }
    }

    let needed = price_sats.saturating_mul(1000);
    if let Some(key) = api_key.as_ref().filter(|_| available >= needed) {
        return Ok(Funding::Ready {
            api_key: key.clone(),
            deposited_sats: 0,
        });
    }
    let deposit_sats = (needed - available).div_ceil(1000);

    let Some(token) =
        crate::swarm::payment::auto_pay_aiui_token(data_dir, policy, accepted_mints, deposit_sats)
            .await?
    else {
        return Ok(Funding::Declined { deposit_sats });
    };

    let client = client()?;
    let sent = match api_key.as_deref() {
        Some(key) => {
            client
                .post(format!("{}/v1/balance/topup", base(base_url)))
                .bearer_auth(key)
                .json(&json!({ "cashu_token": token }))
                .send()
                .await
        }
        None => {
            // Persist the key before the deposit leaves, so a lost response
            // cannot strand the credit under a key this node never learned.
            remember_key(data_dir, base_url, &key_for_token(&token)).await?;
            client
                .post(format!("{}/v1/balance/create", base(base_url)))
                .json(&json!({ "initial_balance_token": token }))
                .send()
                .await
        }
    };

    let deposited = match sent {
        Ok(resp) if resp.status().is_success() => Ok(resp),
        Ok(resp) => Err(anyhow::anyhow!(
            "Routstr refused the deposit: HTTP {} {}",
            resp.status(),
            resp.text()
                .await
                .unwrap_or_default()
                .chars()
                .take(180)
                .collect::<String>()
        )),
        Err(e) => Err(anyhow::Error::new(e).context("Routstr deposit failed")),
    };
    let resp = match deposited {
        Ok(resp) => resp,
        Err(e) => {
            // If the provider never redeemed the token its proofs are still
            // ours. If it did, the reclaim fails and the deposit is on the
            // key, so it counts as spent.
            if crate::wallet::ecash::receive_token(data_dir, &token)
                .await
                .is_err()
            {
                record_spend(data_dir, deposit_sats).await;
            } else if api_key.is_none() {
                let _ = forget_key(data_dir, base_url).await;
            }
            return Err(e);
        }
    };
    record_spend(data_dir, deposit_sats).await;

    let api_key = match api_key {
        Some(key) => key,
        None => {
            let created: Value = resp.json().await.unwrap_or_default();
            let key = created
                .get("api_key")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| key_for_token(&token));
            remember_key(data_dir, base_url, &key).await?;
            key
        }
    };
    Ok(Funding::Ready {
        api_key,
        deposited_sats: deposit_sats,
    })
}

async fn record_spend(data_dir: &Path, sats: u64) {
    let mut budget = crate::assistant::AssistantBudget::load(data_dir).await;
    if let Err(e) = budget.record_spend(data_dir, sats).await {
        tracing::warn!(
            error = %e,
            "routstr: failed to persist a {sats}-sat deposit against the allowance"
        );
    }
}

/// Withdraw every provider key's prepaid balance into the node wallet and
/// credit it back to the allowance. Best effort per provider; returns the
/// sats reclaimed. Keys stay saved (now empty) for reuse.
pub(crate) async fn refund_all(data_dir: &Path) -> u64 {
    let _guard = lock().await;
    let client = match client() {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("routstr: cannot build refund client: {e}");
            return 0;
        }
    };
    let mut reclaimed = 0u64;
    let keys = match load_keys(data_dir).await {
        Ok(keys) => keys,
        Err(e) => {
            tracing::warn!("routstr: cannot read refund accounts: {e}");
            return 0;
        }
    };
    for (base_url, api_key) in keys {
        let resp = match client
            .post(format!("{base_url}/v1/balance/refund"))
            .bearer_auth(&api_key)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("routstr: refund from {base_url} failed: {e}");
                continue;
            }
        };
        if !resp.status().is_success() {
            // 400 "No balance to refund" is the common, harmless case.
            tracing::info!(
                "routstr: no refund from {base_url} (HTTP {})",
                resp.status()
            );
            continue;
        }
        let body: Value = resp.json().await.unwrap_or_default();
        let Some(token) = body.get("token").and_then(|v| v.as_str()) else {
            continue;
        };
        match crate::wallet::ecash::receive_token(data_dir, token).await {
            Ok(sats) => reclaimed += sats,
            Err(e) => {
                tracing::warn!("routstr: redeeming the refund from {base_url} failed: {e}")
            }
        }
    }
    if reclaimed > 0 {
        let mut budget = crate::assistant::AssistantBudget::load(data_dir).await;
        if let Err(e) = budget.record_refund(data_dir, reclaimed).await {
            tracing::warn!(error = %e, "routstr: failed to persist {reclaimed} refunded sats");
        }
    }
    reclaimed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_matches_routstr_core_token_hash() {
        // routstr-core: hashed_key = sha256(token).hexdigest(); api_key = "sk-" + hashed_key
        assert_eq!(
            key_for_token("cashuAtest"),
            format!("sk-{}", hex::encode(Sha256::digest(b"cashuAtest")))
        );
        assert_eq!(key_for_token("x").len(), 3 + 64);
    }

    #[tokio::test]
    async fn keys_persist_per_provider_with_private_mode() {
        let tmp = tempfile::tempdir().unwrap();
        remember_key(tmp.path(), "https://a.example/", "sk-a")
            .await
            .unwrap();
        remember_key(tmp.path(), "https://b.example", "sk-b")
            .await
            .unwrap();
        let keys = load_keys(tmp.path()).await.unwrap();
        assert_eq!(
            keys.get("https://a.example").map(String::as_str),
            Some("sk-a")
        );
        assert_eq!(
            keys.get("https://b.example").map(String::as_str),
            Some("sk-b")
        );
        forget_key(tmp.path(), "https://a.example").await.unwrap();
        assert!(!load_keys(tmp.path())
            .await
            .unwrap()
            .contains_key("https://a.example"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(tmp.path().join(KEYS_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    /// Existing credit that covers the quote is used without touching the
    /// wallet or the allowance.
    #[tokio::test]
    async fn covered_quote_needs_no_deposit() {
        let stub = crate::assistant::backends::routstr::test_stub::StubRoutstr::start(json!({
            "balance": 5_000, "reserved": 0
        }))
        .await;
        let tmp = tempfile::tempdir().unwrap();
        remember_key(tmp.path(), &stub.base_url, "sk-funded")
            .await
            .unwrap();
        let policy = PaymentPolicy::with_budget(0, 0);
        let funding = fund(tmp.path(), &stub.base_url, &policy, &[], 5)
            .await
            .unwrap();
        assert_eq!(
            funding,
            Funding::Ready {
                api_key: "sk-funded".into(),
                deposited_sats: 0
            }
        );
        let reqs = stub.captured.lock().await;
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].path, "/v1/balance/info");
        assert_eq!(
            reqs[0].headers.get("authorization").map(String::as_str),
            Some("Bearer sk-funded")
        );
    }

    #[tokio::test]
    async fn damaged_account_records_are_not_replaced_or_funded_again() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(KEYS_FILE);
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(&path, b"damaged existing credit record")
            .await
            .unwrap();
        assert!(remember_key(tmp.path(), "https://a.example", "sk-new")
            .await
            .is_err());
        assert!(fund(
            tmp.path(),
            "http://127.0.0.1:1",
            &PaymentPolicy::with_budget(100, 0),
            &[],
            5
        )
        .await
        .is_err());
        assert_eq!(
            tokio::fs::read(path).await.unwrap(),
            b"damaged existing credit record"
        );
    }

    /// A shortfall the allowance cannot cover is declined before any
    /// deposit is attempted, sized to the shortfall only.
    #[tokio::test]
    async fn shortfall_over_allowance_is_declined() {
        let stub = crate::assistant::backends::routstr::test_stub::StubRoutstr::start(json!({
            "balance": 2_500, "reserved": 0
        }))
        .await;
        let tmp = tempfile::tempdir().unwrap();
        remember_key(tmp.path(), &stub.base_url, "sk-low")
            .await
            .unwrap();
        let policy = PaymentPolicy::with_budget(5, 0);
        let funding = fund(tmp.path(), &stub.base_url, &policy, &[], 10)
            .await
            .unwrap();
        // 10 000 msat needed, 2 500 available -> 7 500 msat -> 8 sats.
        assert_eq!(funding, Funding::Declined { deposit_sats: 8 });
        assert_eq!(
            stub.captured.lock().await.len(),
            1,
            "no deposit request was made"
        );
    }
}
