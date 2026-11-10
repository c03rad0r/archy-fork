//! Exercise the real RPC boundary; only run through the isolated backend runner.
use super::*;
use serde_json::{json, Value};

#[tokio::test]
async fn security_identity_app_nostr_consent_needs_session_and_origin_not_another_password() {
    let (handler, dir) = tests_support::test_rpc_handler().await;
    handler.auth_manager.complete_onboarding().await.unwrap();
    let manager = crate::identity_manager::IdentityManager::new(dir.path())
        .await
        .unwrap();
    let identity = manager
        .create(
            "App login".into(),
            crate::identity_manager::IdentityPurpose::Personal,
        )
        .await
        .unwrap();
    let token = handler.session_store.create().await;
    let csrf = derive_csrf_token(&token).await.unwrap();
    let params = json!({"id":identity.id,"event":{"kind":27235,"created_at":chrono::Utc::now().timestamp(),"tags":[["u","http://node.example:7778/api/auth/nostr/session"],["method","POST"]],"content":""}});
    for (session, proof, origin) in [
        (None, None, Some("http://node.example")),
        (Some(token.as_str()), None, Some("http://node.example")),
        (
            Some(token.as_str()),
            Some(csrf.as_str()),
            Some("http://node.example:7778"),
        ),
        (
            Some(token.as_str()),
            Some(csrf.as_str()),
            Some("https://attacker.example"),
        ),
    ] {
        let (_, body) = call(
            &handler,
            "identity.nostr-sign",
            params.clone(),
            session,
            proof,
            origin,
        )
        .await;
        assert!(body["result"].is_null(), "{body}");
    }
    let (_, body) = call(
        &handler,
        "identity.nostr-sign",
        params,
        Some(&token),
        Some(&csrf),
        Some("http://node.example"),
    )
    .await;
    assert!(body["error"].is_null(), "{body}");
    let signed: nostr_sdk::Event = serde_json::from_value(body["result"].clone()).unwrap();
    signed.verify().unwrap();
    assert_eq!(Some(signed.pubkey.to_hex()), identity.nostr_pubkey);
    assert!(reauth::protected("identity.export-keys", false));
    assert!(reauth::protected("lnd.payinvoice", true));
}

