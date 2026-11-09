use super::build_response;
use crate::api::rpc::RpcHandler;
use crate::node_message as node_msg;
use anyhow::Result;
use hyper::{Response, StatusCode};
use std::sync::Arc;

use super::{is_valid_pubkey_hex, sanitize_html, sanitize_log_string, ApiHandler};

impl ApiHandler {
    pub(super) async fn handle_node_message(
        &self,
        body: hyper::body::Bytes,
    ) -> Result<Response<hyper::Body>> {
        let incoming: node_msg::SignedNodeMessage = match serde_json::from_slice(&body) {
            Ok(value) => value,
            Err(_) => {
                return Ok(build_response(
                    StatusCode::FORBIDDEN,
                    "application/json",
                    hyper::Body::from(r#"{"error":"Signed node message required"}"#),
                ))
            }
        };
        if incoming.verify(&self.self_pubkey_hex).is_err() {
            return Ok(build_response(
                StatusCode::FORBIDDEN,
                "application/json",
                hyper::Body::from(r#"{"error":"Node message authentication failed"}"#),
            ));
        }
        let from = &incoming.from_pubkey;
        let plaintext = if incoming.encrypted {
            let identity = crate::identity::NodeIdentity::load_existing(
                &self.config.data_dir.join("identity"),
            )
            .await?;
            match node_msg::decrypt_from_peer(identity.signing_key(), from, &incoming.message) {
                Ok(value) => value,
                Err(_) => {
                    return Ok(build_response(
                        StatusCode::BAD_REQUEST,
                        "application/json",
                        hyper::Body::from(r#"{"error":"Decryption failed"}"#),
                    ))
                }
            }
        } else {
            incoming.message.clone()
        };
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&plaintext) {
            match node_msg::handle_connection(&self.config.data_dir, from, &value).await {
                Ok(true) => {
                    return Ok(build_response(
                        StatusCode::OK,
                        "application/json",
                        hyper::Body::from(r#"{"ok":true,"handled":"connection"}"#),
                    ))
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(%error, "Rejected peer connection message");
                    return Ok(build_response(
                        StatusCode::FORBIDDEN,
                        "application/json",
                        hyper::Body::from(r#"{"error":"Connection authorization failed"}"#),
                    ));
                }
            }
            if let Some(handled) = crate::api::rpc::bitcoin_relay::record_incoming_relay_message(
                &self.config.data_dir,
                from,
                incoming.from_name.as_deref(),
                &value,
            )
            .await?
            {
                return Ok(build_response(
                    StatusCode::OK,
                    "application/json",
                    hyper::Body::from(format!(r#"{{"ok":true,"handled":"{}"}}"#, handled)),
                ));
            }
        }
        tracing::info!(from = %sanitize_log_string(from), "Received authenticated node message");
        node_msg::store_received(
            &sanitize_html(from),
            &sanitize_html(&plaintext),
            incoming.from_name.as_deref().map(sanitize_html).as_deref(),
            Some(&incoming.msg_id),
        )
        .await;
        Ok(build_response(
            StatusCode::OK,
            "application/json",
            hyper::Body::from(r#"{"ok":true}"#),
        ))
    }

    /// Federation-routed mesh typed envelope. Body:
    /// `{from_pubkey, from_name?, typed_envelope_b64, signature}`
    /// Signature is ed25519 over the raw wire bytes, verified against
    /// from_pubkey before dispatch.
    pub(super) async fn handle_mesh_typed_relay(
        rpc_handler: Arc<RpcHandler>,
        body: hyper::body::Bytes,
    ) -> Result<Response<hyper::Body>> {
        use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
        #[derive(serde::Deserialize)]
        struct Incoming {
            from_pubkey: String,
            #[serde(default)]
            from_name: Option<String>,
            typed_envelope_b64: String,
            signature: String,
        }
        let incoming: Incoming = match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => {
                return Ok(build_response(
                    StatusCode::BAD_REQUEST,
                    "application/json",
                    hyper::Body::from(format!(r#"{{"error":"bad json: {}"}}"#, e)),
                ));
            }
        };
        if !is_valid_pubkey_hex(&incoming.from_pubkey) {
            return Ok(build_response(
                StatusCode::BAD_REQUEST,
                "application/json",
                hyper::Body::from(r#"{"error":"invalid pubkey"}"#),
            ));
        }
        let wire = match BASE64.decode(incoming.typed_envelope_b64.as_bytes()) {
            Ok(v) => v,
            Err(_) => {
                return Ok(build_response(
                    StatusCode::BAD_REQUEST,
                    "application/json",
                    hyper::Body::from(r#"{"error":"bad base64"}"#),
                ));
            }
        };
        match crate::identity::NodeIdentity::verify(
            &incoming.from_pubkey,
            &wire,
            &incoming.signature,
        ) {
            Ok(true) => {}
            _ => {
                return Ok(build_response(
                    StatusCode::FORBIDDEN,
                    "application/json",
                    hyper::Body::from(r#"{"error":"signature rejected"}"#),
                ));
            }
        }

        // Inject into mesh state via the shared MeshService. Mirrors a radio
        // receive, so the message lands in the same chat stream as LoRa-
        // delivered messages from the same peer.
        let service = rpc_handler.mesh_service_arc();
        let svc_guard = service.read().await;
        let Some(svc) = svc_guard.as_ref() else {
            return Ok(build_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "application/json",
                hyper::Body::from(r#"{"error":"mesh not running"}"#),
            ));
        };
        if let Err(e) = svc
            .inject_typed_from_federation(
                &incoming.from_pubkey,
                incoming.from_name.as_deref(),
                wire,
            )
            .await
        {
            tracing::warn!("mesh-typed relay inject failed: {}", e);
            return Ok(build_response(
                StatusCode::BAD_REQUEST,
                "application/json",
                hyper::Body::from(format!(r#"{{"error":"{}"}}"#, e)),
            ));
        }
        Ok(build_response(
            StatusCode::OK,
            "application/json",
            hyper::Body::from(r#"{"ok":true}"#),
        ))
    }
}

#[cfg(test)]
mod security_node_message_tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn security_node_messages_require_signed_correlated_one_use_acceptance() {
        let dir = tempfile::tempdir().unwrap();
        let handler = ApiHandler::new(
            crate::config::Config {
                data_dir: dir.path().to_path_buf(),
                ..Default::default()
            },
            Arc::new(crate::state::StateManager::new()),
            Arc::new(crate::monitoring::MetricsStore::new()),
            None,
            None,
        )
        .await
        .unwrap();
        let peer = ed25519_dalek::SigningKey::from_bytes(&[42; 32]);
        let peer_pubkey = hex::encode(peer.verifying_key().as_bytes());
        let onion = format!("{}.onion", "a".repeat(56));
        crate::peers::save_peers(dir.path(), &[]).await.unwrap();
        let peer_path = dir.path().join("peers.json");
        let before = std::fs::read(&peer_path).unwrap();
        let id = node_msg::begin_connection(dir.path(), &peer_pubkey, &onion)
            .await
            .unwrap();
        let acceptance = json!({"type":"connection_accepted","request_id":id,"from_pubkey":peer_pubkey,"from_onion":onion});
        let sign = |payload: &serde_json::Value| {
            node_msg::signed_message(
                &peer,
                &peer_pubkey,
                &handler.self_pubkey_hex,
                &payload.to_string(),
                Some("Peer"),
            )
            .unwrap()
        };
        let envelope = sign(&acceptance);
        let mut unsigned = serde_json::to_value(&envelope).unwrap();
        unsigned.as_object_mut().unwrap().remove("signature");
        let mut wrong_inner = acceptance.clone();
        wrong_inner["from_pubkey"] = json!("00".repeat(32));
        let mut wrong_onion = acceptance.clone();
        wrong_onion["from_onion"] = json!(format!("{}.onion", "b".repeat(56)));
        let mut unsolicited = acceptance.clone();
        unsolicited["request_id"] = json!(uuid::Uuid::new_v4().to_string());
        let mut tampered = serde_json::to_value(&envelope).unwrap();
        tampered["encrypted"] = json!(false);
        let mut wrong_destination = serde_json::to_value(&envelope).unwrap();
        wrong_destination["to_pubkey"] = json!("11".repeat(32));
        for value in [
            unsigned,
            serde_json::to_value(sign(&wrong_inner)).unwrap(),
            serde_json::to_value(sign(&wrong_onion)).unwrap(),
            serde_json::to_value(sign(&unsolicited)).unwrap(),
            tampered,
            wrong_destination,
        ] {
            let response = handler
                .handle_node_message(value.to_string().into())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert_eq!(std::fs::read(&peer_path).unwrap(), before);
        }
        let body = serde_json::to_vec(&envelope).unwrap();
        assert_eq!(
            handler
                .handle_node_message(body.clone().into())
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        let peers = crate::peers::load_peers(dir.path()).await.unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].pubkey, peer_pubkey);
        assert_eq!(peers[0].onion, onion);
        let accepted = std::fs::read(&peer_path).unwrap();
        assert_eq!(
            handler
                .handle_node_message(body.into())
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(std::fs::read(&peer_path).unwrap(), accepted);
    }

    #[tokio::test]
    async fn security_signed_request_reaches_owner_pending_queue_without_adding_peer() {
        let dir = tempfile::tempdir().unwrap();
        let peer = ed25519_dalek::SigningKey::from_bytes(&[43; 32]);
        let key = hex::encode(peer.verifying_key().as_bytes());
        let id = uuid::Uuid::new_v4().to_string();
        let request = json!({"type":"connection_request","request_id":id,"from_pubkey":key,
            "from_did":crate::identity::did_key_from_pubkey_hex(&key).unwrap(), "from_onion":format!("{}.onion", "a".repeat(56))});
        assert!(node_msg::handle_connection(dir.path(), &key, &request)
            .await
            .unwrap());
        let saved: node_msg::ConnectionRequest = serde_json::from_slice(
            &std::fs::read(
                dir.path()
                    .join("connection_requests")
                    .join(format!("{id}.json")),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(saved.authenticated);
        assert_eq!(saved.id, id);
        assert!(!dir.path().join("peers.json").exists());
        let path = dir
            .path()
            .join("connection_requests")
            .join(format!("{id}.json"));
        let original = std::fs::read(&path).unwrap();
        assert!(node_msg::handle_connection(dir.path(), &key, &request)
            .await
            .unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        for field in ["message", "from_name", "extension"] {
            let mut changed = request.clone();
            changed[field] = json!("different signed payload");
            assert!(node_msg::handle_connection(dir.path(), &key, &changed)
                .await
                .is_err());
            assert_eq!(std::fs::read(&path).unwrap(), original);
        }
        assert!(!dir.path().join("peers.json").exists());
    }
}
