//! Seller side of Routstr over FIPS: `/routstr/v1/models`,
//! `/routstr/v1/chat/completions` and `/routstr/v1/balance/refund` on the peer
//! listener, forwarded to this node's own Routstr app on `127.0.0.1:8200`.
//!
//! Payment is the authentication. A buyer attaches an `X-Cashu` token, Routstr
//! redeems it at a mint the node wallet trusts, and the unspent remainder comes
//! back in the `x-cashu` response header. Nothing else is forwarded: no
//! `Authorization` (a Bearer token would open an `sk-` account whose change
//! never returns to the buyer), no cookies, no query strings.
//!
//! A buyer whose reply never carried its change (the connection broke, or the
//! request failed after Routstr redeemed the token) claims it afterwards with
//! the original token: Routstr saves the change it owes under that token and
//! hands back the same saved change on every claim. Only the token is
//! forwarded, never a body (no payout to a buyer-chosen Lightning address).
//!
//! Refused (404, indistinguishable from "not offered") unless the operator
//! turned selling on and the request arrived on the FIPS peer listener. Refund
//! claims need only the listener: change owed for earlier sales stays
//! claimable after selling is turned off. The
//! caller is named by its FIPS source address, which the FIPS daemon derives
//! from the peer's node key; it is logged, never trusted for payment.
//!
//! One delivery per request: no retries, so a spent token is never replayed.
//!
//! Each answered completion is added to a small sales ledger (token value minus
//! returned change, read from the tokens themselves), and `seller_status`
//! reports it with what Routstr holds for payout.

use super::ApiHandler;
use crate::api::rpc::{FipsPeerListener, PeerAddr};
use crate::assistant::routstr_transport::RoutstrOperation;
use anyhow::Result;
use hyper::{Body, Request, Response, StatusCode};
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::Semaphore;

/// The Routstr app's host-local port (`apps/routstr/manifest.yml`).
const ROUTSTR_APP: &str = "http://127.0.0.1:8200";
/// A chat request is JSON text; anything larger is not a prompt this node's
/// 4k-context model can take.
const MAX_REQUEST_BYTES: usize = 256 * 1024;
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
/// Local CPU inference: more parallel buyers only queue inside llama-server
/// while their payment is already held.
const MAX_CONCURRENT: usize = 2;
const PAYMENT_HEADER: &str = "x-cashu";
const LEDGER_FILE: &str = "routstr-selling/ledger.json";
const ADMIN_SECRET: &str = "routstr-admin-password";

/// Totals of paid mesh requests this node answered. Gross: what buyers'
/// tokens carried minus the change Routstr returned to them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct SalesLedger {
    pub requests: u64,
    pub earned_sats: u64,
    pub last_sale_at: Option<i64>,
}

fn ledger_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

