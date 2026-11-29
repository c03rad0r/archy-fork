//! Authentication boundary for public application-only releases.
//!
//! This is distinct from a target's protected OS transaction. Cached UI state
//! and its `manifest_signed` boolean never authorize legacy file replacement.

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use super::UpdateManifest;

const SNAPSHOTS: &str = "/var/lib/archipelago-public-updates";
const MAX_DOCUMENT: u64 = 65536;
static MANAGED_RUNTIME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn managed_runtime() -> bool {
    MANAGED_RUNTIME.load(std::sync::atomic::Ordering::Acquire)
}

/// A root-owned transaction record binds startup to the executing inode. The
/// manager must not race its independent owner by promoting runtime/config files
/// or starting host repair/package jobs during this managed generation.
pub(crate) fn initialize_runtime() -> Result<()> {
    use sha2::{Digest, Sha256};
    let path = Path::new("/etc/archipelago/public-update-runtime.json");
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
        Ok(_) => {}
    }
    ensure!(
        selected_runtime_mode()? == RuntimeMode::Legacy,
        "public runtime record conflicts with protected installation"
    );
    for directory in path.parent().unwrap().ancestors() {
        let meta = std::fs::symlink_metadata(directory)?;
        ensure!(
            meta.is_dir()
                && !meta.file_type().is_symlink()
                && meta.uid() == 0
                && meta.mode() & 0o022 == 0,
            "public runtime record ancestry is mutable"
        );
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.uid() == 0 && meta.mode() & 0o022 == 0 && meta.len() <= MAX_DOCUMENT,
        "invalid public runtime record custody"
    );
    let record: Value = serde_json::from_reader(file.take(MAX_DOCUMENT + 1))?;
    ensure!(
        record.get("schema").and_then(Value::as_u64) == Some(1)
            && record.get("version").and_then(Value::as_str) == Some(env!("CARGO_PKG_VERSION")),
        "public runtime record version differs from the executing release"
    );
    let mut executable = std::fs::File::open("/proc/self/exe")?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let count = executable.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    ensure!(
        record.get("backend_sha256").and_then(Value::as_str)
            == Some(hex::encode(digest.finalize()).as_str()),
        "public runtime record does not bind the executing inode"
    );
    MANAGED_RUNTIME.store(true, std::sync::atomic::Ordering::Release);
    Ok(())
}

/// The first invocation after an old updater's pair swap must hand off before
/// runtime promotion or application reconciliation can change the old baseline.
pub(crate) async fn admit_legacy_startup(data_dir: &Path) -> Result<bool> {
    if data_dir != Path::new("/var/lib/archipelago")
        || managed_runtime()
        || selected_runtime_mode()? != RuntimeMode::Legacy
    {
        return Ok(false);
    }
    let path = data_dir.join("update-pending-verify.json");
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
        Ok(_) => {}
    }
    let raw = read_document(&path, false)?;
    let marker: Value = serde_json::from_slice(&raw)?;
    // A stale marker from another release is retained as evidence. It is not
    // authority to migrate, downgrade or restore an arbitrary backup.
    if marker.get("new_version").and_then(Value::as_str) != Some(env!("CARGO_PKG_VERSION")) {
        return Ok(false);
    }
    let command = [
        "/usr/local/bin/archipelago",
        "public-update-owner-v1",
        "adopt",
    ];
    let handoff = super::host_sudo_output_with_input(&command, b"");
    tokio::pin!(handoff);
    let deadline = tokio::time::sleep(std::time::Duration::from_secs(900));
    tokio::pin!(deadline);
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(20));
    let result = loop {
        tokio::select! {
            result = &mut handoff => break result?,
            _ = &mut deadline => anyhow::bail!("public upgrade handoff exceeded its startup deadline"),
            _ = interval.tick() => {
                // Extend Type=notify startup without claiming a ready API.
                let _ = sd_notify::notify(false, &[sd_notify::NotifyState::ExtendTimeoutUsec(120_000_000)]);
            }
        }
    };
    ensure!(
        result.status.success(),
        "public upgrade handoff refused; original data and recovery evidence retained"
    );
    Ok(true)
}

pub(super) async fn activate(prepared: &Path) -> Result<()> {
    ensure!(
        selected_runtime_mode()? == RuntimeMode::Legacy,
        "protected owner appeared before activation"
    );
    ensure!(
        prepared.parent() == Some(Path::new(SNAPSHOTS)),
        "unexpected prepared root"
    );
    let identity = prepared
        .file_name()
        .and_then(|s| s.to_str())
        .context("invalid prepared identity")?;
    if accepted_release(&read_owner_status().await?, identity)? {
        return Ok(());
    }
    let result = super::host_sudo_output_with_input(
        &[
            "/usr/local/bin/archipelago",
            "public-update-owner-v1",
            "submit",
            identity,
        ],
        b"",
    )
    .await;
    acknowledge_submission(result, identity, read_owner_status()).await
}

