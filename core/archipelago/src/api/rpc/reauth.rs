//! Fresh, single-operation authorization. Login, device tokens and restored
//! sessions do not create grants. Grants are volatile and never cookies.
use super::RpcHandler;
use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::HashMap;
use std::time::{Duration, Instant};

const TTL: Duration = Duration::from_secs(60);
const MAX_GRANTS: usize = 128;
const REQUIRED: &str = "Requires fresh password and 2FA authorization for this operation";

pub(super) struct Grant {
    session: blake3::Hash,
    operation: blake3::Hash,
    auth_state: blake3::Hash,
    expires: Instant,
}

#[derive(Default)]
pub(super) struct FreshAuthorization {
    grants: HashMap<String, Grant>,
    attempts: Vec<Instant>,
}

/// Key export, general message signing and security changes require fresh proof.
/// Nostr app signing retains its original dashboard session and app-consent flow;
/// it must not add a password challenge to each application login.
pub(super) fn protected(method: &str, funds: bool) -> bool {
    matches!(
        method,
        "identity.sign"
            | "identity.issue-credential"
            | "identity.create-presentation"
            | "identity.publish-profile"
            | "identity.create-dht-did"
            | "identity.refresh-dht-did"
            | "identity.export-keys"
            | "lnd.export-channel-backup"
            | "backup.create"
            | "backup.to-usb"
            | "backup.upload-s3"
            | "auth.session-policy.set"
            | "auth.createDeviceToken"
            | "auth.signer.enrol.start"
            | "auth.signer.remove"
            | "package.credentials-authorize"
            | "security.rotate-secrets"
            | "security.rotate-app-admin"
            | "lnd.finalize-psbt"
    ) || funds
        && matches!(
            method,
            "lnd.sendcoins"
                | "lnd.payinvoice"
                | "lnd.openchannel"
                | "lnd.closechannel"
                | "lnd.create-psbt"
                | "lnd.create-raw-tx"
                | "lnd.bump-submit"
                | "wallet.ecash-send"
                | "wallet.ecash-melt"
                | "wallet.ecash-melt-confirm"
                | "wallet.fedimint-send"
                | "wallet.ark-send"
                | "wallet.ark-board"
                | "wallet.ark-offboard"
                | "film.approve"
                | "streaming.pay"
                | "streaming.prepare-payment"
                | "content.download-peer-paid"
                | "content.rental-purchase"
                | "content.native-rental-checkout"
                | "content.onchain-pay"
                | "content.invoice-pay"
                | "content.invoice-retry-native"
                | "content.purchase"
        )
}

fn operation_hash(method: &str, params: &Option<Value>) -> Result<blake3::Hash> {
    let mut params = params.clone().unwrap_or_else(|| serde_json::json!({}));
    if let Some(object) = params.as_object_mut() {
        object.remove("reauth_token");
    }
    Ok(blake3::hash(&serde_json::to_vec(&(method, params))?))
}

impl RpcHandler {
    async fn reauth_state(&self) -> Result<blake3::Hash> {
        let user = self
            .auth_manager
            .get_user()
            .await?
            .context("Unauthorized: user unavailable")?;
        // Replay counters are not configuration. Password replacement or TOTP
        // enrollment/removal/rekey changes this fingerprint and revokes grants.
        let totp = user.totp.map(|mut data| {
            data.used_steps.clear();
            data.backup_codes.clear();
            data
        });
        Ok(blake3::hash(&serde_json::to_vec(&(
            user.password_hash,
            totp,
            user.role,
        ))?))
    }

