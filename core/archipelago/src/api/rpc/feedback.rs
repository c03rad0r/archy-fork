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
        let draft =
            crate::feedback::collect(&self.config.data_dir, request.description, &author).await?;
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