pub(crate) async fn load_ledger(data_dir: &Path) -> SalesLedger {
    tokio::fs::read(data_dir.join(LEDGER_FILE))
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

async fn record_sale(data_dir: &Path, earned_sats: u64) {
    let _held = ledger_lock().lock().await;
    let mut ledger = load_ledger(data_dir).await;
    ledger.requests += 1;
    ledger.earned_sats = ledger.earned_sats.saturating_add(earned_sats);
    ledger.last_sale_at = Some(chrono::Utc::now().timestamp());
    let written = match serde_json::to_vec(&ledger) {
        Ok(bytes) => {
            crate::settings::model_provider::write_private(&data_dir.join(LEDGER_FILE), &bytes)
                .await
        }
        Err(error) => Err(error.into()),
    };
    if let Err(error) = written {
        tracing::warn!("routstr gateway: could not record the sale: {error}");
    }
}

fn token_sats(token: &str) -> Option<u64> {
    crate::wallet::cashu::CashuToken::deserialize(token)
        .ok()
        .map(|t| t.total_amount())
}

/// What the buyer paid for one answered request: the token minus the change.
/// No change header means Routstr kept the whole token.
fn earned_sats(paid: Option<u64>, change: Option<&str>) -> Option<u64> {
    let returned = match change {
        Some(change) => token_sats(change)?,
        None => 0,
    };
    Some(paid?.saturating_sub(returned))
}

/// Earnings Routstr holds for this node (the operator's share, paid out to the
/// node wallet's Lightning address once it reaches the payout minimum).
#[derive(Debug, Default, PartialEq, Eq, serde::Serialize)]
pub(crate) struct PayoutStatus {
    pub held_sats: u64,
    pub payout_minimum_sats: u64,
    pub payout_address: String,
}

/// Ask the node's own Routstr app, logging in with the admin password the
/// orchestrator generated for it. The password is read here and sent only to
/// the app on loopback; it is never returned or logged.
pub(crate) async fn payout_status(data_dir: &Path) -> Result<PayoutStatus> {
    payout_status_from(ROUTSTR_APP, &data_dir.join("secrets").join(ADMIN_SECRET)).await
}

async fn payout_status_from(app: &str, secret: &Path) -> Result<PayoutStatus> {
    use anyhow::Context;
    let password = tokio::fs::read_to_string(secret)
        .await
        .context("Routstr Provider is not installed")?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()?;
    let login: serde_json::Value = client
        .post(format!("{app}/admin/api/login"))
        .json(&serde_json::json!({ "password": password.trim() }))
        .send()
        .await
        .context("Routstr Provider is not running")?
        .error_for_status()
        .context("Routstr Provider refused the node's admin login")?
        .json()
        .await?;
    let token = login
        .get("token")
        .and_then(|t| t.as_str())
        .context("Routstr Provider returned no admin session")?;
    let get = |path: &'static str| client.get(format!("{app}{path}")).bearer_auth(token).send();
    let balances: serde_json::Value = get("/admin/api/balances")
        .await?
        .error_for_status()?
        .json()
        .await?;
    let settings: serde_json::Value = get("/admin/api/settings")
        .await?
        .error_for_status()?
        .json()
        .await?;
    let held_sats = balances
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| {
            let owner = entry
                .get("owner_balance")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            match entry.get("unit").and_then(|u| u.as_str()) {
                Some("msat") => owner / 1000,
                _ => owner,
            }
        })
        .sum();
    Ok(PayoutStatus {
        held_sats,
        payout_minimum_sats: settings
            .get("min_payout_sat")
            .and_then(|v| v.as_u64())
            .unwrap_or(210),
        payout_address: settings
            .get("receive_ln_address")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
    })
}

fn slots() -> &'static Semaphore {
    static SLOTS: OnceLock<Semaphore> = OnceLock::new();
    SLOTS.get_or_init(|| Semaphore::new(MAX_CONCURRENT))
}

