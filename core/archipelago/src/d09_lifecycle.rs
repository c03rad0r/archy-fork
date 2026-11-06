//! Fixed client for the separately owned D09 lifecycle service.
//!
//! The privileged owner is intentionally outside this process and survives a
//! replacement or stop of `archipelago.service`.  This module never accepts a
//! caller-selected executable/socket and never reads its protected journal.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::MetadataExt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One invocation lifetime, including the blocking queue and pre-submit work.
/// Cancellation and dispatch share a lock: cancellation observed before send
/// cannot subsequently dispatch. Cancellation after send never erases evidence.
#[derive(Clone)]
pub(crate) struct Invocation {
    pub(crate) deadline: Instant,
    cancelled: Arc<Mutex<bool>>,
}

impl Invocation {
    pub(crate) fn new(operation: &str) -> Self {
        let seconds = if matches!(operation, "activate-admitted" | "prepare") {
            15
        } else {
            3
        };
        Self {
            deadline: Instant::now() + Duration::from_secs(seconds),
            cancelled: Arc::new(Mutex::new(false)),
        }
    }

    pub(crate) fn check(&self) -> Result<()> {
        self.dispatch(|| Ok(()))
    }

    pub(crate) fn dispatch<T>(&self, action: impl FnOnce() -> Result<T>) -> Result<T> {
        let cancelled = self
            .cancelled
            .lock()
            .map_err(|_| anyhow::anyhow!("D09 cancellation state poisoned"))?;
        anyhow::ensure!(!*cancelled, "D09 invocation cancelled");
        anyhow::ensure!(Instant::now() < self.deadline, "D09 invocation deadline");
        action()
    }

    fn cancel(&self) {
        // A poisoned state must never authorize another dispatch.
        *self.cancelled.lock().unwrap_or_else(|e| e.into_inner()) = true;
    }
}

struct CancelOnDrop(Invocation);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

pub(crate) async fn run_scoped<T, F>(invocation: Invocation, work: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce(Invocation) -> Result<T> + Send + 'static,
{
    let _cancel = CancelOnDrop(invocation.clone());
    let deadline = invocation.deadline;
    let worker = tokio::task::spawn_blocking(move || {
        invocation.check()?; // queued workers never acquire a fresh budget
        work(invocation)
    });
    tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), worker)
        .await
        .context("D09 invocation deadline")??
}

async fn run(operation: &str, extra: &[&str]) -> Result<Status> {
    let invocation = Invocation::new(operation); // BEFORE copying/queueing work
    let operation = operation.to_owned();
    let extra: Vec<String> = extra.iter().map(|s| (*s).to_owned()).collect();
    run_scoped(invocation, move |invocation| {
        let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
        crate::d09_transport::invoke_scoped(&operation, &extra, &invocation)?.validate()
    })
    .await
}

const CLIENT: &str = "/usr/libexec/archipelago-d09ctl";
const MAX_RESPONSE: usize = 64 * 1024;

/// Fresh authenticated owner projection, never the manager's view of dpkg files.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OsUpdateStatus {
    pub version: u32,
    pub supported: bool,
    pub plan_sha256: Option<String>,
    pub phase: String,
    pub installed_os: Option<String>,
    pub installed_kernel: Option<String>,
    pub running_kernel: Option<String>,
    pub reboot_required: Option<bool>,
    pub post_boot_verified: bool,
}

impl OsUpdateStatus {
    pub(crate) fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            self.version == 1
                && matches!(
                    self.phase.as_str(),
                    "NO_OS_TRANSACTION"
                        | "PREPARE"
                        | "DOWNLOAD"
                        | "VERIFIED"
                        | "APPLY_INTENT"
                        | "VERIFY"
                        | "REBOOT_REQUIRED"
                        | "POSTBOOT_CONFIRMED"
                        | "RECONCILIATION_REQUIRED"
                        | "UNKNOWN"
                ),
            "unsupported OS status"
        );
        for text in [
            &self.installed_os,
            &self.installed_kernel,
            &self.running_kernel,
        ]
        .into_iter()
        .flatten()
        {
            anyhow::ensure!(
                !text.is_empty()
                    && text.len() <= 128
                    && text.bytes().all(|b| (32..=126).contains(&b)),
                "invalid OS observation"
            );
        }
        if let Some(hash) = &self.plan_sha256 {
            anyhow::ensure!(
                hash.len() == 64
                    && hash
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "invalid OS plan digest"
            );
        }
        let confirmed = self.phase == "POSTBOOT_CONFIRMED";
        anyhow::ensure!(
            self.post_boot_verified == confirmed,
            "OS postboot disposition"
        );
        anyhow::ensure!(
            !confirmed
                || (self.reboot_required == Some(false)
                    && self.installed_kernel.is_some()
                    && self.installed_kernel == self.running_kernel),
            "OS kernel not confirmed"
        );
        anyhow::ensure!(
            self.phase != "REBOOT_REQUIRED" || self.reboot_required == Some(true),
            "OS reboot disposition"
        );
        anyhow::ensure!(
            matches!(self.phase.as_str(), "NO_OS_TRANSACTION" | "UNKNOWN")
                || (self.supported && self.plan_sha256.is_some()),
            "OS plan/capability missing"
        );
        Ok(())
    }

    pub fn require_plan(&self, digest: &str) -> Result<()> {
        self.validate()?;
        anyhow::ensure!(!matches!(self.phase.as_str(), "UNKNOWN" | "RECONCILIATION_REQUIRED" | "APPLY_INTENT" | "VERIFY"),
            "OS transaction requires administrator reconciliation; do not repeat dpkg or assume application rollback restores Debian packages");
        anyhow::ensure!(self.supported, "OS updater upgrade required: ask the administrator to provision the protected OS updater");
        anyhow::ensure!(self.plan_sha256.as_deref() == Some(digest), "OS plan is not admitted: ask the administrator to admit this exact signed release and maintenance operation");
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    #[serde(default)]
    pub os_update: Option<OsUpdateStatus>,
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
    pub selected_release_digest: String,
    pub config_action: String,
    pub staging_generation: Option<String>,
}

