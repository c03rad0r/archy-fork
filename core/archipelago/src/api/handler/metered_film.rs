//! Authenticated exact-body film transport; all file locks/hashes run on a
//! bounded blocking worker. Payments use the existing durable purchase routes.
use super::ApiHandler;
use crate::{
    identity::NodeIdentity,
    media_registration::Limits,
    streaming::{film_publication, film_registration, film_seller},
};
use anyhow::{Context, Result};
use film_publication::{
    MANIFEST_ROUTE as MANIFEST, PREPARE_ROUTE as PREPARE, SEGMENT_ROUTE as SEGMENT,
};
use hyper::{body::HttpBody, Body, Method, Request, Response};
use serde::Deserialize;
use serde_json::json;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, OnceLock,
};
use tokio::io::AsyncReadExt;
pub(super) fn is_path(path: &str) -> bool {
    matches!(path, MANIFEST | PREPARE | SEGMENT)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    content_id: String,
    segment: Option<usize>,
    publication: Option<film_publication::Publication>,
}
struct Cancel(Arc<AtomicBool>);
impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}
enum Output {
    Json(serde_json::Value),
    Segment(std::fs::File, u64, String),
}
impl ApiHandler {
    pub(super) async fn handle_metered_film(
        &self,
        mut request: Request<Body>,
    ) -> Result<Response<Body>> {
        let path = request.uri().path().to_owned();
        anyhow::ensure!(
            request.method() == Method::POST && is_path(&path) && request.uri().query().is_none(),
            "Unsupported film request"
        );
        let bytes = tokio::time::timeout(std::time::Duration::from_secs(15), async {
            let mut bytes = Vec::new();
            while let Some(part) = request.body_mut().data().await {
                let part = part?;
                anyhow::ensure!(
                    bytes.len().saturating_add(part.len()) <= 48 * 1024,
                    "Film request too large"
                );
                bytes.extend_from_slice(&part);
            }
            Ok::<_, anyhow::Error>(bytes)
        })
        .await
        .context("Film request timed out")??;
        let seller = crate::identity::did_key_from_pubkey_hex(&self.self_pubkey_hex)?;
        let buyer = crate::content_auth::authenticate_request(
            request.headers(),
            &seller,
            &Method::POST,
            &path,
            &bytes,
            chrono::Utc::now().timestamp(),
        )?;
        anyhow::ensure!(buyer != seller, "Owner preview requires a separate path");
        let input: Input = serde_json::from_slice(&bytes)?;
        anyhow::ensure!(
            (path == MANIFEST) == input.segment.is_none(),
            "Invalid film segment request"
        );
        static WORKERS: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
        let permit = WORKERS
            .get_or_init(|| Arc::new(tokio::sync::Semaphore::new(4)))
            .clone()
            .try_acquire_owned()
            .context("Film delivery busy")?;
        let cancelled = Arc::new(AtomicBool::new(false));
        let _cancel = Cancel(cancelled.clone());
        let identity = NodeIdentity::load_existing(&self.config.data_dir.join("identity")).await?;
        anyhow::ensure!(identity.did_key()? == seller, "Node identity changed");
        let data = self.config.data_dir.clone();
        let runtime = tokio::runtime::Handle::current();
        let (output,permit)=tokio::task::spawn_blocking(move || runtime.block_on(async move {
            let limits=Limits{max_bytes:256*1024*1024,cancelled:&cancelled};
            let registered=film_registration::load(&data,&identity,&input.content_id)?;
            let output=match path.as_str() {
                MANIFEST=>Output::Json(json!({"version":1,"receipt":registered.receipt,"manifest":registered.manifest})),
                PREPARE=>{
                    let outcome=film_seller::prepare(&data,&identity,&registered,&buyer,input.segment.unwrap(),&limits,||async {
                        let publication=input.publication.as_ref().context("Current signed film publication required")?;
                        film_publication::admit(&data,&identity,&registered.receipt,&buyer,publication).await
                    }).await?;
                    Output::Json(match outcome {
                        film_seller::Prepared::Ready(status)=>json!({"state":"ready","status":status}),
                        film_seller::Prepared::Payment{credit,offer,status}=>json!({"state":"payment","credit":credit,"offer":offer,"status":status}),
                    })
                }
                SEGMENT=>{
                    let index=input.segment.unwrap();
                    let (file,_status)=film_seller::deliver(&data,&identity,&registered,&buyer,index,&limits).await?;
                    let segment=&registered.manifest.segments[index];
                    Output::Segment(file,segment.size,segment.sha256.clone())
                }
                _=>unreachable!(),
            };
            Ok::<_,anyhow::Error>((output,permit))
        })).await??;
        let response = Response::builder()
            .header("Cache-Control", "private, no-store")
            .header("X-Content-Type-Options", "nosniff");
        match output {
            Output::Json(value) => {
                drop(permit);
                Ok(response
                    .header("Content-Type", "application/json")
                    .body(Body::from(serde_json::to_vec(&value)?))?)
            }
            Output::Segment(file, size, hash) => {
                let stream = futures_util::stream::try_unfold(
                    (tokio::fs::File::from_std(file), size, permit),
                    |(mut file, left, permit)| async move {
                        if left == 0 {
                            return Ok::<_, std::io::Error>(None);
                        }
                        let mut bytes = vec![0u8; left.min(64 * 1024) as usize];
                        file.read_exact(&mut bytes).await?;
                        let count = bytes.len() as u64;
                        Ok(Some((bytes, (file, left - count, permit))))
                    },
                );
                Ok(response
                    .header("Content-Type", "video/mp2t")
                    .header("Content-Length", size)
                    .header("X-Content-SHA256", hash)
                    .body(Body::wrap_stream(stream))?)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content_server::retained_offer_test_support::Fixture;
    #[tokio::test]
    async fn film_peer_authenticates_exact_route_body_before_opening_private_files() {
        let f = Fixture::new().await;
        let body = json!({"content_id":format!("metered_{}","ab".repeat(32)),"segment":0,"publication":null});
        let mut unsigned = Request::post(SEGMENT)
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        assert!(f.handler.handle_metered_film(unsigned).await.is_err());
        unsigned = f.request(PREPARE, &body);
        *unsigned.uri_mut() = SEGMENT.parse().unwrap();
        assert!(f.handler.handle_metered_film(unsigned).await.is_err());
        let mut changed = f.request(SEGMENT, &body);
        *changed.body_mut() = Body::from("{}");
        assert!(f.handler.handle_metered_film(changed).await.is_err());
        let path = json!({"content_id":"metered_../../identity","segment":0,"publication":null});
        assert!(f
            .handler
            .handle_metered_film(f.request(SEGMENT, &path))
            .await
            .is_err());
        assert!(!f.manager.join("metered-film-accounts").exists());
        assert!(!f.manager.join("metered-film-registrations").exists());
    }
    #[tokio::test]
    async fn film_peer_returns_verified_manifest_but_never_unpaid_segment_or_unadmitted_quote() {
        use crate::streaming::{
            film::{film_key, Manifest, Policy, Segment},
            film_registration::{Receipt, Stored},
        };
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new().await;
        let identity = NodeIdentity::load_existing(&f.manager.join("identity"))
            .await
            .unwrap();
        let seller = identity.did_key().unwrap();
        let source = "ab".repeat(32);
        let producer = "cd".repeat(32);
        let bytes = b"private-original-film-segment";
        let manifest = Manifest {
            film_key: film_key(&seller, "indeedhub", &producer, "film-one", &source).unwrap(),
            source_sha256: source.clone(),
            policy: Policy {
                interval_micros: 60_000_000,
                price_sats: 10,
                ownership_cap_sats: Some(35),
            },
            segments: vec![Segment {
                sha256: hex::encode(Sha256::digest(bytes)),
                size: bytes.len() as u64,
                duration_micros: 6_000_000,
            }],
        };
        let hash = manifest.commitment().unwrap();
        let content = format!("metered_{hash}");
        let render = "ef".repeat(32);
        let mut receipt = Receipt {
            version: 1,
            app_audience: "indeedhub".into(),
            node_did: seller,
            producer,
            project_id: "film-one".into(),
            content_id: content.clone(),
            manifest_sha256: hash.clone(),
            source_sha256: source,
            size_bytes: bytes.len().to_string(),
            duration_micros: 6_000_000,
            interval_micros: 60_000_000,
            price_sats: 10,
            ownership_cap_sats: Some(35),
            issued_at: 1000,
            signature: String::new(),
        };
        receipt.signature = identity.sign(&receipt.preimage().unwrap());
        let stored = Stored {
            receipt,
            manifest,
            render_sha256: render.clone(),
        };
        let registry = f.manager.join("metered-film-registrations").join(&hash);
        let cache = f.manager.join("metered-film-cache").join(&render);
        for dir in [&registry, &cache] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        for (path, bytes) in [
            (
                registry.join("registration.json"),
                serde_json::to_vec(&stored).unwrap(),
            ),
            (cache.join("seg_000.ts"), bytes.to_vec()),
        ] {
            std::fs::write(&path, bytes).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
        }
        let response = f
            .handler
            .handle_metered_film(f.request(MANIFEST, &json!({"content_id":content})))
            .await
            .unwrap();
        assert_eq!(response.headers()["Cache-Control"], "private, no-store");
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["receipt"]["contentId"], content);
        assert_eq!(value["manifest"]["segments"].as_array().unwrap().len(), 1);
        let request = json!({"content_id":content,"segment":0});
        assert!(f
            .handler
            .handle_metered_film(f.request(SEGMENT, &request))
            .await
            .is_err());
        assert!(f
            .handler
            .handle_metered_film(f.request(PREPARE, &request))
            .await
            .is_err());
        assert_eq!(std::fs::read(cache.join("seg_000.ts")).unwrap(), bytes);
    }
}
