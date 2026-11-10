use super::RpcHandler;
use crate::{
    content_purchase_caller::PurchaseTransport,
    content_purchase_transport::{seller_onion_for_did, FipsPurchaseTransport},
    media_registration::Limits,
    streaming::{
        film_buyer::{Allowance, Store},
        film_publication::{Publication, Quote},
        film_sessions,
    },
};
use anyhow::{Context, Result};
use serde::Deserialize;
use std::sync::atomic::AtomicBool;
impl RpcHandler {
    pub(super) async fn handle_film(
        &self,
        action: &str,
        input: Option<serde_json::Value>,
        session: &Option<String>,
    ) -> Result<serde_json::Value> {
        let (session, context) = self.playback_context(session).await?;
        let data = self.config.data_dir.clone();
        if action == "quote" {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Input {
                publication: Publication,
                maximum_wallet_debit: u64,
            }
            let p: Input = serde_json::from_value(input.context("Missing film selection")?)?;
            anyhow::ensure!(
                (1..=9_007_199_254_740_991).contains(&p.maximum_wallet_debit),
                "Explicit allowance required"
            );
            let (seller, content) = p.publication.destination()?;
            anyhow::ensure!(seller != context.node_did, "Use owner preview");
            let onion = seller_onion_for_did(&data, &seller).await?;
            let transport = FipsPurchaseTransport::load(data.clone(), onion.clone()).await?;
            anyhow::ensure!(transport.seller_did() == seller, "Film seller changed");
            let descriptor = transport.metered_manifest(&content).await?;
            p.publication.verify(
                &descriptor.receipt,
                chrono::Utc::now().timestamp().try_into()?,
            )?;
            let buyer = context.node_did.clone();
            let hash = descriptor.receipt.manifest_sha256.clone();
            let seller_copy = seller.clone();
            let root = data.clone();
            let previous = tokio::task::spawn_blocking(move || {
                let cancelled = AtomicBool::new(false);
                Store::open(
                    &root,
                    &buyer,
                    &seller_copy,
                    &hash,
                    &Limits {
                        max_bytes: 256 * 1024 * 1024,
                        cancelled: &cancelled,
                    },
                )?
                .current()
            })
            .await??;
            let allowance = if let Some(mut old) = previous {
                anyhow::ensure!(
                    old.receipt == descriptor.receipt && old.manifest == descriptor.manifest,
                    "Original film changed"
                );
                old.maximum_wallet_debit = old.maximum_wallet_debit.max(p.maximum_wallet_debit);
                old
            } else {
                let offer = match transport.metered_quote(&content, 0, &p.publication).await? {
                    Quote::Payment { offer, .. } => offer,
                    Quote::Ready { .. } => {
                        anyhow::bail!("Recover original local allowance history")
                    }
                };
                anyhow::ensure!(
                    offer.network == crate::wallet::ecash::load_network(&data).await?,
                    "Film wallet network changed"
                );
                Allowance {
                    approval_id: uuid::Uuid::new_v4().to_string(),
                    buyer_did: context.node_did.clone(),
                    seller_did: seller,
                    network: offer.network,
                    mint_url: offer.mint_url,
                    maximum_wallet_debit: p.maximum_wallet_debit,
                    receipt: descriptor.receipt,
                    manifest: descriptor.manifest,
                }
            };
            let maximum = allowance.maximum_wallet_debit;
            let mint = allowance.mint_url.clone();
            let network = allowance.network;
            let handle = film_sessions::issue(allowance, p.publication, onion, context, &session)?;
            return Ok(
                serde_json::json!({"handle":handle,"maximum_wallet_debit":maximum,"mint_url":mint,"network":network}),
            );
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Input {
            handle: String,
        }
        let p: Input = serde_json::from_value(input.context("Missing film handle")?)?;
        let e = film_sessions::lookup(&p.handle, &session, &context)?;
        if action == "stop" {
            film_sessions::stop(&p.handle, &session, &context)?;
            return Ok(serde_json::json!({"stopped":true}));
        }
        let allowance = e.allowance.clone();
        let approve = action == "approve";
        anyhow::ensure!(approve || action == "status", "Unknown film action");
        let status = tokio::task::spawn_blocking(move || {
            let cancelled = AtomicBool::new(false);
            let store = Store::open(
                &data,
                &allowance.buyer_did,
                &allowance.seller_did,
                &allowance.receipt.manifest_sha256,
                &Limits {
                    max_bytes: 256 * 1024 * 1024,
                    cancelled: &cancelled,
                },
            )?;
            if approve {
                store.authorize(allowance)?;
            }
            store.status()
        })
        .await??;
        if approve {
            film_sessions::activate(&p.handle, &session, &context)?;
            return Ok(
                serde_json::json!({"handle":p.handle,"playback_url":format!("/api/film-playback/{}/index.m3u8",p.handle),"status":status}),
            );
        }
        Ok(status)
    }
}