    pub(super) async fn handle_reauthenticate(
        &self,
        params: Option<Value>,
        session: &Option<String>,
    ) -> Result<Value> {
        let session = session.as_deref().context(REQUIRED)?;
        anyhow::ensure!(
            self.session_store.validate(session).await,
            "Unauthorized: session expired"
        );
        let params = params.context("Missing reauthentication parameters")?;
        let method = params
            .get("method")
            .and_then(Value::as_str)
            .context("Missing method")?;
        anyhow::ensure!(
            protected(method, true),
            "Invalid reauthentication operation"
        );
        let user = self
            .auth_manager
            .get_user()
            .await?
            .context("Unauthorized: user unavailable")?;
        anyhow::ensure!(
            user.role.can_access(method),
            "Forbidden: operation not permitted"
        );
        let target = params.get("params").cloned();
        // One node-wide budget prevents bypass using new devices/sessions/IPs.
        // Serialize proof checks and token minting, including TOTP consumption.
        let mut state = self.fresh_authorization.lock().await;
        let now = Instant::now();
        state
            .attempts
            .retain(|at| now.duration_since(*at) < Duration::from_secs(60));
        anyhow::ensure!(
            state.attempts.len() < 5,
            "Rate limit: fresh authentication attempts"
        );
        state.attempts.push(now);
        let password = params
            .get("password")
            .and_then(Value::as_str)
            .context("Password is required")?;
        anyhow::ensure!(
            self.auth_manager.verify_password(password).await?,
            "Incorrect password"
        );
        let before = self.reauth_state().await?;
        self.auth_manager
            .consume_totp_code(
                password,
                params.get("code").and_then(Value::as_str).unwrap_or(""),
            )
            .await?;
        let auth_state = self.reauth_state().await?;
        anyhow::ensure!(
            before == auth_state,
            "Requires fresh authorization after security settings changed"
        );
        anyhow::ensure!(
            self.session_store.validate(session).await,
            "Unauthorized: session expired"
        );
        state.grants.retain(|_, grant| grant.expires > now);
        anyhow::ensure!(
            state.grants.len() < MAX_GRANTS,
            "Rate limit: pending fresh authorizations"
        );
        let mut bytes = [0u8; 32];
        crate::entropy::draw_key_bytes(&mut rand::rngs::OsRng, &mut bytes)
            .map_err(|e| anyhow::anyhow!("Fresh authorization entropy unavailable: {e}"))?;
        let token = hex::encode(bytes);
        state.grants.insert(
            token.clone(),
            Grant {
                session: blake3::hash(session.as_bytes()),
                operation: operation_hash(method, &target)?,
                auth_state,
                expires: Instant::now() + TTL,
            },
        );
        Ok(serde_json::json!({ "reauth_token": token, "expires_in_secs": TTL.as_secs() }))
    }

