use super::tests_support::test_rpc_handler;
use super::*;
use std::collections::BTreeMap;

/// The host cookie jar after the browser applies each Set-Cookie in order.
#[derive(Default)]
struct BrowserCookies(BTreeMap<String, String>);

impl BrowserCookies {
    fn receive(&mut self, response: &Response<hyper::Body>) {
        for header in response.headers().get_all("set-cookie") {
            let mut parts = header.to_str().unwrap().split(';');
            let (name, value) = parts.next().unwrap().split_once('=').unwrap();
            if parts.any(|attribute| attribute.trim().eq_ignore_ascii_case("Max-Age=0")) {
                self.0.remove(name);
            } else {
                self.0.insert(name.to_owned(), value.to_owned());
            }
        }
    }

    fn request(
        &self,
        method: &str,
        params: serde_json::Value,
        secure: bool,
    ) -> Request<hyper::Body> {
        let cookies = self
            .0
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");
        let mut request = Request::builder()
            .method("POST")
            .uri("/rpc/v1")
            .header("Cookie", cookies);
        if let Some(csrf) = self.0.get("csrf_token") {
            request = request.header("X-CSRF-Token", csrf);
        }
        if secure {
            request = request.header("X-Forwarded-Proto", "https");
        }
        request
            .body(hyper::Body::from(
                serde_json::json!({
                    "method": method, "params": params,
                })
                .to_string(),
            ))
            .unwrap()
    }

    async fn signed_in(handler: &RpcHandler) -> Self {
        let session = handler.session_store.create().await;
        let csrf = derive_csrf_token(&session).await.unwrap();
        let remember = handler
            .session_store
            .create_remember_token(&session, None)
            .await
            .unwrap();
        Self(BTreeMap::from([
            ("session".into(), session),
            ("csrf_token".into(), csrf),
            ("remember".into(), remember),
        ]))
    }
}

async fn request(
    handler: &Arc<RpcHandler>,
    jar: &mut BrowserCookies,
    method: &str,
    params: serde_json::Value,
    secure: bool,
) -> Response<hyper::Body> {
    let response = handler
        .clone()
        .handle(jar.request(method, params, secure))
        .await
        .unwrap();
    jar.receive(&response);
    response
}

#[tokio::test]
async fn logout_removes_remember_cookie_and_reload_stays_signed_out() {
    for secure in [false, true] {
        let (handler, _dir) = test_rpc_handler().await;
        let mut jar = BrowserCookies::signed_in(&handler).await;
        let original_session = jar.0["session"].clone();
        let other_session = handler.session_store.create().await;
        let response = request(
            &handler,
            &mut jar,
            "auth.logout",
            serde_json::json!({}),
            secure,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!handler.session_store.validate(&original_session).await);
        assert!(
            handler.session_store.validate(&other_session).await,
            "logging out one browser must preserve another browser's session"
        );
        let reloaded = request(
            &handler,
            &mut jar,
            "server.get-state",
            serde_json::json!({}),
            secure,
        )
        .await;
        assert_eq!(
            reloaded.status(),
            StatusCode::UNAUTHORIZED,
            "logout must not silently sign back in from the retained remember cookie"
        );
        assert!(jar.0.is_empty());
        for header in response.headers().get_all("set-cookie") {
            let header = header.to_str().unwrap();
            assert!(header.contains("Max-Age=0") && header.contains("Path=/"));
            assert_eq!(header.contains("; Secure"), secure);
            if !header.starts_with("csrf_token=") {
                assert!(header.contains("HttpOnly"));
            }
        }
    }
}

