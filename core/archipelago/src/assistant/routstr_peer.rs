//! Buyer side of Routstr over FIPS: pay a peer node's Routstr gateway
//! (`api/handler/routstr_gateway.rs`) with an `X-Cashu` token and take the
//! change back into the node wallet.
//!
//! Every paid request is journaled before it is sent, with the bearer token,
//! so a crash, a lost reply or an unreachable mint never strands the sats
//! silently. Settlement only ever *receives* tokens into our own wallet, which
//! is safe to repeat: a swap either takes proofs that are still ours or fails
//! because the seller already spent them. A request is never sent twice.
//!
//! When the seller redeemed the token but its reply never carried the change
//! (the connection broke, or the request failed after redemption), the change
//! is claimed from the seller with the original token: Routstr saves what it
//! owes under that token and returns the same saved change on every claim.
//! The seller answers "pending" while the request is still running; such a
//! claim stays in the journal and is retried, for at most a day.

use anyhow::{Context, Result};
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

use super::routstr_transport::{RoutstrFipsTarget, RoutstrOperation};

const JOURNAL_DIR: &str = "assistant/routstr-peer-journal";
const MAX_REPLY_BYTES: usize = 4 * 1024 * 1024;
/// How long a seller may keep answering "pending" before the claim is dropped.
const CLAIM_WINDOW_SECS: i64 = 24 * 3600;
/// Least time between two claims for one request. Unsettled requests are
/// retried before every paid request, which must not wait on the same claim
/// over and over.
const CLAIM_RETRY_SECS: i64 = 60;
/// Longer than a paid request can take (the buyer gives up at 280 s). A
/// younger entry may still be in flight and belongs to its own request:
/// recovering it could take the token back before the seller redeems it.
const IN_FLIGHT_SECS: i64 = 300;

/// One paid request between "token built" and "settled".
#[derive(Debug, Serialize, Deserialize)]
struct Entry {
    npub: String,
    token: String,
    /// Change the seller returned that could not be received yet.
    #[serde(default)]
    change: Option<String>,
    created_at: i64,
    /// The seller redeemed the token without handing back change: the change
    /// is claimed from the seller instead.
    #[serde(default)]
    claim: bool,
    #[serde(default)]
    last_claim_at: Option<i64>,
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

/// What the seller answered to a claim for saved change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Claimed {
    Change(String),
    /// Still running, or the seller could not be asked: try again later.
    Pending,
    /// The seller saved no change for this token (none was owed, it was
    /// already swept, or the seller does not offer claims).
    Nothing,
}

/// Claiming saved change from a seller; a trait so settlement is testable
/// without a peer.
pub(crate) trait RefundDesk: Sync {
    fn claim<'a>(&'a self, npub: &'a str, token: &'a str) -> BoxFuture<'a, Claimed>;
}

/// Claims over FIPS through the seller's gateway (`/routstr/v1/balance/refund`).
pub(crate) struct MeshRefunds;

impl RefundDesk for MeshRefunds {
    fn claim<'a>(&'a self, npub: &'a str, token: &'a str) -> BoxFuture<'a, Claimed> {
        Box::pin(async move {
            let Ok(target) = RoutstrFipsTarget::new(npub) else {
                return Claimed::Nothing;
            };
            let request = target
                .request(RoutstrOperation::Refund)
                .header("X-Cashu", token);
            match request.send_json(&serde_json::json!({})).await {
                Ok((response, _)) => claimed(
                    response.status().as_u16(),
                    response
                        .headers()
                        .get("x-cashu")
                        .and_then(|v| v.to_str().ok()),
                ),
                Err(error) => {
                    tracing::warn!("routstr peer: claiming change from {npub} failed: {error}");
                    Claimed::Pending
                }
            }
        })
    }
}

