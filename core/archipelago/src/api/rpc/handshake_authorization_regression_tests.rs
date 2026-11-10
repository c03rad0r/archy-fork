//! Outer-RPC regression source; execute only in the admitted isolated backend runner.
//! Uses the LP peer fixture and B03/CSRF recovery harness, not a replacement policy model.
//! No positive discover/poll call: connect's missing-parameter error is the dispatch oracle.
use super::*;

const METHODS: [&str; 3] = ["handshake.discover", "handshake.connect", "handshake.poll"];

struct Fixture {
    dir: tempfile::TempDir,
    handler: Arc<RpcHandler>,
    token: String,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut config = crate::config::Config::default();
        config.data_dir = dir.path().to_path_buf();
        config.dev_mode = false;
        // Defense in depth only; the qualification runner must deny networking.
        config.nostr_relays.clear();
        let sessions =
            crate::session::SessionStore::new_for_tests(dir.path().join("sessions.json"));
        let token = sessions.create().await;
        let handler = Arc::new(
            RpcHandler::new(
                config,
                Arc::new(crate::state::StateManager::new()),
                Arc::new(crate::monitoring::MetricsStore::new()),
                sessions,
                None,
                None,
            )
            .await
            .unwrap(),
        );
        Self {
            dir,
            handler,
            token,
        }
    }

    fn role(&self, state: &str) {
        let path = self.dir.path().join("user.json");
        if path.is_dir() {
            std::fs::remove_dir(&path).unwrap();
        } else if path.exists() {
            std::fs::remove_file(&path).unwrap();
        }
        match state {
            "missing" => {}
            "malformed" => std::fs::write(path, "{broken").unwrap(),
            "unreadable" => std::fs::create_dir(path).unwrap(),
            role => std::fs::write(
                path,
                serde_json::json!({
                    "password_hash":"synthetic-not-used", "setup_complete":true,
                    "onboarding_complete":true, "totp":null, "role":role
                })
                .to_string(),
            )
            .unwrap(),
        }
    }

    // Observe every fixture-owned non-session/non-user file, not merely a guessed
    // pending filename. The session persistence file legitimately changes on recovery.
    fn effects(&self) -> std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>> {
        fn visit(
            root: &std::path::Path,
            at: &std::path::Path,
            out: &mut std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>>,
        ) {
            for entry in std::fs::read_dir(at).unwrap() {
                let path = entry.unwrap().path();
                let rel = path.strip_prefix(root).unwrap().to_path_buf();
                if rel == std::path::Path::new("sessions.json")
                    || rel == std::path::Path::new("user.json")
                {
                    continue;
                }
                let metadata = std::fs::symlink_metadata(&path).unwrap();
                assert!(!metadata.file_type().is_symlink());
                if metadata.is_dir() {
                    out.insert(rel, None);
                    visit(root, &path, out);
                } else {
                    out.insert(rel, Some(std::fs::read(path).unwrap()));
                }
            }
        }
        let mut out = std::collections::BTreeMap::new();
        visit(self.dir.path(), self.dir.path(), &mut out);
        out
    }
}

fn request(
    method: &str,
    cookie: Option<&str>,
    csrf: Option<&str>,
    params: Option<serde_json::Value>,
) -> Request<hyper::Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/rpc/v1")
        .header("Host", "node.example")
        .header("X-Forwarded-Proto", "https");
    if let Some(cookie) = cookie {
        builder = builder.header("Cookie", cookie);
    }
    if let Some(csrf) = csrf {
        builder = builder.header("X-CSRF-Token", csrf);
    }
    let mut body = serde_json::json!({"jsonrpc":"2.0", "id":1, "method":method});
    if let Some(params) = params {
        body["params"] = params;
    }
    builder.body(hyper::Body::from(body.to_string())).unwrap()
}

