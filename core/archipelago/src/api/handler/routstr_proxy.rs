//! Session-gated forwarder for `/aiui/api/routstr/*` — the explicit,
//! user-selected Routstr path (as opposed to `assistant/backends/routstr.rs`,
//! which is the D-04 fallback leg the operator never chooses directly).
//!
//! AIUI's model picker lists Routstr as a first-class provider; selecting one
//! of its models routes chat completions through here. Same discipline as
//! `model_proxy.rs`: auth is re-derived from the request's own session cookie
//! (never trusted to nginx), inbound `authorization`/`cookie` headers are
//! never forwarded, and every outbound body is egress-screened (S3) before it
//! leaves the node.
//!
//! Payment is Cashu, D-05-gated end to end: a request is refused unless the
//! operator has set a non-zero Routstr allowance (Settings → System), the
//! quoted price fits the remaining allowance, and `auto_pay_token` (the ONE
//! budget-capped payment primitive, T-13-89) agrees to fund it. Requests are
//! paid from the node's prepaid Routstr API key (`assistant::routstr_account`),
//! topped up only by the shortfall of each quote; unspent credit stays on the
//! key for the next request.
//!
//! Upstream is the public Routstr aggregator instance routstr.com itself
//! ships against (verified live 2026-08-14: `/v1/models` serves the full
//! catalog with `sats_pricing`; the canonical `api.routstr.com` host 404s).
//! Making the instance operator-configurable — or sourcing it from the Nostr
//! provider announcements once those carry real endpoint/pricing content —
//! is the planned follow-up, not this file's job.

use super::ApiHandler;
use crate::assistant::routstr_account;
use crate::session::SessionStore;
use anyhow::Result;
use hyper::{Body, Method, Request, Response, StatusCode};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Mutex as StdMutex;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::model_proxy::{
    bad_gateway, blocked_secret_shaped, forward_screen, is_authenticated, unauthorized,
};

/// The live public Routstr aggregator (the same instance routstr.com's own
/// frontend queries for `/v1/providers` and `/v1/models`).
const ROUTSTR_INSTANCE: &str = "https://routstr.otrta.me";
/// Generation cap forced onto every forwarded completion — never unbounded
/// (T-13-88), and the completion half of the price quote is arithmetic over
/// exactly this figure.
const MAX_COMPLETION_TOKENS: u64 = 1024;
/// Same round-trip ceiling as `model_proxy.rs`'s Claude/Ollama forwarders.
const FORWARD_TIMEOUT_SECS: u64 = 180;
/// Models-catalog cache TTL — mirrors `backends/routstr.rs`'s provider
/// discovery TTL. The catalog prices every chat request, so it cannot be
/// fetched per-message without doubling latency.
const MODELS_CACHE_TTL: Duration = Duration::from_secs(300);

/// One model's sats-denominated pricing, parsed from the aggregator's
/// `/v1/models` entries (`sats_pricing`). Rates are sats PER TOKEN (fractional
/// floats); `request` is a flat per-request fee in sats. Untrusted input — a
/// missing/garbled field parses as 0.0 and simply prices low, which the
/// remaining-allowance ceiling still caps.
#[derive(Debug, Clone, Default, serde::Deserialize)]
struct SatsPricing {
    #[serde(default)]
    prompt: f64,
    #[serde(default)]
    completion: f64,
    #[serde(default)]
    request: f64,
}

/// Quote a price in whole sats for one completion call: flat request fee +
/// prompt rate × (payload chars / 4, the usual chars-per-token rule of thumb)
/// + completion rate × the forced `MAX_COMPLETION_TOKENS` cap, +20% margin,
/// rounded up, never below 1. Deliberately a pure function so the arithmetic
/// is unit-testable; deliberately conservative because the provider debits
/// only the real cost from the API key — overquoting costs nothing but
/// prepaid credit, underquoting gets the request rejected upstream.
fn estimate_price_sats(pricing: &SatsPricing, prompt_chars: usize, completion_tokens: u64) -> u64 {
    let prompt_tokens = (prompt_chars as f64) / 4.0;
    let raw = pricing.request
        + pricing.prompt * prompt_tokens
        + pricing.completion * (completion_tokens as f64);
    let with_margin = raw * 1.2;
    (with_margin.ceil() as u64).max(1)
}