// No mutation or replay on a missing response. The fallback is the typed,
// read-only owner operation and may only acknowledge its current exact release.
async fn acknowledge_submission(
    result: Result<std::process::Output>,
    identity: &str,
    observed: impl std::future::Future<Output = Result<Value>>,
) -> Result<()> {
    let mut storage_refused = false;
    if let Ok(output) = result {
        let receipt = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
        if output.status.success() {
            if accepted_release(&receipt, identity)? {
                return Ok(());
            }
        } else {
            storage_refused = receipt
                == json!({"schema": 1, "release": identity, "refusal": "recovery-storage-limit"});
        }
    }
    if !accepted_release(&observed.await?, identity)? {
        ensure!(
            !storage_refused,
            "Installation stopped before any changes. The OTA recovery storage limit was reached. Ask the node administrator to review archived updates. The verified download is still staged."
        );
        anyhow::bail!(
            "Update submission was not acknowledged by the owner for the selected release"
        );
    }
    Ok(())
}

pub(super) async fn request_recovery() -> Result<()> {
    let output = super::host_sudo_output_with_input(
        &[
            "/usr/local/bin/archipelago",
            "public-update-owner-v1",
            "request-recovery",
        ],
        b"",
    )
    .await?;
    ensure!(
        output.status.success(),
        "independent public pair recovery request refused"
    );
    Ok(())
}

pub(super) async fn status(data_dir: &Path) -> Result<super::UpdateState> {
    status_from_owner(data_dir, read_owner_status().await?).await
}

pub(super) async fn read_owner_status() -> Result<Value> {
    // The journal parent can be root-only. Even stat(current) from the
    // manager fails there. Ask the fixed privileged owner, which returns
    // JSON null before the first transaction and refuses corrupt custody.
    // Never widen journal permissions to make an unprivileged probe work.
    ensure!(
        !crate::host_access::installed(),
        "protected manager requires a typed host operation"
    );
    #[cfg(test)]
    ensure!(
        std::env::var("ARCHY_TEST_ISOLATED").as_deref() == Ok("1"),
        "Host-operation tests require scripts/test-backend-isolated.sh"
    );
    let output = owner_status_command().output().await?;
    ensure!(
        output.stdout.len() <= MAX_DOCUMENT as usize
            && output.stderr.len() <= MAX_DOCUMENT as usize,
        "oversized public owner status response"
    );
    decode_owner_status(output.status.success(), &output.stdout)
}

fn transaction_projection(owner: &Value) -> Option<Value> {
    let id = owner["id"].as_str()?;
    let release = owner["release"].as_str()?;
    let version = owner["new_version"].as_str()?;
    let phase = owner["phase"].as_str()?;
    if owner["schema"] != 1
        || !super::lower_hex(id, 32)
        || !super::lower_hex(release, 64)
        || version.is_empty()
        || version.len() > 128
        || !matches!(
            phase,
            "queued"
                | "preparing"
                | "prepared"
                | "installing"
                | "verifying"
                | "committed"
                | "recovering"
                | "recovery-requested"
                | "restored-pending-start"
                | "restored"
                | "aborted"
        )
    {
        return None;
    }
    let phase = if owner.get("failure").is_some_and(|v| !v.is_null())
        && !matches!(phase, "restored" | "aborted")
    {
        "recovering"
    } else {
        phase
    };
    Some(json!({"id":id,"release_identity":release,"phase":phase,"version":version}))
}

pub(super) fn accepted_release(owner: &Value, identity: &str) -> Result<bool> {
    if owner.get("release").and_then(Value::as_str) != Some(identity) {
        return Ok(false);
    }
    let tx = transaction_projection(owner)
        .context("Update owner returned a malformed matching transaction")?;
    ensure!(matches!(tx["phase"].as_str(),
        Some("queued" | "preparing" | "prepared" | "installing" | "verifying" | "committed")),
        "Update owner reports recovery for the selected transaction; review its state before retrying");
    Ok(true)
}

// Read-only status needs root custody access, not a new host mount namespace.
// Match the installed finite sudoers entry; generic systemd-run is deliberately
// not authorized for the network-facing service account.
fn owner_status_command() -> tokio::process::Command {
    let mut command = tokio::process::Command::new("/usr/bin/sudo");
    command.args([
        "-n",
        "--",
        "/usr/local/bin/archipelago",
        "public-update-owner-v1",
        "status",
    ]);
    command
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    command
}