#[tokio::test]
async fn logout_after_remember_recovery_does_not_reissue_a_session() {
    let (handler, _dir) = test_rpc_handler().await;
    let mut jar = BrowserCookies::signed_in(&handler).await;
    handler
        .session_store
        .expire_for_tests(&jar.0["session"])
        .await;
    let response = request(
        &handler,
        &mut jar,
        "auth.logout",
        serde_json::json!({}),
        true,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(handler.session_store.active_session_count().await, 0);
    assert!(
        jar.0.is_empty(),
        "logout must take precedence over cookies queued by remember-me recovery"
    );
    let reloaded = request(
        &handler,
        &mut jar,
        "server.get-state",
        serde_json::json!({}),
        true,
    )
    .await;
    assert_eq!(reloaded.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn normal_remember_recovery_still_restores_an_expired_session() {
    let (handler, _dir) = test_rpc_handler().await;
    let mut jar = BrowserCookies::signed_in(&handler).await;
    let original_session = jar.0["session"].clone();
    handler
        .session_store
        .expire_for_tests(&original_session)
        .await;
    let response = request(
        &handler,
        &mut jar,
        "server.get-state",
        serde_json::json!({}),
        true,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_ne!(jar.0["session"], original_session);
    assert!(handler.session_store.validate(&jar.0["session"]).await);
    assert_eq!(
        jar.0["csrf_token"],
        derive_csrf_token(&jar.0["session"]).await.unwrap()
    );
    assert!(jar.0.contains_key("remember"));
}

#[tokio::test]
async fn rejected_logout_preserves_the_authenticated_browser() {
    let (handler, _dir) = test_rpc_handler().await;
    let mut jar = BrowserCookies::signed_in(&handler).await;
    jar.0.insert("csrf_token".into(), "invalid-csrf".into());
    let original_session = jar.0["session"].clone();
    let original_remember = jar.0["remember"].clone();
    let response = request(
        &handler,
        &mut jar,
        "auth.logout",
        serde_json::json!({}),
        true,
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(handler.session_store.validate(&original_session).await);
    assert_eq!(jar.0["session"], original_session);
    assert_eq!(jar.0["remember"], original_remember);
}

#[tokio::test]
async fn password_change_after_remember_recovery_keeps_the_rotated_session() {
    let (handler, _dir) = test_rpc_handler().await;
    handler
        .auth_manager
        .setup_user("original-password")
        .await
        .unwrap();
    let mut jar = BrowserCookies::signed_in(&handler).await;
    let stolen_remember = jar.0["remember"].clone();
    handler
        .session_store
        .expire_for_tests(&jar.0["session"])
        .await;
    let response = request(&handler, &mut jar, "auth.changePassword", serde_json::json!({
        "currentPassword": "original-password", "newPassword": "Changed-Password123!", "alsoChangeSsh": false,
    }), true).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
            .unwrap();
    assert!(body["error"].is_null(), "{body}");
    assert!(handler.session_store.validate(&jar.0["session"]).await, "remember-me recovery must not overwrite the rotated session cookie with an invalidated token");
    assert_eq!(
        jar.0["csrf_token"],
        derive_csrf_token(&jar.0["session"]).await.unwrap()
    );
    assert!(handler
        .auth_manager
        .verify_password("Changed-Password123!")
        .await
        .unwrap());
    assert!(handler
        .session_store
        .restore_remembered_session(&stolen_remember)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn logout_revokes_stolen_cookie_and_its_restored_sessions_only() {
    let (handler, _dir) = test_rpc_handler().await;
    let mut owner = BrowserCookies::signed_in(&handler).await;
    let mut other_browser = BrowserCookies::signed_in(&handler).await;
    let stolen = owner.0["remember"].clone();
    let attacker_session = handler
        .session_store
        .restore_remembered_session(&stolen)
        .await
        .unwrap()
        .unwrap();
    assert!(handler.session_store.validate(&attacker_session).await);
    let response = request(
        &handler,
        &mut owner,
        "auth.logout",
        serde_json::json!({}),
        true,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!handler.session_store.validate(&attacker_session).await);
    assert!(handler
        .session_store
        .restore_remembered_session(&stolen)
        .await
        .unwrap()
        .is_none());
    let response = request(
        &handler,
        &mut other_browser,
        "server.get-state",
        serde_json::json!({}),
        true,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn failed_revocation_storage_does_not_change_the_password() {
    let (handler, dir) = test_rpc_handler().await;
    handler
        .auth_manager
        .setup_user("Original-Password123!")
        .await
        .unwrap();
    let mut jar = BrowserCookies::signed_in(&handler).await;
    let path = dir.path().join("sessions.json");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    std::fs::write(path.join("preserve"), b"failure evidence").unwrap();
    let response = request(&handler, &mut jar, "auth.changePassword", serde_json::json!({
        "currentPassword": "Original-Password123!", "newPassword": "Changed-Password123!", "alsoChangeSsh": false,
    }), true).await;
    let body: serde_json::Value =
        serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
            .unwrap();
    assert!(body["error"].is_object(), "{body}");
    assert!(handler
        .auth_manager
        .verify_password("Original-Password123!")
        .await
        .unwrap());
    assert!(!handler
        .auth_manager
        .verify_password("Changed-Password123!")
        .await
        .unwrap());
    assert_eq!(
        std::fs::read(path.join("preserve")).unwrap(),
        b"failure evidence"
    );
}

#[tokio::test]
async fn enabling_totp_revokes_old_browser_sessions_and_remember_credentials() {
    let (handler, _dir) = test_rpc_handler().await;
    let password = "Original-Password123!";
    handler.auth_manager.setup_user(password).await.unwrap();
    let mut jar = BrowserCookies::signed_in(&handler).await;
    let other = BrowserCookies::signed_in(&handler).await;
    let old_remember = jar.0["remember"].clone();
    let response = request(
        &handler,
        &mut jar,
        "auth.totp.setup.begin",
        serde_json::json!({"password":password}),
        true,
    )
    .await;
    let body: serde_json::Value =
        serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
            .unwrap();
    assert!(body["error"].is_null(), "{body}");
    let setup = &body["result"];
    let secret = totp_rs::Secret::Encoded(setup["secret_base32"].as_str().unwrap().to_owned())
        .to_bytes()
        .unwrap();
    let code = totp_rs::TOTP::new(
        totp_rs::Algorithm::SHA1,
        6,
        1,
        30,
        secret,
        None,
        String::new(),
    )
    .unwrap()
    .generate_current()
    .unwrap();
    let response = request(
        &handler,
        &mut jar,
        "auth.totp.setup.confirm",
        serde_json::json!({
            "password":password,"code":code,"pendingToken":setup["pending_token"],
        }),
        true,
    )
    .await;
    let body: serde_json::Value =
        serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
            .unwrap();
    assert!(body["error"].is_null(), "{body}");
    assert!(handler.auth_manager.is_totp_enabled().await.unwrap());
    assert!(handler.session_store.validate(&jar.0["session"]).await);
    assert!(!handler.session_store.validate(&other.0["session"]).await);
    for old in [&old_remember, &other.0["remember"]] {
        assert!(handler
            .session_store
            .restore_remembered_session(old)
            .await
            .unwrap()
            .is_none());
    }
}

#[tokio::test]
async fn queued_password_login_cannot_survive_a_credential_change() {
    let (handler, _dir) = test_rpc_handler().await;
    handler
        .auth_manager
        .setup_user("Original-Password123!")
        .await
        .unwrap();
    let transition = handler.session_store.credential_transition().await;
    let queued_handler = handler.clone();
    let (started, ready) = tokio::sync::oneshot::channel();
    let mut login = tokio::spawn(async move {
        let request = BrowserCookies::default().request(
            "auth.login",
            serde_json::json!({"password":"Original-Password123!"}),
            true,
        );
        started.send(()).unwrap();
        queued_handler.handle(request).await.unwrap()
    });
    ready.await.unwrap();
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), &mut login)
            .await
            .is_err()
    );
    handler
        .session_store
        .invalidate_all_except("")
        .await
        .unwrap();
    handler
        .auth_manager
        .change_password("Original-Password123!", "Changed-Password123!", false)
        .await
        .unwrap();
    drop(transition);
    let response = login.await.unwrap();
    assert!(!response.headers().contains_key("set-cookie"));
    let body: serde_json::Value =
        serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
            .unwrap();
    assert!(body["error"].is_object(), "{body}");
    assert_eq!(handler.session_store.active_session_count().await, 0);
}

#[tokio::test]
async fn queued_device_login_cannot_downgrade_after_device_revocation() {
    let (handler, dir) = test_rpc_handler().await;
    handler
        .auth_manager
        .setup_user("Original-Password123!")
        .await
        .unwrap();
    let device = crate::device_tokens::create(dir.path(), "test-phone")
        .await
        .unwrap();
    let transition = handler.session_store.credential_transition().await;
    let queued_handler = handler.clone();
    let (started, ready) = tokio::sync::oneshot::channel();
    let mut login = tokio::spawn(async move {
        let request = BrowserCookies::default().request(
            "auth.login",
            serde_json::json!({"token":device}),
            true,
        );
        started.send(()).unwrap();
        queued_handler.handle(request).await.unwrap()
    });
    ready.await.unwrap();
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), &mut login)
            .await
            .is_err()
    );
    handler
        .session_store
        .revoke_device_sessions("test-phone")
        .await
        .unwrap();
    crate::device_tokens::remove(dir.path(), "test-phone")
        .await
        .unwrap();
    drop(transition);
    let response = login.await.unwrap();
    assert!(!response.headers().contains_key("set-cookie"));
    let body: serde_json::Value =
        serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
            .unwrap();
    assert!(body["error"].is_object(), "{body}");
    assert_eq!(handler.session_store.active_session_count().await, 0);
}

#[tokio::test]
async fn second_auth_record_read_failure_never_downgrades_to_full_login() {
    let (handler, dir) = test_rpc_handler().await;
    let password = "Original-Password123!";
    handler.auth_manager.setup_user(password).await.unwrap();
    let params = Some(serde_json::json!({"password":password}));
    let result = handler.handle_auth_login(params.clone()).await.unwrap();
    std::fs::write(dir.path().join("user.json"), "{damaged-after-verification").unwrap();
    let mut rpc_response = RpcResponse {
        result: Some(result),
        error: None,
    };
    let mut response = json_response(StatusCode::OK, b"{}");
    assert!(handler
        .apply_auth_cookies(
            "auth.login",
            &mut rpc_response,
            &mut response,
            &None,
            &params,
            &None,
            "127.0.0.1".parse().unwrap(),
            "; Secure",
        )
        .await
        .is_err());
    assert!(!response.headers().contains_key("set-cookie"));
    assert_eq!(handler.session_store.active_session_count().await, 0);
}

#[tokio::test]
async fn actual_device_login_binds_family_and_does_not_expose_verifier_snapshot() {
    for through_password in [false, true] {
        let (handler, dir) = test_rpc_handler().await;
        handler
            .auth_manager
            .setup_user("Original-Password123!")
            .await
            .unwrap();
        let token = crate::device_tokens::create(dir.path(), "fixture-phone")
            .await
            .unwrap();
        let params = if through_password {
            serde_json::json!({"password":token})
        } else {
            serde_json::json!({"token":token})
        };
        let mut browser = BrowserCookies::default();
        let response = request(&handler, &mut browser, "auth.login", params, true).await;
        let body: serde_json::Value =
            serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
                .unwrap();
        assert!(body["error"].is_null(), "{body}");
        assert!(
            body["result"].is_null(),
            "internal verifier metadata must not leave the handler: {body}"
        );
        assert!(handler.session_store.validate(&browser.0["session"]).await);
        // Even a token-file replacement outside the RPC mutation guard must
        // revoke the old remembered family, rather than just its bearer token.
        crate::device_tokens::create(dir.path(), "fixture-phone")
            .await
            .unwrap();
        assert!(!handler.session_store.validate(&browser.0["session"]).await);
        assert!(handler
            .session_store
            .restore_remembered_session(&browser.0["remember"])
            .await
            .unwrap()
            .is_none());
    }
}

#[tokio::test]
async fn signer_cookie_stage_never_resurrects_missing_or_revoked_approval_sessions() {
    for revoked in [false, true] {
        let (handler, _dir) = test_rpc_handler().await;
        let mut result = serde_json::json!({"status":"approved"});
        if revoked {
            let token = handler.session_store.create().await;
            handler.session_store.remove(&token).await.unwrap();
            result["new_session_token"] = token.into();
        }
        let mut rpc_response = RpcResponse {
            result: Some(result),
            error: None,
        };
        let mut response = json_response(StatusCode::OK, b"{}");
        assert!(handler
            .apply_auth_cookies(
                "auth.login.signer.finish",
                &mut rpc_response,
                &mut response,
                &None,
                &None,
                &None,
                "127.0.0.1".parse().unwrap(),
                "; Secure",
            )
            .await
            .is_err());
        assert!(!response.headers().contains_key("set-cookie"));
        assert_eq!(handler.session_store.active_session_count().await, 0);
    }
}

#[tokio::test]
async fn queued_onboarding_key_operations_recheck_after_setup_transition() {
    for method in [
        "node.createBackup",
        "node.signChallenge",
        "identity.create",
        "seed.generate",
        "seed.restore",
        "seed.save-encrypted",
        "backup.restore-identity",
    ] {
        let (handler, dir) = test_rpc_handler().await;
        let key = dir.path().join("identity/node_key");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, b"retained-provisioned-key").unwrap();
        let transition = handler.session_store.credential_transition().await;
        let queued_handler = handler.clone();
        let (started, ready) = tokio::sync::oneshot::channel();
        let mut operation = tokio::spawn(async move {
            let request = BrowserCookies::default().request(method, serde_json::json!({"passphrase":"Caller-Chosen123!", "challenge":"chosen message", "name":"injected"}), true);
            started.send(()).unwrap();
            queued_handler.handle(request).await.unwrap()
        });
        ready.await.unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), &mut operation)
                .await
                .is_err(),
            "{method} bypassed the provisioning transition"
        );
        handler
            .auth_manager
            .setup_user("Original-Password123!")
            .await
            .unwrap();
        drop(transition);
        let response = operation.await.unwrap();
        let body: serde_json::Value =
            serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
                .unwrap();
        assert!(
            body["result"].is_null() && body["error"].is_object(),
            "{method}: {body}"
        );
        assert_eq!(
            std::fs::read(&key).unwrap(),
            b"retained-provisioned-key",
            "{method}"
        );
        assert!(
            !dir.path().join("identities").exists(),
            "{method} created an identity after setup"
        );
    }
}