    pub(super) async fn enforce_fresh_authorization(
        &self,
        method: &str,
        params: &mut Option<Value>,
        session: &Option<String>,
    ) -> Result<()> {
        let policy = crate::settings::session_policy::load(&self.config.data_dir).await;
        // Quotes and recovery reuse the purchase journal; only explicit consent
        // can move a new intent into payment. Do not demand payment authority
        // merely to inspect a quote or recover an already authorized attempt.
        let purchase_without_consent = matches!(
            method,
            "content.purchase" | "content.native-rental-checkout" | "content.rental-purchase"
        ) && params
            .as_ref()
            .and_then(|p| p.get("consent"))
            .map_or(true, Value::is_null);
        // Managed app UI logins are part of ordinary authenticated app launch.
        // The HTTP boundary still requires owner session, CSRF, dashboard origin
        // and a one-use app/session-bound capability. Other exports (including
        // Qortal's API key) retain fresh proof.
        let managed_app_login = method == "package.credentials-authorize"
            && matches!(
                params
                    .as_ref()
                    .and_then(|p| p.get("app_id"))
                    .and_then(Value::as_str),
                Some("filebrowser" | "datum" | "photoprism" | "grafana" | "portainer")
            );
        if !protected(method, policy.reauth_for_funds)
            || purchase_without_consent
            || managed_app_login
        {
            return Ok(());
        }
        let session = session.as_deref().context(REQUIRED)?;
        anyhow::ensure!(
            self.session_store.validate(session).await,
            "Unauthorized: session expired"
        );
        let token = params
            .as_ref()
            .and_then(|p| p.get("reauth_token"))
            .and_then(Value::as_str)
            .context(REQUIRED)?;
        let grant = self
            .fresh_authorization
            .lock()
            .await
            .grants
            .remove(token)
            .context(REQUIRED)?;
        anyhow::ensure!(
            grant.expires > Instant::now()
                && grant.session == blake3::hash(session.as_bytes())
                && grant.operation == operation_hash(method, params)?
                && grant.auth_state == self.reauth_state().await?,
            "{REQUIRED}"
        );
        if let Some(object) = params.as_mut().and_then(Value::as_object_mut) {
            object.remove("reauth_token");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests_support::test_rpc_handler;
    use super::*;

    async fn require_payment_password(handler: &RpcHandler) {
        let mut policy = crate::settings::session_policy::SessionPolicy::default();
        policy.reauth_for_funds = true;
        crate::settings::session_policy::save(&handler.config.data_dir, policy)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn payment_password_is_optional_by_default_but_exports_remain_protected() {
        let (handler, _dir) = test_rpc_handler().await;
        assert!(
            !crate::settings::session_policy::load(&handler.config.data_dir)
                .await
                .reauth_for_funds
        );
        let mut approval = Some(serde_json::json!({"handle":"fixture"}));
        handler
            .enforce_fresh_authorization("film.approve", &mut approval, &None)
            .await
            .unwrap();
        assert_eq!(approval, Some(serde_json::json!({"handle":"fixture"})));
        assert!(handler
            .enforce_fresh_authorization("identity.export-keys", &mut None, &None)
            .await
            .unwrap_err()
            .to_string()
            .contains(REQUIRED));
        require_payment_password(&handler).await;
        assert!(handler
            .enforce_fresh_authorization("film.approve", &mut approval, &None)
            .await
            .unwrap_err()
            .to_string()
            .contains(REQUIRED));
    }

    #[tokio::test]
    async fn managed_app_logins_skip_fresh_proof_but_other_credentials_do_not() {
        let (handler, _directory) = test_rpc_handler().await;
        for app in ["filebrowser", "datum", "photoprism", "grafana", "portainer"] {
            handler
                .enforce_fresh_authorization(
                    "package.credentials-authorize",
                    &mut Some(serde_json::json!({"app_id": app})),
                    &None,
                )
                .await
                .unwrap();
        }
        for params in [
            None,
            Some(serde_json::json!({})),
            Some(serde_json::json!({"app_id":"qortal"})),
            Some(serde_json::json!({"app_id":"unknown"})),
        ] {
            assert!(handler
                .enforce_fresh_authorization(
                    "package.credentials-authorize",
                    &mut params.clone(),
                    &None
                )
                .await
                .is_err());
        }
        for method in [
            "identity.export-keys",
            "security.rotate-app-admin",
            "wallet.ecash-send",
        ] {
            assert!(protected(method, true));
        }
    }

    #[tokio::test]
    async fn purchase_quote_and_recovery_do_not_request_fresh_payment_authority() {
        let (handler, _directory) = test_rpc_handler().await;
        require_payment_password(&handler).await;
        for method in [
            "content.purchase",
            "content.native-rental-checkout",
            "content.rental-purchase",
        ] {
            for params in [
                None,
                Some(serde_json::json!({})),
                Some(serde_json::json!({"consent":null})),
            ] {
                handler
                    .enforce_fresh_authorization(method, &mut params.clone(), &None)
                    .await
                    .unwrap();
            }
            for consent in [
                serde_json::json!({"operation_id":"fixture"}),
                serde_json::json!(false),
                serde_json::json!(0),
                serde_json::json!({}),
                serde_json::json!(""),
            ] {
                let error = handler
                    .enforce_fresh_authorization(
                        method,
                        &mut Some(serde_json::json!({"consent":consent})),
                        &None,
                    )
                    .await
                    .unwrap_err();
                assert!(error.to_string().contains(REQUIRED));
            }
        }
    }

    #[tokio::test]
    async fn native_rental_payment_keeps_exact_single_use_funds_authorization() {
        let (handler, _directory) = test_rpc_handler().await;
        require_payment_password(&handler).await;
        handler
            .auth_manager
            .setup_user("fixture-password")
            .await
            .unwrap();
        let session = Some(handler.session_store.create().await);
        let method = "content.native-rental-checkout";
        let selection = serde_json::json!({"payment_method":"cashu","max_wallet_debit":2,
            "renew_expired":false,"consent":{"operation_id":"original-rental",
                "envelope_sha256":"original-terms","wallet_debit_sats":2}});
        assert!(handler
            .enforce_fresh_authorization(method, &mut Some(selection.clone()), &session)
            .await
            .is_err());
        let grant = handler.handle_reauthenticate(Some(serde_json::json!({"method":method,"params":selection,"password":"fixture-password"})),&session).await.unwrap();
        let mut authorized = selection.clone();
        authorized["reauth_token"] = grant["reauth_token"].clone();
        let mut request = Some(authorized.clone());
        handler
            .enforce_fresh_authorization(method, &mut request, &session)
            .await
            .unwrap();
        assert_eq!(request, Some(selection.clone()));
        assert!(handler
            .enforce_fresh_authorization(method, &mut Some(authorized), &session)
            .await
            .is_err());
        let grant = handler.handle_reauthenticate(Some(serde_json::json!({"method":method,"params":selection,"password":"fixture-password"})),&session).await.unwrap();
        let mut changed = selection.clone();
        changed["consent"]["wallet_debit_sats"] = serde_json::json!(3);
        changed["reauth_token"] = grant["reauth_token"].clone();
        assert!(handler
            .enforce_fresh_authorization(method, &mut Some(changed), &session)
            .await
            .is_err());
    }

    #[test]
    fn funds_preference_cannot_disable_signing_exports_or_policy_protection() {
        for method in ["identity.nostr-sign", "node.nostr-sign"] {
            assert!(!protected(method, false));
            assert!(!protected(method, true));
        }
        for method in [
            "lnd.sendcoins",
            "lnd.payinvoice",
            "lnd.openchannel",
            "lnd.create-psbt",
            "content.invoice-pay",
            "film.approve",
        ] {
            assert!(protected(method, true));
            assert!(!protected(method, false));
        }
        for method in [
            "identity.sign",
            "identity.export-keys",
            "lnd.finalize-psbt",
            "backup.create",
            "auth.session-policy.set",
        ] {
            assert!(protected(method, false));
        }
        // Recovery never pays again and must not be coupled to a new grant.
        assert!(!protected("content.invoice-recover", true));
        assert!(!protected("content.onchain-download", true));
    }

    #[tokio::test]
    async fn film_allowance_approval_requires_bound_one_time_funds_authority() {
        let (handler, _dir) = test_rpc_handler().await;
        require_payment_password(&handler).await;
        handler
            .auth_manager
            .setup_user("fixture-password")
            .await
            .unwrap();
        let session = Some(handler.session_store.create().await);
        let selection = serde_json::json!({"handle":"original-film-handle"});
        for method in ["film.quote", "film.status", "film.stop"] {
            assert!(!protected(method, true));
            handler
                .enforce_fresh_authorization(method, &mut Some(selection.clone()), &session)
                .await
                .unwrap();
        }
        assert!(handler
            .enforce_fresh_authorization("film.approve", &mut Some(selection.clone()), &session)
            .await
            .is_err());
        let grant = handler.handle_reauthenticate(Some(serde_json::json!({"method":"film.approve","params":selection,"password":"fixture-password"})), &session).await.unwrap();
        let mut authorized = selection.clone();
        authorized["reauth_token"] = grant["reauth_token"].clone();
        let mut request = Some(authorized.clone());
        handler
            .enforce_fresh_authorization("film.approve", &mut request, &session)
            .await
            .unwrap();
        assert_eq!(request, Some(selection.clone()));
        assert!(handler
            .enforce_fresh_authorization("film.approve", &mut Some(authorized), &session)
            .await
            .is_err());
        let grant = handler.handle_reauthenticate(Some(serde_json::json!({"method":"film.approve","params":selection,"password":"fixture-password"})), &session).await.unwrap();
        let mut changed = Some(
            serde_json::json!({"handle":"different-film-handle","reauth_token":grant["reauth_token"]}),
        );
        assert!(handler
            .enforce_fresh_authorization("film.approve", &mut changed, &session)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn grants_bind_session_operation_and_are_single_use() {
        let (handler, _dir) = test_rpc_handler().await;
        require_payment_password(&handler).await;
        handler
            .auth_manager
            .setup_user("fixture-password")
            .await
            .unwrap();
        let session = Some(handler.session_store.create().await);
        let target = serde_json::json!({"amount": 123, "addr": "fixture"});
        let grant = handler
            .handle_reauthenticate(
                Some(serde_json::json!({
                    "method": "lnd.sendcoins", "params": target, "password": "fixture-password"
                })),
                &session,
            )
            .await
            .unwrap();
        let mut operation = target.clone();
        operation["reauth_token"] = grant["reauth_token"].clone();
        let mut operation = Some(operation);
        handler
            .enforce_fresh_authorization("lnd.sendcoins", &mut operation, &session)
            .await
            .unwrap();
        assert_eq!(operation.unwrap(), target);
        let mut replay = Some(
            serde_json::json!({"amount":123, "addr":"fixture", "reauth_token":grant["reauth_token"]}),
        );
        assert!(handler
            .enforce_fresh_authorization("lnd.sendcoins", &mut replay, &session)
            .await
            .is_err());
        assert!(handler
            .enforce_fresh_authorization("lnd.sendcoins", &mut Some(target), &session)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn stolen_device_and_restored_sessions_cannot_authorize_without_password() {
        let (handler, dir) = test_rpc_handler().await;
        require_payment_password(&handler).await;
        handler
            .auth_manager
            .setup_user("fixture-password")
            .await
            .unwrap();
        let session = Some(handler.session_store.create().await);
        let token = crate::device_tokens::create(dir.path(), "fixture")
            .await
            .unwrap();
        for password in ["", "wrong", token.as_str()] {
            assert!(handler
                .handle_reauthenticate(
                    Some(serde_json::json!({
                        "method":"lnd.sendcoins", "password":password
                    })),
                    &session
                )
                .await
                .is_err());
        }
        let result = RpcHandler::dispatch(
            &handler,
            "lnd.sendcoins",
            Some(serde_json::json!({})),
            &session,
        )
        .await;
        assert!(result
            .unwrap_err()
            .to_string()
            .starts_with("Requires fresh"));
    }
    #[tokio::test]
    async fn grants_reject_other_sessions_parameters_expiry_and_password_change() {
        let (handler, dir) = test_rpc_handler().await;
        require_payment_password(&handler).await;
        handler
            .auth_manager
            .setup_user("fixture-password")
            .await
            .unwrap();
        let session = Some(handler.session_store.create().await);
        for scenario in [
            "other-session",
            "changed-amount",
            "expired",
            "password-change",
        ] {
            let grant = handler.handle_reauthenticate(Some(serde_json::json!({
                "method":"lnd.sendcoins", "params":{"amount":123}, "password":"fixture-password"
            })), &session).await.unwrap();
            let mut target =
                Some(serde_json::json!({"amount":123,"reauth_token":grant["reauth_token"]}));
            let mut caller = session.clone();
            match scenario {
                "other-session" => caller = Some(handler.session_store.create().await),
                "changed-amount" => target.as_mut().unwrap()["amount"] = serde_json::json!(124),
                "expired" => {
                    handler
                        .fresh_authorization
                        .lock()
                        .await
                        .grants
                        .get_mut(grant["reauth_token"].as_str().unwrap())
                        .unwrap()
                        .expires = Instant::now() - Duration::from_secs(1)
                }
                "password-change" => {
                    let path = dir.path().join("user.json");
                    let mut user: Value =
                        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                    user["password_hash"] = serde_json::json!("changed-password-hash");
                    std::fs::write(path, serde_json::to_vec(&user).unwrap()).unwrap();
                }
                _ => unreachable!(),
            }
            assert!(
                handler
                    .enforce_fresh_authorization("lnd.sendcoins", &mut target, &caller)
                    .await
                    .is_err(),
                "{scenario}"
            );
        }
    }

    #[tokio::test]
    async fn valid_session_and_csrf_still_cannot_spend_or_sign_without_fresh_proof() {
        let (handler, dir) = test_rpc_handler().await;
        require_payment_password(&handler).await;
        handler
            .auth_manager
            .setup_user("fixture-password")
            .await
            .unwrap();
        let session = handler.session_store.create().await;
        let csrf = crate::api::rpc::derive_csrf_token(&session).await.unwrap();
        let identity = dir.path().join("identity");
        std::fs::create_dir_all(&identity).unwrap();
        std::fs::write(identity.join("node_key"), b"retained-key-material").unwrap();
        for method in [
            "lnd.sendcoins",
            "lnd.payinvoice",
            "lnd.openchannel",
            "lnd.finalize-psbt",
            "identity.sign",
            "identity.export-keys",
            "security.rotate-app-admin",
        ] {
            let request = hyper::Request::builder()
                .method("POST")
                .uri("/rpc/v1")
                .header("host", "127.0.0.1:5678")
                .header("origin", "http://127.0.0.1:5678")
                .header("cookie", format!("session={session}"))
                .header("X-CSRF-Token", &csrf)
                .body(hyper::Body::from(
                    serde_json::json!({"method":method,"params":{}}).to_string(),
                ))
                .unwrap();
            let response = handler.clone().handle(request).await.unwrap();
            let bytes = hyper::body::to_bytes(response.into_body()).await.unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert!(
                body["error"]["message"]
                    .as_str()
                    .unwrap()
                    .starts_with("Requires fresh"),
                "{method}: {body}"
            );
            assert_eq!(
                std::fs::read(identity.join("node_key")).unwrap(),
                b"retained-key-material"
            );
        }
    }
}