async fn error(response: Response<hyper::Body>, status: StatusCode, code: i64, message: &str) {
    assert_eq!(response.status(), status);
    let body: serde_json::Value =
        serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
            .unwrap();
    assert!(
        body["result"].is_null(),
        "an error must not contain a result: {body}"
    );
    assert_eq!(body["error"]["code"], serde_json::json!(code));
    assert_eq!(body["error"]["message"], serde_json::json!(message));
}

async fn connect_oracle(f: &Fixture, session: &str, csrf: &str) {
    let before = f.effects();
    for (params, message) in [
        (None, "Missing params"),
        (
            Some(serde_json::json!({})),
            "Missing recipient_nostr_pubkey",
        ),
    ] {
        let cookie = format!("session={session}");
        let response = f
            .handler
            .clone()
            .handle(request(
                "handshake.connect",
                Some(&cookie),
                Some(csrf),
                params,
            ))
            .await
            .unwrap();
        // Not merely HTTP 200 / not-403: blanket denial, unknown-method,
        // activation refusal, and generic sanitizer failures cannot pass.
        error(response, StatusCode::OK, -1, message).await;
        assert_eq!(f.effects(), before);
    }
}

#[tokio::test]
async fn loaded_nonadmin_none_and_err_refuse_every_registered_handshake() {
    for state in ["viewer", "appuser", "missing", "malformed", "unreadable"] {
        let f = Fixture::new().await;
        f.role(state);
        // Establish that the real loader produces the intended branch, rather
        // than accepting an unrelated setup or deserialization failure.
        let loaded = f.handler.auth_manager.get_user().await;
        match state {
            "missing" => assert!(matches!(loaded, Ok(None))),
            "malformed" | "unreadable" => assert!(loaded.is_err()),
            "viewer" => assert_eq!(loaded.unwrap().unwrap().role, crate::auth::UserRole::Viewer),
            "appuser" => assert_eq!(
                loaded.unwrap().unwrap().role,
                crate::auth::UserRole::AppUser
            ),
            _ => unreachable!(),
        }
        let csrf = derive_csrf_token(&f.token).await.unwrap();
        let cookie = format!("session={}", f.token);
        let before = f.effects();
        for method in METHODS {
            let response = f
                .handler
                .clone()
                .handle(request(method, Some(&cookie), Some(&csrf), None))
                .await
                .unwrap();
            assert!(!response.headers().contains_key("set-cookie"));
            error(
                response,
                StatusCode::FORBIDDEN,
                403,
                "Forbidden: administrator credentials unavailable",
            )
            .await;
            assert_eq!(f.effects(), before, "{state}: {method}");
        }
    }
}

#[tokio::test]
async fn loaded_admin_valid_csrf_reaches_only_connect_parameter_errors() {
    let f = Fixture::new().await;
    f.role("admin");
    let csrf = derive_csrf_token(&f.token).await.unwrap();
    connect_oracle(&f, &f.token, &csrf).await;
}

#[tokio::test]
async fn missing_or_invalid_sessions_never_disclose_authenticated_cookies() {
    let f = Fixture::new().await;
    f.role("admin");
    let before = f.effects();
    for method in METHODS {
        for cookie in [
            None,
            Some("session=invalid"),
            Some("session=invalid; remember=invalid"),
        ] {
            let response = f
                .handler
                .clone()
                .handle(request(method, cookie, None, None))
                .await
                .unwrap();
            assert!(!response.headers().contains_key("set-cookie"));
            error(response, StatusCode::UNAUTHORIZED, 401, "Unauthorized").await;
            assert_eq!(f.effects(), before);
        }
    }
}

