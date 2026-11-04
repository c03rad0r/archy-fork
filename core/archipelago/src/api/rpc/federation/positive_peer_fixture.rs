//! Real separately owned approver RPC process for the paired acceptance oracle.
//! Only onion routing is replaced with isolated loopback HTTP. The child executes
//! real protected preparation, signature verification, final membership CAS and ACK.
use super::*;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

pub(super) struct Peer {
    child: Child,
    data: PathBuf,
    requester: PathBuf,
}
impl Drop for Peer {
    fn drop(&mut self) {
        crate::federation::correlated_membership::fixture_route(&self.requester, None);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) async fn accept(
    handler: &HandlerFixture,
    dir: &Path,
    proof: &Event,
    trust: Option<&str>,
) -> Event {
    let root = dir.join(format!("paired-{}", uuid::Uuid::new_v4()));
    tokio::fs::create_dir(&root).await.unwrap();
    let data = root.join("data");
    let ready = root.join("ready.json");
    let config = root.join("config.json");
    tokio::fs::write(
        &config,
        serde_json::to_vec(&json!({"data":data,"ready":ready,
        "proof":proof,"trust":trust,"parent":std::process::id()}))
        .unwrap(),
    )
    .await
    .unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "api::rpc::federation::handshake_tests::positive_regression_tests::paired_peer::authority_peer_child",
            "--nocapture", "--test-threads=1"])
        .env("ARCHY_C01_PAIRED_PEER", &config).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::inherit())
        .spawn().unwrap();
    let mut peer = Peer {
        child,
        data,
        requester: dir.to_owned(),
    };
    let response: Value = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            assert!(
                peer.child.try_wait().unwrap().is_none(),
                "paired RPC child exited before ready"
            );
            if let Ok(bytes) = tokio::fs::read(&ready).await {
                if let Ok(value) = serde_json::from_slice(&bytes) {
                    break value;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("paired RPC startup timed out");
    crate::federation::correlated_membership::fixture_route(
        dir,
        Some(response["address"].as_str().unwrap().parse().unwrap()),
    );
    let event = serde_json::from_value(response["event"].clone()).unwrap();
    handler.peers.lock().unwrap().push(peer);
    event
}

pub(super) async fn assert_membership(handler: &HandlerFixture, proof: &Event) {
    let dirs: Vec<_> = handler
        .peers
        .lock()
        .unwrap()
        .iter()
        .map(|p| p.data.clone())
        .collect();
    assert_eq!(dirs.len(), 1);
    let nodes = crate::federation::load_nodes(&dirs[0]).await.unwrap();
    let requester =
        crate::identity::NodeIdentity::load_existing(&handler.config.data_dir.join("identity"))
            .await
            .unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].did, requester.did_key().unwrap());
    assert_eq!(
        nodes[0].trust_level,
        crate::federation::TrustLevel::Observer
    );
    proof.verify().unwrap();
}

#[test]
fn authority_peer_child() {
    let Some(config) = std::env::var_os("ARCHY_C01_PAIRED_PEER") else {
        return;
    };
    assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
    let config: Value = serde_json::from_slice(&std::fs::read(config).unwrap()).unwrap();
    assert_eq!(
        unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) },
        0
    );
    assert_eq!(
        unsafe { libc::getppid() } as u64,
        config["parent"].as_u64().unwrap()
    );
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let data = PathBuf::from(config["data"].as_str().unwrap());
            tokio::fs::create_dir_all(data.join("identity"))
                .await
                .unwrap();
            tokio::fs::write(data.join("identity/node_key"), [0x44; 32])
                .await
                .unwrap();
            let identity = identity(&data, &keys("22")).await;
            assert_eq!(identity.pubkey_hex(), remote_pubkey());
            let proof: Event = serde_json::from_value(config["proof"].clone()).unwrap();
            let row = journal::receive_request(&data, &proof)
                .await
                .unwrap()
                .unwrap();
            let guard = Arc::new(pending::outbound_decision_guard().await);
            let code = journal::protected_owner::mint_invitation(
                &data,
                row.id.clone(),
                journal::MintInput {
                    did: did(),
                    pubkey: remote_pubkey(),
                    onion: format!("{}.onion", "b".repeat(56)),
                    fips_npub: None,
                },
                guard.clone(),
            )
            .await
            .unwrap();
            let mut event = journal::local_decision(
                &data,
                &row.id,
                PeerDecision::Accept {
                    invite_code: code.clone(),
                },
            )
            .await
            .unwrap();
            // Historical/malicious peer trust spellings remain real signed inputs.
            // Keep the actual protected Observer mint/token, but seed that peer's
            // retained exact decision for the receiver's trust-cap oracle.
            // Decode the exact wire DTO, not the parser's internal field names.
            let mut invite: Value = serde_json::from_slice(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(code.strip_prefix("fed1:").unwrap())
                    .unwrap(),
            )
            .unwrap();
            if let Some(trust) = config["trust"].as_str() {
                invite["trust"] = json!(trust);
            } else {
                invite.as_object_mut().unwrap().remove("trust");
            }
            let variant = encode_invite(&invite);
            if variant != code {
                event = decision(
                    &keys("22"),
                    &keys("11"),
                    &proof,
                    PeerDecision::Accept {
                        invite_code: variant,
                    },
                );
                let mut file = serde_json::to_value(
                    journal::protected_owner::fixture::snapshot(&data)
                        .await
                        .unwrap(),
                )
                .unwrap();
                let record = file["protected"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|r| r["proof"]["id"] == json!(proof.id.to_hex()))
                    .unwrap();
                record["decision_id"] = json!(event.id.to_hex());
                record["outbox"] = json!(event);
                journal::protected_owner::fixture::seed(
                    &data,
                    &serde_json::from_value(file).unwrap(),
                )
                .await
                .unwrap();
            }
            drop(guard);
            let mut rpc_config = crate::config::Config::default();
            rpc_config.data_dir = data.clone();
            let state = Arc::new(crate::state::StateManager::new());
            state
                .mutate_data(|s| {
                    s.server_info.pubkey = remote_pubkey();
                    s.server_info.tor_address = Some(format!("{}.onion", "b".repeat(56)));
                })
                .await;
            let rpc = Arc::new(
                RpcHandler::new(
                    rpc_config,
                    state,
                    Arc::new(crate::monitoring::MetricsStore::new()),
                    crate::session::SessionStore::new_for_tests(data.join("sessions.json")),
                    None,
                    None,
                )
                .await
                .unwrap(),
            );
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            listener.set_nonblocking(true).unwrap();
            let make = hyper::service::make_service_fn(move |_| {
                let rpc = rpc.clone();
                async move {
                    Ok::<_, std::convert::Infallible>(hyper::service::service_fn(move |request| {
                        let rpc = rpc.clone();
                        async move { rpc.handle(request).await }
                    }))
                }
            });
            let server = hyper::Server::from_tcp(listener).unwrap().serve(make);
            tokio::fs::write(
                config["ready"].as_str().unwrap(),
                serde_json::to_vec(&json!({"address":address.to_string(),"event":event})).unwrap(),
            )
            .await
            .unwrap();
            server.await.unwrap();
        });
}
