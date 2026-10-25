//! Buyer side of Routstr over FIPS: pay a peer node's Routstr gateway
//! (`api/handler/routstr_gateway.rs`) with an `X-Cashu` token and take the
//! change back into the node wallet.
//!
//! Every paid request is journaled before it is sent, with the bearer token,
//! so a crash, a lost reply or an unreachable mint never strands the sats
//! silently. Settlement only ever *receives* tokens into our own wallet, which
//! is safe to repeat: a swap either takes proofs that are still ours or fails
//! because the seller already spent them. A request is never sent twice.

use anyhow::{Context, Result};
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

use super::routstr_transport::{RoutstrFipsTarget, RoutstrOperation};

const JOURNAL_DIR: &str = "assistant/routstr-peer-journal";
const MAX_REPLY_BYTES: usize = 4 * 1024 * 1024;

/// One paid request between "token built" and "settled".
#[derive(Debug, Serialize, Deserialize)]
struct Entry {
    npub: String,
    token: String,
    /// Change the seller returned that could not be received yet.
    #[serde(default)]
    change: Option<String>,
    created_at: i64,
}

/// What the peer answered, if the request reached it.
pub(crate) struct PeerReply {
    pub status: u16,
    pub change: Option<String>,
    pub body: Vec<u8>,
}

/// The outcome of one paid request: the seller's answer and what came back.
pub(crate) struct Settled {
    pub reply: Option<PeerReply>,
    /// Sats received back into the wallet (change, or the whole token).
    pub returned_sats: u64,
    /// A returned token is held in the journal until its mint is reachable.
    pub kept_in_journal: bool,
}

/// Receiving a token into the node wallet; a trait so settlement is testable
/// without a mint.
pub(crate) trait Wallet: Sync {
    fn receive<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<u64>>;
}

pub(crate) struct NodeWallet<'a>(pub &'a Path);

impl Wallet for NodeWallet<'_> {
    fn receive<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<u64>> {
        Box::pin(crate::wallet::ecash::receive_token(self.0, token))
    }
}

enum Received {
    Sats(u64),
    /// The seller spent it: nothing to take back, nothing to retry.
    Spent,
    /// The mint could not be asked; keep the token for later.
    Retry,
}

async fn receive(wallet: &dyn Wallet, token: &str) -> Received {
    match wallet.receive(token).await {
        Ok(sats) => Received::Sats(sats),
        Err(error) if crate::wallet::mint_client::is_already_redeemed(&error) => Received::Spent,
        Err(error) => {
            tracing::warn!("routstr peer: receiving a token failed, kept for retry: {error}");
            Received::Retry
        }
    }
}

fn journal_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(JOURNAL_DIR)
}

async fn write_entry(path: &Path, entry: &Entry) -> Result<()> {
    crate::settings::model_provider::write_private(path, &serde_json::to_vec(entry)?).await
}

async fn remove_entry(path: &Path) {
    if let Err(error) = tokio::fs::remove_file(path).await {
        tracing::warn!("routstr peer: could not clear journal entry {path:?}: {error}");
    }
}

/// The seller's catalog over FIPS. Unpaid and safe to retry.
pub(crate) async fn fetch_models(target: &RoutstrFipsTarget) -> Result<Value> {
    let (response, _) = target.request(RoutstrOperation::Models).send_get().await?;
    anyhow::ensure!(
        response.status().is_success(),
        "peer Routstr catalog returned HTTP {}",
        response.status()
    );
    let body = read_reply(response).await?;
    serde_json::from_slice(&body).context("peer Routstr catalog is not JSON")
}

/// One federated peer that answered as a Routstr seller.
#[derive(Debug, serde::Serialize)]
pub(crate) struct Seller {
    pub name: String,
    pub npub: String,
    pub trust_level: String,
    pub models: Vec<SellerModel>,
}

#[derive(Debug, serde::Serialize)]
pub(crate) struct SellerModel {
    pub id: String,
    pub name: String,
    /// Sats sent up front per request; the unused part comes back.
    pub quote_sats: Option<u64>,
}

const SELLER_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);
const SELLER_PROBE_PARALLEL: usize = 8;

