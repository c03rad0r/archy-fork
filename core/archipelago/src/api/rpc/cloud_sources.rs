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
    #[test]
    fn private_sources_require_owner_session_csrf_and_dashboard_origin_and_never_use_shared_cache()
    {
        use crate::{api::rpc, auth::UserRole};
        for method in [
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