fn decode_owner_status(success: bool, raw: &[u8]) -> Result<Value> {
    ensure!(success, "public update owner status unavailable");
    let owner: Value = serde_json::from_slice(raw)?;
    ensure!(
        owner.is_null()
            || (owner.get("schema").and_then(Value::as_u64) == Some(1)
                && owner.get("phase").and_then(Value::as_str).is_some()),
        "invalid public update owner status"
    );
    Ok(owner)
}

fn prerequisite_projection(owner: &Value) -> Result<Option<Value>> {
    if owner.is_null() {
        return Ok(None);
    }
    let value = owner
        .get("runtime_prerequisites")
        .context("public owner omitted runtime prerequisite status")?;
    let required = value
        .get("required")
        .and_then(Value::as_bool)
        .context("invalid runtime prerequisite requirement")?;
    let phase = value
        .get("phase")
        .and_then(Value::as_str)
        .context("invalid runtime prerequisite phase")?;
    ensure!(
        matches!(
            phase,
            "not-required"
                | "pending"
                | "applying"
                | "complete"
                | "blocked"
                | "reconciliation-required"
        ),
        "unknown runtime prerequisite phase"
    );
    ensure!(
        required == (phase != "not-required"),
        "inconsistent runtime prerequisite requirement"
    );
    if required {
        ensure!(
            value.get("transaction").unwrap_or(&Value::Null)
                == owner.get("id").unwrap_or(&Value::Null),
            "runtime prerequisite transaction mismatch"
        );
        ensure!(
            phase == "blocked" || owner.get("id").and_then(Value::as_str).is_some(),
            "runtime prerequisite transaction missing"
        );
    }
    // Expose only fixed vocabulary; journal error text and package details are
    // protected diagnostic evidence, not arbitrary UI content.
    Ok(Some(
        json!({"required": required, "phase": phase, "transaction": owner.get("id")}),
    ))
}

async fn status_from_owner(data_dir: &Path, owner: Value) -> Result<super::UpdateState> {
    use sha2::{Digest, Sha256};
    let lock = super::UPDATE_OP_LOCK.try_lock().ok();
    let mut state = if lock.is_some() {
        super::load_state(data_dir).await?
    } else {
        match tokio::fs::read(data_dir.join(super::UPDATE_STATE_FILE)).await {
            Ok(raw) => serde_json::from_slice(&raw)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                super::UpdateState::default()
            }
            Err(error) => return Err(error.into()),
        }
    };
    // A downloaded application pair does not establish that its native runtime
    // requirements were applied. Refresh this even while a download holds the lock.
    state.application_transaction = transaction_projection(&owner);
    state.runtime_prerequisites = prerequisite_projection(&owner)?;
    let prerequisites_pending = state
        .runtime_prerequisites
        .as_ref()
        .is_some_and(|value| value["required"] == true && value["phase"] != "complete");
    if let Some(phase) = owner.get("phase").and_then(Value::as_str) {
        let terminal = matches!(phase, "committed" | "restored" | "aborted");
        state.rollback_available = phase == "committed";
        if !terminal || prerequisites_pending {
            state.update_in_progress = true;
        } else if let Some(marker) =
            super::completed_staging_generation(&data_dir.join("update-staging")).await
        {
            let selected = hex::encode(Sha256::digest(marker.release_identity.as_bytes()));
            if owner.get("release").and_then(Value::as_str) == Some(selected.as_str()) {
                state.update_in_progress = false;
                if phase == "committed"
                    && state.available_update.as_ref().is_some_and(|manifest| {
                        super::d09_release_identity(manifest).ok().as_deref()
                            == Some(marker.release_identity.as_str())
                    })
                {
                    state.available_update = None;
                }
            }
        }
        if lock.is_some() {
            super::save_state(data_dir, &state).await?;
        }
    }
    Ok(state)
}

fn read_document(path: &Path, root_owned: bool) -> Result<Vec<u8>> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_DOCUMENT,
        "invalid signed manifest file"
    );
    if root_owned {
        ensure!(
            metadata.uid() == 0 && metadata.mode() & 0o222 == 0,
            "mutable prepared manifest"
        );
    }
    let mut raw = Vec::new();
    file.take(MAX_DOCUMENT + 1).read_to_end(&mut raw)?;
    ensure!(
        raw.len() <= MAX_DOCUMENT as usize,
        "signed manifest grew while reading"
    );
    Ok(raw)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Prepared {
    version: u32,
    path: PathBuf,
    manifest_sha256: String,
}

