use super::package::validate_app_id;
use super::RpcHandler;
use anyhow::Result;

impl RpcHandler {
    pub(super) async fn handle_security_rotate_app_admin(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.ok_or_else(|| anyhow::anyhow!("Missing params"))?;
        let app = params
            .get("app_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing app_id"))?;
        anyhow::ensure!(
            crate::container::app_admin::supported(app),
            "Invalid managed administrator app"
        );
        let username = params
            .get("username")
            .and_then(|v| v.as_str())
            .unwrap_or("admin");
        let current = params
            .get("app_password")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        // Existing apps only; this endpoint never installs, starts, stops,
        // removes or recreates a container and never changes desired state.
        let _queue = crate::app_ops::command_queue(app).lock_owned().await;
        let _lifecycle = crate::container::update_transaction::Guard::acquire_waiting(
            &self.config.data_dir,
            std::time::Duration::from_secs(10),
        )
        .await?;
        anyhow::ensure!(
            self.config.runtime_data_dir().join(app).is_dir(),
            "Not found: installed app data; no application was started"
        );
        let default_port = if app == "photoprism" { 2342 } else { 3000 };
        let port = self
            .port_allocator
            .lock()
            .await
            .get(app)
            .map(|(host, _)| host)
            .unwrap_or(default_port);
        let native = crate::container::app_admin::HttpAdmin::new(app, port)?;
        crate::container::app_admin::rotate(
            &self.config.data_dir.join("secrets"),
            app,
            username,
            current,
            &native,
        )
        .await?;
        Ok(serde_json::json!({"app_id":app,"username":username,"verified":true}))
    }

    pub(super) async fn handle_security_rotate_secrets(
        &self,
        params: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        let app_id = params
            .get("app_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing app_id"))?;
        validate_app_id(app_id)?;

        let mgr = self.open_secrets_manager().await?;

        let secret_ids = mgr.list_secrets(app_id).await?;
        let mut rotated = Vec::new();

        for secret_id in &secret_ids {
            mgr.rotate_secret(app_id, secret_id).await?;
            rotated.push(secret_id.clone());
        }

        Ok(serde_json::json!({
            "app_id": app_id,
            "rotated_count": rotated.len(),
            "rotated_ids": rotated,
        }))
    }

    pub(super) async fn handle_security_list_expiring(
        &self,
        params: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        let max_age_days = params
            .get("max_age_days")
            .and_then(|v| v.as_i64())
            .unwrap_or(90);

        let mgr = self.open_secrets_manager().await?;

        let expiring = mgr.list_expiring(max_age_days).await?;

        Ok(serde_json::json!({
            "max_age_days": max_age_days,
            "expiring_count": expiring.len(),
            "secrets": expiring,
        }))
    }

    /// Retain the old derivation solely to authenticate an existing v1 store.
    /// The protected store creates and persists an independent random v2 key.
    async fn open_secrets_manager(&self) -> Result<archipelago_security::SecretsManager> {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(b"archipelago-secrets-v1-");
        hasher.update(self.config.data_dir.to_string_lossy().as_bytes());
        let legacy_key = hasher.finalize().to_vec();
        let secrets_dir = self.config.data_dir.join("secrets");
        tokio::task::spawn_blocking(move || {
            archipelago_security::SecretsManager::open_protected(secrets_dir, legacy_key)
        })
        .await?
    }
}
