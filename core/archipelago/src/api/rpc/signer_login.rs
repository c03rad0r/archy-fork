//! RPC methods for logging in with a linked signer. The logic is in
//! `crate::signer_login`; these wrappers read what it needs from the request
//! (the node origin for the challenge, the session and binding cookies, and
//! the client address for the log).

use super::middleware::extract_cookie;
use super::RpcHandler;
use crate::identity_manager::IdentityManager;
use crate::signer_login::{self, Bound, QUICK_APPROVAL};
use anyhow::Result;
use std::net::IpAddr;
use std::sync::Arc;

/// Text for a 2FA login whose pending session expired or was used during
/// the signer's approval. Starts with "Session" so it reaches the page.
const PENDING_GONE: &str = "Session expired. Please log in with your password again.";

/// Methods that manage login signers. They follow the dashboard origin rule,
/// like linking a signer.
pub(super) fn login_signer_method(method: &str) -> bool {
    matches!(
        method,
        "auth.signer.enrol.start"
            | "auth.signer.enrol.finish"
            | "auth.signer.list"
            | "auth.signer.remove"
            | "auth.signer.status"
    )
}

/// Methods that put a prompt on the signer or collect its answer. They need
/// the request headers, so `RpcHandler::handle` routes them here, and they
/// follow [`signer_prompt_origin_allowed`].
pub(super) fn signer_prompt_method(method: &str) -> bool {
    matches!(
        method,
        "auth.signer.enrol.start"
            | "auth.signer.enrol.finish"
            | "auth.login.signer.start"
            | "auth.login.signer.finish"
    )
}

/// The origin rule for [`signer_prompt_method`]s: no `Origin` (a non-browser
/// client), or an http(s) `Origin` on the same host as the `Host` header and
/// on port 80 or 443, the dashboard. Loopback origins are allowed in
/// development. App ports on the node's own host are refused, so an app page
/// cannot start a login, read its code and show it to the owner; so are
/// other sites.
pub(super) fn signer_prompt_origin_allowed(headers: &hyper::HeaderMap, dev_mode: bool) -> bool {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let Some(origin) = header("origin") else {
        return true;
    };
    let Ok(origin) = reqwest::Url::parse(origin) else {
        return false;
    };
    if !matches!(origin.scheme(), "http" | "https") {
        return false;
    }
    let Some(origin_host) = origin.host_str() else {
        return false;
    };
    if dev_mode && matches!(origin_host, "localhost" | "127.0.0.1" | "[::1]") {
        return true;
    }
    let host = header("host")
        .and_then(|host| reqwest::Url::parse(&format!("http://{host}")).ok())
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase));
    host.as_deref() == Some(origin_host.to_ascii_lowercase().as_str())
        && matches!(origin.port_or_known_default(), Some(80 | 443))
}

/// The node origin the browser used, for the challenge's `relay` tag: the
/// `Origin` header when it is an http(s) origin (which
/// [`signer_prompt_origin_allowed`] has pinned to the dashboard), else the
/// scheme and `Host`.
pub(super) fn node_origin(headers: &hyper::HeaderMap) -> Result<String> {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    if let Some(Ok(url)) = header("origin").map(reqwest::Url::parse) {
        if matches!(url.scheme(), "http" | "https") && url.host_str().is_some() {
            return Ok(url.origin().ascii_serialization());
        }
    }
    let host = header("host").ok_or_else(|| anyhow::anyhow!("Missing Host header"))?;
    let scheme = match header("x-forwarded-proto") {
        Some("https") => "https",
        _ => "http",
    };
    let url = reqwest::Url::parse(&format!("{scheme}://{host}"))
        .ok()
        .filter(|url| url.host_str().is_some() && url.path() == "/")
        .ok_or_else(|| anyhow::anyhow!("Invalid Host header"))?;
    Ok(url.origin().ascii_serialization())
}

fn identity_id_param(params: &serde_json::Value) -> Result<&str> {
    let id = params
        .get("identity_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("Missing required parameter: identity_id"))?;
    super::identity::validate_identity_id(id)?;
    Ok(id)
}

fn password_param(params: &serde_json::Value) -> Result<&str> {
    params
        .get("password")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("Missing password"))
}