/// Process-lifetime cache of the aggregator's models catalog (same pattern as
/// `backends/routstr.rs`'s `PROVIDER_CACHE`).
static MODELS_CACHE: OnceLock<StdMutex<Option<(Instant, Value)>>> = OnceLock::new();

fn cached_models() -> Option<Value> {
    let cache = MODELS_CACHE.get_or_init(|| StdMutex::new(None));
    let guard = cache.lock().expect("routstr models cache poisoned");
    guard.as_ref().and_then(|(at, models)| {
        if at.elapsed() < MODELS_CACHE_TTL {
            Some(models.clone())
        } else {
            None
        }
    })
}

fn set_cached_models(models: Value) {
    let cache = MODELS_CACHE.get_or_init(|| StdMutex::new(None));
    *cache.lock().expect("routstr models cache poisoned") = Some((Instant::now(), models));
}

/// Fetch (or serve cached) the aggregator's `/v1/models` catalog.
async fn fetch_models() -> Result<Value> {
    if let Some(cached) = cached_models() {
        return Ok(cached);
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()?;
    let url = format!("{ROUTSTR_INSTANCE}/v1/models");
    let resp = client.get(&url).send().await?;
    if !resp.status().is_success() {
        anyhow::bail!("routstr models upstream returned HTTP {}", resp.status());
    }
    let models: Value = resp.json().await?;
    set_cached_models(models.clone());
    Ok(models)
}

/// Find one model's `sats_pricing` in the catalog by exact id.
fn pricing_for_model(models: &Value, model_id: &str) -> Option<SatsPricing> {
    models
        .get("data")?
        .as_array()?
        .iter()
        .find(|m| m.get("id").and_then(|v| v.as_str()) == Some(model_id))
        .and_then(|m| m.get("sats_pricing"))
        .and_then(|sp| serde_json::from_value(sp.clone()).ok())
}

fn json_response(status: StatusCode, body: Value) -> Response<Body> {
    Response::builder()
        .status(status)
        .header("Content-Type", "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap_or_default()))
        .unwrap_or_else(|_| Response::new(Body::from("{}")))
}

/// Plain-language refusal naming the UI path that fixes it — never a bare
/// status (RULE: every action needs a UI path).
fn budget_refusal(msg: String) -> Response<Body> {
    json_response(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({ "error": { "message": msg } }),
    )
}

impl ApiHandler {
    /// Entry point wired into the `/aiui/api/routstr/` arm in `mod.rs` —
    /// thin, like `handle_model_proxy`, so the routing/budget logic below is
    /// testable without a full `ApiHandler`.
    pub(super) async fn handle_routstr_proxy(
        &self,
        req: Request<Body>,
        path: &str,
    ) -> Result<Response<Body>> {
        route_routstr_proxy(&self.session_store, &self.config.data_dir, req, path).await
    }
}

async fn route_routstr_proxy(
    session_store: &SessionStore,
    data_dir: &Path,
    req: Request<Body>,
    path: &str,
) -> Result<Response<Body>> {
    if !is_authenticated(session_store, req.headers()).await {
        tracing::warn!("401 routstr proxy {} — session invalid or missing", path);
        return Ok(unauthorized());
    }
    match path.strip_prefix("/aiui/api/routstr/") {
        Some("models") if req.method() == Method::GET => forward_models(data_dir).await,
        Some("chat/completions") if req.method() == Method::POST => {
            forward_chat(req, data_dir).await
        }
        _ => Ok(unauthorized()),
    }
}

/// GET /aiui/api/routstr/models — the full catalog, passed through so AIUI
/// can render ids/names and show sats pricing. Read-only and unpaid.
async fn forward_models(data_dir: &Path) -> Result<Response<Body>> {
    let settings = crate::settings::model_provider::ModelProvider::load(data_dir).await?;
    let models = match settings.routstr_peer() {
        Some(peer) => crate::assistant::routstr_peer::fetch_models(&peer)
            .await
            .map(label_peer_models),
        None => fetch_models().await,
    };
    match models {
        Ok(models) => Ok(json_response(StatusCode::OK, models)),
        Err(e) => {
            tracing::warn!("routstr proxy: models upstream failed: {}", e);
            Ok(bad_gateway("Routstr model catalog is unreachable"))
        }
    }
}

/// POST /aiui/api/routstr/chat/completions — one paid, non-streaming,
/// OpenAI-shaped completion. Order matters: screen (S3) → budget gate (D-05,
/// offline) → price quote → fund the API key → forward.
async fn forward_chat(req: Request<Body>, data_dir: &Path) -> Result<Response<Body>> {
    // An already-open iframe may still show its previous selection. The node's
    // saved choice is authoritative before any pricing, token or network work.
    let settings = crate::settings::model_provider::ModelProvider::load(data_dir).await?;
    if settings.provider != crate::settings::model_provider::Provider::Routstr {
        return Ok(json_response(
            StatusCode::CONFLICT,
            json!({"error": {
                "code": "provider_changed", "message": "Your AI provider changed. Reopen AIUI before sending this request."
            }}),
        ));
    }
    let payload = hyper::body::to_bytes(req.into_body())
        .await
        .map_err(|e| anyhow::anyhow!("read request payload: {e}"))?;
    let payload_str = String::from_utf8_lossy(&payload).to_string();

    // S3: the standalone frontend posts full history straight here with no
    // assistant loop (and no egress screen) behind it.
    if let Some(kind) = forward_screen(&payload_str, data_dir).await {
        tracing::error!(
            kind,
            "routstr proxy: blocked chat forward — secret-shaped content"
        );
        return Ok(blocked_secret_shaped());
    }

    let mut body: Value = match serde_json::from_str(&payload_str) {
        Ok(v) => v,
        Err(_) => {
            return Ok(json_response(
                StatusCode::BAD_REQUEST,
                json!({ "error": { "message": "request body is not valid JSON" } }),
            ));
        }
    };
    let Some(model_id) = body.get("model").and_then(|v| v.as_str()).map(String::from) else {
        return Ok(json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": { "message": "request is missing a model id" } }),
        ));
    };

    // D-05 gate, checked before any network I/O: a zero allowance means
    // Routstr is refused outright, with the UI path that arms it.
    // Settle anything an earlier peer request left unsettled first, so its
    // change counts toward this request's allowance.
    let recovered = crate::assistant::routstr_peer::recover(data_dir).await;
    let mut budget = crate::assistant::AssistantBudget::load(data_dir).await;
    if recovered > 0 {
        if let Err(e) = budget.record_refund(data_dir, recovered).await {
            tracing::warn!("routstr proxy: failed to credit recovered change: {e}");
        }
    }
    if budget.allowance_sats == 0 {
        return Ok(budget_refusal(
            "Routstr is disabled on this node — set a sats budget in Settings → System → \
             Routstr AI budget to enable it."
                .to_string(),
        ));
    }
    if let Some(peer) = settings.routstr_peer() {
        if budget.remaining_sats() == 0 {
            return Ok(budget_refusal(
                "This period's Routstr budget is spent.".into(),
            ));
        }
        return forward_chat_to_peer(data_dir, &peer, body, &model_id, budget).await;
    }

    // Price the request from the catalog. An unknown model is a caller bug
    // (the dropdown only offers catalog models), not a reason to guess a
    // price.
    let models = match fetch_models().await {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!("routstr proxy: cannot price request, models fetch failed: {e}");
            return Ok(bad_gateway(
                "Routstr model catalog is unreachable — cannot price this request",
            ));
        }
    };
    let Some(pricing) = pricing_for_model(&models, &model_id) else {
        return Ok(json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": { "message": format!("unknown Routstr model: {model_id}") } }),
        ));
    };

    // Force the shape this forwarder actually supports: non-streaming, with
    // an explicit, capped generation limit (T-13-88).
    let max_tokens = body
        .get("max_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(MAX_COMPLETION_TOKENS)
        .min(MAX_COMPLETION_TOKENS);
    body["stream"] = json!(false);
    body["max_tokens"] = json!(max_tokens);

    let price_sats = estimate_price_sats(&pricing, payload_str.len(), max_tokens);

    // Fund the API key via the ONE budget-capped primitive (T-13-89) — same
    // account, same mint list as the fallback leg in backends/routstr.rs.
    // Existing credit is used first, so only the shortfall leaves the wallet.
    let accepted_mints = crate::wallet::ecash::load_accepted_mints(data_dir)
        .await
        .map(|m| m.mints)
        .unwrap_or_default();
    let _account = routstr_account::lock().await;
    let funding = routstr_account::fund(
        data_dir,
        ROUTSTR_INSTANCE,
        &budget.payment_policy(),
        &accepted_mints,
        price_sats,
    )
    .await;
    let (api_key, deposited) = match funding {
        Ok(routstr_account::Funding::Ready {
            api_key,
            deposited_sats,
        }) => (api_key, deposited_sats),
        Ok(routstr_account::Funding::Declined { deposit_sats }) => {
            let remaining = budget.remaining_sats();
            return Ok(budget_refusal(if deposit_sats > remaining {
                format!(
                    "This request needs ~{deposit_sats} more sats of Routstr credit but only \
                     {remaining} sats remain in this period's Routstr budget ({} of {} spent). \
                     Raise the allowance in Settings → System → Routstr AI budget to continue.",
                    budget.spent_sats, budget.allowance_sats
                )
            } else {
                format!(
                    "The node wallet could not fund this request (~{deposit_sats} sats) — check \
                     the ecash balance and accepted mints in Settings → Wallet."
                )
            }));
        }
        Err(e) => {
            tracing::warn!("routstr proxy: funding the API key failed: {e:#}");
            return Ok(bad_gateway("Routstr provider is unreachable"));
        }
    };

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(FORWARD_TIMEOUT_SECS))
        .build()?;
    let url = format!("{ROUTSTR_INSTANCE}/v1/chat/completions");
    let resp = match client
        .post(&url)
        .bearer_auth(&api_key)
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            // Nothing to reclaim: the deposit is credit on the key.
            tracing::warn!("routstr proxy: upstream send failed: {e}");
            return Ok(bad_gateway("Routstr provider is unreachable"));
        }
    };
    let status = resp.status();
    let resp_body = resp.bytes().await.unwrap_or_default();
    tracing::info!(
        model = %model_id,
        quoted = price_sats,
        deposited,
        status = %status,
        "routstr proxy: forwarded paid chat completion"
    );

    Ok(Response::builder()
        .status(status.as_u16())
        .header("Content-Type", "application/json")
        .body(Body::from(resp_body))
        .unwrap_or_else(|_| Response::new(Body::from("{}"))))
}

