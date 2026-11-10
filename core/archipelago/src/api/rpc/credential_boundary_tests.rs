use super::*;

#[test]
fn credential_authority_mint_requires_dashboard_origin_and_is_not_native_by_absence() {
    let mut headers = hyper::HeaderMap::new();
    headers.insert("host", "node.example".parse().unwrap());
    assert!(!native_consent_origin_allowed(
        "package.credentials-authorize",
        &headers,
        false
    ));
    for origin in ["null", "http://node.example:8337", "https://other.example"] {
        headers.insert("origin", origin.parse().unwrap());
        assert!(!native_consent_origin_allowed(
            "package.credentials-authorize",
            &headers,
            false
        ));
    }
    headers.insert("origin", "https://node.example".parse().unwrap());
    assert!(native_consent_origin_allowed(
        "package.credentials-authorize",
        &headers,
        false
    ));
}

#[tokio::test]
async fn credentials_require_admin_csrf_and_single_use_session_bound_capability() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = crate::config::Config::default();
    config.data_dir = dir.path().to_path_buf();
    config.dev_mode = false;
    let sessions = crate::session::SessionStore::new_for_tests(dir.path().join("sessions.json"));
    let token = sessions.create().await;
    let other_token = sessions.create().await;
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
    let other_csrf = derive_csrf_token(&other_token).await.unwrap();
    let secret = "synthetic-credential-must-not-leak";
    std::fs::create_dir_all(dir.path().join("secrets")).unwrap();
    std::fs::write(dir.path().join("secrets/datum-admin-password"), secret).unwrap();
    handler
        .auth_manager
        .setup_user("Credential-Test123!")
        .await
        .unwrap();

    let request = |method: &str,
                   session: &str,
                   csrf: &str,
                   origin: Option<&str>,
                   params: serde_json::Value| {
        let mut builder = Request::builder()
            .method("POST")
            .uri("/rpc/v1")
            .header("Host", "node.example")
            .header("Cookie", format!("session={session}"))
            .header("X-CSRF-Token", csrf);
        if let Some(origin) = origin {
            builder = builder.header("Origin", origin);
        }
        builder
            .body(hyper::Body::from(
                serde_json::json!({
                    "jsonrpc":"2.0", "id":1, "method":method, "params":params
                })
                .to_string(),
            ))
            .unwrap()
    };

    let raw = handler
        .clone()
        .handle(request(
            "package.credentials",
            &token,
            &csrf,
            None,
            serde_json::json!({"app_id":"datum"}),
        ))
        .await
        .unwrap();
    assert_eq!(raw.status(), StatusCode::OK);
    assert_eq!(raw.headers()["cache-control"], "private, no-store");
    let raw_body = hyper::body::to_bytes(raw.into_body()).await.unwrap();
    assert!(!String::from_utf8_lossy(&raw_body).contains(secret));

    let refused = handler
        .clone()
        .handle(request(
            "package.credentials-authorize",
            &token,
            &csrf,
            Some("https://node.example"),
            serde_json::json!({"app_id":"datum"}),
        ))
        .await
        .unwrap();
    let refused: serde_json::Value =
        serde_json::from_slice(&hyper::body::to_bytes(refused.into_body()).await.unwrap()).unwrap();
    assert_eq!(refused["error"]["code"], -32041);
    assert!(handler.credential_capabilities.lock().await.is_empty());

    let proof = handler.clone().handle(request(
        "auth.reauthenticate", &token, &csrf, Some("https://node.example"),
        serde_json::json!({"method":"package.credentials-authorize", "params":{"app_id":"datum"}, "password":"Credential-Test123!"}),
    )).await.unwrap();
    let proof: serde_json::Value =
        serde_json::from_slice(&hyper::body::to_bytes(proof.into_body()).await.unwrap()).unwrap();
    let grant = proof["result"]["reauth_token"].as_str().unwrap();
    let minted = handler
        .clone()
        .handle(request(
            "package.credentials-authorize",
            &token,
            &csrf,
            Some("https://node.example"),
            serde_json::json!({"app_id":"datum", "reauth_token":grant}),
        ))
        .await
        .unwrap();
    assert_eq!(minted.headers()["cache-control"], "private, no-store");
    let body: serde_json::Value =
        serde_json::from_slice(&hyper::body::to_bytes(minted.into_body()).await.unwrap()).unwrap();
    let capability = body["result"]["capability"].as_str().unwrap();

    let wrong_session = handler
        .clone()
        .handle(request(
            "package.credentials",
            &other_token,
            &other_csrf,
            None,
            serde_json::json!({"app_id":"datum","capability":capability}),
        ))
        .await
        .unwrap();
    let wrong_body = hyper::body::to_bytes(wrong_session.into_body())
        .await
        .unwrap();
    assert!(!String::from_utf8_lossy(&wrong_body).contains(secret));
    let replay = handler
        .clone()
        .handle(request(
            "package.credentials",
            &token,
            &csrf,
            None,
            serde_json::json!({"app_id":"datum","capability":capability}),
        ))
        .await
        .unwrap();
    let replay_body = hyper::body::to_bytes(replay.into_body()).await.unwrap();
    assert!(!String::from_utf8_lossy(&replay_body).contains(secret));

    let proof = handler.clone().handle(request(
        "auth.reauthenticate", &token, &csrf, Some("https://node.example"),
        serde_json::json!({"method":"package.credentials-authorize", "params":{"app_id":"datum"}, "password":"Credential-Test123!"}),
    )).await.unwrap();
    let proof: serde_json::Value =
        serde_json::from_slice(&hyper::body::to_bytes(proof.into_body()).await.unwrap()).unwrap();
    let grant = proof["result"]["reauth_token"].as_str().unwrap();
    let reminted = handler
        .clone()
        .handle(request(
            "package.credentials-authorize",
            &token,
            &csrf,
            Some("https://node.example"),
            serde_json::json!({"app_id":"datum", "reauth_token":grant}),
        ))
        .await
        .unwrap();
    let body: serde_json::Value =
        serde_json::from_slice(&hyper::body::to_bytes(reminted.into_body()).await.unwrap())
            .unwrap();
    let capability = body["result"]["capability"].as_str().unwrap();
    let redeemed = handler
        .handle(request(
            "package.credentials",
            &token,
            &csrf,
            None,
            serde_json::json!({"app_id":"datum","capability":capability}),
        ))
        .await
        .unwrap();
    let redeemed_body = hyper::body::to_bytes(redeemed.into_body()).await.unwrap();
    assert!(String::from_utf8_lossy(&redeemed_body).contains(secret));
}