fn reply(status: StatusCode, message: &str) -> Response<Body> {
    let body = serde_json::json!({ "error": { "message": message } });
    Response::builder()
        .status(status)
        .header("Content-Type", "application/json")
        .header("Cache-Control", "no-store")
        .body(Body::from(body.to_string()))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn not_offered() -> Response<Body> {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .body(Body::empty())
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// The FIPS source address of a request from the peer listener, or `None`
/// for every other surface (nginx, LAN, loopback), whatever its path.
fn fips_caller(req: &Request<Body>) -> Option<std::net::Ipv6Addr> {
    req.extensions().get::<FipsPeerListener>()?;
    match req.extensions().get::<PeerAddr>()?.0.ip() {
        std::net::IpAddr::V6(ip) if crate::fips::iface::is_ula(&ip) => Some(ip),
        _ => None,
    }
}

/// A completion this gateway can settle: valid JSON, and not streamed, since
/// Routstr returns the change in a header that must arrive with the answer.
/// The buyer's `X-Cashu` token, if the request carries a plausible one.
fn payment_token(req: &Request<Body>) -> Option<String> {
    req.headers()
        .get(PAYMENT_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|t| t.starts_with("cashu") && t.len() <= 64 * 1024)
        .map(String::from)
}

fn check_completion(body: &[u8]) -> Result<(), &'static str> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| "request body is not valid JSON")?;
    if !value.is_object() {
        return Err("request body must be a JSON object");
    }
    if value.get("stream").and_then(|s| s.as_bool()) == Some(true) {
        return Err("streaming is not offered over the mesh; send stream: false");
    }
    Ok(())
}

impl ApiHandler {
    /// Entry point for the three exact routes (`RoutstrOperation::from_request`).
    pub(super) async fn handle_routstr_gateway(
        &self,
        operation: RoutstrOperation,
        req: Request<Body>,
    ) -> Result<Response<Body>> {
        route_routstr_gateway(&self.config.data_dir, ROUTSTR_APP, slots(), operation, req).await
    }
}

async fn route_routstr_gateway(
    data_dir: &Path,
    upstream: &str,
    slots: &Semaphore,
    operation: RoutstrOperation,
    req: Request<Body>,
) -> Result<Response<Body>> {
    let Some(caller) = fips_caller(&req) else {
        return Ok(not_offered());
    };
    if req.uri().query().is_some() {
        return Ok(not_offered());
    }
    if operation != RoutstrOperation::Refund
        && !crate::settings::routstr_selling::RoutstrSelling::enabled(data_dir).await
    {
        return Ok(not_offered());
    }
    // A refund claim is a database lookup, not inference: it never queues
    // behind (or is turned away by) the buyers being served.
    let _slot = match operation {
        RoutstrOperation::Refund => None,
        RoutstrOperation::Models | RoutstrOperation::Completion => match slots.try_acquire() {
            Ok(slot) => Some(slot),
            Err(_) => {
                return Ok(reply(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "this node is busy serving other requests; retry later",
                ))
            }
        },
    };

    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(match operation {
            RoutstrOperation::Models | RoutstrOperation::Refund => Duration::from_secs(20),
            // Longer than the app's own upstream limit (UPSTREAM_READ_TIMEOUT
            // 240s): Routstr v0.5.0 keeps the buyer's token when its caller
            // hangs up first, so the gateway must never be the one to give up.
            RoutstrOperation::Completion => Duration::from_secs(260),
        })
        .build()?;
    let url = format!(
        "{upstream}{}",
        operation.path().trim_start_matches("/routstr")
    );

    let (outbound, paid_sats) = match operation {
        RoutstrOperation::Models => (client.get(&url), None),
        RoutstrOperation::Refund => {
            let Some(token) = payment_token(&req) else {
                return Ok(reply(
                    StatusCode::PAYMENT_REQUIRED,
                    "attach the original Cashu token in the X-Cashu header",
                ));
            };
            (client.post(&url).header("X-Cashu", token), None)
        }
        RoutstrOperation::Completion => {
            let Some(token) = payment_token(&req) else {
                return Ok(reply(
                    StatusCode::PAYMENT_REQUIRED,
                    "attach a Cashu token in the X-Cashu header",
                ));
            };
            let declared = req
                .headers()
                .get(hyper::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<usize>().ok());
            if declared.is_some_and(|n| n > MAX_REQUEST_BYTES) {
                return Ok(reply(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "request body is too large",
                ));
            }
            let body = match read_limited(req.into_body(), MAX_REQUEST_BYTES).await {
                Ok(body) => body,
                Err(status) => return Ok(reply(status, "request body is too large or unreadable")),
            };
            if let Err(message) = check_completion(&body) {
                return Ok(reply(StatusCode::BAD_REQUEST, message));
            }
            let paid = token_sats(&token);
            let request = client
                .post(&url)
                .header("Content-Type", "application/json")
                .header("X-Cashu", token)
                .body(body);
            (request, paid)
        }
    };

    let response = match outbound.send().await {
        Ok(response) => response,
        Err(error) => {
            // Routstr never answered, so it holds nothing to give back; the
            // buyer still holds its own token and decides whether it was spent.
            tracing::warn!(%caller, ?operation, "routstr gateway: app unreachable: {error}");
            return Ok(reply(
                StatusCode::BAD_GATEWAY,
                "inference provider is unavailable",
            ));
        }
    };
    let status = response.status();
    let change = response.headers().get(PAYMENT_HEADER).cloned();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .cloned()
        .unwrap_or_else(|| reqwest::header::HeaderValue::from_static("application/json"));
    let body = match read_response_limited(response, MAX_RESPONSE_BYTES).await {
        Ok(body) => body,
        Err(error) => {
            // Change, if any, is in the header we already hold: still return it.
            tracing::warn!(%caller, ?operation, "routstr gateway: response unreadable: {error}");
            Vec::new()
        }
    };
    tracing::info!(
        %caller,
        ?operation,
        status = status.as_u16(),
        change_returned = change.is_some(),
        "routstr gateway: served mesh request"
    );
    if operation == RoutstrOperation::Completion && status.is_success() {
        let change_text = change.as_ref().and_then(|c| c.to_str().ok());
        match earned_sats(paid_sats, change_text) {
            Some(earned) => record_sale(data_dir, earned).await,
            None => tracing::warn!(%caller, "routstr gateway: sale not recorded, unreadable token"),
        }
    }

    let mut builder = Response::builder()
        .status(status.as_u16())
        .header("Content-Type", content_type.as_bytes())
        .header("Cache-Control", "no-store");
    if let Some(change) = change {
        builder = builder.header("X-Cashu", change.as_bytes());
    }
    Ok(builder
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty())))
}

