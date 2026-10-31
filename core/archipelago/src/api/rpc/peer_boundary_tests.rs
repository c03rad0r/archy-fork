use super::*;

#[tokio::test]
async fn persistent_peer_writer_requires_native_loaded_admin_session_and_csrf() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = crate::config::Config::default();
    config.data_dir = dir.path().to_path_buf();
    config.dev_mode = false;
    let sessions = crate::session::SessionStore::new_for_tests(dir.path().join("sessions.json"));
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
    let csrf = derive_csrf_token(&token).await.unwrap();
    let user_path = dir.path().join("user.json");
    let user = |role: &str| {
        serde_json::json!({"password_hash":"synthetic-not-used",
        "setup_complete":true,"onboarding_complete":true,"totp":null,"role":role})
        .to_string()
    };
    let request = |origin: Option<&str>, authenticated: bool, csrf: Option<&str>| {
        let mut builder = Request::builder()
            .method("POST")
            .uri("/rpc/v1")
            .header("Host", "node.example");
        if authenticated {
            builder = builder.header("Cookie", format!("session={token}"));
        }
        if let Some(csrf) = csrf {
            builder = builder.header("X-CSRF-Token", csrf);
        }
        if let Some(origin) = origin {
            builder = builder.header("Origin", origin);
        }
        // Invalid key must be rejected by argument validation before any LND
        // client or macaroon access. A privileged caller gets that bounded
        // error; rejected callers must never reach it.
        builder
            .body(hyper::Body::from(
                serde_json::json!({"jsonrpc":"2.0", "id":1,
            "method":"lnd.connectpeer","params":{"pubkey":"invalid","address":"peer.example:9735"}})
                .to_string(),
            ))
            .unwrap()
    };
    std::fs::write(&user_path, user("admin")).unwrap();
    for origin in [
        Some("http://node.example:7778"),
        Some("https://other.example"),
        Some("null"),
        Some("not-an-origin"),
    ] {
        let response = handler
            .clone()
            .handle(request(origin, true, Some(&csrf)))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let response = handler
        .clone()
        .handle(request(None, false, Some(&csrf)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    for invalid_csrf in [None, Some("invalid-or-stale")] {
        let response = handler
            .clone()
            .handle(request(None, true, invalid_csrf))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    for origin in [
        None,
        Some("http://node.example"),
        Some("https://node.example"),
    ] {
        let response = handler
            .clone()
            .handle(request(origin, true, Some(&csrf)))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("Invalid pubkey"));
    }
    // Three admitted validation calls above; admit exactly three more before
    // the seventh is rate-limited, still without touching LND.
    for _ in 0..3 {
        let response = handler
            .clone()
            .handle(request(None, true, Some(&csrf)))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
    let response = handler
        .clone()
        .handle(request(None, true, Some(&csrf)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    for record in [
        Some(user("viewer")),
        Some(user("appuser")),
        None,
        Some("{broken".into()),
    ] {
        if let Some(record) = record {
            std::fs::write(&user_path, record).unwrap();
        } else {
            std::fs::remove_file(&user_path).unwrap();
        }
        let response = handler
            .clone()
            .handle(request(None, true, Some(&csrf)))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    std::fs::remove_file(&user_path).unwrap();
    std::fs::create_dir(&user_path).unwrap();
    let response = handler
        .handle(request(None, true, Some(&csrf)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn peer_rate_admission_is_atomic_for_concurrent_calls() {
    let limiter = EndpointRateLimiter::new();
    let mut jobs = tokio::task::JoinSet::new();
    for _ in 0..20 {
        let limiter = limiter.clone();
        jobs.spawn(async move {
            limiter
                .admit("lnd.connectpeer", "192.0.2.1".parse().unwrap())
                .await
        });
    }
    let mut admitted = 0;
    while let Some(result) = jobs.join_next().await {
        admitted += usize::from(result.unwrap());
    }
    assert_eq!(admitted, 6);
}

#[test]
fn peer_readiness_errors_remain_actionable_without_transport_details() {
    for message in [
        "Peer connection timed out; retry before purchasing",
        "Peer connection requested but not yet online. Please retry before purchasing.",
    ] {
        assert_eq!(sanitize_error_message(message), message);
        let secret_detail = format!("{message}: synthetic-macaroon internal-transport");
        assert!(!sanitize_error_message(&secret_detail).contains("synthetic-macaroon"));
    }
}
