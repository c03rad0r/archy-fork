//! Producer-side native checkout composition behind authenticated FIPS routes.
use super::{rental_invoice::RentalInvoiceNode, rental_network, LND_REST_BASE_URL};
use crate::{
    api::rpc::RpcHandler,
    content_lightning::{published_reservation::ReservationOutcome, Journal},
    native_publication_admission::{self as admission, preparation, Action, AdmissionIntent},
    native_rental_admission_client::AdmissionConfig,
    native_rental_checkout::Publication,
};
use anyhow::{Context, Result};
use hyper::{body::HttpBody, Body, Request, Response};

fn now() -> Result<u64> {
    Ok(u64::try_from(chrono::Utc::now().timestamp())?)
}

impl RpcHandler {
    pub(crate) async fn native_rental_peer_request(
        &self,
        mut request: Request<Body>,
    ) -> Result<Response<Body>> {
        let path = request
            .uri()
            .path_and_query()
            .context("Missing path")?
            .as_str()
            .to_string();
        anyhow::ensure!(
            request.method() == hyper::Method::POST && crate::native_rental_peer::is_path(&path),
            "Not offered"
        );
        let mut bytes = Vec::new();
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            while let Some(chunk) = request.body_mut().data().await {
                let chunk = chunk?;
                anyhow::ensure!(
                    bytes.len().saturating_add(chunk.len()) <= 32 * 1024,
                    "Not offered"
                );
                bytes.extend_from_slice(&chunk);
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        let identity = std::sync::Arc::new(
            crate::identity::NodeIdentity::load_existing(&self.config.data_dir.join("identity"))
                .await?,
        );
        let seller = identity.did_key()?;
        let buyer = crate::content_auth::authenticate_request(
            request.headers(),
            &seller,
            request.method(),
            &path,
            &bytes,
            chrono::Utc::now().timestamp(),
        )?;
        anyhow::ensure!(buyer != seller, "Owner preview required");
        let data = &self.config.data_dir;
        let value = if path == crate::native_rental_peer::METADATA
            || path == crate::native_rental_peer::ONCHAIN_METADATA
        {
            let publication: Publication = serde_json::from_slice(&bytes)?;
            let onchain = path == crate::native_rental_peer::ONCHAIN_METADATA;
            let selected = publication.selection(if onchain { "onchain" } else { "lightning" })?;
            anyhow::ensure!(selected.seller_did == seller, "Not offered");
            publication.verify_fresh(now()?)?;
            let (state, _) = self.state_manager.get_snapshot().await;
            let installed =
                crate::container::registration_pin::installed_context(data, &identity, &state)?;
            let pin = crate::media_registration::InstallationPin {
                node_did: installed.node_did,
                app_audience: installed.app_audience,
            };
            let _configured = AdmissionConfig::load(data, &pin)?;
            let root = data.clone();
            let id = identity.clone();
            let content = selected.content_id.clone();
            let readiness = tokio::task::spawn_blocking(move || {
                crate::registered_media::prepare_registered(root, id, &content, false)
            })
            .await??;
            match readiness {
                crate::rental_readiness::Status::Ready { .. } => {
                    let root = data.clone();
                    let id = identity.clone();
                    let content = selected.content_id.clone();
                    let (receipt, _) = tokio::task::spawn_blocking(move || {
                        crate::registered_media::registered_terms(&root, &id, &content)
                    })
                    .await??;
                    publication.verify_registration(&receipt)?;
                    if onchain {
                        let network = self.onchain_purchase_wallet().await?.network().await?;
                        let value = serde_json::json!({"state":"ready","metadata":crate::content_onchain_rental::Metadata {receipt,network}});
                        return Ok(Response::builder()
                            .status(200)
                            .header("Content-Type", "application/json")
                            .header("Cache-Control", "private, no-store")
                            .body(Body::from(serde_json::to_vec(&value)?))?);
                    }
                    let (client, macaroon) = rental_network::installed_client().await?;
                    let info = rental_network::get_info(
                        &client,
                        &format!("{LND_REST_BASE_URL}/v1/getinfo"),
                        &macaroon,
                    )
                    .await?;
                    serde_json::json!({"state":"ready", "metadata": crate::content_lightning::checkout::Metadata {
                        receipt, network: crate::content_lightning::native_rental_network(&info)?.into(),
                        payee: crate::content_lightning::checkout::native_payee(&info)?,
                        cashu_receive: super::cashu_receive::rental_receiver(data, &info).await? }})
                }
                other => serde_json::to_value(other)?,
            }
        } else if path.ends_with("/lightning-prepare") {
            let original = preparation::authenticate_preparation(
                request.headers(),
                request.method(),
                &path,
                &bytes,
                &seller,
                chrono::Utc::now().timestamp(),
            )?;
            let binding = original.request().binding();
            let _lock =
                crate::content_payment_admission::lock(data, &buyer, &seller, &binding.content_id)
                    .await?;
            {
                let mut journal = Journal::open(data).await?;
                if journal.has_published_preparation(binding)? {
                    // Repeating preparation can only read its original. Never
                    // regenerate a preimage or adopt a replacement installed key.
                    journal.prepare_published_seller(&original, &serde_json::json!({}))?;
                    return peer_response(serde_json::to_value(
                        crate::lightning_rental_protocol::producer_response(
                            &journal, binding, &buyer, &seller,
                        )?,
                    )?);
                }
            }
            let (state, _) = self.state_manager.get_snapshot().await;
            let installed =
                crate::container::registration_pin::installed_context(data, &identity, &state)?;
            let pin = crate::media_registration::InstallationPin {
                node_did: installed.node_did,
                app_audience: installed.app_audience,
            };
            let config = AdmissionConfig::load(data, &pin)?;
            crate::registered_media::validate_lightning_invoice_registration(
                data, &identity, &buyer, binding,
            )?;
            let (client, macaroon) = rental_network::installed_client().await?;
            let info = rental_network::get_info(
                &client,
                &format!("{LND_REST_BASE_URL}/v1/getinfo"),
                &macaroon,
            )
            .await?;
            anyhow::ensure!(
                crate::content_lightning::native_rental_network(&info)?
                    == original.request().network(),
                "Not offered"
            );
            let receive_pin = if super::cashu_receive::rental_receiver(data, &info).await? {
                Some(super::cashu_receive::prepare_pin(data, binding).await?)
            } else {
                None
            };
            let mut journal = Journal::open(data).await?;
            journal.pin_checkout_seller(binding, &info, &config.service_public_key)?;
            journal.prepare_published_seller_receiver(&original, &info, receive_pin)?;
            serde_json::to_value(crate::lightning_rental_protocol::producer_response(
                &journal, binding, &buyer, &seller,
            )?)?
        } else {
            let original = admission::authenticate_creation(
                request.headers(),
                request.method(),
                &path,
                &bytes,
                &seller,
                chrono::Utc::now().timestamp(),
            )?;
            let binding = original.request().binding();
            let _lock =
                crate::content_payment_admission::lock(data, &buyer, &seller, &binding.content_id)
                    .await?;
            let (state, _) = self.state_manager.get_snapshot().await;
            let installed =
                crate::container::registration_pin::installed_context(data, &identity, &state)?;
            let pin = crate::media_registration::InstallationPin {
                node_did: installed.node_did,
                app_audience: installed.app_audience,
            };
            let config = AdmissionConfig::load(data, &pin)?;
            let live_and_proof = {
                let mut journal = Journal::open(data).await?;
                anyhow::ensure!(
                    journal.checkout_service_key(binding)? == config.service_public_key,
                    "Original admission identity changed"
                );
                let record = journal
                    .seller(binding)?
                    .context("Original seller missing")?;
                anyhow::ensure!(
                    record.payment_hash == original.request().prepared_payment_hash(),
                    "Original hash changed"
                );
                if record.phase != crate::content_lightning::Phase::Prepared {
                    return peer_response(serde_json::to_value(
                        super::rental_invoice::recover_registered_original(
                            &journal, binding, &buyer, &seller,
                        )
                        .await?,
                    )?);
                }
                crate::registered_media::validate_lightning_invoice_registration(
                    data, &identity, &buyer, binding,
                )?;
                let (receipt, _) = crate::registered_media::registered_terms(
                    data,
                    &identity,
                    &binding.content_id,
                )?;
                let intent =
                    AdmissionIntent::from_authenticated(&original, receipt, &pin, &identity)?;
                let mut nonce = [0u8; 32];
                rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut nonce);
                let proof = intent.sign(Action::Admit, now()?, nonce, &pin, &identity)?;
                match journal.reserve_published_admission(
                    &original,
                    &proof,
                    &pin,
                    &identity,
                    &config.service_public_key,
                    now()?,
                )? {
                    ReservationOutcome::Fresh(live) => (live, proof),
                    ReservationOutcome::RecoveryOnly => {
                        return peer_response(serde_json::to_value(
                            crate::lightning_rental_protocol::producer_response(
                                &journal, binding, &buyer, &seller,
                            )?,
                        )?)
                    }
                }
            };
            let (live, proof) = live_and_proof;
            let response = config.admit(live.request_bytes()).await?;
            let evidence = admission::response::verify_signed_response(
                &response,
                &proof,
                &pin,
                &identity,
                &config.service_public_key,
                now()?,
            )?
            .context("Not offered")?;
            let journal = Journal::open(data).await?;
            let node = RentalInvoiceNode::installed(&journal, binding).await?;
            journal
                .dispatch_published_invoice(
                    &original,
                    live,
                    &evidence,
                    &node,
                    || {
                        proof.check_fresh_time(now()?)?;
                        crate::registered_media::validate_lightning_invoice_registration(
                            data, &identity, &buyer, binding,
                        )
                    },
                    now()?,
                )
                .await?;
            serde_json::to_value(crate::lightning_rental_protocol::producer_response(
                &journal, binding, &buyer, &seller,
            )?)?
        };
        peer_response(value)
    }
}
fn peer_response(value: serde_json::Value) -> Result<Response<Body>> {
    Ok(Response::builder()
        .status(200)
        .header("Content-Type", "application/json")
        .header("Cache-Control", "private, no-store")
        .body(Body::from(serde_json::to_vec(&value)?))?)
}