/// Routstr answers a claim with the saved change (200), "pending" (425) while
/// the paid request is still running, 404 when it saved nothing for the token
/// and 410 once the change was swept.
fn claimed(status: u16, change: Option<&str>) -> Claimed {
    match status {
        200..=299 => match change.map(str::trim) {
            Some(change) if change.starts_with("cashu") => Claimed::Change(change.to_string()),
            _ => Claimed::Nothing,
        },
        425 | 429 | 500..=599 => Claimed::Pending,
        _ => Claimed::Nothing,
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

/// What became of one unsettled request.
enum Outcome {
    /// Sats received back into the wallet.
    Returned(u64),
    /// Nothing (more) to take back.
    Done,
    /// Try again later; the entry may have changed and must be rewritten.
    Keep,
}

/// Take back whatever an unsettled request is still owed: its change, the
/// token itself if the seller never redeemed it, or else the change the seller
/// saved for it.
async fn take_back(
    wallet: &dyn Wallet,
    desk: &dyn RefundDesk,
    entry: &mut Entry,
    now: i64,
) -> Outcome {
    // Older journals stored an unreceivable token as its own "change".
    if entry.change.as_deref() == Some(entry.token.as_str()) {
        entry.change = None;
    }
    if let Some(change) = entry.change.clone() {
        return match receive(wallet, &change).await {
            Received::Sats(sats) => Outcome::Returned(sats),
            Received::Spent => Outcome::Done,
            Received::Retry => Outcome::Keep,
        };
    }
    if !entry.claim {
        match receive(wallet, &entry.token).await {
            Received::Sats(sats) => return Outcome::Returned(sats),
            Received::Retry => return Outcome::Keep,
            // The seller redeemed it: what it owes back is claimed below.
            Received::Spent => entry.claim = true,
        }
    }
    if entry
        .last_claim_at
        .is_some_and(|at| now - at < CLAIM_RETRY_SECS)
    {
        return Outcome::Keep;
    }
    entry.last_claim_at = Some(now);
    match desk.claim(&entry.npub, &entry.token).await {
        Claimed::Change(change) => match receive(wallet, &change).await {
            Received::Sats(sats) => Outcome::Returned(sats),
            Received::Spent => Outcome::Done,
            Received::Retry => {
                entry.change = Some(change);
                Outcome::Keep
            }
        },
        Claimed::Pending if now - entry.created_at < CLAIM_WINDOW_SECS => Outcome::Keep,
        Claimed::Pending => {
            tracing::warn!(
                "routstr peer: {} still has no change for a request from a day ago; claim dropped",
                entry.npub
            );
            Outcome::Done
        }
        Claimed::Nothing => Outcome::Done,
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
    sellers.sort_by_key(|seller| seller.name.to_lowercase());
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
    settle(
        data_dir,
        &wallet,
        &MeshRefunds,
        target.npub(),
        token,
        |token| {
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
        },
    )
    .await
}

async fn settle<'a>(
    data_dir: &Path,
    wallet: &dyn Wallet,
    desk: &dyn RefundDesk,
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
        claim: false,
        last_claim_at: None,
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
    // Change comes back on success and on refusal. An answer without change
    // was fully spent; a refused or undelivered request without change may
    // have left the token unspent, or its change saved at the seller.
    let fully_spent = match &reply {
        Some(PeerReply {
            change: Some(change),
            ..
        }) => {
            entry.change = Some(change.clone());
            false
        }
        Some(reply) => (200..300).contains(&reply.status),
        None => false,
    };
    let (returned_sats, pending) = if fully_spent {
        (0, false)
    } else {
        match take_back(wallet, desk, &mut entry, chrono::Utc::now().timestamp()).await {
            Outcome::Returned(sats) => (sats, false),
            Outcome::Done => (0, false),
            Outcome::Keep => {
                // If this rewrite fails, the entry as first written still
                // holds the token, which recovers the same money.
                if let Err(error) = write_entry(&path, &entry).await {
                    tracing::warn!(
                        "routstr peer: could not update journal entry {path:?}: {error}"
                    );
                }
                (0, true)
            }
        }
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
    recover_with(data_dir, &NodeWallet(data_dir), &MeshRefunds).await
}

async fn recover_with(data_dir: &Path, wallet: &dyn Wallet, desk: &dyn RefundDesk) -> u64 {
    let Ok(mut entries) = tokio::fs::read_dir(journal_dir(data_dir)).await else {
        return 0;
    };
    let mut recovered = 0;
    while let Ok(Some(file)) = entries.next_entry().await {
        let path = file.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(mut entry) = tokio::fs::read(&path)
            .await
            .map_err(anyhow::Error::from)
            .and_then(|bytes| serde_json::from_slice::<Entry>(&bytes).map_err(Into::into))
        else {
            tracing::warn!("routstr peer: unreadable journal entry {path:?} kept");
            continue;
        };
        let now = chrono::Utc::now().timestamp();
        if now - entry.created_at < IN_FLIGHT_SECS {
            continue;
        }
        match take_back(wallet, desk, &mut entry, now).await {
            Outcome::Returned(sats) => {
                recovered += sats;
                remove_entry(&path).await;
            }
            Outcome::Done => remove_entry(&path).await,
            Outcome::Keep => {
                if let Err(error) = write_entry(&path, &entry).await {
                    tracing::warn!(
                        "routstr peer: could not update journal entry {path:?}: {error}"
                    );
                }
            }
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

    /// Answers every claim the same way and records the tokens claimed with.
    struct FakeDesk {
        answer: Mutex<Claimed>,
        claims: Mutex<Vec<String>>,
    }

    impl FakeDesk {
        fn answering(answer: Claimed) -> Self {
            Self {
                answer: Mutex::new(answer),
                claims: Mutex::default(),
            }
        }

        fn claims(&self) -> Vec<String> {
            self.claims.lock().unwrap().clone()
        }
    }

    impl RefundDesk for FakeDesk {
        fn claim<'a>(&'a self, npub: &'a str, token: &'a str) -> BoxFuture<'a, Claimed> {
            assert_eq!(npub, "npub1x");
            self.claims.lock().unwrap().push(token.to_string());
            let answer = self.answer.lock().unwrap().clone();
            Box::pin(async move { answer })
        }
    }

    async fn only_entry(dir: &Path) -> (PathBuf, Entry) {
        let mut entries = tokio::fs::read_dir(journal_dir(dir)).await.unwrap();
        let path = entries.next_entry().await.unwrap().unwrap().path();
        let entry = serde_json::from_slice(&tokio::fs::read(&path).await.unwrap()).unwrap();
        (path, entry)
    }

    /// Make the only journal entry look `secs` old.
    async fn age(dir: &Path, secs: i64) -> (PathBuf, Entry) {
        let (path, mut entry) = only_entry(dir).await;
        entry.created_at = chrono::Utc::now().timestamp() - secs;
        write_entry(&path, &entry).await.unwrap();
        (path, entry)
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
        let desk = FakeDesk::answering(Claimed::Nothing);
        let settled = settle(
            dir.path(),
            &wallet,
            &desk,
            "npub1x",
            "paid".into(),
            |token| {
                assert_eq!(token, "paid");
                Box::pin(async { reply(200, Some("change")) })
            },
        )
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
        let desk = FakeDesk::answering(Claimed::Nothing);
        let path = dir.path().to_path_buf();
        settle(
            dir.path(),
            &wallet,
            &desk,
            "npub1x",
            "paid".into(),
            move |_| {
                Box::pin(async move {
                    assert_eq!(journal_len(&path).await, 1, "sent before journaling");
                    reply(200, None)
                })
            },
        )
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
            let desk = FakeDesk::answering(Claimed::Change("never".into()));
            let settled = settle(dir.path(), &wallet, &desk, "npub1x", "token".into(), |_| {
                Box::pin(async { outcome })
            })
            .await
            .unwrap();
            assert_eq!(settled.returned_sats, 5);
            assert_eq!(*wallet.0.lock().unwrap(), ["token"]);
            assert!(desk.claims().is_empty(), "an unspent token needs no claim");
            assert_eq!(journal_len(dir.path()).await, 0);
        }
    }

    #[tokio::test]
    async fn a_spent_token_with_no_saved_change_is_not_retried() {
        let dir = tempfile::tempdir().unwrap();
        let wallet = FakeWallet::default();
        let desk = FakeDesk::answering(Claimed::Nothing);
        let settled = settle(
            dir.path(),
            &wallet,
            &desk,
            "npub1x",
            "spent-token".into(),
            |_| Box::pin(async { Err(anyhow::anyhow!("timed out after possible delivery")) }),
        )
        .await
        .unwrap();
        assert_eq!(settled.returned_sats, 0);
        assert!(!settled.kept_in_journal);
        assert_eq!(desk.claims(), ["spent-token"]);
        assert_eq!(journal_len(dir.path()).await, 0);
    }

    #[tokio::test]
    async fn change_that_cannot_be_received_yet_is_kept_and_recovered_later() {
        let dir = tempfile::tempdir().unwrap();
        let wallet = FakeWallet::default();
        let desk = FakeDesk::answering(Claimed::Nothing);
        let settled = settle(dir.path(), &wallet, &desk, "npub1x", "paid".into(), |_| {
            Box::pin(async { reply(200, Some("down-change")) })
        })
        .await
        .unwrap();
        assert!(settled.kept_in_journal);
        assert_eq!(journal_len(dir.path()).await, 1);

        // Still down: kept. Then the journal is rewritten as if the mint came
        // back, and the change, not the spent token, is what gets received.
        age(dir.path(), IN_FLIGHT_SECS).await;
        assert_eq!(recover_with(dir.path(), &wallet, &desk).await, 0);
        assert_eq!(journal_len(dir.path()).await, 1);
        let mut entries = tokio::fs::read_dir(journal_dir(dir.path())).await.unwrap();
        let path = entries.next_entry().await.unwrap().unwrap().path();
        let mut entry: Entry =
            serde_json::from_slice(&tokio::fs::read(&path).await.unwrap()).unwrap();
        assert_eq!(entry.change.as_deref(), Some("down-change"));
        entry.change = Some("change-ok".into());
        write_entry(&path, &entry).await.unwrap();
        assert_eq!(recover_with(dir.path(), &wallet, &desk).await, 9);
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

    #[tokio::test]
    async fn an_answer_without_change_was_fully_spent_and_is_not_claimed() {
        let dir = tempfile::tempdir().unwrap();
        let wallet = FakeWallet::default();
        let desk = FakeDesk::answering(Claimed::Change("change".into()));
        let settled = settle(dir.path(), &wallet, &desk, "npub1x", "paid".into(), |_| {
            Box::pin(async { reply(200, None) })
        })
        .await
        .unwrap();
        assert_eq!(settled.returned_sats, 0);
        assert!(desk.claims().is_empty());
        assert!(wallet.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn change_the_seller_saved_is_claimed_when_the_reply_lost_it() {
        for outcome in [
            Err(anyhow::anyhow!("connection reset after delivery")),
            reply(502, None),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let wallet = FakeWallet::default();
            let desk = FakeDesk::answering(Claimed::Change("saved-change".into()));
            let settled = settle(
                dir.path(),
                &wallet,
                &desk,
                "npub1x",
                "spent-token".into(),
                |_| Box::pin(async { outcome }),
            )
            .await
            .unwrap();
            assert_eq!(settled.returned_sats, 12);
            assert!(!settled.kept_in_journal);
            assert_eq!(desk.claims(), ["spent-token"]);
            assert_eq!(*wallet.0.lock().unwrap(), ["spent-token", "saved-change"]);
            assert_eq!(journal_len(dir.path()).await, 0);
        }
    }

    #[tokio::test]
    async fn a_pending_claim_is_kept_and_retried_after_a_pause() {
        let dir = tempfile::tempdir().unwrap();
        let wallet = FakeWallet::default();
        let desk = FakeDesk::answering(Claimed::Pending);
        let settled = settle(
            dir.path(),
            &wallet,
            &desk,
            "npub1x",
            "spent-token".into(),
            |_| Box::pin(async { Err(anyhow::anyhow!("timed out after possible delivery")) }),
        )
        .await
        .unwrap();
        assert_eq!(settled.returned_sats, 0);
        assert!(settled.kept_in_journal);
        let (path, mut entry) = age(dir.path(), IN_FLIGHT_SECS).await;
        assert!(entry.claim);
        assert!(entry.change.is_none());

        // Too soon: the seller is not asked again.
        assert_eq!(recover_with(dir.path(), &wallet, &desk).await, 0);
        assert_eq!(desk.claims().len(), 1);

        // A minute on, the seller has finished and saved the change; the
        // spent token is not tried at the mint again.
        entry.last_claim_at = Some(chrono::Utc::now().timestamp() - CLAIM_RETRY_SECS);
        write_entry(&path, &entry).await.unwrap();
        *desk.answer.lock().unwrap() = Claimed::Change("saved".into());
        assert_eq!(recover_with(dir.path(), &wallet, &desk).await, 5);
        assert_eq!(desk.claims().len(), 2);
        assert_eq!(journal_len(dir.path()).await, 0);
        assert_eq!(*wallet.0.lock().unwrap(), ["spent-token", "saved"]);
    }

    #[tokio::test]
    async fn a_claim_still_pending_after_a_day_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let wallet = FakeWallet::default();
        let desk = FakeDesk::answering(Claimed::Pending);
        let now = chrono::Utc::now().timestamp();
        let path = journal_dir(dir.path()).join("old.json");
        let mut entry = Entry {
            npub: "npub1x".into(),
            token: "spent-token".into(),
            change: None,
            created_at: now - CLAIM_WINDOW_SECS + 120,
            claim: true,
            last_claim_at: None,
        };
        write_entry(&path, &entry).await.unwrap();
        assert_eq!(recover_with(dir.path(), &wallet, &desk).await, 0);
        assert_eq!(journal_len(dir.path()).await, 1, "inside the window: kept");

        entry.created_at = now - CLAIM_WINDOW_SECS;
        write_entry(&path, &entry).await.unwrap();
        assert_eq!(recover_with(dir.path(), &wallet, &desk).await, 0);
        assert_eq!(journal_len(dir.path()).await, 0);
        assert_eq!(desk.claims().len(), 2);
        assert!(
            wallet.0.lock().unwrap().is_empty(),
            "a claimed token is not retried at the mint"
        );
    }

    #[tokio::test]
    async fn claimed_change_behind_an_unreachable_mint_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let wallet = FakeWallet::default();
        let desk = FakeDesk::answering(Claimed::Change("down-saved".into()));
        let settled = settle(
            dir.path(),
            &wallet,
            &desk,
            "npub1x",
            "spent-token".into(),
            |_| Box::pin(async { reply(500, None) }),
        )
        .await
        .unwrap();
        assert!(settled.kept_in_journal);
        let (_, entry) = only_entry(dir.path()).await;
        assert_eq!(entry.change.as_deref(), Some("down-saved"));
    }

    #[tokio::test]
    async fn an_older_journal_entry_with_the_token_as_change_is_still_claimed() {
        let dir = tempfile::tempdir().unwrap();
        let wallet = FakeWallet::default();
        let desk = FakeDesk::answering(Claimed::Change("saved".into()));
        let path = journal_dir(dir.path()).join("old.json");
        crate::settings::model_provider::write_private(
            &path,
            br#"{"npub":"npub1x","token":"spent-token","change":"spent-token","created_at":0}"#,
        )
        .await
        .unwrap();
        assert_eq!(recover_with(dir.path(), &wallet, &desk).await, 5);
        assert_eq!(journal_len(dir.path()).await, 0);
    }

    #[test]
    fn seller_claim_answers_are_read_conservatively() {
        assert_eq!(
            claimed(200, Some(" cashuBsaved ")),
            Claimed::Change("cashuBsaved".into())
        );
        assert_eq!(claimed(200, None), Claimed::Nothing);
        assert_eq!(claimed(200, Some("not-a-token")), Claimed::Nothing);
        for pending in [425, 429, 500, 502, 503] {
            assert_eq!(claimed(pending, None), Claimed::Pending, "{pending}");
        }
        for nothing in [400, 402, 404, 410] {
            assert_eq!(
                claimed(nothing, Some("cashuBx")),
                Claimed::Nothing,
                "{nothing}"
            );
        }
    }

    #[tokio::test]
    async fn recovery_leaves_a_request_that_may_still_be_in_flight_alone() {
        let dir = tempfile::tempdir().unwrap();
        let wallet = FakeWallet::default();
        let desk = FakeDesk::answering(Claimed::Change("saved".into()));
        let path = journal_dir(dir.path()).join("fresh.json");
        let entry = Entry {
            npub: "npub1x".into(),
            token: "paid".into(),
            change: None,
            created_at: chrono::Utc::now().timestamp() - IN_FLIGHT_SECS + 30,
            claim: false,
            last_claim_at: None,
        };
        write_entry(&path, &entry).await.unwrap();
        assert_eq!(recover_with(dir.path(), &wallet, &desk).await, 0);
        assert!(
            wallet.0.lock().unwrap().is_empty(),
            "token taken back mid-request"
        );
        assert!(desk.claims().is_empty());
        assert_eq!(journal_len(dir.path()).await, 1);

        age(dir.path(), IN_FLIGHT_SECS).await;
        assert_eq!(recover_with(dir.path(), &wallet, &desk).await, 4);
        assert_eq!(journal_len(dir.path()).await, 0);
    }
}