impl Status {
    fn validate(self) -> Result<Self> {
        if let Some(os) = &self.os_update {
            os.validate()?;
        }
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
                self.staging_generation
                    .as_deref()
                    .is_some_and(|v| v.len() == 32
                        && v.bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                        && v.bytes().any(|b| b != b'0')),
                "missing D09 staging generation"
            );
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
            &self.selected_release_digest,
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
            anyhow::ensure!(
                matches!(self.config_action.as_str(), "APPLY" | "RESTORE"),
                "missing completed disposition"
            );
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

    pub fn os_json(&self) -> serde_json::Value {
        self.os_update.as_ref().map(|os| serde_json::to_value(os).expect("OS projection"))
            .unwrap_or_else(|| serde_json::json!({"version":1,"supported":false,"phase":"UNSUPPORTED",
                "plan_sha256":null,"installed_os":null,"installed_kernel":null,"running_kernel":null,
                "reboot_required":null,"post_boot_verified":false}))
    }
}

async fn invoke(operation: &str, extra: &[&str]) -> Result<Status> {
    if crate::d09_transport::installed() {
        return run(operation, extra).await;
    }
    anyhow::ensure!(
        !crate::host_access::installed(),
        "protected D09 descriptor required; no exec fallback"
    );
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

/// Activate only the immutable candidate already appointed by the independent
/// root owner. This cannot select/download/install a release or create a grant.
pub async fn activate_admitted() -> Result<Status> {
    anyhow::ensure!(
        crate::d09_transport::installed(),
        "protected D09 descriptor required"
    );
    run("activate-admitted", &[]).await
}

pub async fn prepare_apply(selected_release: &str, staging_generation: &str) -> Result<Status> {
    let status = invoke(
        "prepare",
        &[
            "--selected-release",
            selected_release,
            "--staging-generation",
            staging_generation,
        ],
    )
    .await?;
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

    fn os_status(phase: &str) -> OsUpdateStatus {
        OsUpdateStatus {
            version: 1,
            supported: true,
            plan_sha256: Some("a".repeat(64)),
            phase: phase.into(),
            installed_os: Some("Debian trixie".into()),
            installed_kernel: Some("6.12-new".into()),
            running_kernel: Some("6.12-old".into()),
            reboot_required: Some(true),
            post_boot_verified: false,
        }
    }

    #[test]
    fn os_completion_requires_distinct_postboot_observation() {
        let mut os = os_status("REBOOT_REQUIRED");
        assert!(os.validate().is_ok());
        os.phase = "POSTBOOT_CONFIRMED".into();
        assert!(os.validate().is_err());
        os.post_boot_verified = true;
        os.reboot_required = Some(false);
        assert!(os.validate().is_err());
        os.running_kernel = os.installed_kernel.clone();
        assert!(os.validate().is_ok());
        os.phase = "COMPLETE".into();
        assert!(os.validate().is_err());
    }

    #[test]
    fn os_apply_refuses_legacy_mismatched_and_uncertain_owner() {
        let mut os = os_status("VERIFIED");
        assert!(os.require_plan(&"a".repeat(64)).is_ok());
        assert!(os.require_plan(&"b".repeat(64)).is_err());
        for phase in [
            "UNKNOWN",
            "RECONCILIATION_REQUIRED",
            "APPLY_INTENT",
            "VERIFY",
        ] {
            os.phase = phase.into();
            assert!(os.require_plan(&"a".repeat(64)).is_err());
        }
        os.phase = "NO_OS_TRANSACTION".into();
        os.supported = false;
        assert!(os.require_plan(&"a".repeat(64)).is_err());
        os.phase = "UNKNOWN".into();
        let error = os.require_plan(&"a".repeat(64)).unwrap_err();
        assert!(error.to_string().contains("reconciliation"));
    }

    #[test]
    fn strict_status_rejects_unknown_fields() {
        let value = br#"{"schema_version":1,"state":"UNKNOWN","reason":"x","transaction_id":null,"target_binding_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","composition_digest":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","receipt_digest":null,"sequence":0,"service_invocation_id":null,"observed_at":null,"extra":true}"#;
        assert!(serde_json::from_slice::<Status>(value).is_err());
    }

    #[test]
    fn completion_is_narrow() {
        let base = Status {
            os_update: None,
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
            selected_release_digest: "f".repeat(64),
            config_action: "NONE".into(),
            staging_generation: None,
        };
        assert!(!base.recovery_complete());
        let mut completed = base;
        completed.state = "CONFIG_RESTORED_AWAITING_AUTHORIZED_INVOCATION".into();
        assert!(!completed.recovery_complete());
        completed.state = "NARROW_ACTIVATION_OBSERVED".into();
        assert!(completed.recovery_complete());
    }
}
