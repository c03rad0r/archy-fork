use super::{build_response, ApiHandler};
pub(crate) use crate::content_lightning::OPERATION_ROUTE as ROUTE;
use crate::content_lightning::{Binding, Journal, Phase};
use anyhow::{Context, Result};
use hyper::{body::HttpBody, Body, Method, Request, Response, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Operation {
    pub binding: Binding,
    pub action: String,
}

#[cfg(test)]
mod retained_source_tests {
    use super::*;
    use crate::content_lightning::{Invoice, InvoiceNode, Status};
    use crate::content_server::retained_offer_test_support::{
        self as support, Fixture, Swap, PUBLIC,
    };
    use std::{
        path::PathBuf,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Mutex,
        },
    };

    #[derive(Default)]
    struct FakeNode {
        creates: AtomicUsize,
        invoice: Mutex<Option<Invoice>>,
    }
    impl InvoiceNode for FakeNode {
        async fn prepare_creation(&self) -> Result<()> {
            Ok(())
        }
        async fn lookup(&self, _: &str) -> Result<Option<Invoice>> {
            Ok(self.invoice.lock().unwrap().clone())
        }
        async fn add(&self, binding: &Binding, preimage: &str) -> Result<()> {
            use sha2::Digest;
            self.creates.fetch_add(1, Ordering::SeqCst);
            *self.invoice.lock().unwrap() = Some(Invoice {
                payment_hash: hex::encode(sha2::Sha256::digest(hex::decode(preimage)?)),
                bolt11: "synthetic-settled-invoice".into(),
                price_sats: binding.price_sats,
                state: "SETTLED".into(),
                paid_sats: Some(binding.price_sats),
                paid_msats: Some(binding.price_sats * 1000),
                settle_date: None,
            });
            anyhow::bail!("simulated lost AddInvoice reply")
        }
        async fn cancel(&self, _: &str) -> Result<()> {
            panic!("unexpected cancellation")
        }
    }
    struct FakeDriver {
        manager: PathBuf,
        node: FakeNode,
    }
    impl InvoiceDriver for FakeDriver {
        async fn drive(
            &self,
            journal: &Journal,
            binding: &Binding,
            cancel: bool,
        ) -> Result<Status> {
            // Inspect the actual retained bytes at the financial boundary,
            // before permitting even a simulated AddInvoice.
            let source = journal.seller(binding)?.unwrap().source.unwrap();
            support::assert_retained(&self.manager, &source.sha256, source.size);
            crate::content_lightning::drive(journal, binding, &self.node, cancel).await
        }
    }
    #[tokio::test]
    async fn cancellation_before_seller_admission_is_durable_and_blocks_late_creation() {
        let fixture = Fixture::new().await;
        let binding = fixture.binding();
        let mut first = None;
        for action in ["cancel", "create", "status", "cancel"] {
            let operation = Operation {
                binding: binding.clone(),
                action: action.into(),
            };
            // The actual public router must handle this without touching a wallet.
            let response = fixture
                .handler
                .handle_request(fixture.request(ROUTE, &operation))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = hyper::body::to_bytes(response.into_body()).await.unwrap();
            let status: Status = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(status.state, Phase::CanceledUnpaid);
            assert!(status.can_switch_method && status.bolt11.is_none() && status.source.is_none());
            if let Some(hash) = &first {
                assert_eq!(&status.payment_hash, hash);
            } else {
                first = Some(status.payment_hash);
            }
        }
        let download = Operation {
            binding: binding.clone(),
            action: "download".into(),
        };
        assert!(fixture
            .handler
            .handle_request(fixture.request(ROUTE, &download))
            .await
            .is_err());
        let mut changed = binding;
        changed.price_sats += 1;
        let replay = Operation {
            binding: changed,
            action: "create".into(),
        };
        assert!(fixture
            .handler
            .handle_request(fixture.request(ROUTE, &replay))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn invoice_boundary_retains_admitted_bytes_and_never_reissues_after_root_swap() {
        for swap in [Swap::FileBrowserRoot, Swap::RuntimeAncestor] {
            let fixture = Fixture::new().await;
            let driver = FakeDriver {
                manager: fixture.manager.clone(),
                node: FakeNode::default(),
            };
            let binding = fixture.binding();
            let hook = fixture.arm_swap(swap);
            let create = Operation {
                binding: binding.clone(),
                action: "create".into(),
            };
            let response = fixture
                .handler
                .handle_lightning_purchase_with_driver(fixture.request(ROUTE, &create), &driver)
                .await
                .unwrap();
            assert!(hook.fired());
            let status: Status =
                serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
                    .unwrap();
            assert_eq!(status.state, Phase::Settled);
            let source = status.source.as_ref().unwrap();
            fixture.assert_snapshots(&source.sha256, source.size);
            assert_eq!(driver.node.creates.load(Ordering::SeqCst), 1);
            fixture.unshare().await;
            let no_readmission = fixture.forbid_readmission();
            for action in ["create", "status", "download"] {
                let operation = Operation {
                    binding: binding.clone(),
                    action: action.into(),
                };
                let response = fixture
                    .handler
                    .handle_lightning_purchase_with_driver(
                        fixture.request(ROUTE, &operation),
                        &driver,
                    )
                    .await
                    .unwrap();
                let bytes = hyper::body::to_bytes(response.into_body()).await.unwrap();
                if action == "download" {
                    assert_eq!(bytes.as_ref(), PUBLIC.as_slice());
                } else {
                    assert_eq!(serde_json::from_slice::<Status>(&bytes).unwrap(), status);
                }
            }
            assert!(!no_readmission.fired());
            assert_eq!(driver.node.creates.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn changed_admitted_source_refuses_before_invoice_publication_or_dispatch() {
        let fixture = Fixture::new().await;
        let driver = FakeDriver {
            manager: fixture.manager.clone(),
            node: FakeNode::default(),
        };
        let path = fixture.runtime.join("filebrowser/node_key");
        let hook = support::install(&fixture.manager, move || {
            std::fs::write(path, b"changed size").unwrap()
        });
        let binding = fixture.binding();
        let operation = Operation {
            binding: binding.clone(),
            action: "create".into(),
        };
        assert!(fixture
            .handler
            .handle_lightning_purchase_with_driver(fixture.request(ROUTE, &operation), &driver)
            .await
            .is_err());
        assert!(hook.fired());
        assert_eq!(driver.node.creates.load(Ordering::SeqCst), 0);
        assert!(Journal::open(&fixture.manager)
            .await
            .unwrap()
            .seller(&binding)
            .unwrap()
            .is_none());
        assert!(!fixture.manager.join("content-snapshots").exists());
    }
}

// Keep the real financial adapter unchanged; tests inject this last boundary
// while exercising authentication, source admission, snapshots and publication.
trait InvoiceDriver {
    async fn drive(
        &self,
        journal: &Journal,
        binding: &Binding,
        cancel: bool,
    ) -> Result<crate::content_lightning::Status>;
}
struct NativeInvoiceDriver<'a>(&'a crate::api::rpc::RpcHandler);
impl InvoiceDriver for NativeInvoiceDriver<'_> {
    async fn drive(
        &self,
        journal: &Journal,
        binding: &Binding,
        cancel: bool,
    ) -> Result<crate::content_lightning::Status> {
        self.0
            .drive_external_invoice(journal, binding, cancel)
            .await
    }
}
impl ApiHandler {
    pub(super) async fn handle_lightning_purchase(
        &self,
        request: Request<Body>,
    ) -> Result<Response<Body>> {
        self.handle_lightning_purchase_with_driver(request, &NativeInvoiceDriver(&self.rpc_handler))
            .await
    }

    async fn handle_lightning_purchase_with_driver<D: InvoiceDriver>(
        &self,
        mut request: Request<Body>,
        driver: &D,
    ) -> Result<Response<Body>> {
        anyhow::ensure!(
            request.method() == Method::POST && request.uri().path() == ROUTE,
            "Invalid invoice route"
        );
        let bytes = tokio::time::timeout(std::time::Duration::from_secs(15), async {
            let mut bytes = Vec::new();
            while let Some(chunk) = request.body_mut().data().await {
                let chunk = chunk?;
                anyhow::ensure!(
                    bytes.len() + chunk.len() <= 16384,
                    "Invoice request too large"
                );
                bytes.extend_from_slice(&chunk)
            }
            Ok::<_, anyhow::Error>(bytes)
        })
        .await
        .context("Invoice request timed out")??;
        let seller = crate::identity::did_key_from_pubkey_hex(&self.self_pubkey_hex)?;
        let buyer = crate::content_auth::authenticate_request(
            request.headers(),
            &seller,
            &Method::POST,
            ROUTE,
            &bytes,
            chrono::Utc::now().timestamp(),
        )?;
        let operation: Operation = serde_json::from_slice(&bytes)?;
        anyhow::ensure!(
            operation.binding.buyer_did == buyer && operation.binding.seller_did == seller,
            "Invoice peer identity mismatch"
        );
        anyhow::ensure!(
            matches!(
                operation.action.as_str(),
                "create" | "status" | "cancel" | "download"
            ),
            "Invalid invoice action"
        );
        let binding = &operation.binding;
        let journal = Journal::open(&self.config.data_dir).await?;
        let mut saved = journal.seller(binding)?;
        if saved.is_none() && operation.action == "cancel" {
            saved = Some(journal.cancel_uncreated_seller(binding.clone())?);
        }
        if let Some(record) = saved.as_ref().filter(|record| {
            record.phase == Phase::CanceledUnpaid
                && record.source.is_none()
                && record.bolt11.is_none()
        }) {
            anyhow::ensure!(
                operation.action != "download",
                "Canceled invoice has no purchased file"
            );
            return Ok(build_response(
                StatusCode::OK,
                "application/json",
                Body::from(serde_json::to_vec(&record.status())?),
            ));
        }
        if saved.is_none() {
            anyhow::ensure!(
                operation.action == "create",
                "Unknown original invoice operation"
            );
            anyhow::ensure!(
                !binding.content_id.starts_with("registered_"),
                "Registered rentals use their native purchase contract"
            );
            let catalog = crate::content_server::load_catalog(&self.config.data_dir).await?;
            let item = catalog
                .items
                .iter()
                .find(|v| v.id == binding.content_id)
                .context("Shared item unavailable")?;
            let visible = match &item.availability {
                crate::content_server::Availability::Nobody => false,
                crate::content_server::Availability::AllPeers => true,
                crate::content_server::Availability::Specific { peers } => peers.contains(&buyer),
            };
            anyhow::ensure!(visible, "Item is not shared with this buyer");
            anyhow::ensure!(
                matches!(&item.access,crate::content_server::AccessControl::Paid{price_sats,..} if *price_sats==binding.price_sats)
                    && crate::content_server::method_accepted(&item.access, "lightning"),
                "Invoice price or accepted method changed"
            );
            let source = crate::content_server::admit_payment_source(
                &self.config.data_dir,
                self.config.runtime_data_dir(),
                item,
            )
            .await?;
            let data = self.config.data_dir.clone();
            let id = binding.content_id.clone();
            struct CancelCopy(std::sync::Arc<std::sync::atomic::AtomicBool>);
            impl Drop for CancelCopy {
                fn drop(&mut self) {
                    self.0.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
            let cancel_copy = CancelCopy(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
                false,
            )));
            let cancelled = cancel_copy.0.clone();
            let snapshot = tokio::task::spawn_blocking(move || {
                crate::content_snapshot::prepare(
                    &data,
                    &id,
                    source,
                    &crate::media_registration::Limits {
                        max_bytes: 64 * 1024 * 1024 * 1024,
                        cancelled: &cancelled,
                    },
                    64 * 1024 * 1024 * 1024,
                    512 * 1024 * 1024,
                    |_| Ok(()),
                )
            })
            .await??;
            anyhow::ensure!(
                snapshot.size == item.size_bytes,
                "Shared file changed before invoice"
            );
            // Source metadata is private and committed before AddInvoice dispatch.
            let record = crate::content_server::publish_snapshot_invoice(
                &self.config.data_dir,
                item,
                &journal,
                binding.clone(),
                crate::content_lightning::RetainedFile {
                    sha256: snapshot.sha256,
                    size: snapshot.size,
                    filename: item.filename.clone(),
                    mime_type: item.mime_type.clone(),
                },
            )
            .await?;
            saved = Some(record);
        }
        let mut saved = saved.context("Missing invoice operation")?;
        anyhow::ensure!(
            saved.source.is_some(),
            "Original invoice source is not prepared; no new invoice dispatched"
        );
        let status = if operation.action == "cancel" && saved.phase == Phase::Prepared {
            saved.phase = Phase::CanceledUnpaid;
            journal.save_seller(&saved)?;
            saved.status()
        } else if operation.action != "create"
            && operation.action != "cancel"
            && saved.phase == Phase::Prepared
        {
            saved.status()
        } else {
            driver
                .drive(&journal, binding, operation.action == "cancel")
                .await?
        };
        // The original legacy delivery mechanism remains usable by its hash.
        if status.bolt11.is_some() {
            crate::content_invoice::record_pending(
                &self.config.data_dir,
                &status.payment_hash,
                &binding.content_id,
                binding.price_sats,
            )
            .await?;
            if status.state == Phase::Settled {
                crate::content_invoice::mark_paid(&self.config.data_dir, &status.payment_hash)
                    .await?;
            }
        }
        if operation.action == "download" {
            anyhow::ensure!(
                status.state == Phase::Settled,
                "Original invoice has not settled"
            );
            let source = status
                .source
                .as_ref()
                .context("Original invoice snapshot is missing")?;
            let data = self.config.data_dir.clone();
            let id = binding.content_id.clone();
            let retained = source.clone();
            let snapshot = tokio::task::spawn_blocking(move || {
                crate::content_snapshot::open_matching(&data, &id, &retained.sha256, retained.size)
            })
            .await??;
            let stream = futures_util::stream::try_unfold(
                (tokio::fs::File::from_std(snapshot.file), source.size),
                |(mut file, left)| async move {
                    if left == 0 {
                        return Ok::<_, std::io::Error>(None);
                    }
                    let mut bytes = vec![0; left.min(65536) as usize];
                    let count = file.read(&mut bytes).await?;
                    if count == 0 {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "Original invoice snapshot ended early",
                        ));
                    }
                    bytes.truncate(count);
                    Ok(Some((bytes, (file, left - count as u64))))
                },
            );
            return Ok(Response::builder()
                .status(StatusCode::OK)
                .header("Content-Type", &source.mime_type)
                .header("Content-Length", source.size)
                .header("Cache-Control", "private, no-store")
                .body(Body::wrap_stream(stream))?);
        }
        Ok(build_response(
            StatusCode::OK,
            "application/json",
            Body::from(serde_json::to_vec(&status)?),
        ))
    }
}
