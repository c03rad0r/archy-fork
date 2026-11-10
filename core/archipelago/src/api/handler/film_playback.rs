use super::ApiHandler;
use crate::{
    content_purchase_transport::FipsPurchaseTransport,
    identity::NodeIdentity,
    media_registration::Limits,
    streaming::{film_buyer::Store, film_sessions},
};
use anyhow::{Context, Result};
use hyper::{Body, HeaderMap, Response};
use std::sync::{atomic::Ordering, Arc, OnceLock};
impl ApiHandler {
    pub(super) async fn handle_local_film(
        &self,
        path: &str,
        headers: &HeaderMap,
    ) -> Result<Response<Body>> {
        let session =
            crate::session::extract_session_cookie(headers).context("Owner session required")?;
        anyhow::ensure!(
            self.session_store.validate(&session).await,
            "Owner session expired"
        );
        let rest = path
            .strip_prefix("/api/film-playback/")
            .context("Invalid film path")?;
        let (handle, object) = rest.split_once('/').context("Invalid film object")?;
        let identity = NodeIdentity::load_existing(&self.config.data_dir.join("identity")).await?;
        let (state, _) = self.state_manager.get_snapshot().await;
        let root = self.config.data_dir.clone();
        let context = tokio::task::spawn_blocking(move || {
            crate::container::registration_pin::installed_context(&root, &identity, &state)
        })
        .await??;
        let e = film_sessions::lookup(handle, &session, &context)?;
        anyhow::ensure!(
            e.approved && e.active.load(Ordering::SeqCst),
            "Film playback stopped"
        );
        let response = Response::builder()
            .header("Cache-Control", "private, no-store")
            .header("X-Content-Type-Options", "nosniff");
        if object == "index.m3u8" {
            return Ok(response
                .header("Content-Type", "application/vnd.apple.mpegurl")
                .body(Body::from(film_sessions::playlist(&e)?))?);
        }
        let index = object
            .strip_suffix(".ts")
            .context("Invalid segment")?
            .parse::<usize>()?;
        anyhow::ensure!(object == format!("{index}.ts"), "Invalid segment path");
        static WORKERS: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
        let permit = WORKERS
            .get_or_init(|| Arc::new(tokio::sync::Semaphore::new(2)))
            .clone()
            .try_acquire_owned()
            .context("Film playback busy")?;
        let data = self.config.data_dir.clone();
        let runtime = tokio::runtime::Handle::current();
        let sessions = self.session_store.clone();
        let token = session.clone();
        let handle = handle.to_owned();
        let bytes = tokio::task::spawn_blocking(move || {
            runtime.block_on(async move {
                let _permit = permit;
                let authorization = {
                    let active = e.active.clone();
                    let context = e.context.clone();
                    let sessions = sessions.clone();
                    let token = token.clone();
                    move || -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>> {
                        let active = active.clone();
                        let context = context.clone();
                        let sessions = sessions.clone();
                        let token = token.clone();
                        let handle = handle.clone();
                        Box::pin(async move {
                            sessions.validate(&token).await
                                && film_sessions::lookup(&handle, &token, &context).is_ok()
                                && active.load(Ordering::SeqCst)
                        })
                    }
                };
                let a = &e.allowance;
                let store = Store::open(
                    &data,
                    &a.buyer_did,
                    &a.seller_did,
                    &a.receipt.manifest_sha256,
                    &Limits {
                        max_bytes: 256 * 1024 * 1024,
                        cancelled: &e.cancelled,
                    },
                )?;
                anyhow::ensure!(
                    e.active.load(Ordering::SeqCst) && sessions.validate(&token).await,
                    "Film playback stopped"
                );
                let transport = FipsPurchaseTransport::load(data.clone(), e.onion.clone()).await?;
                let bytes = store
                    .fetch_segment(&data, index, &e.publication, &transport, &authorization)
                    .await?;
                anyhow::ensure!(
                    e.active.load(Ordering::SeqCst) && sessions.validate(&token).await,
                    "Film playback stopped"
                );
                Ok::<_, anyhow::Error>(bytes)
            })
        })
        .await??;
        Ok(response
            .header("Content-Type", "video/mp2t")
            .header("Content-Length", bytes.len())
            .body(Body::from(bytes))?)
    }
}