/// Ask every federated peer with a mesh address whether it sells inference.
/// Unpaid catalog reads only; peers that are offline, do not sell, or answer
/// with anything but a catalog are left out.
pub(crate) async fn find_sellers(data_dir: &Path) -> Result<Vec<Seller>> {
    use futures_util::StreamExt;
    let peers = crate::federation::load_nodes(data_dir).await?;
    let mut sellers: Vec<Seller> = futures_util::stream::iter(peers)
        .map(|peer| async move {
            let npub = peer.fips_npub.clone()?;
            let target = RoutstrFipsTarget::new(&npub).ok()?;
            let models = tokio::time::timeout(SELLER_PROBE_TIMEOUT, fetch_models(&target))
                .await
                .ok()?
                .ok()?;
            seller_from_catalog(
                peer.name.clone().unwrap_or_else(|| peer.did.clone()),
                npub,
                peer.trust_level.to_string(),
                &models,
            )
        })
        .buffer_unordered(SELLER_PROBE_PARALLEL)
        .filter_map(|seller| async move { seller })
        .collect()
        .await;
    sellers.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(sellers)
}

fn seller_from_catalog(
    name: String,
    npub: String,
    trust_level: String,
    models: &Value,
) -> Option<Seller> {
    let list = models.get("data")?.as_array()?;
    let models: Vec<SellerModel> = list
        .iter()
        .filter_map(|m| {
            let id = m.get("id")?.as_str()?.to_string();
            Some(SellerModel {
                name: m
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(&id)
                    .to_string(),
                quote_sats: quote_sats(models, &id),
                id,
            })
        })
        .collect();
    (!models.is_empty()).then_some(Seller {
        name,
        npub,
        trust_level,
        models,
    })
}

/// Whole sats to put in the token: the seller's own worst-case reservation for
/// this model (`sats_pricing.max_cost`), which Routstr requires up front, plus
/// one sat for rounding. The unused part comes back as change.
pub(crate) fn quote_sats(models: &Value, model_id: &str) -> Option<u64> {
    let max_cost = models
        .get("data")?
        .as_array()?
        .iter()
        .find(|m| m.get("id").and_then(Value::as_str) == Some(model_id))?
        .get("sats_pricing")?
        .get("max_cost")?
        .as_f64()?;
    (max_cost.is_finite() && max_cost >= 0.0).then(|| max_cost.ceil() as u64 + 1)
}

/// The peer's cheapest model by up-front quote, for callers that do not let
/// the operator pick one (the assistant).
pub(crate) fn cheapest_model(models: &Value) -> Option<(String, u64)> {
    models
        .get("data")?
        .as_array()?
        .iter()
        .filter_map(|m| {
            let id = m.get("id")?.as_str()?;
            Some((id.to_string(), quote_sats(models, id)?))
        })
        .min_by_key(|(_, quote)| *quote)
}

pub(crate) fn context_length(models: &Value, model_id: &str) -> Option<u64> {
    models
        .get("data")?
        .as_array()?
        .iter()
        .find(|m| m.get("id").and_then(Value::as_str) == Some(model_id))?
        .get("context_length")?
        .as_u64()
}

/// Routstr's own refusal text ("Error forwarding request to upstream") names
/// neither the cause nor the money. Say what most likely happened and what
/// became of the payment.
pub(crate) fn peer_failure_message(
    body: &[u8],
    context: Option<u64>,
    paid_sats: u64,
    returned_sats: u64,
) -> String {
    let error = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.get("error").cloned());
    let upstream_status = error
        .as_ref()
        .and_then(|e| e.get("upstream_status"))
        .and_then(Value::as_u64);
    let cause = match (upstream_status, context) {
        (Some(400), Some(tokens)) => format!(
            "The seller's model refused this request. It reads at most {tokens} tokens, so a \
             long conversation may not fit; try a new chat."
        ),
        (Some(400), None) => "The seller's model refused this request; a long conversation \
                              may not fit, so try a new chat."
            .to_string(),
        _ => match error
            .as_ref()
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
        {
            Some(text) => format!("The seller node could not answer: {text}."),
            None => "The seller node could not answer.".to_string(),
        },
    };
    let money = if returned_sats >= paid_sats {
        format!("Your {paid_sats} sats were returned.")
    } else if returned_sats > 0 {
        format!("{returned_sats} of {paid_sats} sats were returned.")
    } else {
        format!("The {paid_sats} sats paid for it were not returned.")
    };
    format!("{cause} {money}")
}

