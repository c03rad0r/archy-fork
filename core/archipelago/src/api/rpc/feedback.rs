//! Feedback collection is private and has no automatic sign/upload/publish side effect.
use super::RpcHandler;
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::Value;

impl RpcHandler {
    pub(super) async fn handle_feedback_collect(&self, params: Option<Value>) -> Result<Value> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Request {
            identity_id: String,
            description: crate::feedback::Description,
            #[serde(default)]
            browser_errors: Vec<String>,
            #[serde(default)]
            operation: Option<crate::feedback::OperationContext>,
        }
        let request: Request =
            serde_json::from_value(params.context("Missing feedback description")?)?;
        let manager = crate::identity_manager::IdentityManager::new(&self.config.data_dir).await?;
        let identity = manager.get(&request.identity_id).await?;
        let (snapshot, _) = self.state_manager.get_snapshot().await;
        let node = snapshot.server_info.pubkey.clone();
        ensure!(
            !node.is_empty(),
            "Node identity is unavailable; profile selection cannot be verified"
        );
        ensure!(
            !crate::identity_manager::is_hidden_from_app_signer(&identity, &node),
            "Choose a public profile identity for feedback"
        );
        let author = identity
            .nostr_pubkey
            .context("Selected profile has no Nostr public key")?;
        ensure!(
            request.browser_errors.len() <= 10
                && request.browser_errors.iter().all(|s| s.len() <= 512),
            "Browser error capture exceeds the limit"
        );
        let browser_errors: Vec<Value> = request
            .browser_errors
            .iter()
            .map(|message| {
                let codes: Vec<&str> = [
                    "TypeError",
                    "ReferenceError",
                    "SyntaxError",
                    "RangeError",
                    "AbortError",
                    "NetworkError",
                ]
                .into_iter()
                .filter(|code| {
                    message
                        .split(|c: char| !c.is_ascii_alphanumeric())
                        .any(|word| word == *code)
                })
                .collect();
                serde_json::json!({"category":"browser-error","codes":codes})
            })
            .collect();
        let mut apps = Vec::new();
        for (index, (id, package)) in snapshot.package_data.iter().take(32).enumerate() {
            // Custom instance names can identify users or private infrastructure.
            let kind = match id.as_str() {
                "filebrowser" | "gitea" | "datum" | "bitcoin" | "lnd" | "phoenixd" | "indeehub"
                | "nextcloud" | "photoprism" | "portainer" => id.as_str(),
                _ => "other",
            };
            let version = &package.manifest.version;
            let version = if kind != "other"
                && version.len() <= 80
                && version
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-_+".contains(&b))
            {
                Some(version)
            } else {
                None
            };
            apps.push(serde_json::json!({"slot":index + 1,"kind":kind,"version":version,"state":package.state,"ui_ready":package.ui_ready,"exit_code":package.exit_code,"health":package.health.as_deref().filter(|s| matches!(*s,"healthy"|"unhealthy"|"starting")),"restart_count":{"status":"unavailable"}}));
        }
        let app_snapshot = serde_json::json!({"status":if snapshot.server_info.status_info.containers_scanned {"captured"} else {"not scanned"},"maximum_apps":32,"total_apps":snapshot.package_data.len(),"apps":apps,"browser_errors":{"status":"captured","observations":browser_errors},"capabilities":{"crash_recovery_complete":crate::crash_recovery::is_recovery_complete(),"tor_running":snapshot.server_info.tor_running,"zram_enabled":snapshot.server_info.zram_enabled}});
        let draft = crate::feedback::collect(
            &self.config.data_dir,
            request.description,
            &author,
            app_snapshot,
            request.operation,
        )
        .await?;
        Ok(serde_json::to_value(draft)?)
    }

    pub(super) async fn handle_feedback_get(&self, params: Option<Value>) -> Result<Value> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Request {
            id: String,
        }
        let request: Request = serde_json::from_value(params.context("Missing feedback draft")?)?;
        Ok(serde_json::to_value(
            crate::feedback::load(&self.config.data_dir, &request.id).await?,
        )?)
    }

    pub(super) async fn handle_feedback_retain(&self, params: Option<Value>) -> Result<Value> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Request {
            id: String,
            review_digest: String,
            acknowledge_public: bool,
            event: nostr_sdk::Event,
        }
        let request: Request =
            serde_json::from_value(params.context("Missing reviewed feedback event")?)?;
        Ok(serde_json::to_value(
            crate::feedback::retain_reviewed(
                &self.config.data_dir,
                &request.id,
                &request.review_digest,
                request.acknowledge_public,
                request.event,
            )
            .await?,
        )?)
    }
}

impl RpcHandler {
    pub(super) async fn handle_feedback_manage(&self, params: Option<Value>) -> Result<Value> {
        #[derive(Deserialize)]
        #[serde(tag = "operation", rename_all = "kebab-case", deny_unknown_fields)]
        enum Request {
            List,
            Prepare {
                id: String,
                review_digest: String,
                description: crate::feedback::Description,
                diagnostic_sections: Vec<String>,
                repository: nostr_sdk::Event,
                server_list: Option<nostr_sdk::Event>,
                server: Option<String>,
            },
            ScreenshotStore {
                id: String,
                review_digest: String,
                png_base64: String,
            },
            ScreenshotGet {
                id: String,
                sha256: String,
            },
            ScreenshotRemove {
                id: String,
                review_digest: String,
                sha256: String,
            },
            UploadReceipt {
                id: String,
                review_digest: String,
                sha256: String,
                reviewed_pixels_and_public_store: bool,
            },
            BeginSend {
                id: String,
                review_digest: String,
                acknowledge_public: bool,
            },
            FinishSend {
                id: String,
                attempt_id: String,
                results: Vec<crate::feedback::outbox::RelayResult>,
            },
        }
        use crate::feedback::outbox as f;
        let root = &self.config.data_dir;
        let request: Request = serde_json::from_value(params.context("Missing feedback action")?)?;
        let result = match request {
            Request::List => return f::list(root).await,
            Request::Prepare {
                id,
                review_digest,
                description,
                diagnostic_sections,
                repository,
                server_list,
                server,
            } => {
                f::prepare(
                    root,
                    &id,
                    &review_digest,
                    description,
                    diagnostic_sections,
                    repository,
                    server_list,
                    server,
                )
                .await?
            }
            Request::ScreenshotStore {
                id,
                review_digest,
                png_base64,
            } => f::screenshot_store(root, &id, &review_digest, &png_base64).await?,
            Request::ScreenshotGet { id, sha256 } => {
                return f::screenshot_get(root, &id, &sha256).await
            }
            Request::ScreenshotRemove {
                id,
                review_digest,
                sha256,
            } => f::screenshot_remove(root, &id, &review_digest, &sha256).await?,
            Request::UploadReceipt {
                id,
                review_digest,
                sha256,
                reviewed_pixels_and_public_store,
            } => {
                f::upload_receipt(
                    root,
                    &id,
                    &review_digest,
                    &sha256,
                    reviewed_pixels_and_public_store,
                )
                .await?
            }
            Request::BeginSend {
                id,
                review_digest,
                acknowledge_public,
            } => f::begin(root, &id, &review_digest, acknowledge_public).await?,
            Request::FinishSend {
                id,
                attempt_id,
                results,
            } => f::finish(root, &id, &attempt_id, results).await?,
        };
        Ok(serde_json::to_value(result)?)
    }
}
