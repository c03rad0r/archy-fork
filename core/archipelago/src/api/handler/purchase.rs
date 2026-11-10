//! Add as api/handler/purchase.rs; dispatch only exact supported POST routes.
use super::{build_response, ApiHandler};
use crate::{
    content_purchase::Journal, content_purchase_protocol as protocol, identity::NodeIdentity,
};
use anyhow::{Context, Result};
use hyper::{body::HttpBody, Body, Method, Request, Response, StatusCode};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OfferRequest {
    id: String,
    content_id: String,
    expected: Option<crate::content_purchase_caller::ExpectedRental>,
}

#[cfg(test)]
mod retained_source_tests {
    use super::*;
    use crate::content_server::retained_offer_test_support::{self as support, Fixture, Swap};

    async fn synthetic_purse(manager: &std::path::Path) -> (std::path::PathBuf, Vec<u8>) {
        use crate::wallet::ecash::{self, AcceptedMints, EcashNetwork, WalletState};
        ecash::save_network(manager, EcashNetwork::Testnet)
            .await
            .unwrap();
        let mint = "https://mint.example.test";
        ecash::save_accepted_mints(
            manager,
            &AcceptedMints {
                mints: vec![mint.into()],
            },
        )
        .await
        .unwrap();
        let mut purse = WalletState::default();
        purse.mint_url = mint.into();
        let path = manager.join("wallet/ecash.testnet.json");
        let bytes = serde_json::to_vec(&purse).unwrap();
        tokio::fs::write(&path, &bytes).await.unwrap();
        (path, bytes)
    }

