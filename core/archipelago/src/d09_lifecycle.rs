//! Fixed client for the separately owned D09 lifecycle service.
//!
//! The privileged owner is intentionally outside this process and survives a
//! replacement or stop of `archipelago.service`.  This module never accepts a
//! caller-selected executable/socket and never reads its protected journal.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::MetadataExt;
use std::time::Duration;

const CLIENT: &str = "/usr/libexec/archipelago-d09ctl";
const MAX_RESPONSE: usize = 64 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub schema_version: u32,
    pub state: String,
    pub reason: String,
    pub transaction_id: Option<String>,
    pub target_binding_digest: String,
    pub composition_digest: String,
    pub receipt_digest: Option<String>,
    pub sequence: u64,
    pub service_invocation_id: Option<String>,
    pub observed_at: Option<String>,
    pub receiving_backend_sha256: String,
    pub paired_frontend_sha256: String,
}

impl Status {
    fn validate(self) -> Result<Self> {
        anyhow::ensure!(self.schema_version == 1, "unsupported D09 schema");
        anyhow::ensure!(
            self.target_binding_digest.len() == 64,
            "invalid D09 target binding"
        );
        anyhow::ensure!(
            self.composition_digest.len() == 64,
            "invalid D09 composition binding"
        );
        anyhow::ensure!(
            matches!(
                self.state.as_str(),
                "NO_D09_TRANSACTION"
                    | "PREPARED"
                    | "CONFIG_COMMITTED"
                    | "CONFIG_RESTORED_AWAITING_AUTHORIZED_INVOCATION"
                    | "NARROW_ACTIVATION_OBSERVED"
                    | "PENDING"
                    | "UNKNOWN"
                    | "CONFLICT"
                    | "READMISSION_REQUIRED"
            ),
            "unknown D09 lifecycle state"
        );
        if self.state != "NO_D09_TRANSACTION" && self.state != "UNKNOWN" {
            anyhow::ensure!(
                self.transaction_id
                    .as_deref()
                    .is_some_and(|v| !v.is_empty()),
                "missing D09 transaction"
            );
            anyhow::ensure!(
                self.receipt_digest
                    .as_deref()
                    .is_some_and(|v| v.len() == 64),
                "missing D09 receipt"
            );
        }
        for value in [
            &self.target_binding_digest,
            &self.composition_digest,
            &self.receiving_backend_sha256,
            &self.paired_frontend_sha256,
        ] {
            anyhow::ensure!(
                value.len() == 64
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "invalid D09 digest"
            );
        }
        if self.state == "NARROW_ACTIVATION_OBSERVED" {
            let invocation =
                std::env::var("INVOCATION_ID").context("missing current invocation")?;
            anyhow::ensure!(
                self.service_invocation_id.as_deref() == Some(invocation.as_str())
                    && self.observed_at.is_some(),
                "stale D09 readiness"
            );
        }
        Ok(self)
    }

    pub fn recovery_complete(&self) -> bool {
        self.state == "NARROW_ACTIVATION_OBSERVED"
    }

    pub fn sanitized_json(&self) -> serde_json::Value {
        serde_json::json!({
            "schema_version": self.schema_version,
            "state": self.state,
            "reason": self.reason,
            "transaction_id": self.transaction_id,
            "receiving_backend_sha256": self.receiving_backend_sha256,
            "paired_frontend_sha256": self.paired_frontend_sha256,
            "service_invocation_id": self.service_invocation_id,
            "observed_at": self.observed_at,
        })
    }
}

async fn invoke(operation: &str, extra: &[&str]) -> Result<Status> {
    // Pin the fixed child and all ancestry before executing it. The installed
    // Python client verifies the live socket peer, challenge and accepted wire.
    for path in std::path::Path::new(CLIENT).ancestors() {
        let metadata = std::fs::symlink_metadata(path)?;
        anyhow::ensure!(
            !metadata.file_type().is_symlink()
                && metadata.uid() == 0
                && metadata.mode() & 0o022 == 0,
            "unprotected D09 client ancestry"
        );
    }
    let mut command = tokio::process::Command::new(CLIENT);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C");
    if let Ok(invocation) = std::env::var("INVOCATION_ID") {
        command.env("INVOCATION_ID", invocation);
    }
    command.kill_on_drop(true);
    command.arg(operation);
    command.args(extra);
    let output = tokio::time::timeout(Duration::from_secs(5), command.output())
        .await
        .context("D09 lifecycle client timed out")?
        .context("spawn fixed D09 lifecycle client")?;
    anyhow::ensure!(
        output.status.success(),
        "D09 lifecycle {} refused",
        operation
    );
    anyhow::ensure!(
        output.stdout.len() <= MAX_RESPONSE,
        "oversized D09 response"
    );
    anyhow::ensure!(
        output.stderr.len() <= MAX_RESPONSE,
        "oversized D09 diagnostic"
    );
    let status: Status = serde_json::from_slice(&output.stdout).context("parse D09 response")?;
    status.validate()
}

pub async fn inspect() -> Result<Status> {
    invoke("inspect", &[]).await
}

pub async fn prepare_apply() -> Result<Status> {
    let status = invoke("prepare", &[]).await?;
    anyhow::ensure!(
        matches!(
            status.state.as_str(),
            "PENDING" | "NARROW_ACTIVATION_OBSERVED"
        ),
        "D09 lifecycle not prepared: {}",
        status.state
    );
    Ok(status)
}

pub async fn recover(reason: &str) -> Result<Status> {
    anyhow::ensure!(
        matches!(reason, "automatic" | "manual" | "guard"),
        "invalid D09 recovery route"
    );
    let status = invoke("recover", &["--reason", reason]).await?;
    anyhow::ensure!(
        matches!(
            status.state.as_str(),
            "PENDING" | "NARROW_ACTIVATION_OBSERVED"
        ),
        "D09 recovery not admitted: {}",
        status.state
    );
    Ok(status)
}

pub async fn observe_current_invocation() -> Result<Status> {
    // The managed process cannot attest its own installed acceptance. Only the
    // independent observer's protected receipt can advance COMPLETE.
    inspect().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_status_rejects_unknown_fields() {
        let value = br#"{"schema_version":1,"state":"UNKNOWN","reason":"x","transaction_id":null,"target_binding_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","composition_digest":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","receipt_digest":null,"sequence":0,"service_invocation_id":null,"observed_at":null,"extra":true}"#;
        assert!(serde_json::from_slice::<Status>(value).is_err());
    }

    #[test]
    fn completion_is_narrow() {
        let base = Status {
            schema_version: 1,
            state: "PENDING".into(),
            reason: "TEST".into(),
            transaction_id: Some("t".into()),
            target_binding_digest: "a".repeat(64),
            composition_digest: "b".repeat(64),
            receipt_digest: Some("c".repeat(64)),
            sequence: 1,
            service_invocation_id: None,
            observed_at: None,
            receiving_backend_sha256: "d".repeat(64),
            paired_frontend_sha256: "e".repeat(64),
        };
        assert!(!base.recovery_complete());
        let mut completed = base;
        completed.state = "CONFIG_RESTORED_AWAITING_AUTHORIZED_INVOCATION".into();
        assert!(!completed.recovery_complete());
        completed.state = "NARROW_ACTIVATION_OBSERVED".into();
        assert!(completed.recovery_complete());
    }
}