fn attempt_id_param(params: &serde_json::Value) -> Result<&str> {
    params
        .get("attempt_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("Missing required parameter: attempt_id"))
}

impl RpcHandler {
    /// `session` is the caller's session token (the restored one if the
    /// session was just restored from remember-me).
    pub(super) async fn dispatch_signer_login(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
        headers: &hyper::HeaderMap,
        session: Option<&str>,
        client_ip: IpAddr,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();
        match method {
            "auth.signer.enrol.start" => {
                self.handle_signer_enrol_start(&params, headers, session)
                    .await
            }
            "auth.signer.enrol.finish" => self.handle_signer_enrol_finish(&params, session).await,
            "auth.login.signer.start" => {
                self.handle_signer_login_start(headers, session, client_ip)
                    .await
            }
            "auth.login.signer.finish" => {
                self.handle_signer_login_finish(&params, headers, session, client_ip)
                    .await
            }
            _ => Err(anyhow::anyhow!("Unknown method: {method}")),
        }
    }

    /// The name the challenge says it is for: the node's name, else its
    /// hostname.
    async fn node_display_name(&self) -> String {
        let (data, _) = self.state_manager.get_snapshot().await;
        if let Some(name) = data.server_info.name.filter(|n| !n.trim().is_empty()) {
            return name.trim().to_string();
        }
        tokio::fs::read_to_string("/etc/hostname")
            .await
            .map(|s| s.trim().to_string())
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Archipelago".to_string())
    }

    /// `auth.signer.enrol.start { identity_id, password }` gives
    /// `{ attempt_id, code }`: the signer is asked to sign a login challenge,
    /// and the dashboard shows the code to check against the device.
    async fn handle_signer_enrol_start(
        &self,
        params: &serde_json::Value,
        headers: &hyper::HeaderMap,
        session: Option<&str>,
    ) -> Result<serde_json::Value> {
        let _transition = self.session_store.credential_transition().await;
        let session = session.ok_or_else(|| anyhow::anyhow!("Unauthorized"))?;
        anyhow::ensure!(
            self.session_store.validate(session).await,
            "Unauthorized: session expired"
        );
        let identity_id = identity_id_param(params)?;
        let password = password_param(params)?;
        let relay = node_origin(headers)?;
        let node_name = self.node_display_name().await;
        let manager = Arc::new(IdentityManager::new(&self.config.data_dir).await?);
        let (attempt_id, code) = signer_login::enrol_start(
            &self.signer_logins,
            &self.auth_manager,
            manager,
            identity_id,
            password,
            session,
            &relay,
            &node_name,
        )
        .await?;
        Ok(serde_json::json!({ "attempt_id": attempt_id, "code": code }))
    }

    /// `auth.signer.enrol.finish { attempt_id }` gives `{ status: "pending" }`
    /// within 10 s, or `{ status: "enrolled", … }` once the current session
    /// and account state have been revalidated and the enrolment saved. `approval_ms`
    /// is how long the signer took; `quick_approval` means faster than a
    /// person could press, so it probably signs without asking.
    async fn handle_signer_enrol_finish(
        &self,
        params: &serde_json::Value,
        session: Option<&str>,
    ) -> Result<serde_json::Value> {
        let session = session.ok_or_else(|| anyhow::anyhow!("Unauthorized"))?;
        let attempt_id = attempt_id_param(params)?;
        let Some(approval) =
            signer_login::enrol_finish(&self.signer_logins, attempt_id, session).await?
        else {
            return Ok(serde_json::json!({ "status": "pending" }));
        };
        let _transition = self.session_store.credential_transition().await;
        anyhow::ensure!(
            self.session_store.validate(session).await,
            "Unauthorized: session expired"
        );
        let manager = IdentityManager::new(&self.config.data_dir).await?;
        signer_login::commit_enrolment(
            &self.signer_logins,
            &self.auth_manager,
            &manager,
            &approval,
        )
        .await?;
        Ok(serde_json::json!({
            "status": "enrolled",
            "identity_id": approval.signer.identity_id,
            "pubkey": approval.signer.pubkey,
            "added_at": approval.signer.added_at,
            "approval_ms": approval.approval.as_millis() as u64,
            "quick_approval": approval.approval < QUICK_APPROVAL,
        }))
    }

    /// `auth.signer.list`: the enrolled login signers.
    pub(super) async fn handle_signer_list(&self) -> Result<serde_json::Value> {
        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let mut signers = Vec::new();
        for signer in self.auth_manager.login_signers().await? {
            let name = manager.get(&signer.identity_id).await.ok().map(|r| r.name);
            signers.push(serde_json::json!({
                "identity_id": signer.identity_id,
                "pubkey": signer.pubkey,
                "added_at": signer.added_at,
                "name": name,
            }));
        }
        Ok(serde_json::json!(signers))
    }

    /// `auth.signer.remove { identity_id, password }`. Password login is
    /// never affected.
    pub(super) async fn handle_signer_remove(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.unwrap_or_default();
        let identity_id = identity_id_param(&params)?;
        let password = password_param(&params)?;
        let removed = signer_login::remove(&self.auth_manager, identity_id, password).await?;
        self.signer_logins.cancel_enrolment(identity_id);
        Ok(serde_json::json!({ "removed": removed }))
    }

    /// `auth.signer.status`: when signer login is paused until (Unix
    /// seconds, or null) and the recent login starts, `{ at, ip, outcome,
    /// identity_id }`, so the dashboard can say who tripped a pause and which
    /// signer approved a login.
    pub(super) async fn handle_signer_status(&self) -> Result<serde_json::Value> {
        Ok(serde_json::to_value(self.signer_logins.status())?)
    }

    /// `auth.login.signer.available`: whether the login page should offer
    /// the signer before the password. Public, so it says nothing more; on a
    /// 2FA node it is false and `auth.login` says `signer: true` at the TOTP
    /// step instead.
    pub(super) async fn handle_signer_login_available(&self) -> Result<serde_json::Value> {
        Ok(serde_json::json!(
            signer_login::available(&self.auth_manager).await?
        ))
    }

    /// `auth.login.signer.start {}` gives `{ attempt_id, code }`. Without
    /// 2FA, the binding token also returned here is moved into an HttpOnly
    /// cookie by `apply_auth_cookies`. With 2FA it needs the pending session
    /// `auth.login` left, and is bound to it.
    async fn handle_signer_login_start(
        &self,
        headers: &hyper::HeaderMap,
        session: Option<&str>,
        client_ip: IpAddr,
    ) -> Result<serde_json::Value> {
        let relay = node_origin(headers)?;
        let node_name = self.node_display_name().await;
        let manager = Arc::new(IdentityManager::new(&self.config.data_dir).await?);
        // Checked without counting as a TOTP attempt.
        let pending = match session {
            Some(token) if self.session_store.is_pending(token).await => Some(token),
            _ => None,
        };
        let started = signer_login::start(
            &self.signer_logins,
            &self.auth_manager,
            manager,
            &relay,
            &node_name,
            pending,
            Some(client_ip),
        )
        .await;
        let (started, code) = match started {
            Ok(started) => started,
            Err(e) => {
                tracing::info!(client = %client_ip, "[login] signer login start refused: {e}");
                return Err(e);
            }
        };
        tracing::info!(client = %client_ip, "[login] signer login started");
        Ok(serde_json::json!({
            "attempt_id": started.attempt_id,
            "code": code,
            "binding": started.binding,
        }))
    }

    /// `auth.login.signer.finish { attempt_id }` gives `{ status: "pending" }`
    /// within 10 s, or an approved result with an internal session token.
    /// Both login variants mint under the credential transition here;
    /// `apply_auth_cookies` revalidates that token before issuing cookies.
    async fn handle_signer_login_finish(
        &self,
        params: &serde_json::Value,
        headers: &hyper::HeaderMap,
        session: Option<&str>,
        client_ip: IpAddr,
    ) -> Result<serde_json::Value> {
        let attempt_id = attempt_id_param(params)?;
        let cookie = signer_login::binding_cookie_name(attempt_id)
            .and_then(|name| extract_cookie(headers, &name));
        let finished =
            match signer_login::finish(&self.signer_logins, attempt_id, cookie.as_deref(), session)
                .await
            {
                Ok(Some(finished)) => finished,
                Ok(None) => return Ok(serde_json::json!({ "status": "pending" })),
                Err(e) => {
                    tracing::warn!(client = %client_ip, "[login] signer login failed: {e}");
                    return Err(e);
                }
            };
        // The long poll above holds no credential lock. Recheck current
        // authority and mint under the same transition used by revocation.
        let _transition = self.session_store.credential_transition().await;
        let manager = IdentityManager::new(&self.config.data_dir).await?;
        anyhow::ensure!(
            signer_login::still_enrolled(&self.auth_manager, &manager, &finished.approval.signer)
                .await,
            "Session security configuration changed; please sign in again"
        );
        if finished.bound == Bound::Session {
            // The pending session may have expired, or been used by the TOTP
            // code, while the signer was asking.
            let pending = match session {
                Some(token) if self.session_store.is_pending(token).await => token,
                _ => anyhow::bail!(PENDING_GONE),
            };
            let expected = self
                .session_store
                .pending_login_config(pending)
                .await
                .ok_or_else(|| anyhow::anyhow!(PENDING_GONE))?;
            let current = self
                .auth_manager
                .get_totp_data()
                .await?
                .ok_or_else(|| anyhow::anyhow!(PENDING_GONE))?;
            crate::auth::ensure_same_totp_config(&current, &expected)?;
            let new_token = self
                .session_store
                .upgrade_to_full(pending)
                .await
                .ok_or_else(|| anyhow::anyhow!(PENDING_GONE))?;
            tracing::info!(client = %client_ip, "[login] signer login approved (in place of the TOTP code)");
            return Ok(serde_json::json!({
                "status": "approved",
                "new_session_token": new_token,
            }));
        }
        // Started without a password, so only good while the node has no
        // 2FA: if it was switched on during the press, the password (and
        // the TOTP code or the signer) is needed after all.
        if self.auth_manager.is_totp_enabled().await? {
            tracing::warn!(client = %client_ip, "[login] signer login refused: 2FA was switched on during it");
            anyhow::bail!(PENDING_GONE);
        }
        let new_token = self.session_store.create().await;
        tracing::info!(client = %client_ip, "[login] signer login approved");
        Ok(serde_json::json!({ "status": "approved", "new_session_token": new_token }))
    }
}

#[cfg(test)]
pub(in crate::api::rpc) mod tests {
    use super::*;
    use hyper::header::HeaderValue;

    pub(in crate::api::rpc) async fn linked_fixture(
        enrolled: bool,
    ) -> (
        Arc<RpcHandler>,
        tempfile::TempDir,
        Arc<IdentityManager>,
        crate::auth::LoginSigner,
    ) {
        use crate::identity_manager::IdentityPurpose;
        use crate::remote_signer::tests::{FakeMode, FakeSigner, FakeSource};
        use crate::remote_signer::RemoteRequests;
        use nostr_sdk::Keys;
        let (handler, dir) = super::super::tests_support::test_rpc_handler().await;
        handler
            .auth_manager
            .setup_user("Signer-Fixture123!")
            .await
            .unwrap();
        let signer = Arc::new(FakeSigner::new(Keys::generate(), FakeMode::Honest));
        let manager = Arc::new(
            IdentityManager::with_remote_signers(
                dir.path(),
                Arc::new(FakeSource(signer.clone())),
                Arc::new(RemoteRequests::default()),
            )
            .await
            .unwrap(),
        );
        let uri = crate::remote_signer::parse_bunker_uri(&format!(
            "bunker://{}?relay=wss://relay.example.com",
            Keys::generate().public_key().to_hex(),
        ))
        .unwrap();
        let record = manager
            .create_linked(
                "Fixture signer".into(),
                IdentityPurpose::Personal,
                &uri,
                &Keys::generate(),
                signer.as_ref(),
                None,
            )
            .await
            .unwrap();
        let authority = crate::auth::LoginSigner {
            identity_id: record.id,
            pubkey: signer.keys.public_key().to_hex(),
            added_at: "fixture-enrolment".into(),
        };
        if enrolled {
            handler
                .auth_manager
                .add_login_signer(authority.clone())
                .await
                .unwrap();
        }
        (handler, dir, manager, authority)
    }

    fn ready_login(
        handler: &RpcHandler,
        signer: crate::auth::LoginSigner,
        pending: Option<&str>,
    ) -> crate::signer_login::Started {
        handler
            .signer_logins
            .start(
                crate::signer_login::Purpose::Login,
                &signer.pubkey.clone(),
                pending,
                async move {
                    Ok(crate::signer_login::Approval {
                        signer,
                        approval: std::time::Duration::ZERO,
                        enrolment: None,
                    })
                },
            )
            .unwrap()
    }

    fn finish_headers(started: &crate::signer_login::Started) -> hyper::HeaderMap {
        let mut headers = hyper::HeaderMap::new();
        if let Some(binding) = &started.binding {
            let name = crate::signer_login::binding_cookie_name(&started.attempt_id).unwrap();
            headers.insert(
                "cookie",
                HeaderValue::from_str(&format!("{name}={binding}")).unwrap(),
            );
        }
        headers
    }

    #[tokio::test]
    async fn signer_finish_returns_a_valid_minted_token_for_both_login_variants() {
        for with_totp in [false, true] {
            let (handler, _dir, _manager, signer) = linked_fixture(true).await;
            let pending = if with_totp {
                let setup = crate::totp::setup("Signer-Fixture123!").unwrap();
                let secret =
                    crate::totp::decrypt_secret(&setup.totp_data, "Signer-Fixture123!").unwrap();
                handler
                    .auth_manager
                    .save_totp(setup.totp_data.clone())
                    .await
                    .unwrap();
                Some(
                    handler
                        .session_store
                        .create_pending_login(secret, setup.totp_data)
                        .await,
                )
            } else {
                None
            };
            let started = ready_login(&handler, signer, pending.as_deref());
            let result = handler
                .handle_signer_login_finish(
                    &serde_json::json!({"attempt_id":started.attempt_id}),
                    &finish_headers(&started),
                    pending.as_deref(),
                    "127.0.0.1".parse().unwrap(),
                )
                .await
                .unwrap();
            let token = result["new_session_token"].as_str().unwrap();
            assert_eq!(result["status"], "approved");
            assert!(handler.session_store.validate(token).await);
            if let Some(pending) = pending {
                assert!(!handler.session_store.is_pending(&pending).await);
            }
        }
    }

    #[tokio::test]
    async fn a_removed_signer_cannot_turn_an_already_approved_attempt_into_a_session() {
        let (handler, _dir, _manager, signer) = linked_fixture(true).await;
        let identity = signer.identity_id.clone();
        let started = ready_login(&handler, signer, None);
        tokio::task::yield_now().await;
        handler
            .auth_manager
            .remove_login_signer(&identity)
            .await
            .unwrap();
        let result = handler
            .handle_signer_login_finish(
                &serde_json::json!({"attempt_id":started.attempt_id}),
                &finish_headers(&started),
                None,
                "127.0.0.1".parse().unwrap(),
            )
            .await;
        assert!(result.is_err());
        assert_eq!(handler.session_store.active_session_count().await, 0);
    }

    #[tokio::test]
    async fn enrolment_finish_refuses_a_session_revoked_while_the_signer_was_asked() {
        let (handler, _dir, manager, signer) = linked_fixture(false).await;
        let session = handler.session_store.create().await;
        let (attempt_id, _) = signer_login::enrol_start(
            &handler.signer_logins,
            &handler.auth_manager,
            manager,
            &signer.identity_id,
            "Signer-Fixture123!",
            &session,
            "https://node.local",
            "Fixture node",
        )
        .await
        .unwrap();
        handler.session_store.remove(&session).await.unwrap();
        let result = handler
            .handle_signer_enrol_finish(
                &serde_json::json!({"attempt_id":attempt_id}),
                Some(&session),
            )
            .await;
        assert!(result.is_err());
        assert!(handler
            .auth_manager
            .login_signers()
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn a_pending_signer_http_poll_does_not_hold_the_credential_transition() {
        let (handler, _dir, _manager, signer) = linked_fixture(true).await;
        let started = handler
            .signer_logins
            .start(
                crate::signer_login::Purpose::Login,
                &signer.pubkey,
                None,
                std::future::pending::<anyhow::Result<crate::signer_login::Approval>>(),
            )
            .unwrap();
        let cookie = finish_headers(&started)["cookie"].clone();
        let request = hyper::Request::builder()
            .method("POST")
            .uri("/rpc/v1")
            .header("host", "node.local")
            .header("cookie", cookie)
            .body(hyper::Body::from(
                serde_json::json!({
                    "method":"auth.login.signer.finish", "params":{"attempt_id":started.attempt_id},
                })
                .to_string(),
            ))
            .unwrap();
        let polling = handler.clone();
        let task = tokio::spawn(async move { polling.handle(request).await });
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        assert!(
            !task.is_finished(),
            "fixture should still be awaiting signer approval"
        );
        let guard = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            handler.session_store.credential_transition(),
        )
        .await
        .expect("remote signer polling must not block password login or revocation");
        drop(guard);
        task.abort();
        let _ = task.await;
    }

    fn headers(pairs: &[(&'static str, &str)]) -> hyper::HeaderMap {
        let mut headers = hyper::HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(*name, HeaderValue::from_str(value).unwrap());
        }
        headers
    }

    #[test]
    fn the_node_origin_comes_from_origin_then_host() {
        assert_eq!(
            node_origin(&headers(&[
                ("origin", "https://node.local"),
                ("host", "node.local")
            ]))
            .unwrap(),
            "https://node.local"
        );
        // An opaque origin falls back to the Host header.
        assert_eq!(
            node_origin(&headers(&[("origin", "null"), ("host", "node.local")])).unwrap(),
            "http://node.local"
        );
        assert_eq!(
            node_origin(&headers(&[
                ("host", "node.local"),
                ("x-forwarded-proto", "https")
            ]))
            .unwrap(),
            "https://node.local"
        );
        assert!(node_origin(&headers(&[])).is_err());
        assert!(node_origin(&headers(&[("host", "node.local/path")])).is_err());
    }

    #[test]
    fn signer_prompts_come_only_from_the_dashboard_or_non_browser_clients() {
        let allowed = |pairs: &[(&'static str, &str)], dev: bool| {
            signer_prompt_origin_allowed(&headers(pairs), dev)
        };
        // No Origin: a non-browser client.
        assert!(allowed(&[("host", "node.local")], false));
        assert!(allowed(&[], false));
        // The dashboard, on 80 or 443, with nginx's port-less Host.
        assert!(allowed(
            &[("origin", "https://node.local"), ("host", "node.local")],
            false
        ));
        assert!(allowed(
            &[("origin", "http://192.0.2.10"), ("host", "192.0.2.10")],
            false
        ));
        assert!(allowed(
            &[("origin", "https://Node.Local"), ("host", "node.local:443")],
            false
        ));
        // An app port on the same host.
        assert!(!allowed(
            &[
                ("origin", "https://node.local:8337"),
                ("host", "node.local")
            ],
            false
        ));
        // Another site, even on 443.
        assert!(!allowed(
            &[("origin", "https://evil.example"), ("host", "node.local")],
            false
        ));
        // Opaque or malformed origins, and an Origin with no Host to match.
        assert!(!allowed(
            &[("origin", "null"), ("host", "node.local")],
            false
        ));
        assert!(!allowed(&[("origin", "https://node.local")], false));
        // Development: the loopback dev server.
        assert!(allowed(
            &[
                ("origin", "http://localhost:5173"),
                ("host", "localhost:5173")
            ],
            true
        ));
        assert!(!allowed(
            &[("origin", "http://localhost:5173"), ("host", "node.local")],
            false
        ));
    }

    #[test]
    fn method_groups() {
        for method in [
            "auth.signer.enrol.start",
            "auth.signer.enrol.finish",
            "auth.signer.list",
            "auth.signer.remove",
            "auth.signer.status",
        ] {
            assert!(login_signer_method(method), "{method}");
        }
        for method in [
            "auth.login.signer.available",
            "auth.login.signer.start",
            "auth.login.signer.finish",
            "identity.link-nip46",
        ] {
            assert!(!login_signer_method(method), "{method}");
        }
        for method in [
            "auth.signer.enrol.start",
            "auth.signer.enrol.finish",
            "auth.login.signer.start",
            "auth.login.signer.finish",
        ] {
            assert!(signer_prompt_method(method), "{method}");
        }
        for method in [
            "auth.login.signer.available",
            "auth.signer.list",
            "auth.signer.remove",
            "auth.login",
        ] {
            assert!(!signer_prompt_method(method), "{method}");
        }
    }
}
