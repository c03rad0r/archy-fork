use super::validate_identity_id;
use crate::api::rpc::RpcHandler;
use crate::data_model::PackageState;
use crate::identity_manager::{is_hidden_from_app_signer, IdentityManager};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AppHttpAuth {
    id: String,
    app_id: String,
    event: HttpAuthEvent,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HttpAuthEvent {
    kind: u64,
    created_at: u64,
    tags: Vec<Vec<String>>,
    content: String,
    pubkey: Option<String>,
}

fn session_event(
    event: &HttpAuthEvent,
    origin: &str,
    installed_port: u16,
    installed_tor: &str,
    pubkey: &str,
    now: u64,
) -> Result<Value> {
    ensure!(
        event.kind == 27235 && event.content.is_empty(),
        "Only app session authentication is allowed"
    );
    ensure!(
        event.created_at.abs_diff(now) <= 60,
        "App session proof timestamp expired"
    );
    ensure!(
        event.pubkey.as_deref().is_none_or(|key| key == pubkey),
        "App session identity changed"
    );
    ensure!(
        event.tags.len() == 2 && event.tags.iter().all(|tag| tag.len() == 2),
        "Unexpected app session tags"
    );
    let urls: Vec<_> = event.tags.iter().filter(|tag| tag[0] == "u").collect();
    let methods: Vec<_> = event.tags.iter().filter(|tag| tag[0] == "method").collect();
    ensure!(
        urls.len() == 1 && methods.len() == 1 && methods[0][1] == "POST",
        "Only bodyless POST session authentication is allowed"
    );
    let mut expected = reqwest::Url::parse(origin).context("Invalid dashboard origin")?;
    ensure!(
        matches!(expected.scheme(), "http" | "https")
            && expected.host_str().is_some()
            && expected.path() == "/"
            && expected.query().is_none()
            && expected.fragment().is_none()
            && expected.username().is_empty()
            && expected.password().is_none()
            && installed_port != 0,
        "Invalid app authentication origin"
    );
    expected
        .set_port(Some(installed_port))
        .map_err(|_| anyhow::anyhow!("Invalid installed app port"))?;
    expected.set_path("/api/auth/nostr/session");
    // Exact string comparison rejects aliases, encoded traversal, queries,
    // credentials, fragments, extra slashes and a different app's port.
    let tor_endpoint = trusted_tor_session(installed_tor);
    ensure!(
        urls[0][1] == expected.as_str() || tor_endpoint.as_deref() == Some(urls[0][1].as_str()),
        "App session endpoint does not match the installed app"
    );
    Ok(
        json!({"kind":27235,"created_at":event.created_at,"tags":event.tags,"content":"","pubkey":pubkey}),
    )
}

// Scanner-owned Tor interfaces are normally bare v3 onion names. Also accept
// a fully specified trusted interface URL, retaining its configured port.
fn trusted_tor_session(address: &str) -> Option<String> {
    if address.is_empty() {
        return None;
    }
    let raw = if address.contains("://") {
        address.to_owned()
    } else {
        format!("http://{address}")
    };
    let mut url = reqwest::Url::parse(&raw).ok()?;
    let host = url.host_str()?;
    let label = host.strip_suffix(".onion")?;
    if label.len() != 56
        || !label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
        || !matches!(url.scheme(), "http" | "https")
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    url.set_path("/api/auth/nostr/session");
    Some(url.to_string())
}

impl RpcHandler {
    /// Narrow NIP-98 bodyless app-session login. Only the authenticated HTTP
    /// boundary calls this; generic/internal event signing remains protected.
    pub(in crate::api::rpc) async fn handle_identity_app_http_auth(
        &self,
        params: Option<Value>,
        headers: &hyper::HeaderMap,
    ) -> Result<Value> {
        ensure!(
            crate::api::rpc::credential_dashboard_origin_allowed(headers, self.config.dev_mode),
            "App HTTP authentication requires dashboard origin"
        );
        let request: AppHttpAuth =
            serde_json::from_value(params.context("Missing app HTTP authentication parameters")?)?;
        validate_identity_id(&request.id)?;
        ensure!(
            request.app_id == "indeedhub",
            "App HTTP authentication is not available for this app"
        );
        let (state, _) = self.state_manager.get_snapshot().await;
        let app = state
            .package_data
            .get("indeedhub")
            .context("IndeeHub is not installed")?;
        ensure!(
            app.state == PackageState::Running,
            "IndeeHub is not running"
        );
        let address = app
            .installed
            .as_ref()
            .and_then(|installed| installed.interface_addresses.get("main"))
            .context("Installed IndeeHub endpoint unavailable")?;
        let lan = address
            .lan_address
            .as_deref()
            .context("Installed IndeeHub LAN endpoint unavailable")?;
        let port = reqwest::Url::parse(lan)?
            .port_or_known_default()
            .context("Installed IndeeHub port unavailable")?;
        let manager = IdentityManager::new(&self.config.data_dir).await?;
        let identity = manager.get(&request.id).await?;
        ensure!(
            !is_hidden_from_app_signer(&identity, &state.server_info.pubkey),
            "Choose a profile identity for app sign-in"
        );
        let pubkey = identity
            .nostr_pubkey
            .as_deref()
            .context("Identity has no Nostr key")?;
        let origin = headers
            .get("origin")
            .context("Missing dashboard origin")?
            .to_str()?;
        let event = session_event(
            &request.event,
            origin,
            port,
            &address.tor_address,
            pubkey,
            chrono::Utc::now().timestamp() as u64,
        )?;
        self.handle_identity_nostr_sign(Some(json!({"id":request.id,"event":event})))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn event() -> HttpAuthEvent {
        serde_json::from_value(json!({"kind":27235,"created_at":1000,"tags":[["u","http://node.example:7778/api/auth/nostr/session"],["method","POST"]],"content":""})).unwrap()
    }
    #[test]
    fn app_http_auth_exact_session_is_reconstructed() {
        let signed = session_event(
            &event(),
            "http://node.example",
            7778,
            "",
            "chosen-key",
            1000,
        )
        .unwrap();
        assert_eq!(signed["pubkey"], "chosen-key");
        assert_eq!(signed["content"], "");
        assert_eq!(signed["created_at"], 1000);
    }
    #[test]
    fn app_http_auth_only_exact_installed_tor_endpoint_is_allowed() {
        let onion = format!("{}.onion", "a".repeat(56));
        let mut e = event();
        e.tags[0][1] = format!("http://{onion}/api/auth/nostr/session");
        assert!(session_event(&e, "http://node.example", 7778, &onion, "chosen-key", 1000).is_ok());
        assert!(session_event(
            &e,
            "http://node.example",
            7778,
            &format!("{}.onion", "b".repeat(56)),
            "chosen-key",
            1000
        )
        .is_err());
        let configured = format!("http://{onion}:8080");
        e.tags[0][1] = format!("{configured}/api/auth/nostr/session");
        assert!(session_event(
            &e,
            "http://node.example",
            7778,
            &configured,
            "chosen-key",
            1000
        )
        .is_ok());
        assert!(
            session_event(&e, "http://node.example", 7778, &onion, "chosen-key", 1000).is_err()
        );
        assert!(trusted_tor_session("http://attacker.example").is_none());
    }
    #[test]
    fn app_http_auth_rejects_cross_origin_port_path_method_body_and_replay() {
        for url in [
            "http://attacker.example:7778/api/auth/nostr/session",
            "http://node.example:7777/api/auth/nostr/session",
            "http://node.example:7778/api/auth/nostr/session?pay=1",
            "http://node.example:7778/api/auth/nostr/session#fragment",
            "http://user@node.example:7778/api/auth/nostr/session",
            "http://node.example:7778/api/auth/nostr/../session",
            "https://node.example:7778/api/auth/nostr/session",
        ] {
            let mut e = event();
            e.tags[0][1] = url.into();
            assert!(
                session_event(&e, "http://node.example", 7778, "", "chosen-key", 1000).is_err()
            );
        }
        for change in 0..8 {
            let mut e = event();
            match change {
                0 => e.kind = 1,
                1 => e.content = "body".into(),
                2 => e.created_at = 939,
                3 => e.created_at = 1061,
                4 => e.pubkey = Some("other-key".into()),
                5 => e.tags[1][1] = "GET".into(),
                6 => e.tags.push(vec!["payload".into(), "hash".into()]),
                _ => e.tags[1] = e.tags[0].clone(),
            };
            assert!(
                session_event(&e, "http://node.example", 7778, "", "chosen-key", 1000).is_err()
            );
        }
    }
}