/// A peer's model names describe its own node ("Local model …"). In this
/// node's picker they must say the model runs elsewhere.
fn label_peer_models(mut models: Value) -> Value {
    if let Some(list) = models.get_mut("data").and_then(Value::as_array_mut) {
        for model in list {
            let name = model
                .get("name")
                .and_then(Value::as_str)
                .or_else(|| model.get("id").and_then(Value::as_str))
                .unwrap_or("Model")
                .to_string();
            model["name"] = json!(format!("{name} · via mesh peer"));
        }
    }
    models
}

/// The same request, bought from the operator's chosen peer node over FIPS.
/// The token covers the seller's own worst-case reservation for the model;
/// the unused part comes back as change and only the net is recorded.
async fn forward_chat_to_peer(
    data_dir: &Path,
    peer: &crate::assistant::routstr_transport::RoutstrFipsTarget,
    mut body: Value,
    model_id: &str,
    mut budget: crate::assistant::AssistantBudget,
) -> Result<Response<Body>> {
    let models = match crate::assistant::routstr_peer::fetch_models(peer).await {
        Ok(models) => models,
        Err(e) => {
            tracing::warn!("routstr proxy: peer catalog unreachable: {e}");
            return Ok(bad_gateway(
                "The chosen Routstr peer is unreachable over the mesh — cannot price this request",
            ));
        }
    };
    let Some(price_sats) = crate::assistant::routstr_peer::quote_sats(&models, model_id) else {
        return Ok(json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": { "message": format!("the Routstr peer does not offer {model_id}") } }),
        ));
    };
    let remaining = budget.remaining_sats();
    if price_sats > remaining {
        return Ok(budget_refusal(format!(
            "The Routstr peer needs {price_sats} sats up front (the unused part is returned), but \
             only {remaining} sats remain in this period's Routstr budget (Settings → System → \
             Routstr AI budget)."
        )));
    }
    let max_tokens = body
        .get("max_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(MAX_COMPLETION_TOKENS)
        .min(MAX_COMPLETION_TOKENS);
    body["stream"] = json!(false);
    body["max_tokens"] = json!(max_tokens);

    let accepted_mints = crate::wallet::ecash::load_accepted_mints(data_dir)
        .await
        .map(|m| m.mints)
        .unwrap_or_default();
    let Some(token) = crate::swarm::payment::auto_pay_aiui_token(
        data_dir,
        &budget.payment_policy(),
        &accepted_mints,
        price_sats,
    )
    .await?
    else {
        return Ok(budget_refusal(format!(
            "The node wallet could not fund this request ({price_sats} sats) — check the \
             ecash balance and accepted mints in Settings → Wallet."
        )));
    };
    // Debit in full before sending; returned change is credited back.
    if let Err(e) = budget.record_spend(data_dir, price_sats).await {
        tracing::warn!("routstr proxy: failed to persist the budget spend: {e}");
    }
    let settled =
        crate::assistant::routstr_peer::paid_completion(data_dir, peer, token, &body).await?;
    if settled.returned_sats > 0 {
        if let Err(e) = budget.record_refund(data_dir, settled.returned_sats).await {
            tracing::warn!("routstr proxy: failed to credit returned change: {e}");
        }
    }
    tracing::info!(
        peer = %peer.npub(),
        model = %model_id,
        paid = price_sats,
        returned = settled.returned_sats,
        kept_in_journal = settled.kept_in_journal,
        status = settled.reply.as_ref().map(|r| r.status),
        "routstr proxy: paid chat completion via mesh peer"
    );
    let Some(reply) = settled.reply else {
        return Ok(bad_gateway(
            "The Routstr peer did not answer. Any unspent payment was returned to your wallet.",
        ));
    };
    if !(200..300).contains(&reply.status) {
        let message = crate::assistant::routstr_peer::peer_failure_message(
            &reply.body,
            crate::assistant::routstr_peer::context_length(&models, model_id),
            price_sats,
            settled.returned_sats,
        );
        return Ok(json_response(
            StatusCode::from_u16(reply.status).unwrap_or(StatusCode::BAD_GATEWAY),
            json!({ "error": { "message": message } }),
        ));
    }
    Ok(Response::builder()
        .status(reply.status)
        .header("Content-Type", "application/json")
        .body(Body::from(reply.body))
        .unwrap_or_else(|_| Response::new(Body::from("{}"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn test_store() -> SessionStore {
        let path = std::env::temp_dir().join(format!(
            "archy-routstr-proxy-test-sessions-{}.json",
            rand::RngCore::next_u64(&mut rand::rngs::OsRng)
        ));
        SessionStore::new_for_tests(path)
    }

    fn req(method: &str, path: &str, cookie: Option<&str>, body: &'static str) -> Request<Body> {
        let mut builder = Request::builder().method(method).uri(path);
        if let Some(c) = cookie {
            builder = builder.header("cookie", format!("session={c}"));
        }
        builder.body(Body::from(body)).unwrap()
    }

    #[tokio::test]
    async fn models_without_session_is_401() {
        let store = test_store().await;
        let data_dir = tempfile::tempdir().unwrap();
        let r = req("GET", "/aiui/api/routstr/models", None, "");
        let resp = route_routstr_proxy(&store, data_dir.path(), r, "/aiui/api/routstr/models")
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn chat_without_session_is_401() {
        let store = test_store().await;
        let data_dir = tempfile::tempdir().unwrap();
        let r = req("POST", "/aiui/api/routstr/chat/completions", None, "{}");
        let resp = route_routstr_proxy(
            &store,
            data_dir.path(),
            r,
            "/aiui/api/routstr/chat/completions",
        )
        .await
        .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn stale_routstr_selection_cannot_pay_after_provider_change() {
        let store = test_store().await;
        let token = store.create().await;
        let data_dir = tempfile::tempdir().unwrap();
        crate::settings::model_provider::ModelProvider {
            provider: crate::settings::model_provider::Provider::Claude,
            openai_model: String::new(),
            routstr_peer: String::new(),
        }
        .save(data_dir.path())
        .await
        .unwrap();
        let r = req(
            "POST",
            "/aiui/api/routstr/chat/completions",
            Some(&token),
            "{}",
        );
        let response = route_routstr_proxy(
            &store,
            data_dir.path(),
            r,
            "/aiui/api/routstr/chat/completions",
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(
            crate::assistant::AssistantBudget::load(data_dir.path())
                .await
                .spent_sats,
            0
        );
    }

    /// D-05: a fresh node (no budget file → zero allowance) refuses the paid
    /// path BEFORE any pricing/network I/O — this test runs fully offline.
    #[tokio::test]
    async fn chat_with_zero_allowance_is_refused_offline() {
        let store = test_store().await;
        let token = store.create().await;
        let data_dir = tempfile::tempdir().unwrap();
        let r = req(
            "POST",
            "/aiui/api/routstr/chat/completions",
            Some(&token),
            r#"{"model":"some-model","messages":[{"role":"user","content":"hi"}]}"#,
        );
        let resp = route_routstr_proxy(
            &store,
            data_dir.path(),
            r,
            "/aiui/api/routstr/chat/completions",
        )
        .await
        .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = hyper::body::to_bytes(resp.into_body()).await.unwrap();
        let v: Value = serde_json::from_slice(&body).unwrap();
        let msg = v["error"]["message"].as_str().unwrap();
        assert!(msg.contains("Settings"), "refusal must name the UI path");
    }

    #[tokio::test]
    async fn chat_body_carrying_bip39_is_blocked() {
        let store = test_store().await;
        let token = store.create().await;
        let data_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(data_dir.path().join("secrets")).unwrap();
        let r = req(
            "POST",
            "/aiui/api/routstr/chat/completions",
            Some(&token),
            r#"{"model":"m","messages":[{"role":"user","content":"abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about"}]}"#,
        );
        let resp = route_routstr_proxy(
            &store,
            data_dir.path(),
            r,
            "/aiui/api/routstr/chat/completions",
        )
        .await
        .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn price_estimate_is_conservative_and_never_zero() {
        // A free/garbled pricing entry still quotes at least 1 sat.
        assert_eq!(estimate_price_sats(&SatsPricing::default(), 100, 1024), 1);

        // Live-catalog-shaped numbers (deepseek-v4-flash, 2026-08-14):
        // request 0.001, prompt ~0.000178/tok, completion ~0.000267/tok.
        let p = SatsPricing {
            prompt: 0.000178,
            completion: 0.000267,
            request: 0.001,
        };
        let quote = estimate_price_sats(&p, 4000, 1024);
        // ~0.18 + ~0.27 + flat, with margin → rounds up to 1 sat.
        assert_eq!(quote, 1);

        // A pricier model scales with the prompt.
        let expensive = SatsPricing {
            prompt: 0.05,
            completion: 0.1,
            request: 1.0,
        };
        let quote = estimate_price_sats(&expensive, 40_000, 1024);
        assert!(quote >= 600, "quote {quote} should reflect real rates");
    }

    #[test]
    fn peer_models_are_labelled_as_remote() {
        let labelled = label_peer_models(json!({"data": [
            {"id": "archy-llama", "name": "Qwen2.5 1.5B Instruct"},
            {"id": "unnamed"},
        ]}));
        assert_eq!(
            labelled["data"][0]["name"],
            "Qwen2.5 1.5B Instruct · via mesh peer"
        );
        assert_eq!(labelled["data"][0]["id"], "archy-llama");
        assert_eq!(labelled["data"][1]["name"], "unnamed · via mesh peer");
    }

    #[test]
    fn pricing_lookup_finds_exact_model_id() {
        let models = json!({ "data": [
            { "id": "a-model", "sats_pricing": { "prompt": 0.1, "completion": 0.2, "request": 1.0 } },
            { "id": "other", "sats_pricing": { "prompt": 0.3 } }
        ]});
        let p = pricing_for_model(&models, "a-model").unwrap();
        assert_eq!(p.request, 1.0);
        assert!(pricing_for_model(&models, "missing").is_none());
    }
}