#[tokio::test]
async fn remembered_admin_rejects_bad_csrf_then_accepts_a_separate_cookie_bound_connect() {
    for method in METHODS {
        for kind in ["missing", "malformed", "wrong", "stale-session"] {
            let f = Fixture::new().await;
            f.role("admin");
            let stale = derive_csrf_token(&f.token).await.unwrap();
            let remember = f
                .handler
                .session_store
                .create_remember_token(&f.token, None)
                .await
                .unwrap();
            f.handler.session_store.expire_for_tests(&f.token).await;
            assert!(!f.handler.session_store.validate(&f.token).await);
            let wrong = "00".repeat(32);
            let header = match kind {
                "missing" => None,
                "malformed" => Some("not-hex"),
                "wrong" => Some(wrong.as_str()),
                _ => Some(stale.as_str()),
            };
            let cookie = format!("session={}; remember={remember}", f.token);
            let before = f.effects();
            let response = f
                .handler
                .clone()
                .handle(request(method, Some(&cookie), header, None))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{method}: {kind}");
            assert_eq!(response.headers()["cache-control"], "private, no-store");
            let cookies: Vec<String> = response
                .headers()
                .get_all("set-cookie")
                .iter()
                .map(|v| v.to_str().unwrap().to_owned())
                .collect();
            assert_eq!(cookies.len(), 2);
            let session_cookie = cookies.iter().find(|c| c.starts_with("session=")).unwrap();
            let csrf_cookie = cookies
                .iter()
                .find(|c| c.starts_with("csrf_token="))
                .unwrap();
            let session = session_cookie
                .strip_prefix("session=")
                .unwrap()
                .split(';')
                .next()
                .unwrap();
            let csrf = csrf_cookie
                .strip_prefix("csrf_token=")
                .unwrap()
                .split(';')
                .next()
                .unwrap();
            assert_ne!(session, f.token);
            assert_ne!(csrf, stale);
            assert!(f.handler.session_store.validate(session).await);
            assert_eq!(csrf, derive_csrf_token(session).await.unwrap());
            assert_eq!(
                session_cookie,
                &format!("session={session}; HttpOnly; SameSite=Lax; Path=/; Secure")
            );
            assert_eq!(
                csrf_cookie,
                &format!("csrf_token={csrf}; SameSite=Lax; Path=/; Secure")
            );
            error(
                response,
                StatusCode::FORBIDDEN,
                403,
                "CSRF token missing or invalid",
            )
            .await;
            assert_eq!(f.effects(), before);
            // Use only the actual response cookies, not a precomputed new-session
            // HMAC. This is a distinct caller request, never automatic replay.
            // Connect is the safe oracle even for rejected discover/poll cases.
            connect_oracle(&f, session, csrf).await;
        }
    }
}

#[tokio::test]
async fn ordinary_session_bad_csrf_refreshes_only_csrf_without_dispatch() {
    for method in METHODS {
        let f = Fixture::new().await;
        f.role("admin");
        let expected = derive_csrf_token(&f.token).await.unwrap();
        let cookie = format!("session={}", f.token);
        let before = f.effects();
        for csrf in [None, Some("not-hex")] {
            let response = f
                .handler
                .clone()
                .handle(request(method, Some(&cookie), csrf, None))
                .await
                .unwrap();
            assert_eq!(response.headers()["cache-control"], "private, no-store");
            let cookies: Vec<_> = response
                .headers()
                .get_all("set-cookie")
                .iter()
                .map(|v| v.to_str().unwrap())
                .collect();
            assert_eq!(
                cookies,
                vec![format!(
                    "csrf_token={expected}; SameSite=Lax; Path=/; Secure"
                )]
            );
            error(
                response,
                StatusCode::FORBIDDEN,
                403,
                "CSRF token missing or invalid",
            )
            .await;
            assert_eq!(f.effects(), before);
        }
    }
}

#[test]
fn handshake_membership_stays_registered_authenticated_and_nonexempt() {
    let dispatcher = include_str!("dispatcher.rs");
    for method in METHODS {
        assert!(dispatcher.contains(&format!("\"{method}\" =>")));
        assert!(!UNAUTHENTICATED_METHODS.contains(&method));
        assert!(!csrf_exempt_method(method));
        assert!(!crate::auth::UserRole::Viewer.can_access(method));
        assert!(!crate::auth::UserRole::AppUser.can_access(method));
        assert!(crate::auth::UserRole::Admin.can_access(method));
    }
    assert!(!dispatcher.contains("\"handshake.command."));
}