/// Request a root-owned immutable copy, then independently re-check its exact
/// signed identity. The caller must already hold the update-operation lock.
pub(super) async fn prepare(data_dir: &Path, selected: &UpdateManifest) -> Result<PathBuf> {
    use sha2::{Digest, Sha256};
    ensure!(
        selected_runtime_mode()? == RuntimeMode::Legacy,
        "legacy preparation is not a protected-owner fallback"
    );
    ensure!(
        data_dir == Path::new("/var/lib/archipelago"),
        "public legacy preparation requires the installed data root"
    );
    let raw = read_document(&data_dir.join(super::SIGNED_MANIFEST_FILE), false)
        .context("signed release document missing; check for updates again")?;
    verify(
        serde_json::from_slice(&raw)?,
        selected,
        env!("CARGO_PKG_VERSION"),
    )?;
    let output = super::host_sudo_output_with_input(
        &["/usr/local/bin/archipelago", "public-update-prepare-v1"],
        &raw,
    )
    .await?;
    ensure!(
        output.status.success(),
        "root application-update preparation refused"
    );
    let prepared: Prepared = serde_json::from_slice(&output.stdout)?;
    let identity = super::d09_release_identity(selected)?;
    let expected = Path::new(SNAPSHOTS).join(hex::encode(Sha256::digest(identity.as_bytes())));
    ensure!(
        prepared.version == 1 && prepared.path == expected,
        "prepared snapshot identity mismatch"
    );
    for path in prepared.path.ancestors() {
        let metadata = std::fs::symlink_metadata(path)?;
        ensure!(
            metadata.is_dir()
                && !metadata.file_type().is_symlink()
                && metadata.uid() == 0
                && metadata.mode() & 0o022 == 0,
            "unprotected prepared snapshot ancestry"
        );
    }
    let frozen = read_document(&prepared.path.join("signed-manifest.json"), true)?;
    ensure!(
        hex::encode(Sha256::digest(&frozen)) == prepared.manifest_sha256,
        "prepared manifest digest mismatch"
    );
    verify(
        serde_json::from_slice(&frozen)?,
        selected,
        env!("CARGO_PKG_VERSION"),
    )?;
    for component in &selected.components {
        let metadata = std::fs::symlink_metadata(prepared.path.join(&component.name))?;
        ensure!(
            metadata.is_file()
                && !metadata.file_type().is_symlink()
                && metadata.uid() == 0
                && metadata.mode() & 0o222 == 0,
            "mutable prepared component"
        );
    }
    super::verify_staged_components(&prepared.path, selected).await?;
    Ok(prepared.path)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum RuntimeMode {
    Protected,
    Legacy,
}

pub(super) fn runtime_mode(
    d09_installed: bool,
    host_installed: bool,
    configured_owner: bool,
) -> Result<RuntimeMode> {
    match (d09_installed, host_installed) {
        (true, true) => Ok(RuntimeMode::Protected),
        (false, false) if configured_owner => Ok(RuntimeMode::Protected),
        (false, false) => Ok(RuntimeMode::Legacy),
        _ => anyhow::bail!("incomplete protected updater capabilities; legacy fallback refused"),
    }
}

pub(super) fn selected_runtime_mode() -> Result<RuntimeMode> {
    let d09 = crate::d09_transport::installed();
    let host = crate::host_access::installed();
    if d09 || host {
        return runtime_mode(d09, host, false);
    }
    // Ordinary D09 installations use the fixed client, without managed FDs.
    // Missing/broken transport never turns an existing owner into legacy mode.
    for path in [
        "/etc/archipelago-d09",
        "/etc/archipelago-d09/binding.json",
        "/var/lib/archipelago-d09",
        "/run/archipelago-d09",
        "/etc/archipelago-c01",
        "/etc/archipelago-c01/launch.json",
        "/usr/libexec/archipelago-d09ctl",
        "/usr/libexec/archipelago-d09-owner",
        "/etc/systemd/system/archipelago-d09-lifecycle.service",
        "/usr/lib/systemd/system/archipelago-d09-lifecycle.service",
        "/lib/systemd/system/archipelago-d09-lifecycle.service",
        "/etc/systemd/system/archipelago.service.d/50-d09-lifecycle.conf",
        "/etc/systemd/system/archipelago.service.d/60-terminal-workspace.conf",
    ] {
        match std::fs::symlink_metadata(path) {
            Ok(_) => return runtime_mode(false, false, true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("cannot determine updater ownership"),
        }
    }
    runtime_mode(false, false, false)
}

pub(super) fn verify(
    raw: Value,
    selected: &UpdateManifest,
    running_version: &str,
) -> Result<UpdateManifest> {
    let policy = raw.get("application_update").cloned();
    let (manifest, anchored) = super::parse_and_verify_manifest(raw)?;
    ensure!(
        anchored,
        "public application update requires a verified release-root signature"
    );
    ensure!(
        policy == Some(json!({"version": 1, "mode": "signed-application-only"}))
            || policy == Some(json!({"version": 2, "mode": "signed-application-runtime"})),
        "release does not authorize the public application-only updater"
    );
    ensure!(
        manifest.os_update.is_none(),
        "target OS transactions require the protected updater"
    );
    let candidate =
        super::parse_version_triple(&manifest.version).context("invalid public release version")?;
    let current =
        super::parse_version_triple(running_version).context("invalid running release version")?;
    ensure!(
        candidate > current,
        "public release is not newer than the running binary"
    );
    let mut names: Vec<_> = manifest
        .components
        .iter()
        .map(|component| component.name.clone())
        .collect();
    names.sort();
    let mut expected = vec![
        "archipelago".to_owned(),
        format!("archipelago-frontend-{}.tar.gz", manifest.version),
    ];
    expected.sort();
    ensure!(
        names == expected,
        "public release must contain exactly the backend and frontend/runtime archive"
    );
    ensure!(
        manifest
            .components
            .iter()
            .all(|component| component.new_version == manifest.version),
        "public component version differs from release"
    );
    ensure!(
        super::d09_release_identity(&manifest)? == super::d09_release_identity(selected)?,
        "selected update differs from the freshly authenticated release"
    );
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    #[tokio::test]
    async fn durable_apply_checks_the_owner_after_lost_submit_acknowledgement() {
        use std::os::unix::process::ExitStatusExt;
        let release = "a".repeat(64);
        let state = json!({"schema":1,"release":release,"id":"b".repeat(32),"new_version":"2.1.28","phase":"installing"});
        let failed = || {
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(256),
                stdout: Vec::new(),
                stderr: Vec::new(),
            })
        };
        assert!(
            acknowledge_submission(failed(), &release, async { Ok(state.clone()) })
                .await
                .is_ok()
        );
        assert!(
            acknowledge_submission(failed(), &release, async { Ok(Value::Null) })
                .await
                .is_err()
        );
        assert!(
            acknowledge_submission(failed(), &release, async { anyhow::bail!("unavailable") })
                .await
                .is_err()
        );
        let refusal = || {
            let mut output = failed().unwrap();
            output.stdout = serde_json::to_vec(
                &json!({"schema": 1, "release": release, "refusal": "recovery-storage-limit"}),
            )
            .unwrap();
            Ok(output)
        };
        let error = acknowledge_submission(refusal(), &release, async { Ok(Value::Null) })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("OTA recovery storage limit"));
        assert!(
            acknowledge_submission(refusal(), &release, async { Ok(state.clone()) })
                .await
                .is_ok()
        );
        let wrong = acknowledge_submission(refusal(), &"f".repeat(64), async { Ok(Value::Null) })
            .await
            .unwrap_err();
        assert!(wrong.to_string().contains("not acknowledged"));
        let mut restored = state.clone();
        restored["phase"] = json!("restored");
        assert!(
            acknowledge_submission(failed(), &release, async { Ok(restored) })
                .await
                .is_err()
        );
        let stale = Ok(std::process::Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: serde_json::to_vec(&state).unwrap(),
            stderr: Vec::new(),
        });
        assert!(
            acknowledge_submission(stale, &"f".repeat(64), async { Ok(Value::Null) })
                .await
                .is_err()
        );
    }

    #[test]
    fn durable_apply_acknowledges_only_the_exact_live_owner_release() {
        let release = "a".repeat(64);
        let mut owner = json!({"schema":1,"release":release,"id":"b".repeat(32),"new_version":"2.1.28","phase":"queued"});
        assert!(!accepted_release(&Value::Null, &release).unwrap());
        assert!(!accepted_release(&owner, &"c".repeat(64)).unwrap());
        for phase in [
            "queued",
            "preparing",
            "prepared",
            "installing",
            "verifying",
            "committed",
        ] {
            owner["phase"] = json!(phase);
            assert!(accepted_release(&owner, &release).unwrap());
        }
        for phase in [
            "recovery-requested",
            "recovering",
            "restored-pending-start",
            "restored",
            "aborted",
            "unknown",
        ] {
            owner["phase"] = json!(phase);
            assert!(accepted_release(&owner, &release).is_err());
        }
        owner["phase"] = json!("preparing");
        owner["failure"] = json!("internal details");
        assert!(accepted_release(&owner, &release).is_err());
        assert_eq!(
            transaction_projection(&owner).unwrap()["phase"],
            "recovering"
        );
        owner["failure"] = Value::Null;
        owner["id"] = json!("invalid");
        assert!(accepted_release(&owner, &release).is_err());
    }

    fn document() -> Value {
        json!({
            "architecture": std::env::consts::ARCH,
            "version": "2.0.4-alpha", "release_date": "2026-11-09", "changelog": ["Public application update"],
            "application_update": {"version": 1, "mode": "signed-application-only"},
            "components": [
                {"name": "archipelago", "current_version": "", "new_version": "2.0.4-alpha",
                 "download_url": "https://releases.example/archipelago", "sha256": "a".repeat(64), "size_bytes": 10},
                {"name": "archipelago-frontend-2.0.4-alpha.tar.gz", "current_version": "", "new_version": "2.0.4-alpha",
                 "download_url": "https://releases.example/frontend", "sha256": "b".repeat(64), "size_bytes": 20}
            ]
        })
    }

    fn sign(mut value: Value, seed: u8) -> Value {
        // Same isolated-test anchor used by the existing trust tests. Production
        // artifacts and production signature evidence never use this test key.
        let anchor = SigningKey::from_bytes(&[7; 32]);
        std::env::set_var(
            "ARCHY_RELEASE_ROOT_PUBKEY",
            hex::encode(anchor.verifying_key().to_bytes()),
        );
        let (signature, signer) =
            crate::trust::signed_doc::sign_detached(&SigningKey::from_bytes(&[seed; 32]), &value)
                .unwrap();
        value["signature"] = json!(signature);
        value["signed_by"] = json!(signer);
        value
    }

    #[test]
    fn public_admission_authenticates_bytes_not_cached_signed_flag() {
        let raw = sign(document(), 7);
        let mut selected: UpdateManifest = serde_json::from_value(raw.clone()).unwrap();
        assert!(verify(raw.clone(), &selected, "1.8.22-alpha").is_ok());
        selected.components[0].sha256 = "c".repeat(64);
        assert!(verify(raw, &selected, "1.8.22-alpha").is_err());
    }

    #[test]
    fn public_admission_refuses_unsigned_tampered_and_other_signers() {
        let selected: UpdateManifest = serde_json::from_value(document()).unwrap();
        assert!(verify(document(), &selected, "2.0.3-alpha").is_err());
        assert!(verify(sign(document(), 11), &selected, "2.0.3-alpha").is_err());
        let mut tampered = sign(document(), 7);
        tampered["components"][0]["sha256"] = json!("c".repeat(64));
        assert!(verify(tampered, &selected, "2.0.3-alpha").is_err());
    }

    #[test]
    fn public_admission_requires_explicit_policy_and_refuses_replay() {
        let selected: UpdateManifest = serde_json::from_value(document()).unwrap();
        let mut old_policy = document();
        old_policy
            .as_object_mut()
            .unwrap()
            .remove("application_update");
        assert!(verify(sign(old_policy, 7), &selected, "2.0.3-alpha").is_err());
        assert!(verify(sign(document(), 7), &selected, "2.0.4-alpha").is_err());
        assert!(verify(sign(document(), 7), &selected, "2.0.5-alpha").is_err());
    }

    #[test]
    fn public_admission_never_converts_a_signed_os_plan_to_legacy_authority() {
        let mut value = document();
        value["os_update"] = json!({"version": 1, "plan_sha256": "c".repeat(64)});
        value["components"].as_array_mut().unwrap().push(json!({
            "name": "os-update-plan.json", "current_version": "", "new_version": "2.0.4-alpha",
            "download_url": "https://releases.example/os-update-plan.json", "sha256": "c".repeat(64), "size_bytes": 30
        }));
        let selected: UpdateManifest = serde_json::from_value(value.clone()).unwrap();
        assert!(verify(sign(value, 7), &selected, "2.0.3-alpha").is_err());
    }

    #[test]
    fn public_admission_partial_capabilities_never_select_legacy() {
        assert_eq!(
            runtime_mode(false, false, false).unwrap(),
            RuntimeMode::Legacy
        );
        assert_eq!(
            runtime_mode(true, true, false).unwrap(),
            RuntimeMode::Protected
        );
        assert_eq!(
            runtime_mode(false, false, true).unwrap(),
            RuntimeMode::Protected
        );
        assert!(runtime_mode(true, false, false).is_err());
        assert!(runtime_mode(false, true, false).is_err());
        assert!(runtime_mode(false, true, true).is_err());
    }

    #[tokio::test]
    async fn public_admission_status_during_download_is_read_only_and_nonblocking() {
        let _serial = super::super::tests::APPLY_TEST_SERIAL.lock().await;
        let directory = tempfile::tempdir().unwrap();
        let state = super::super::UpdateState {
            current_version: "1.0.0-alpha".into(),
            update_in_progress: true,
            ..super::super::UpdateState::default()
        };
        super::super::save_state(directory.path(), &state)
            .await
            .unwrap();
        let before = std::fs::read(directory.path().join(super::super::UPDATE_STATE_FILE)).unwrap();
        let _download = super::super::UPDATE_OP_LOCK.lock().await;
        let observed = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            status_from_owner(directory.path(), Value::Null),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(observed.current_version, "1.0.0-alpha");
        assert!(observed.update_in_progress);
        assert_eq!(
            std::fs::read(directory.path().join(super::super::UPDATE_STATE_FILE)).unwrap(),
            before
        );
    }

    #[test]
    fn public_admission_status_uses_only_the_installed_typed_sudo_entry() {
        let command = owner_status_command();
        let command = command.as_std();
        assert_eq!(command.get_program(), "/usr/bin/sudo");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [
                "-n",
                "--",
                "/usr/local/bin/archipelago",
                "public-update-owner-v1",
                "status",
            ]
        );
        // In particular, no systemd-run wrapper or password prompt is needed.
        assert!(decode_owner_status(false, b"null").is_err());
        assert!(decode_owner_status(false, br#"{"schema":1,"phase":"committed"}"#).is_err());
    }

    #[test]
    fn public_admission_owner_status_distinguishes_absence_from_failure() {
        assert!(decode_owner_status(true, b"null").unwrap().is_null());
        assert!(decode_owner_status(false, b"null").is_err());
        for raw in [b"".as_slice(), b"{}", b"[]", b"false", b"{\"schema\":1}"] {
            assert!(decode_owner_status(true, raw).is_err());
        }
        let committed = br#"{"schema":1,"phase":"committed"}"#;
        assert_eq!(
            decode_owner_status(true, committed).unwrap()["phase"],
            "committed"
        );
    }

    #[tokio::test]
    async fn public_admission_owner_status_preserves_active_transaction() {
        let _serial = super::super::tests::APPLY_TEST_SERIAL.lock().await;
        let directory = tempfile::tempdir().unwrap();
        let observed =
            status_from_owner(directory.path(), json!({"schema":1,"phase":"installing","runtime_prerequisites":{"required":false,"phase":"not-required"}}))
                .await
                .unwrap();
        assert!(observed.update_in_progress);
        assert!(!observed.rollback_available);
        let observed = status_from_owner(directory.path(), json!({"schema":1,"phase":"committed","runtime_prerequisites":{"required":false,"phase":"not-required"}}))
            .await
            .unwrap();
        assert!(observed.rollback_available);
        // No matching download marker: do not invent completion or remove
        // another operation's staging state just because the owner is done.
        assert!(observed.update_in_progress);
    }

    #[test]
    fn prerequisite_projection_refuses_missing_malformed_and_mismatched_status() {
        for prerequisites in [
            Value::Null,
            json!({"required":true,"phase":"complete","transaction":"other"}),
            json!({"required":false,"phase":"complete"}),
            json!({"required":true,"phase":"invented"}),
        ] {
            assert!(prerequisite_projection(
                &json!({"id":"selected", "runtime_prerequisites":prerequisites})
            )
            .is_err());
        }
    }

    #[tokio::test]
    async fn prerequisite_pending_survives_committed_pair_and_busy_download_lock() {
        let _serial = super::super::tests::APPLY_TEST_SERIAL.lock().await;
        let directory = tempfile::tempdir().unwrap();
        let _download = super::super::UPDATE_OP_LOCK.lock().await;
        // No timer or package job is running. Absence of a prerequisite receipt
        // is explicitly pending, never inferred complete from the pair commit.
        for phase in ["pending", "applying", "blocked", "reconciliation-required"] {
            let observed = status_from_owner(
                directory.path(),
                json!({"schema":1,"id":"selected","phase":"committed",
                "runtime_prerequisites":{"required":true,"phase":phase,"transaction":"selected"}}),
            )
            .await
            .unwrap();
            assert!(observed.update_in_progress);
            assert!(observed.rollback_available);
            assert_eq!(observed.runtime_prerequisites.unwrap()["phase"], phase);
            assert!(!directory
                .path()
                .join(super::super::UPDATE_STATE_FILE)
                .exists());
        }
    }

    #[test]
    fn public_admission_root_dispatch_rejects_arbitrary_commands_and_paths() {
        for arguments in [
            vec![],
            vec!["run"],
            vec!["submit", "../other"],
            vec!["status", "extra"],
            vec!["request-recovery", "extra"],
        ] {
            let arguments = arguments.into_iter().map(str::to_owned).collect::<Vec<_>>();
            assert!(super::super::public_update_owner(&arguments).is_err());
        }
    }

    #[tokio::test]
    async fn public_admission_discovery_download_preserves_signed_origin_and_checks_bytes() {
        use super::super as update;
        use sha2::{Digest, Sha256};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        // Real HTTP and filesystem exercise, only inside the isolated runner.
        // These bytes are deliberately non-executable download fixtures.
        let backend = super::super::architecture::tests::elf(std::env::consts::ARCH);
        let frontend = b"public frontend download fixture".to_vec();
        let mut value = document();
        let (major, minor, patch) =
            update::parse_version_triple(env!("CARGO_PKG_VERSION")).unwrap();
        let version = format!("{major}.{minor}.{}-alpha", patch + 1);
        value["version"] = json!(version);
        value["components"][1]["name"] = json!(format!("archipelago-frontend-{version}.tar.gz"));
        for (index, bytes) in [&backend, &frontend].into_iter().enumerate() {
            value["components"][index]["new_version"] = json!(version);
            value["components"][index]["sha256"] = json!(hex::encode(Sha256::digest(bytes)));
            value["components"][index]["size_bytes"] = json!(bytes.len());
        }
        let signed = sign(value, 7);
        let raw = serde_json::to_vec(&signed).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    assert!(request.len() < 16384);
                    request.push(socket.read_u8().await.unwrap());
                }
                let request = String::from_utf8(request).unwrap();
                let body = match request.split_whitespace().nth(1).unwrap() {
                    "/manifest.json" => &raw,
                    "/archipelago" => &backend,
                    "/frontend" => &frontend,
                    path => panic!("unexpected fixture request: {path}"),
                };
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
                socket.write_all(body).await.unwrap();
            }
        });
        struct RestoreUrl(Option<std::ffi::OsString>);
        impl Drop for RestoreUrl {
            fn drop(&mut self) {
                if let Some(value) = &self.0 {
                    std::env::set_var("ARCHIPELAGO_UPDATE_URL", value);
                } else {
                    std::env::remove_var("ARCHIPELAGO_UPDATE_URL");
                }
            }
        }
        let _restore = RestoreUrl(std::env::var_os("ARCHIPELAGO_UPDATE_URL"));
        std::env::set_var("ARCHIPELAGO_UPDATE_URL", format!("{origin}/manifest.json"));
        let directory = tempfile::tempdir().unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            let state = update::check_for_updates(directory.path()).await.unwrap();
            assert!(state.manifest_signed);
            let selected = state.available_update.unwrap();
            assert!(selected.components[0].download_url.starts_with(&origin));
            let cached =
                read_document(&directory.path().join(update::SIGNED_MANIFEST_FILE), false).unwrap();
            assert_eq!(serde_json::from_slice::<Value>(&cached).unwrap(), signed);
            verify(
                serde_json::from_slice(&cached).unwrap(),
                &selected,
                env!("CARGO_PKG_VERSION"),
            )
            .unwrap();
            let progress = update::download_update(directory.path()).await.unwrap();
            assert_eq!(progress.components_downloaded, 2);
            assert_eq!(progress.total_bytes, progress.downloaded_bytes);
            assert!(update::has_staged_update(directory.path()).await);
            update::validate_staged_update(directory.path())
                .await
                .unwrap();
            let state_before =
                std::fs::read(directory.path().join(update::UPDATE_STATE_FILE)).unwrap();
            let staged = directory.path().join("update-staging/archipelago");
            let size = std::fs::metadata(&staged).unwrap().len() as usize;
            std::fs::write(&staged, vec![b'X'; size]).unwrap();
            assert!(update::validate_staged_update(directory.path())
                .await
                .is_err());
            assert_eq!(
                std::fs::read(directory.path().join(update::UPDATE_STATE_FILE)).unwrap(),
                state_before
            );
            assert!(!directory.path().join("update-backup").exists());
            server.await.unwrap();
        })
        .await
        .expect("public discovery/download fixture timed out");
    }
}
