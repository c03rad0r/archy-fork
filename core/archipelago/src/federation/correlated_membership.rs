//! Endpoint acknowledgement for the protected bilateral handshake. Never a
//! legacy invitation token lookup or an unmatched Observer fallback.
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Endpoint {
    pub request_id: String,
    pub decision_id: String,
    pub did: String,
    pub onion: String,
    pub pubkey: String,
    pub token: String,
    pub signature: String,
}
impl Endpoint {
    pub(crate) fn signing_bytes(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(
            "c01-membership-v1",
            &self.request_id,
            &self.decision_id,
            &self.did,
            &self.onion,
            &self.pubkey,
            &self.token,
        ))?)
    }
    pub(crate) fn verify(&self) -> Result<()> {
        for id in [&self.request_id, &self.decision_id, &self.pubkey] {
            anyhow::ensure!(
                id.len() == 64 && hex::encode(hex::decode(id)?) == *id,
                "C01 endpoint noncanonical id"
            );
        }
        let host = self
            .onion
            .strip_suffix(".onion")
            .context("C01 endpoint requires onion")?;
        anyhow::ensure!(
            host.len() == 56
                && host
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b)),
            "C01 endpoint invalid onion"
        );
        anyhow::ensure!(
            self.token.len() == 32 && hex::encode(hex::decode(&self.token)?) == self.token,
            "C01 endpoint invalid mint token"
        );
        anyhow::ensure!(
            self.did == crate::identity::did_key_from_pubkey_hex(&self.pubkey)?,
            "C01 endpoint DID mismatch"
        );
        anyhow::ensure!(
            self.signature.len() <= 256
                && crate::identity::NodeIdentity::verify(
                    &self.pubkey,
                    &self.signing_bytes()?,
                    &self.signature
                )?,
            "C01 endpoint signature refused"
        );
        Ok(())
    }
    pub(crate) fn observer_code(&self) -> Result<String> {
        use base64::Engine;
        Ok(format!(
            "fed1:{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(
                &serde_json::json!({"did": self.did, "pubkey": self.pubkey,
                "onion": self.onion, "token": self.token, "trust": "observer"})
            )?)
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ApproverMembership {
    pub endpoint: Endpoint,
    pub committed: bool,
}

// Isolated integration tests replace only the unavailable onion route with a
// loopback HTTP route to a SEPARATE real RPC process. No synthesized ACK or
// membership/authentication shortcut; ordinary builds contain no route table.
#[cfg(test)]
static FIXTURE_ROUTES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, std::net::SocketAddr>>,
> = std::sync::LazyLock::new(Default::default);
#[cfg(test)]
pub(crate) fn fixture_route(data_dir: &Path, address: Option<std::net::SocketAddr>) {
    assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
    let path = data_dir.canonicalize().unwrap();
    let mut routes = FIXTURE_ROUTES.lock().unwrap();
    if let Some(address) = address {
        assert!(address.ip().is_loopback());
        routes.insert(path, address);
    } else {
        routes.remove(&path);
    }
}

/// Await the actual authenticated RPC response. There is no spawned retry or
/// legacy fallback. The recipient gates the actual rename with original H;
/// successful transport/queueing is never reported as bilateral membership.
pub(crate) async fn notify(
    data_dir: &Path,
    proof: &nostr_sdk::Event,
    decision_id: &str,
    invite_code: &str,
    local_onion: &str,
) -> Result<()> {
    let invite = super::parse_invite(invite_code)?;
    let identity = crate::identity::NodeIdentity::load_existing(&data_dir.join("identity")).await?;
    let pubkey = identity.pubkey_hex();
    let mut endpoint = Endpoint {
        request_id: proof.id.to_hex(),
        decision_id: decision_id.to_owned(),
        did: crate::identity::did_key_from_pubkey_hex(&pubkey)?,
        pubkey,
        onion: local_onion.to_owned(),
        token: invite.token,
        signature: String::new(),
    };
    endpoint.signature = identity.sign(&endpoint.signing_bytes()?);
    endpoint.verify()?;
    // Without live admission, request ONLY previously committed truth. This
    // unsigned flag can only remove grant authority; the remote always fences
    // a new commit independently against the original signed request horizon.
    let reconcile_only = super::pending::correlation::require_action_time(proof).is_err();
    let body = serde_json::json!({"method":"federation.peer-joined",
        "params":{"c01":endpoint, "reconcile_only":reconcile_only}});
    #[cfg(test)]
    {
        let address = FIXTURE_ROUTES
            .lock()
            .unwrap()
            .get(&data_dir.canonicalize()?)
            .copied();
        if let Some(address) = address {
            let response = reqwest::Client::builder()
                .no_proxy()
                .timeout(std::time::Duration::from_secs(10))
                .build()?
                .post(format!("http://{address}/rpc/v1"))
                .json(&body)
                .send()
                .await?;
            return require_ack(response).await;
        }
    }
    let (response, _) =
        crate::fips::dial::PeerRequest::new(invite.fips_npub.as_deref(), &invite.onion, "/rpc/v1")
            .service(crate::settings::transport::PeerService::Federation)
            .timeout(std::time::Duration::from_secs(30))
            .fips_timeout(std::time::Duration::from_secs(6))
            .send_json(&body)
            .await?;
    require_ack(response).await
}

async fn require_ack(response: reqwest::Response) -> Result<()> {
    anyhow::ensure!(
        response.status().is_success(),
        "C01 bilateral membership response refused"
    );
    let value: serde_json::Value = response.json().await?;
    anyhow::ensure!(
        value.get("error").map(|v| v.is_null()).unwrap_or(true)
            && value
                .get("result")
                .and_then(|v| v.get("joined"))
                .and_then(|v| v.as_bool())
                == Some(true),
        "C01 bilateral membership not acknowledged"
    );
    Ok(())
}