async fn call(
    handler: &Arc<RpcHandler>,
    method: &str,
    params: Value,
    token: Option<&str>,
    csrf: Option<&str>,
    origin: Option<&str>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method("POST")
        .uri("/rpc/v1")
        .header("host", "node.example");
    if let Some(token) = token {
        request = request.header("cookie", format!("session={token}"));
    }
    if let Some(csrf) = csrf {
        request = request.header("x-csrf-token", csrf);
    }
    if let Some(origin) = origin {
        request = request.header("origin", origin);
    }
    let response = handler
        .clone()
        .handle(
            request
                .body(hyper::Body::from(
                    json!({"id":1,"method":method,"params":params}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn security_identity_provisioned_key_exports_and_signatures_are_refused_before_key_access() {
    let (handler, dir) = tests_support::test_rpc_handler().await;
    handler.auth_manager.complete_onboarding().await.unwrap();
    let identity = dir.path().join("identity");
    std::fs::create_dir_all(&identity).unwrap();
    // Invalid key bytes prove the gate fires before a read/parse/sign/backup attempt.
    std::fs::write(identity.join("node_key"), b"fixture-key-never-read").unwrap();
    let token = handler.session_store.create().await;
    let csrf = derive_csrf_token(&token).await.unwrap();
    for (method, params) in [
        ("node.createBackup", json!({"passphrase":"attacker-chosen"})),
        ("node.signChallenge", json!({"challenge":"chosen-message"})),
    ] {
        for (cookie, csrf, origin) in [
            (None, None, None),
            (Some("invalid"), None, None),
            (Some(token.as_str()), Some(csrf.as_str()), None),
            (Some(token.as_str()), None, Some("https://attacker.example")),
        ] {
            let (_, body) = call(&handler, method, params.clone(), cookie, csrf, origin).await;
            assert!(body["result"].is_null(), "{body}");
            assert!(
                body["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("already provisioned"),
                "{body}"
            );
            assert_eq!(
                std::fs::read(identity.join("node_key")).unwrap(),
                b"fixture-key-never-read"
            );
        }
    }
}

#[tokio::test]
async fn security_identity_fresh_onboarding_sign_backup_and_create_work_without_mutating_node_key()
{
    let (handler, dir) = tests_support::test_rpc_handler().await;
    let identity_dir = dir.path().join("identity");
    let identity = crate::identity::NodeIdentity::load_or_create(&identity_dir)
        .await
        .unwrap();
    let before = std::fs::read(identity_dir.join("node_key")).unwrap();
    let (mut state, _) = handler.state_manager.get_snapshot().await;
    state.server_info.pubkey = identity.pubkey_hex();
    handler.state_manager.update_data(state).await;
    let (_, signed) = call(
        &handler,
        "node.signChallenge",
        json!({"challenge":"onboarding"}),
        None,
        None,
        None,
    )
    .await;
    assert!(crate::identity::NodeIdentity::verify(
        &identity.pubkey_hex(),
        b"onboarding",
        signed["result"]["signature"].as_str().unwrap()
    )
    .unwrap());
    let (_, backup) = call(
        &handler,
        "node.createBackup",
        json!({"passphrase":"onboarding passphrase"}),
        None,
        None,
        None,
    )
    .await;
    let restored = tempfile::tempdir().unwrap();
    crate::backup::restore_encrypted_backup(
        restored.path(),
        &backup["result"],
        "onboarding passphrase",
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(restored.path().join("node_key")).unwrap(),
        before
    );
    let (_, created) = call(
        &handler,
        "identity.create",
        json!({"name":"Personal"}),
        None,
        None,
        None,
    )
    .await;
    assert!(created["result"]["id"].is_string(), "{created}");
    assert_eq!(
        std::fs::read(identity_dir.join("node_key")).unwrap(),
        before
    );
}

#[tokio::test]
async fn security_identity_create_requires_session_csrf_origin_and_role_after_setup() {
    let (handler, dir) = tests_support::test_rpc_handler().await;
    let user_path = dir.path().join("user.json");
    let user = |role: &str| json!({"password_hash":"unused", "setup_complete":true,"onboarding_complete":true,"role":role});
    std::fs::write(&user_path, user("admin").to_string()).unwrap();
    let token = handler.session_store.create().await;
    let csrf = derive_csrf_token(&token).await.unwrap();
    for (cookie, csrf, origin) in [
        (None, None, None),
        (Some("invalid"), None, None),
        (Some(token.as_str()), None, None),
        (
            Some(token.as_str()),
            Some(csrf.as_str()),
            Some("https://attacker.example"),
        ),
    ] {
        let (_, body) = call(
            &handler,
            "identity.create",
            json!({"name":"denied"}),
            cookie,
            csrf,
            origin,
        )
        .await;
        assert!(body["result"].is_null(), "{body}");
    }
    std::fs::write(&user_path, user("viewer").to_string()).unwrap();
    let (_, denied) = call(
        &handler,
        "identity.create",
        json!({"name":"denied"}),
        Some(&token),
        Some(&csrf),
        None,
    )
    .await;
    assert!(denied["result"].is_null(), "{denied}");
    let manager = crate::identity_manager::IdentityManager::new(dir.path())
        .await
        .unwrap();
    assert!(manager.list().await.unwrap().0.is_empty());
    std::fs::write(&user_path, user("admin").to_string()).unwrap();
    let (_, created) = call(
        &handler,
        "identity.create",
        json!({"name":"allowed"}),
        Some(&token),
        Some(&csrf),
        None,
    )
    .await;
    assert!(created["result"]["id"].is_string(), "{created}");
    assert_eq!(manager.list().await.unwrap().0.len(), 1);
    assert!(!UNAUTHENTICATED_METHODS.contains(&"identity.create"));
}

#[tokio::test]
async fn security_identity_owner_dwn_mutation_keeps_session_and_csrf_enforcement() {
    let (handler, dir) = tests_support::test_rpc_handler().await;
    let params = json!({"author":"owner", "data":{"private":"record"}});
    for (token, csrf) in [(None, None), (Some("invalid"), None)] {
        let (_, body) = call(
            &handler,
            "dwn.write-message",
            params.clone(),
            token,
            csrf,
            None,
        )
        .await;
        assert!(body["result"].is_null(), "{body}");
        assert!(!dir.path().join("dwn").exists());
    }
    let token = handler.session_store.create().await;
    let (_, body) = call(
        &handler,
        "dwn.write-message",
        params.clone(),
        Some(&token),
        None,
        None,
    )
    .await;
    assert!(body["result"].is_null(), "{body}");
    assert!(!dir.path().join("dwn").exists());
    let csrf = derive_csrf_token(&token).await.unwrap();
    let (_, body) = call(
        &handler,
        "dwn.write-message",
        params,
        Some(&token),
        Some(&csrf),
        None,
    )
    .await;
    assert!(body["error"].is_null(), "{body}");
    assert!(dir.path().join("dwn/messages").exists());
}

#[tokio::test]
async fn security_identity_unauthenticated_telemetry_is_bounded_at_rpc_and_store() {
    let (handler, dir) = tests_support::test_rpc_handler().await;
    let report = json!({"node_id":"bounded-node", "version":"fixture", "reported_at":"now"});
    let (_, first) = call(
        &handler,
        "telemetry.ingest",
        report.clone(),
        None,
        None,
        None,
    )
    .await;
    assert!(first["error"].is_null(), "{first}");
    let latest = dir.path().join("telemetry-fleet/bounded-node.json");
    let history = dir.path().join("telemetry-fleet/bounded-node-history.json");
    let before = (
        std::fs::read(&latest).unwrap(),
        std::fs::read(&history).unwrap(),
    );
    for _ in 0..10 {
        let (_, result) = call(
            &handler,
            "telemetry.ingest",
            report.clone(),
            None,
            None,
            None,
        )
        .await;
        assert!(result["result"].is_null(), "{result}");
    }
    let (_, oversized) = call(&handler,"telemetry.ingest",json!({"node_id":"oversized", "version":"fixture", "reported_at":"now", "payload":"x".repeat(17 * 1024)}),None,None,None).await;
    assert!(oversized["result"].is_null(), "{oversized}");
    assert_eq!(
        (
            std::fs::read(&latest).unwrap(),
            std::fs::read(&history).unwrap()
        ),
        before
    );
    assert!(!dir.path().join("telemetry-fleet/oversized.json").exists());
    let request = Request::builder()
        .method("POST")
        .uri("/rpc/v1")
        .body(hyper::Body::from(vec![
            b' ';
            crate::api::body_limits::RPC_LIMIT
                + 1
        ]))
        .unwrap();
    assert_eq!(
        handler.handle(request).await.unwrap().status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[tokio::test]
async fn app_login_proof_is_dashboard_bound_and_never_signs_caller_messages() {
    let (handler, dir) = tests_support::test_rpc_handler().await;
    handler.auth_manager.complete_onboarding().await.unwrap();
    let manager = crate::identity_manager::IdentityManager::new(dir.path())
        .await
        .unwrap();
    let identity = manager
        .create(
            "App profile".into(),
            crate::identity_manager::IdentityPurpose::Personal,
        )
        .await
        .unwrap();
    let token = handler.session_store.create().await;
    let csrf = derive_csrf_token(&token).await.unwrap();
    let params = json!({"id":identity.id,"app_id":"indeedhub"});
    for (session, proof, origin) in [
        (None, None, Some("http://node.example")),
        (Some(token.as_str()), None, Some("http://node.example")),
        (Some(token.as_str()), Some(csrf.as_str()), None),
        (
            Some(token.as_str()),
            Some(csrf.as_str()),
            Some("http://node.example:3333"),
        ),
        (
            Some(token.as_str()),
            Some(csrf.as_str()),
            Some("https://attacker.example"),
        ),
    ] {
        let (_, body) = call(
            &handler,
            "identity.app-login",
            params.clone(),
            session,
            proof,
            origin,
        )
        .await;
        assert!(body["result"].is_null(), "{body}");
    }
    let (_, body) = call(
        &handler,
        "identity.app-login",
        params.clone(),
        Some(&token),
        Some(&csrf),
        Some("http://node.example"),
    )
    .await;
    let result = &body["result"];
    let challenge = result["challenge"]
        .as_str()
        .unwrap_or_else(|| panic!("{body}"));
    let timestamp: i64 = challenge
        .strip_prefix("archipelago-identity:")
        .unwrap()
        .parse()
        .unwrap();
    assert!((chrono::Utc::now().timestamp_millis() - timestamp).abs() < 5000);
    assert!(manager
        .verify(
            &identity.did,
            challenge.as_bytes(),
            result["signature"].as_str().unwrap()
        )
        .await
        .unwrap());
    for bad in [
        json!({"id":identity.id,"app_id":"indeedhub","message":"pay arbitrary recipient"}),
        json!({"id":identity.id,"app_id":"other-app"}),
        json!({"id":"../node_key","app_id":"indeedhub"}),
    ] {
        let (_, body) = call(
            &handler,
            "identity.app-login",
            bad,
            Some(&token),
            Some(&csrf),
            Some("http://node.example"),
        )
        .await;
        assert!(body["result"].is_null(), "{body}");
    }
    let (mut state, _) = handler.state_manager.get_snapshot().await;
    state.server_info.pubkey = identity.pubkey_hex;
    handler.state_manager.update_data(state).await;
    let (_, body) = call(
        &handler,
        "identity.app-login",
        params,
        Some(&token),
        Some(&csrf),
        Some("http://node.example"),
    )
    .await;
    assert!(body["result"].is_null(), "{body}");
    assert!(reauth::protected("identity.sign", false));
    assert!(!reauth::protected("identity.nostr-sign", false));
}

#[tokio::test]
async fn security_identity_app_http_auth_binds_installed_app_session_without_generic_authority() {
    let (handler, dir) = tests_support::test_rpc_handler().await;
    handler.auth_manager.complete_onboarding().await.unwrap();
    let manager = crate::identity_manager::IdentityManager::new(dir.path())
        .await
        .unwrap();
    let identity = manager
        .create(
            "App session profile".into(),
            crate::identity_manager::IdentityPurpose::Personal,
        )
        .await
        .unwrap();
    let pubkey = identity
        .nostr_pubkey
        .clone()
        .expect("new profile Nostr key");
    let (mut state, _) = handler.state_manager.get_snapshot().await;
    let package: crate::data_model::PackageDataEntry = serde_json::from_value(json!({
        "state":"running","static-files":{"license":"","instructions":"","icon":""},
        "manifest":{"id":"indeedhub","title":"IndeeHub","version":"fixture","description":{"short":"","long":""},"release-notes":"","license":"","wrapper-repo":"","upstream-repo":"","support-site":"","marketing-site":""},
        "installed":{"current-dependents":{},"current-dependencies":{},"interface-addresses":{"main":{"tor-address":format!("{}.onion", "a".repeat(56)),"lan-address":"http://localhost:7778"}},"status":"running"}
    })).unwrap();
    state.package_data.insert("indeedhub".into(), package);
    handler.state_manager.update_data(state).await;
    let token = handler.session_store.create().await;
    let csrf = derive_csrf_token(&token).await.unwrap();
    let params = json!({"id":identity.id,"app_id":"indeedhub","event":{"kind":27235,"created_at":chrono::Utc::now().timestamp(),"tags":[["u","http://node.example:7778/api/auth/nostr/session"],["method","POST"]],"content":"","pubkey":pubkey}});
    for (session, proof, origin) in [
        (None, None, Some("http://node.example")),
        (Some(token.as_str()), None, Some("http://node.example")),
        (Some(token.as_str()), Some(csrf.as_str()), None),
        (
            Some(token.as_str()),
            Some(csrf.as_str()),
            Some("http://node.example:7778"),
        ),
        (
            Some(token.as_str()),
            Some(csrf.as_str()),
            Some("https://attacker.example"),
        ),
    ] {
        let (_, body) = call(
            &handler,
            "identity.app-http-auth",
            params.clone(),
            session,
            proof,
            origin,
        )
        .await;
        assert!(body["result"].is_null(), "{body}");
    }
    let (_, body) = call(
        &handler,
        "identity.app-http-auth",
        params.clone(),
        Some(&token),
        Some(&csrf),
        Some("http://node.example"),
    )
    .await;
    assert!(body["error"].is_null(), "{body}");
    let signed: nostr_sdk::Event = serde_json::from_value(body["result"].clone()).unwrap();
    signed.verify().unwrap();
    assert_eq!(signed.pubkey.to_hex(), pubkey);
    for (host, allowed) in [("a".repeat(56), true), ("b".repeat(56), false)] {
        let mut tor = params.clone();
        tor["event"]["tags"][0][1] = json!(format!("http://{host}.onion/api/auth/nostr/session"));
        let (_, result) = call(
            &handler,
            "identity.app-http-auth",
            tor,
            Some(&token),
            Some(&csrf),
            Some("http://node.example"),
        )
        .await;
        assert_eq!(result["error"].is_null(), allowed, "{result}");
    }
    assert!(handler
        .dispatch(
            "identity.app-http-auth",
            Some(params.clone()),
            &Some(token.clone())
        )
        .await
        .is_err());
    for change in 0..5 {
        let mut bad = params.clone();
        match change {
            0 => bad["app_id"] = json!("other"),
            1 => bad["event"]["pubkey"] = json!("00".repeat(32)),
            2 => {
                bad["event"]["tags"][0][1] =
                    json!("http://node.example:7777/api/auth/nostr/session")
            }
            3 => bad["event"]["sig"] = json!("supplied"),
            _ => bad["event_hash"] = json!("00".repeat(32)),
        };
        let (_, body) = call(
            &handler,
            "identity.app-http-auth",
            bad,
            Some(&token),
            Some(&csrf),
            Some("http://node.example"),
        )
        .await;
        assert!(body["result"].is_null(), "{body}");
    }
    let (mut state, _) = handler.state_manager.get_snapshot().await;
    state.package_data.get_mut("indeedhub").unwrap().state =
        crate::data_model::PackageState::Stopped;
    handler.state_manager.update_data(state).await;
    let (_, body) = call(
        &handler,
        "identity.app-http-auth",
        params.clone(),
        Some(&token),
        Some(&csrf),
        Some("http://node.example"),
    )
    .await;
    assert!(body["result"].is_null(), "{body}");
    let (mut state, _) = handler.state_manager.get_snapshot().await;
    state.package_data.get_mut("indeedhub").unwrap().state =
        crate::data_model::PackageState::Running;
    state.server_info.pubkey = identity.pubkey_hex;
    handler.state_manager.update_data(state).await;
    let (_, body) = call(
        &handler,
        "identity.app-http-auth",
        params,
        Some(&token),
        Some(&csrf),
        Some("http://node.example"),
    )
    .await;
    assert!(body["result"].is_null(), "{body}");
    assert!(!reauth::protected("identity.nostr-sign", false));
    assert!(reauth::protected("identity.sign", false));
}