async fn read_limited(mut body: Body, limit: usize) -> Result<Vec<u8>, StatusCode> {
    use hyper::body::HttpBody;
    let mut out = Vec::new();
    while let Some(chunk) = body.data().await {
        let chunk = chunk.map_err(|_| StatusCode::BAD_REQUEST)?;
        if out.len() + chunk.len() > limit {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn read_response_limited(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(
            out.len() + chunk.len() <= limit,
            "response exceeds {limit} bytes"
        );
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    const FIPS_PEER: &str = "[fd9d:1234::5]:40000";
    const TOKEN: &str = "cashuBo2FteBtodHRwOi8vbWludDozMzM4";

    /// Requests the fake Routstr saw: (method, path, headers, body).
    type Seen = Arc<Mutex<Vec<(String, String, hyper::HeaderMap, Vec<u8>)>>>;

    async fn fake_routstr(status: u16, change: Option<String>) -> (String, Seen) {
        let seen: Seen = Arc::default();
        let log = seen.clone();
        let make = hyper::service::make_service_fn(move |_| {
            let log = log.clone();
            let change = change.clone();
            async move {
                Ok::<_, std::convert::Infallible>(hyper::service::service_fn(
                    move |req: Request<Body>| {
                        let log = log.clone();
                        let change = change.clone();
                        async move {
                            let (parts, body) = req.into_parts();
                            let body = hyper::body::to_bytes(body).await.unwrap().to_vec();
                            log.lock().unwrap().push((
                                parts.method.to_string(),
                                parts.uri.to_string(),
                                parts.headers,
                                body,
                            ));
                            let mut response = Response::builder()
                                .status(status)
                                .header("Content-Type", "application/json")
                                .header("Set-Cookie", "session=upstream");
                            if let Some(change) = change {
                                response = response.header("x-cashu", change);
                            }
                            Ok::<_, std::convert::Infallible>(
                                response.body(Body::from(r#"{"ok":true}"#)).unwrap(),
                            )
                        }
                    },
                ))
            }
        });
        let server = hyper::Server::bind(&"127.0.0.1:0".parse().unwrap()).serve(make);
        let url = format!("http://{}", server.local_addr());
        tokio::spawn(server);
        (url, seen)
    }

    fn request(
        operation: RoutstrOperation,
        peer: Option<&str>,
        on_peer_listener: bool,
    ) -> hyper::http::request::Builder {
        let mut builder = Request::builder()
            .method(operation.method())
            .uri(operation.path());
        if let Some(peer) = peer {
            builder = builder.extension(PeerAddr(peer.parse().unwrap()));
        }
        if on_peer_listener {
            builder = builder.extension(FipsPeerListener);
        }
        builder
    }

    fn completion(stream: bool) -> Request<Body> {
        request(RoutstrOperation::Completion, Some(FIPS_PEER), true)
            .header("X-Cashu", TOKEN)
            .header("Authorization", "Bearer sk-buyer-account")
            .header("Cookie", "session=operator")
            .header("X-Forwarded-For", "203.0.113.9")
            .body(Body::from(format!(
                r#"{{"model":"archy-llama","messages":[],"stream":{stream}}}"#
            )))
            .unwrap()
    }

    async fn selling(on: bool) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        crate::settings::routstr_selling::RoutstrSelling { enabled: on }
            .save(dir.path())
            .await
            .unwrap();
        dir
    }

    fn cashu(amounts: &[u64]) -> String {
        let proofs = amounts
            .iter()
            .map(|&amount| crate::wallet::cashu::Proof {
                amount,
                id: "009a1f293253e41e".into(),
                secret: format!("secret-{amount}"),
                c: "02".to_string() + &"11".repeat(32),
            })
            .collect();
        crate::wallet::cashu::CashuToken::new("https://mint.example", proofs)
            .serialize()
            .unwrap()
    }

    async fn paid_completion(url: &str, dir: &Path, token: String) {
        let req = request(RoutstrOperation::Completion, Some(FIPS_PEER), true)
            .header("X-Cashu", token)
            .body(Body::from(r#"{"model":"archy-llama","messages":[]}"#))
            .unwrap();
        route_routstr_gateway(
            dir,
            url,
            &Semaphore::new(1),
            RoutstrOperation::Completion,
            req,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn answered_sales_are_recorded_as_token_minus_change() {
        let dir = selling(true).await;
        let (with_change, _) = fake_routstr(200, Some(cashu(&[8, 2]))).await;
        let (no_change, _) = fake_routstr(200, None).await;
        let (refusing, _) = fake_routstr(503, Some(cashu(&[8]))).await;
        paid_completion(&with_change, dir.path(), cashu(&[8, 4, 1])).await;
        paid_completion(&no_change, dir.path(), cashu(&[8, 4, 1])).await;
        // A refusal returns the token and is not a sale.
        paid_completion(&refusing, dir.path(), cashu(&[8])).await;
        // 13 - 10 for the first; the whole 13 for the second (no change).
        let ledger = load_ledger(dir.path()).await;
        assert_eq!((ledger.requests, ledger.earned_sats), (2, 16));
        assert!(ledger.last_sale_at.is_some());
    }

    #[test]
    fn earnings_need_a_readable_payment() {
        assert_eq!(earned_sats(Some(13), None), Some(13));
        assert_eq!(earned_sats(Some(13), Some(&cashu(&[8, 2]))), Some(3));
        assert_eq!(earned_sats(None, None), None);
        assert_eq!(earned_sats(Some(13), Some("cashuBgarbage")), None);
    }

    #[tokio::test]
    async fn payout_status_reads_the_owner_share_from_routstr() {
        let make = hyper::service::make_service_fn(|_| async {
            Ok::<_, std::convert::Infallible>(hyper::service::service_fn(
                |req: Request<Body>| async move {
                    let authed = req.headers().get("authorization").map(|v| v.as_bytes())
                        == Some(b"Bearer admin-session".as_slice());
                    let body = match (req.uri().path(), authed) {
                        ("/admin/api/login", _) => {
                            let sent = hyper::body::to_bytes(req.into_body()).await.unwrap();
                            if sent.as_ref() == br#"{"password":"generated"}"# {
                                r#"{"token":"admin-session"}"#
                            } else {
                                return Ok::<_, std::convert::Infallible>(
                                    Response::builder().status(401).body(Body::empty()).unwrap(),
                                );
                            }
                        }
                        ("/admin/api/balances", true) => {
                            r#"[{"mint_url":"https://m","unit":"sat","owner_balance":17,"user_balance":0},
                                {"mint_url":"https://m","unit":"msat","owner_balance":5000}]"#
                        }
                        ("/admin/api/settings", true) => {
                            r#"{"min_payout_sat":210,"receive_ln_address":"node@minibits.cash"}"#
                        }
                        _ => {
                            return Ok(Response::builder().status(401).body(Body::empty()).unwrap())
                        }
                    };
                    Ok(Response::new(Body::from(body)))
                },
            ))
        });
        let server = hyper::Server::bind(&"127.0.0.1:0".parse().unwrap()).serve(make);
        let url = format!("http://{}", server.local_addr());
        tokio::spawn(server);
        let dir = tempfile::tempdir().unwrap();
        let secret = dir.path().join(ADMIN_SECRET);
        assert!(
            payout_status_from(&url, &secret).await.is_err(),
            "not installed"
        );
        tokio::fs::write(&secret, "generated\n").await.unwrap();
        assert_eq!(
            payout_status_from(&url, &secret).await.unwrap(),
            PayoutStatus {
                held_sats: 22,
                payout_minimum_sats: 210,
                payout_address: "node@minibits.cash".into(),
            }
        );
    }

    #[tokio::test]
    async fn gateway_is_not_offered_until_the_operator_opts_in() {
        let (url, seen) = fake_routstr(200, None).await;
        let dir = selling(false).await;
        let response = route_routstr_gateway(
            dir.path(),
            &url,
            &Semaphore::new(1),
            RoutstrOperation::Completion,
            completion(false),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn gateway_is_only_reachable_from_the_fips_peer_listener() {
        let (url, seen) = fake_routstr(200, None).await;
        let dir = selling(true).await;
        for (peer, on_listener) in [
            // nginx / the dashboard, even with the right path.
            (Some("127.0.0.1:5000"), false),
            // A LAN ULA client on the main IPv6 listener.
            (Some(FIPS_PEER), false),
            // Marker without an address, and a non-ULA on the peer listener.
            (None, true),
            (Some("[2001:db8::1]:1"), true),
        ] {
            let req = request(RoutstrOperation::Models, peer, on_listener)
                .body(Body::empty())
                .unwrap();
            let response = route_routstr_gateway(
                dir.path(),
                &url,
                &Semaphore::new(1),
                RoutstrOperation::Models,
                req,
            )
            .await
            .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::NOT_FOUND,
                "{peer:?} {on_listener}"
            );
        }
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn paid_completion_forwards_only_the_token_and_returns_change() {
        let change = "cashuBchangeforthebuyer";
        let (url, seen) = fake_routstr(200, Some(change.into())).await;
        let dir = selling(true).await;
        let response = route_routstr_gateway(
            dir.path(),
            &url,
            &Semaphore::new(1),
            RoutstrOperation::Completion,
            completion(false),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["x-cashu"], change);
        assert!(response.headers().get("set-cookie").is_none());

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "exactly one delivery");
        let (method, path, headers, body) = &seen[0];
        assert_eq!(
            (method.as_str(), path.as_str()),
            ("POST", "/v1/chat/completions")
        );
        assert_eq!(headers["x-cashu"], TOKEN);
        for leaked in ["authorization", "cookie", "x-forwarded-for"] {
            assert!(headers.get(leaked).is_none(), "{leaked} forwarded");
        }
        assert!(String::from_utf8_lossy(body).contains("archy-llama"));
    }

    #[tokio::test]
    async fn refused_completion_still_hands_back_the_returned_token() {
        let (url, _) = fake_routstr(503, Some("cashuBwholetokenback".into())).await;
        let dir = selling(true).await;
        let response = route_routstr_gateway(
            dir.path(),
            &url,
            &Semaphore::new(1),
            RoutstrOperation::Completion,
            completion(false),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()["x-cashu"], "cashuBwholetokenback");
    }

    #[tokio::test]
    async fn unpayable_or_unsettleable_completions_never_reach_routstr() {
        let (url, seen) = fake_routstr(200, None).await;
        let dir = selling(true).await;
        let no_token = request(RoutstrOperation::Completion, Some(FIPS_PEER), true)
            .header("Authorization", "Bearer sk-buyer-account")
            .body(Body::from(r#"{"model":"archy-llama"}"#))
            .unwrap();
        let oversized = request(RoutstrOperation::Completion, Some(FIPS_PEER), true)
            .header("X-Cashu", TOKEN)
            .body(Body::from(vec![b' '; MAX_REQUEST_BYTES + 1]))
            .unwrap();
        for (req, status) in [
            (no_token, StatusCode::PAYMENT_REQUIRED),
            (completion(true), StatusCode::BAD_REQUEST),
            (oversized, StatusCode::PAYLOAD_TOO_LARGE),
        ] {
            let response = route_routstr_gateway(
                dir.path(),
                &url,
                &Semaphore::new(1),
                RoutstrOperation::Completion,
                req,
            )
            .await
            .unwrap();
            assert_eq!(response.status(), status);
        }
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn model_catalog_is_served_without_payment_and_without_queries() {
        let (url, seen) = fake_routstr(200, None).await;
        let dir = selling(true).await;
        let req = request(RoutstrOperation::Models, Some(FIPS_PEER), true)
            .body(Body::empty())
            .unwrap();
        let response = route_routstr_gateway(
            dir.path(),
            &url,
            &Semaphore::new(1),
            RoutstrOperation::Models,
            req,
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(seen.lock().unwrap()[0].1, "/v1/models");

        let req = Request::builder()
            .uri("/routstr/v1/models?upstream=https://example.com")
            .extension(PeerAddr(FIPS_PEER.parse().unwrap()))
            .extension(FipsPeerListener)
            .body(Body::empty())
            .unwrap();
        let response = route_routstr_gateway(
            dir.path(),
            &url,
            &Semaphore::new(1),
            RoutstrOperation::Models,
            req,
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn refund_claim_forwards_only_the_token_even_when_not_selling() {
        let saved = "cashuBsavedchange";
        let (url, seen) = fake_routstr(200, Some(saved.into())).await;
        let dir = selling(false).await;
        let req = request(RoutstrOperation::Refund, Some(FIPS_PEER), true)
            .header("X-Cashu", TOKEN)
            .header("Authorization", "Bearer sk-buyer-account")
            .header("Cookie", "session=operator")
            .body(Body::from(r#"{"lightning_address":"someone@example.com"}"#))
            .unwrap();
        // No free slot: a claim must not wait behind inference.
        let response = route_routstr_gateway(
            dir.path(),
            &url,
            &Semaphore::new(0),
            RoutstrOperation::Refund,
            req,
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["x-cashu"], saved);

        {
            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), 1);
            let (method, path, headers, body) = &seen[0];
            assert_eq!(
                (method.as_str(), path.as_str()),
                ("POST", "/v1/balance/refund")
            );
            assert_eq!(headers["x-cashu"], TOKEN);
            for leaked in ["authorization", "cookie"] {
                assert!(headers.get(leaked).is_none(), "{leaked} forwarded");
            }
            assert!(body.is_empty(), "a payout address must never reach Routstr");
        }
        assert_eq!(load_ledger(dir.path()).await, SalesLedger::default());
    }

    #[tokio::test]
    async fn refund_claim_needs_the_token_and_the_peer_listener() {
        let (url, seen) = fake_routstr(200, Some("cashuBsavedchange".into())).await;
        let dir = selling(true).await;
        let no_token = request(RoutstrOperation::Refund, Some(FIPS_PEER), true)
            .body(Body::empty())
            .unwrap();
        let off_listener = request(RoutstrOperation::Refund, Some(FIPS_PEER), false)
            .header("X-Cashu", TOKEN)
            .body(Body::empty())
            .unwrap();
        for (req, status) in [
            (no_token, StatusCode::PAYMENT_REQUIRED),
            (off_listener, StatusCode::NOT_FOUND),
        ] {
            let response = route_routstr_gateway(
                dir.path(),
                &url,
                &Semaphore::new(1),
                RoutstrOperation::Refund,
                req,
            )
            .await
            .unwrap();
            assert_eq!(response.status(), status);
        }
        assert!(seen.lock().unwrap().is_empty());
    }
}