async fn read_reply(mut response: reqwest::Response) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(
            out.len() + chunk.len() <= MAX_REPLY_BYTES,
            "peer reply is too large"
        );
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Send one paid, non-streaming completion to the peer over FIPS only.
pub(crate) async fn paid_completion(
    data_dir: &Path,
    target: &RoutstrFipsTarget,
    token: String,
    body: &Value,
) -> Result<Settled> {
    let wallet = NodeWallet(data_dir);
    settle(data_dir, &wallet, target.npub(), token, |token| {
        Box::pin(async move {
            let request = target
                .request(RoutstrOperation::Completion)
                .header("X-Cashu", token);
            let (response, _) = request.send_json(body).await?;
            let status = response.status().as_u16();
            let change = response
                .headers()
                .get("x-cashu")
                .and_then(|v| v.to_str().ok())
                .map(String::from);
            // The change is already in hand; a body that fails to arrive
            // must not lose it.
            let body = read_reply(response).await.unwrap_or_default();
            Ok(PeerReply {
                status,
                change,
                body,
            })
        })
    })
    .await
}

async fn settle<'a>(
    data_dir: &Path,
    wallet: &dyn Wallet,
    npub: &str,
    token: String,
    send: impl FnOnce(String) -> BoxFuture<'a, Result<PeerReply>>,
) -> Result<Settled> {
    let dir = journal_dir(data_dir);
    let path = dir.join(format!("{}.json", uuid::Uuid::new_v4()));
    let mut entry = Entry {
        npub: npub.to_string(),
        token: token.clone(),
        change: None,
        created_at: chrono::Utc::now().timestamp(),
    };
    if let Err(error) = write_entry(&path, &entry).await {
        // Not journaled, so not sent: take the token straight back.
        let _ = receive(wallet, &token).await;
        return Err(error.context("could not journal the payment; nothing was sent"));
    }

    let reply = match send(token.clone()).await {
        Ok(reply) => Some(reply),
        Err(error) => {
            tracing::warn!("routstr peer: request to {npub} failed: {error}");
            None
        }
    };
    // Change comes back on success and on refusal. Without change, a refused
    // or undelivered request may have left the token unspent: take it back.
    let to_receive = match &reply {
        Some(PeerReply {
            change: Some(change),
            ..
        }) => Some(change.clone()),
        Some(reply) if (200..300).contains(&reply.status) => None,
        _ => Some(token),
    };
    let (returned_sats, pending) = match to_receive {
        None => (0, false),
        Some(back) => match receive(wallet, &back).await {
            Received::Sats(sats) => (sats, false),
            Received::Spent => (0, false),
            Received::Retry => {
                entry.change = Some(back);
                (0, write_entry(&path, &entry).await.is_ok())
            }
        },
    };
    if !pending {
        remove_entry(&path).await;
    }
    Ok(Settled {
        reply,
        returned_sats,
        kept_in_journal: pending,
    })
}

/// Retry every journaled request that never settled. Returns the sats
/// received back. Safe to run at any time and repeatedly.
pub(crate) async fn recover(data_dir: &Path) -> u64 {
    recover_with(data_dir, &NodeWallet(data_dir)).await
}

