//! Owner-only, private account connections. Never expose credentials in results.
use super::RpcHandler;
use crate::cloud_sources;
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};

impl RpcHandler {
    pub(super) async fn handle_cloud_sources(
        &self,
        method: &str,
        params: Option<Value>,
        session_token: &Option<String>,
    ) -> Result<Value> {
        let user = self
            .auth_manager
            .get_user()
            .await?
            .context("Cloud sources require a configured owner")?;
        ensure!(
            user.role == crate::auth::UserRole::Admin,
            "Cloud sources require owner access"
        );
        match method {
            "cloud.sources.discover" => {
                #[derive(Deserialize, Default)]
                #[serde(deny_unknown_fields)]
                struct Discover {
                    kind: Option<cloud_sources::SourceKind>,
                }
                let input: Discover =
                    serde_json::from_value(params.unwrap_or_else(|| json!({})))
                        .map_err(|_| anyhow::anyhow!("Invalid app discovery request"))?;
                let orchestrator = self
                    .orchestrator
                    .as_deref()
                    .context("Installed app services unavailable")?;
                let (sources, setup_issues) = cloud_sources::automatic::discover(
                    &self.config.data_dir,
                    orchestrator,
                    input.kind,
                )
                .await?;
                Ok(json!({"sources": sources, "setup_issues": setup_issues}))
            }
            "cloud.sources.list" => {
                Ok(json!({"sources": cloud_sources::configured(&self.config.data_dir).await?}))
            }
            "cloud.sources.connect" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Connect {
                    credential: cloud_sources::SourceCredential,
                }
                // Do not attach serde's input-dependent error to a loggable chain.
                let input: Connect =
                    serde_json::from_value(params.context("Missing Cloud source setup")?)
                        .map_err(|_| anyhow::anyhow!("Invalid Cloud source setup fields"))?;
                let orchestrator = self
                    .orchestrator
                    .as_deref()
                    .context("Installed app services unavailable")?;
                let identity =
                    cloud_sources::connect(&self.config.data_dir, orchestrator, input.credential)
                        .await?;
                Ok(json!({"source": identity}))
            }
            "cloud.sources.delete" => {
                let request = serde_json::from_value(params.context("Missing source item")?)
                    .map_err(|_| anyhow::anyhow!("Invalid source item"))?;
                let orchestrator = self
                    .orchestrator
                    .as_deref()
                    .context("Installed app services unavailable")?;
                cloud_sources::mutations::delete(&self.config.data_dir, orchestrator, request)
                    .await?;
                Ok(json!({"deleted": true}))
            }
            "cloud.sources.publish" => {
                use hyper::body::HttpBody;
                use tokio::io::AsyncWriteExt;
                let mut input = params.context("Missing Cloud sharing request")?;
                let request: cloud_sources::handles::StreamRequest = serde_json::from_value(
                    input
                        .get("source")
                        .cloned()
                        .context("Missing source item")?,
                )
                .map_err(|_| anyhow::anyhow!("Invalid source item"))?;
                let filename = validate_share_snapshot(&input, &request)?;
                let session = session_token.as_deref().context("Owner session required")?;
                ensure!(
                    self.session_store.validate(session).await,
                    "Owner session required"
                );
                let handle =
                    cloud_sources::prepare_stream(&self.config.data_dir, session, request).await?;
                let response = self
                    .open_cloud_stream(&handle, session, &hyper::HeaderMap::new())
                    .await;
                cloud_sources::handles::release(&self.config.data_dir, session, &handle).await?;
                let response = response?;
                ensure!(response.status().is_success(), "Source file unavailable");
                let expected = response
                    .headers()
                    .get(hyper::header::CONTENT_LENGTH)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<u64>().ok())
                    .context("Source file size unavailable")?;
                let root = self.config.data_dir.join("content/files");
                tokio::fs::create_dir_all(&root).await?;
                let root = tokio::fs::canonicalize(root).await?;
                let destination = root.join(&filename);
                let parent = destination.parent().context("Invalid shared destination")?;
                tokio::fs::create_dir_all(parent).await?;
                ensure!(
                    tokio::fs::canonicalize(parent).await?.starts_with(&root),
                    "Invalid shared destination"
                );
                // A private temporary file is dropped on cancellation/failure. Only
                // a fully transferred snapshot is renamed and explicitly published.
                let temporary = tempfile::NamedTempFile::new_in(parent)?;
                let mut output = tokio::fs::File::from_std(temporary.reopen()?);
                let mut body = response.into_body();
                let mut received = 0u64;
                while let Some(chunk) = body.data().await {
                    let chunk = chunk.context("Source file transfer failed")?;
                    received = received
                        .checked_add(chunk.len() as u64)
                        .context("Source file too large")?;
                    ensure!(received <= expected, "Source file size changed");
                    output.write_all(&chunk).await?;
                }
                ensure!(received == expected, "Source file transfer incomplete");
                output.sync_all().await?;
                drop(output);
                temporary
                    .persist(&destination)
                    .map_err(|_| anyhow::anyhow!("Unable to save shared snapshot"))?;
                input
                    .as_object_mut()
                    .context("Invalid sharing request")?
                    .remove("source");
                self.handle_content_publish(Some(input)).await
            }
            "cloud.sources.browse" => {
                let input: cloud_sources::BrowseRequest =
                    serde_json::from_value(params.context("Missing Cloud browse request")?)
                        .map_err(|_| anyhow::anyhow!("Invalid Cloud browse fields"))?;
                let orchestrator = self
                    .orchestrator
                    .as_deref()
                    .context("Installed app services unavailable")?;
                Ok(serde_json::to_value(
                    cloud_sources::browse(&self.config.data_dir, orchestrator, input).await?,
                )?)
            }
            "cloud.sources.release-stream" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Release {
                    handle: String,
                }
                let session = session_token.as_deref().context("Owner session required")?;
                ensure!(
                    self.session_store.validate(session).await,
                    "Owner session required"
                );
                let input: Release =
                    serde_json::from_value(params.context("Missing Cloud stream handle")?)
                        .map_err(|_| anyhow::anyhow!("Invalid Cloud stream handle"))?;
                cloud_sources::handles::release(&self.config.data_dir, session, &input.handle)
                    .await?;
                Ok(json!({"released":true}))
            }
            "cloud.sources.prepare-stream" => {
                let session = session_token.as_deref().context("Owner session required")?;
                ensure!(
                    self.session_store.validate(session).await,
                    "Owner session changed; retry after signing in"
                );
                let input: cloud_sources::handles::StreamRequest =
                    serde_json::from_value(params.context("Missing Cloud stream request")?)
                        .map_err(|_| anyhow::anyhow!("Invalid Cloud stream fields"))?;
                let handle =
                    cloud_sources::prepare_stream(&self.config.data_dir, session, input).await?;
                Ok(json!({"url":format!("/api/blob/cloud-source/{handle}")}))
            }
            "cloud.sources.disconnect" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Disconnect {
                    connection_id: String,
                }
                let input: Disconnect =
                    serde_json::from_value(params.context("Missing Cloud connection")?)
                        .map_err(|_| anyhow::anyhow!("Invalid Cloud disconnect fields"))?;
                cloud_sources::disconnect(&self.config.data_dir, &input.connection_id).await?;
                Ok(json!({"disconnected": true}))
            }
            _ => anyhow::bail!("Unknown Cloud source method"),
        }
    }
    pub(crate) async fn upload_cloud_source(
        &self,
        session: &str,
        request: cloud_sources::mutations::UploadRequest,
        length: u64,
        body: hyper::Body,
    ) -> Result<()> {
        ensure!(
            self.session_store.validate(session).await,
            "Owner session required"
        );
        let user = self
            .auth_manager
            .get_user()
            .await?
            .context("Owner required")?;
        ensure!(user.role == crate::auth::UserRole::Admin, "Owner required");
        let orchestrator = self
            .orchestrator
            .as_deref()
            .context("Installed app services unavailable")?;
        cloud_sources::mutations::upload(&self.config.data_dir, orchestrator, request, length, body)
            .await
    }
    pub(crate) async fn open_cloud_stream(
        &self,
        handle: &str,
        session: &str,
        headers: &hyper::HeaderMap,
    ) -> Result<hyper::Response<hyper::Body>> {
        ensure!(
            self.session_store.validate(session).await,
            "Owner session required"
        );
        let user = self
            .auth_manager
            .get_user()
            .await?
            .context("Cloud sources require a configured owner")?;
        ensure!(
            user.role == crate::auth::UserRole::Admin,
            "Cloud sources require owner access"
        );
        let orchestrator = self
            .orchestrator
            .as_deref()
            .context("Installed app services unavailable")?;
        cloud_sources::open_stream(
            &self.config.data_dir,
            orchestrator,
            session,
            handle,
            headers,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn cloud_source_routes_reach_their_handlers() {
        let (handler, _directory) = crate::api::rpc::tests_support::test_rpc_handler().await;
        handler
            .auth_manager
            .setup_user("fixture-password")
            .await
            .unwrap();
        for (method, expected) in [
            (
                "cloud.sources.discover",
                "Installed app services unavailable",
            ),
            ("cloud.sources.delete", "Missing source item"),
            ("cloud.sources.publish", "Missing Cloud sharing request"),
        ] {
            let error = handler.dispatch(method, None, &None).await.unwrap_err();
            assert_eq!(error.to_string(), expected, "{method}");
        }
    }

    #[test]
    fn private_sources_require_owner_session_csrf_and_dashboard_origin_and_never_use_shared_cache()
    {
        use crate::{api::rpc, auth::UserRole};
        for method in [
            "cloud.sources.discover",
            "cloud.sources.delete",
            "cloud.sources.publish",
            "cloud.sources.list",
            "cloud.sources.connect",
            "cloud.sources.browse",
            "cloud.sources.disconnect",
            "cloud.sources.prepare-stream",
            "cloud.sources.release-stream",
        ] {
            assert!(!rpc::UNAUTHENTICATED_METHODS.contains(&method));
            assert!(!rpc::csrf_exempt_method(method));
            assert!(!rpc::CACHEABLE_METHODS.contains(&method));
            assert!(!UserRole::Viewer.can_access(method));
            assert!(!UserRole::AppUser.can_access(method));
            assert!(UserRole::Admin.can_access(method));
        }
    }
}

// A revision gets its own snapshot path so updating a private source never
// replaces the bytes of a previously shared revision under an older policy.
fn validate_share_snapshot(
    input: &Value,
    request: &cloud_sources::handles::StreamRequest,
) -> Result<String> {
    ensure!(request.download, "Sharing requires the original file");
    let filename = input
        .get("filename")
        .and_then(Value::as_str)
        .context("Missing shared filename")?;
    super::cloud_source_snapshot::validate_filename(
        filename,
        &request.connection_id,
        &request.upstream_id,
        &request.revision,
    )?;
    ensure!(
        input.get("access").is_some() && input.get("availability").is_some(),
        "A complete sharing policy is required"
    );
    super::content::parse_content_access(input)?;
    super::content::parse_content_availability(input, "nobody")?;
    Ok(filename.to_owned())
}