    #[tokio::test]
    async fn cashu_offer_retains_admitted_bytes_across_root_swaps_and_original_recovery() {
        for swap in [Swap::FileBrowserRoot, Swap::RuntimeAncestor] {
            let fixture = Fixture::new().await;
            // Synthetic local purse/policy only. Offer creation must neither
            // contact this nonexistent mint nor mutate/spend the purse.
            let (purse_path, purse_bytes) = synthetic_purse(&fixture.manager).await;
            let binding = fixture.binding();
            let body = serde_json::json!({"id":binding.id.clone(), "content_id":binding.content_id.clone(), "expected":null});
            let hook = fixture.arm_swap(swap);
            let response = fixture
                .handler
                .handle_purchase_request(fixture.request(protocol::OFFER_ROUTE, &body))
                .await
                .unwrap();
            assert!(hook.fired());
            let offer: protocol::Offer =
                serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
                    .unwrap();
            fixture.assert_snapshots(&offer.content_sha256, offer.content_size);
            let saved = Journal::open(&fixture.manager)
                .await
                .unwrap()
                .protocol_offer(&binding.id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(saved.content_sha256, offer.content_sha256);
            assert_eq!(tokio::fs::read(&purse_path).await.unwrap(), purse_bytes);
            // Lost original reply: replay the same operation after unsharing
            // and replacing its source. Recover the exact original offer.
            fixture.unshare().await;
            let no_readmission = fixture.forbid_readmission();
            let response = fixture
                .handler
                .handle_purchase_request(fixture.request(protocol::OFFER_ROUTE, &body))
                .await
                .unwrap();
            let recovered: protocol::Offer =
                serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
                    .unwrap();
            assert_eq!(
                serde_json::to_value(&recovered).unwrap(),
                serde_json::to_value(&offer).unwrap()
            );
            assert!(!no_readmission.fired());
            fixture.assert_snapshots(&recovered.content_sha256, recovered.content_size);
            assert_eq!(tokio::fs::read(purse_path).await.unwrap(), purse_bytes);
        }
    }

    #[tokio::test]
    async fn changed_admitted_source_refuses_before_cashu_offer_publication() {
        let fixture = Fixture::new().await;
        let (purse_path, purse_bytes) = synthetic_purse(&fixture.manager).await;
        let binding = fixture.binding();
        let body = serde_json::json!({"id":binding.id.clone(), "content_id":binding.content_id.clone(), "expected":null});
        let path = fixture.runtime.join("filebrowser/node_key");
        let hook = support::install(&fixture.manager, move || {
            std::fs::write(path, b"changed size").unwrap()
        });
        assert!(fixture
            .handler
            .handle_purchase_request(fixture.request(protocol::OFFER_ROUTE, &body))
            .await
            .is_err());
        assert!(hook.fired());
        assert!(Journal::open(&fixture.manager)
            .await
            .unwrap()
            .protocol_offer(&binding.id)
            .await
            .unwrap()
            .is_none());
        assert!(!fixture.manager.join("content-snapshots").exists());
        assert_eq!(tokio::fs::read(purse_path).await.unwrap(), purse_bytes);
    }
}
impl ApiHandler {
    pub(super) async fn handle_purchase_request(
        &self,
        mut request: Request<Body>,
    ) -> Result<Response<Body>> {
        let path = request.uri().path().to_owned();
        anyhow::ensure!(
            request.method() == Method::POST
                && matches!(
                    path.as_str(),
                    protocol::PREPARE_OFFER_ROUTE
                        | protocol::OFFER_ROUTE
                        | protocol::ACCEPT_ROUTE
                        | protocol::SETTLE_ROUTE
                        | protocol::STATUS_ROUTE
                        | protocol::CANCEL_ROUTE
                ),
            "Unsupported purchase route"
        );
        let audience = crate::identity::did_key_from_pubkey_hex(&self.self_pubkey_hex)?;
        let bytes = tokio::time::timeout(std::time::Duration::from_secs(15), async {
            let mut bytes = Vec::new();
            while let Some(chunk) = request.body_mut().data().await {
                let chunk = chunk?;
                anyhow::ensure!(
                    bytes
                        .len()
                        .checked_add(chunk.len())
                        .is_some_and(|n| n <= 1024 * 1024),
                    "Purchase body too large"
                );
                bytes.extend_from_slice(&chunk);
            }
            Ok::<_, anyhow::Error>(bytes)
        })
        .await
        .context("Purchase body timed out")??;
        let buyer = crate::content_auth::authenticate_request(
            request.headers(),
            &audience,
            &Method::POST,
            &path,
            &bytes,
            chrono::Utc::now().timestamp(),
        )?;
        let data_dir = &self.config.data_dir;
        let result = match path.as_str() {
            protocol::PREPARE_OFFER_ROUTE => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Prepare {
                    content_id: String,
                    #[serde(default)]
                    retry: bool,
                    expected: Option<crate::content_purchase_caller::ExpectedRental>,
                }
                let input: Prepare = serde_json::from_slice(&bytes)?;
                let identity = std::sync::Arc::new(
                    NodeIdentity::load_existing(&data_dir.join("identity")).await?,
                );
                anyhow::ensure!(identity.did_key()? == audience, "Node identity changed");
                let root = data_dir.clone();
                serde_json::to_value(
                    tokio::task::spawn_blocking(move || {
                        if let Some(expected) = &input.expected {
                            let (receipt, _) = crate::registered_media::registered_metadata(
                                &root,
                                &identity,
                                &input.content_id,
                            )?;
                            expected.verify_metadata(&identity.did_key()?, &receipt)?;
                        }
                        crate::registered_media::prepare_registered(
                            root,
                            identity,
                            &input.content_id,
                            input.retry,
                        )
                    })
                    .await??,
                )?
            }
            protocol::OFFER_ROUTE => {
                let body: OfferRequest = serde_json::from_slice(&bytes)?;
                if let Some(expected) = &body.expected {
                    anyhow::ensure!(
                        buyer != audience && expected.content_id == body.content_id,
                        "Owner preview or original recovery required"
                    );
                    let identity = NodeIdentity::load_existing(&data_dir.join("identity")).await?;
                    let root = data_dir.clone();
                    let selected = body.content_id.clone();
                    let receipt = tokio::task::spawn_blocking(move || {
                        crate::registered_media::registered_metadata(&root, &identity, &selected)
                    })
                    .await??
                    .0;
                    expected.verify_metadata(&audience, &receipt)?;
                }
                anyhow::ensure!(
                    uuid::Uuid::parse_str(&body.id)?.to_string() == body.id,
                    "Invalid operation identifier"
                );
                let saved = {
                    Journal::open(data_dir)
                        .await?
                        .protocol_offer(&body.id)
                        .await?
                };
                let offer = if let Some(saved) = saved {
                    anyhow::ensure!(
                        saved.buyer_did == buyer && saved.content_id == body.content_id,
                        "Original offer binding changed"
                    );
                    saved
                } else {
                    // Registration pins and immutable snapshot are node-owned;
                    // no content hash/price/path is accepted from the request.
                    if !body.content_id.starts_with("registered_") {
                        let wallet = crate::wallet::ecash::load_wallet(data_dir).await?;
                        let offer = crate::content_cloud_offer::offer(
                            data_dir,
                            self.config.runtime_data_dir(),
                            &body.id,
                            &body.content_id,
                            &buyer,
                            &audience,
                            crate::wallet::ecash::load_network(data_dir).await?,
                            wallet.mint_url.trim_end_matches('/'),
                            crate::content_cloud_offer::SnapshotPolicy {
                                max_file_bytes: 64 * 1024 * 1024 * 1024,
                                max_total_bytes: 64 * 1024 * 1024 * 1024,
                                minimum_free_bytes: 512 * 1024 * 1024,
                            },
                        )
                        .await?;
                        return Ok(build_response(
                            StatusCode::OK,
                            "application/json",
                            Body::from(serde_json::to_vec(&offer)?),
                        ));
                    }
                    let identity = NodeIdentity::load_existing(&data_dir.join("identity")).await?;
                    anyhow::ensure!(identity.did_key()? == audience, "Node identity changed");
                    let selected = body.content_id.clone();
                    let root = data_dir.clone();
                    let (receipt, terms) = tokio::task::spawn_blocking(move || {
                        crate::registered_media::registered_terms(&root, &identity, &selected)
                    })
                    .await??;
                    anyhow::ensure!(
                        receipt
                            .payment_methods
                            .iter()
                            .any(|method| method == "cashu"),
                        "Content does not accept Cashu"
                    );
                    let now = chrono::Utc::now().timestamp();
                    let deadline = now.checked_add(120).context("Offer clock overflow")?;
                    let wallet = crate::wallet::ecash::load_wallet(data_dir).await?;
                    let offer = protocol::Offer {
                        id: body.id,
                        buyer_did: buyer.clone(),
                        seller_did: audience.clone(),
                        filename: receipt.content_id.clone(),
                        mime_type: "application/octet-stream".into(),
                        content_id: receipt.content_id,
                        content_sha256: receipt.sha256,
                        content_size: receipt.size_bytes.parse()?,
                        viewing_seconds: Some(receipt.viewing_seconds),
                        terms_sha256: terms,
                        network: crate::wallet::ecash::load_network(data_dir).await?,
                        mint_url: wallet.mint_url.trim_end_matches('/').to_owned(),
                        seller_net_sats: receipt.price_sats,
                        offered_at: now,
                        expires_at: deadline,
                    };
                    protocol::save_revenue_offer(
                        data_dir,
                        &offer,
                        &buyer,
                        now,
                        crate::wallet::profits::ProfitSource::FixedFilmSale,
                    )
                    .await?
                };
                protocol::ensure_seller_mint_policy(data_dir, offer.network, &offer.mint_url)
                    .await?;
                serde_json::to_value(offer)?
            }
            protocol::ACCEPT_ROUTE => serde_json::to_value(
                protocol::accept(data_dir, &serde_json::from_slice(&bytes)?, &buyer, || {
                    chrono::Utc::now().timestamp()
                })
                .await?,
            )?,
            protocol::SETTLE_ROUTE => serde_json::to_value(
                protocol::settle(data_dir, &serde_json::from_slice(&bytes)?, &buyer).await?,
            )?,
            protocol::CANCEL_ROUTE => serde_json::to_value(
                protocol::cancel(data_dir, &serde_json::from_slice(&bytes)?, &buyer).await?,
            )?,
            protocol::STATUS_ROUTE => serde_json::to_value(
                protocol::status(data_dir, &serde_json::from_slice(&bytes)?, &buyer).await?,
            )?,
            _ => unreachable!(),
        };
        Ok(build_response(
            StatusCode::OK,
            "application/json",
            Body::from(serde_json::to_vec(&result)?),
        ))
    }
}