async fn recover_with(data_dir: &Path, wallet: &dyn Wallet) -> u64 {
    let Ok(mut entries) = tokio::fs::read_dir(journal_dir(data_dir)).await else {
        return 0;
    };
    let mut recovered = 0;
    while let Ok(Some(file)) = entries.next_entry().await {
        let path = file.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(entry) = tokio::fs::read(&path)
            .await
            .map_err(anyhow::Error::from)
            .and_then(|bytes| serde_json::from_slice::<Entry>(&bytes).map_err(Into::into))
        else {
            tracing::warn!("routstr peer: unreadable journal entry {path:?} kept");
            continue;
        };
        let token = entry.change.as_deref().unwrap_or(&entry.token);
        match receive(wallet, token).await {
            Received::Sats(sats) => {
                recovered += sats;
                remove_entry(&path).await;
            }
            Received::Spent => remove_entry(&path).await,
            Received::Retry => {}
        }
    }
    if recovered > 0 {
        tracing::info!("routstr peer: recovered {recovered} sats from unsettled requests");
    }
    recovered
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Tokens named "spent…" are spent, "down…" hit an unreachable mint, and
    /// anything else receives `len()` sats.
    #[derive(Default)]
    struct FakeWallet(Mutex<Vec<String>>);

    impl Wallet for FakeWallet {
        fn receive<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<u64>> {
            self.0.lock().unwrap().push(token.to_string());
            Box::pin(async move {
                if token.starts_with("spent") {
                    Err(anyhow::anyhow!("swap failed")
                        .context(crate::wallet::mint_client::tests_support::already_redeemed()))
                } else if token.starts_with("down") {
                    anyhow::bail!("mint unreachable")
                } else {
                    Ok(token.len() as u64)
                }
            })
        }
    }

    fn reply(status: u16, change: Option<&str>) -> Result<PeerReply> {
        Ok(PeerReply {
            status,
            change: change.map(String::from),
            body: b"{}".to_vec(),
        })
    }

    async fn journal_len(dir: &Path) -> usize {
        match tokio::fs::read_dir(journal_dir(dir)).await {
            Ok(mut entries) => {
                let mut n = 0;
                while entries.next_entry().await.unwrap().is_some() {
                    n += 1;
                }
                n
            }
            Err(_) => 0,
        }
    }

    #[tokio::test]
    async fn change_is_received_and_the_journal_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let wallet = FakeWallet::default();
        let settled = settle(dir.path(), &wallet, "npub1x", "paid".into(), |token| {
            assert_eq!(token, "paid");
            Box::pin(async { reply(200, Some("change")) })
        })
        .await
        .unwrap();
        assert_eq!(settled.returned_sats, 6);
        assert!(!settled.kept_in_journal);
        assert_eq!(*wallet.0.lock().unwrap(), ["change"]);
        assert_eq!(journal_len(dir.path()).await, 0);
    }

    #[tokio::test]
    async fn the_request_is_journaled_before_it_is_sent() {
        let dir = tempfile::tempdir().unwrap();
        let wallet = FakeWallet::default();
        let path = dir.path().to_path_buf();
        settle(dir.path(), &wallet, "npub1x", "paid".into(), move |_| {
            Box::pin(async move {
                assert_eq!(journal_len(&path).await, 1, "sent before journaling");
                reply(200, None)
            })
        })
        .await
        .unwrap();
        assert_eq!(journal_len(dir.path()).await, 0);
        assert!(
            wallet.0.lock().unwrap().is_empty(),
            "fully spent: nothing to take back"
        );
    }

    #[tokio::test]
    async fn an_undelivered_or_refused_request_takes_the_token_back() {
        for outcome in [
            Err(anyhow::anyhow!("peer unreachable over FIPS")),
            reply(503, None),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let wallet = FakeWallet::default();
            let settled = settle(dir.path(), &wallet, "npub1x", "token".into(), |_| {
                Box::pin(async { outcome })
            })
            .await
            .unwrap();
            assert_eq!(settled.returned_sats, 5);
            assert_eq!(*wallet.0.lock().unwrap(), ["token"]);
            assert_eq!(journal_len(dir.path()).await, 0);
        }
    }

    #[tokio::test]
    async fn a_token_the_seller_spent_is_not_retried() {
        let dir = tempfile::tempdir().unwrap();
        let wallet = FakeWallet::default();
        let settled = settle(dir.path(), &wallet, "npub1x", "spent-token".into(), |_| {
            Box::pin(async { Err(anyhow::anyhow!("timed out after possible delivery")) })
        })
        .await
        .unwrap();
        assert_eq!(settled.returned_sats, 0);
        assert!(!settled.kept_in_journal);
        assert_eq!(journal_len(dir.path()).await, 0);
    }

    #[tokio::test]
    async fn change_that_cannot_be_received_yet_is_kept_and_recovered_later() {
        let dir = tempfile::tempdir().unwrap();
        let wallet = FakeWallet::default();
        let settled = settle(dir.path(), &wallet, "npub1x", "paid".into(), |_| {
            Box::pin(async { reply(200, Some("down-change")) })
        })
        .await
        .unwrap();
        assert!(settled.kept_in_journal);
        assert_eq!(journal_len(dir.path()).await, 1);

        // Still down: kept. Then the journal is rewritten as if the mint came
        // back, and the change, not the spent token, is what gets received.
        assert_eq!(recover_with(dir.path(), &wallet).await, 0);
        assert_eq!(journal_len(dir.path()).await, 1);
        let mut entries = tokio::fs::read_dir(journal_dir(dir.path())).await.unwrap();
        let path = entries.next_entry().await.unwrap().unwrap().path();
        let mut entry: Entry =
            serde_json::from_slice(&tokio::fs::read(&path).await.unwrap()).unwrap();
        assert_eq!(entry.change.as_deref(), Some("down-change"));
        entry.change = Some("change-ok".into());
        write_entry(&path, &entry).await.unwrap();
        assert_eq!(recover_with(dir.path(), &wallet).await, 9);
        assert_eq!(journal_len(dir.path()).await, 0);
        assert!(!wallet.0.lock().unwrap().contains(&"paid".to_string()));
    }

    #[test]
    fn peer_refusals_explain_the_cause_and_the_money() {
        let too_long = br#"{"error":{"message":"Error forwarding request to upstream","upstream_status":400}}"#;
        assert_eq!(
            peer_failure_message(too_long, Some(8192), 8, 8),
            "The seller's model refused this request. It reads at most 8192 tokens, so a long \
             conversation may not fit; try a new chat. Your 8 sats were returned."
        );
        let busy =
            br#"{"error":{"message":"this node is busy serving other requests; retry later"}}"#;
        assert_eq!(
            peer_failure_message(busy, Some(8192), 8, 3),
            "The seller node could not answer: this node is busy serving other requests; retry \
             later. 3 of 8 sats were returned."
        );
        assert_eq!(
            peer_failure_message(b"not json", None, 8, 0),
            "The seller node could not answer. The 8 sats paid for it were not returned."
        );
    }

    #[test]
    fn a_seller_needs_at_least_one_model() {
        let catalog = serde_json::json!({"data": [
            {"id": "archy-llama", "name": "Qwen2.5 1.5B Instruct", "sats_pricing": {"max_cost": 11.6}},
            {"id": "bare"},
        ]});
        let seller =
            seller_from_catalog("pa3".into(), "npub1x".into(), "trusted".into(), &catalog).unwrap();
        assert_eq!(seller.models.len(), 2);
        assert_eq!(seller.models[0].name, "Qwen2.5 1.5B Instruct");
        assert_eq!(seller.models[0].quote_sats, Some(13));
        assert_eq!(seller.models[1].name, "bare");
        assert_eq!(seller.models[1].quote_sats, None);
        for empty in [
            serde_json::json!({"data": []}),
            serde_json::json!({"error": "no"}),
        ] {
            assert!(seller_from_catalog("x".into(), "n".into(), "t".into(), &empty).is_none());
        }
    }

    #[test]
    fn quote_is_the_sellers_reservation_rounded_up() {
        let models = serde_json::json!({"data": [
            {"id": "archy-llama", "sats_pricing": {"max_cost": 21.7534}},
            {"id": "free", "sats_pricing": {"max_cost": 0.0}},
            {"id": "broken", "sats_pricing": {"max_cost": "lots"}},
        ]});
        assert_eq!(quote_sats(&models, "archy-llama"), Some(23));
        assert_eq!(quote_sats(&models, "free"), Some(1));
        assert_eq!(quote_sats(&models, "broken"), None);
        assert_eq!(quote_sats(&models, "missing"), None);
        assert_eq!(cheapest_model(&models), Some(("free".to_string(), 1)));
        assert_eq!(cheapest_model(&serde_json::json!({"data": []})), None);
    }
}
