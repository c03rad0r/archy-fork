use super::config::{
    all_container_names, get_app_capabilities, get_containers_for_app, get_data_dirs_for_app,
    get_health_check_args, get_memory_limit, is_valid_docker_image,
};
use super::dependencies::{ordered_containers_for_start, startup_order};
use super::install::install_log;
use super::validation::validate_app_id;
use crate::api::rpc::RpcHandler;
use crate::data_model::PackageState;
use anyhow::{Context, Result};
use archipelago_container::AppManifest;
use std::path::Path;
use std::process::Output;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::warn;

const PODMAN_CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
const PODMAN_LOG_TIMEOUT: Duration = Duration::from_secs(15);

/// Per-container graceful shutdown timeout in seconds.
/// Bitcoin Core needs 600s to flush UTXO set, LND 330s for channel state,
/// indexers 300s for index flush, databases 120s for WAL/transaction commit.
///
/// MIRRORS `archipelago_container::runtime::stop_grace_secs_for` (which returns
/// `u64` and is the canonical table used by the orchestrator stop path). This
/// `&str` variant exists for the legacy `podman stop -t <s>` call sites here —
/// keep the two tables in sync until those are migrated to the orchestrator.
pub fn stop_timeout_secs(container_name: &str) -> &'static str {
    let id = container_name
        .strip_prefix("archy-")
        .unwrap_or(container_name);
    match id {
        "bitcoin-knots" | "bitcoin-core" | "bitcoin" => "600",
        "lnd" => "330",
        "electrumx" | "electrs" | "mempool-electrs" => "300",
        "btcpay-db" | "mempool-db" | "penpot-postgres" | "immich_postgres" | "nextcloud-db"
        | "endurain-db" => "120",
        "btcpay-server" | "nbxplorer" | "fedimint" | "fedimint-gateway" => "60",
        _ => "30",
    }
}

/// Lifecycle-lock admission for start/stop/restart. They answer the UI inside
/// its 15s RPC timeout, but one reconcile step can hold the lock for longer
/// than that, so a command whose lock isn't free within `USER_LOCK_WAIT` is
/// still accepted and its background task waits for the lock instead.
///
/// Every command also holds its app's place in `app_ops::command_queue` until
/// it is done, so a deferred Stop cannot be overtaken by the Start sent after
/// it: the Start would find the container still running and do nothing, and
/// the Stop would then leave the app down (lifecycle gate, x250-pa3,
/// 2026-10-26).
enum Admission {
    Now(Turn, crate::container::update_transaction::Guard),
    Deferred(Turn, std::path::PathBuf, Vec<String>),
    /// An earlier command for the same app is still queued or running.
    Queued(PendingTurn, std::path::PathBuf, Vec<String>),
}

/// A command's place at the head of its app's queue.
type Turn = tokio::sync::OwnedMutexGuard<()>;
type PendingTurn = std::pin::Pin<Box<dyn std::future::Future<Output = Turn> + Send>>;

async fn admit(data_dir: &Path, package_id: &str) -> Result<Admission> {
    admit_within(
        data_dir,
        package_id,
        crate::container::update_transaction::USER_LOCK_WAIT,
    )
    .await
}

async fn admit_within(data_dir: &Path, package_id: &str, wait: Duration) -> Result<Admission> {
    use crate::container::update_transaction::Guard;
    let names = super::config::all_container_names(package_id);
    let queue = crate::app_ops::command_queue(orchestrator_app_id(package_id));
    // Register in Tokio's FIFO now, before returning to the RPC handler.
    // Creating the future only in the spawned worker orders by scheduling,
    // allowing a later Start to overtake an already accepted Stop.
    let mut pending: PendingTurn = Box::pin(queue.lock_owned());
    let turn = match futures_util::poll!(pending.as_mut()) {
        std::task::Poll::Ready(turn) => turn,
        std::task::Poll::Pending => {
            return Ok(Admission::Queued(pending, data_dir.to_path_buf(), names));
        }
    };
    match Guard::acquire_within(data_dir, wait).await? {
        Some(guard) => {
            guard.require_clear()?;
            guard.require_unheld(&names)?;
            Ok(Admission::Now(turn, guard))
        }
        None => Ok(Admission::Deferred(turn, data_dir.to_path_buf(), names)),
    }
}

impl Admission {
    /// The command's turn and the lifecycle lock for its background task,
    /// checked as `admit` would have.
    async fn into_guard(self) -> Result<(Turn, crate::container::update_transaction::Guard)> {
        use crate::container::update_transaction::{Guard, BACKGROUND_LOCK_WAIT};
        let (turn, data_dir, names) = match self {
            Admission::Now(turn, guard) => return Ok((turn, guard)),
            Admission::Deferred(turn, data_dir, names) => (turn, data_dir, names),
            Admission::Queued(pending, data_dir, names) => (pending.await, data_dir, names),
        };
        let guard = Guard::acquire_waiting(&data_dir, BACKGROUND_LOCK_WAIT).await?;
        guard.require_clear()?;
        guard.require_unheld(&names)?;
        Ok((turn, guard))
    }
}

impl RpcHandler {
    /// Start a package: start all containers in dependency order.
    ///
    /// Returns immediately with `{ "status": "starting" }` after flipping
    /// the package state to `Starting` in the StateManager. The actual
    /// podman-start sequence + post-start exit verification runs in a
    /// background task. On success the state becomes `Running`; on error
    /// it reverts to the pre-transition state.
    pub(in crate::api::rpc) async fn handle_package_start(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.ok_or_else(|| anyhow::anyhow!("Missing params"))?;
        let package_id = params
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing package id"))?;
        validate_app_id(package_id)?;
        let admission = admit(&self.config.data_dir, package_id).await?;
        // A cuprate node that starts on a too-small disk fills it and takes
        // Archipelago down with it (no upstream pruning — see
        // dependencies::check_cuprate_disk_compatibility). Fail the start
        // before clearing user-stopped or flipping state, so the app stays
        // cleanly stopped and the error carries the actionable message.
        super::dependencies::check_cuprate_disk_compatibility(package_id).await?;

        let to_start = if self.orchestrator.is_some() && uses_single_orchestrator_app(package_id) {
            vec![orchestrator_app_id(package_id).to_string()]
        } else if let Some(members) =
            orchestrator_stack_members(self.orchestrator.is_some(), package_id)
        {
            members
        } else {
            ordered_containers_for_start(package_id).await?
        };
        if to_start.is_empty() {
            tracing::warn!("package.start {}: no containers found", package_id);
            return Err(anyhow::anyhow!("No containers found for {}", package_id));
        }

        validate_package_start(
            self.orchestrator.as_deref(),
            &self.config.data_dir,
            package_id,
            &to_start,
        )
        .await?;

        let package_id_owned = package_id.to_string();
        let companion_app_id = package_id_owned.clone();
        let orchestrator = self.orchestrator.clone();
        let state_manager = Arc::clone(&self.state_manager);

        install_log(&format!(
            "START: {} (containers: {:?})",
            package_id_owned, to_start
        ))
        .await;

        let op_lock = app_op_lock(package_id);
        let data_dir = self.config.data_dir.clone();
        tokio::spawn(async move {
            let (_turn, _lifecycle_guard) = match admission.into_guard().await {
                Ok(held) => held,
                Err(e) => {
                    tracing::error!("package.start {} failed: {:#}", package_id_owned, e);
                    install_log(&format!("START FAIL: {} — {:#}", package_id_owned, e)).await;
                    return;
                }
            };
            let _op_guard = op_lock.lock().await;
            // Revalidate at execution time: uninstall may have completed while
            // this request waited in the FIFO or for the lifecycle lock.
            if let Err(e) = validate_package_start(
                orchestrator.as_deref(),
                &data_dir,
                &package_id_owned,
                &to_start,
            )
            .await
            {
                install_log(&format!("START REFUSED: {} — {e:#}", package_id_owned)).await;
                return;
            }
            clear_package_user_stopped(&data_dir, &package_id_owned, &to_start).await;
            let pre_state =
                flip_package_state(&state_manager, &package_id_owned, PackageState::Starting).await;
            let result = if let Some(orchestrator) = orchestrator.as_ref() {
                do_orchestrator_package_start(orchestrator.as_ref(), &to_start, &data_dir).await
            } else {
                do_package_start(&to_start).await
            };
            match result {
                Ok(()) => {
                    reconcile_companions_for(&companion_app_id, &data_dir).await;
                    set_package_state(&state_manager, &package_id_owned, PackageState::Running)
                        .await;
                    cascade_restart_address_caching_dependents(
                        orchestrator.as_ref(),
                        &state_manager,
                        &data_dir,
                        &package_id_owned,
                    )
                    .await;
                }
                Err(e) => {
                    tracing::error!("package.start {} failed: {:#}", package_id_owned, e);
                    install_log(&format!("START FAIL: {} — {:#}", package_id_owned, e)).await;
                    if e.downcast_ref::<crate::container::prod_orchestrator::StagedCleanupFailure>()
                        .is_some()
                    {
                        // Installed is neutral and scanner-owned. Restoring the
                        // prior Stopped state would conceal a failed cleanup;
                        // keeping Starting would prevent scanner convergence.
                        set_package_state(
                            &state_manager,
                            &package_id_owned,
                            PackageState::Installed,
                        )
                        .await;
                    } else if let Some(prev) = pre_state {
                        set_package_state(&state_manager, &package_id_owned, prev).await;
                    } else {
                        warn!(
                            "package.start {}: no pre-state recorded; relying on next scan",
                            package_id_owned
                        );
                    }
                }
            }
        });

        Ok(serde_json::json!({ "status": "starting" }))
    }

    /// Stop a package: mark as user-stopped and stop all containers.
    ///
    /// Returns immediately with `{ "status": "stopping" }`. podman stop
    /// (up to 600s for bitcoin-core) runs in the background.
    pub(in crate::api::rpc) async fn handle_package_stop(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.ok_or_else(|| anyhow::anyhow!("Missing params"))?;
        let package_id = params
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing package id"))?;
        validate_app_id(package_id)?;
        let admission = admit(&self.config.data_dir, package_id).await?;

        let single_orchestrator_app =
            self.orchestrator.is_some() && uses_single_orchestrator_app(package_id);
        let mut containers = if single_orchestrator_app {
            vec![orchestrator_app_id(package_id).to_string()]
        } else {
            get_containers_for_app(package_id).await?
        };
        if !single_orchestrator_app {
            containers.reverse();
        }
        if containers.is_empty() {
            tracing::warn!("package.stop {}: no containers found", package_id);
            return Err(anyhow::anyhow!("No containers found for {}", package_id));
        }

        // Orchestrator-managed stacks are stopped via member APP ids (reverse
        // start order), never live container names: orchestrator.stop(app_id)
        // stops the member's quadlet .service (systemd removes the --rm
        // container), while a container NAME falls through the unknown-app-id
        // fallback to a raw `podman stop` that races systemd over the unit
        // (immich, gate 2026-07-09).
        let to_stop_ids = if !single_orchestrator_app {
            orchestrator_stack_members(self.orchestrator.is_some(), package_id).map(
                |mut members| {
                    members.reverse();
                    members
                },
            )
        } else {
            None
        };

        // Mark as user-stopped BEFORE the spawn so health monitor and
        // crash recovery don't auto-restart mid-flight. Ordering is
        // load-bearing — see runtime.rs:145-148 original note.
        crate::crash_recovery::mark_user_stopped(&self.config.data_dir, package_id).await;
        for name in &containers {
            crate::crash_recovery::mark_user_stopped(&self.config.data_dir, name).await;
        }
        // Stack members are marked under their app ids too, so the reconcile
        // guard holds for members whose container is currently absent (a live
        // container list can't name those).
        if let Some(ids) = &to_stop_ids {
            for id in ids {
                crate::crash_recovery::mark_user_stopped(&self.config.data_dir, id).await;
            }
        }

        let package_id_owned = package_id.to_string();
        let to_stop = to_stop_ids.unwrap_or_else(|| containers.clone());
        let orchestrator = self.orchestrator.clone();
        let state_manager = Arc::clone(&self.state_manager);
        let pre_state =
            flip_package_state(&state_manager, &package_id_owned, PackageState::Stopping).await;

        install_log(&format!(
            "STOP: {} (containers: {:?})",
            package_id_owned, containers
        ))
        .await;

        let op_lock = app_op_lock(package_id);
        let data_dir = self.config.data_dir.clone();
        tokio::spawn(async move {
            let (_turn, _lifecycle_guard) = match admission.into_guard().await {
                Ok(held) => held,
                Err(e) => {
                    tracing::error!("package.stop {} failed: {:#}", package_id_owned, e);
                    install_log(&format!("STOP FAIL: {} — {:#}", package_id_owned, e)).await;
                    if let Some(prev) = pre_state {
                        set_package_state(&state_manager, &package_id_owned, prev).await;
                    }
                    return;
                }
            };
            let _op_guard = op_lock.lock().await;
            let result = if let Some(orchestrator) = orchestrator.as_ref() {
                do_orchestrator_package_stop(orchestrator.as_ref(), &to_stop, &data_dir).await
            } else {
                do_package_stop(&containers).await
            };
            match result {
                Ok(()) => {
                    set_package_state(&state_manager, &package_id_owned, PackageState::Stopped)
                        .await;
                }
                Err(e) => {
                    tracing::error!("package.stop {} failed: {:#}", package_id_owned, e);
                    install_log(&format!("STOP FAIL: {} — {:#}", package_id_owned, e)).await;
                    if let Some(prev) = pre_state {
                        set_package_state(&state_manager, &package_id_owned, prev).await;
                    }
                }
            }
        });

        Ok(serde_json::json!({ "status": "stopping" }))
    }

    /// Restart a package: restart all containers.
    ///
    /// Returns immediately with `{ "status": "restarting" }`. The restart
    /// (up to 600s per container for bitcoin-core) runs in the background.
    pub(in crate::api::rpc) async fn handle_package_restart(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.ok_or_else(|| anyhow::anyhow!("Missing params"))?;
        let package_id = params
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing package id"))?;
        validate_app_id(package_id)?;
        let admission = admit(&self.config.data_dir, package_id).await?;
        // Restart is stop + recreate, so on a disk that shrank below the cuprate
        // minimum after install it resumes the doomed unprunable sync just like
        // start would — same gate, same "fail before clearing user-stopped /
        // flipping state" contract (see handle_package_start).
        super::dependencies::check_cuprate_disk_compatibility(package_id).await?;

        let single_orchestrator_app =
            self.orchestrator.is_some() && uses_single_orchestrator_app(package_id);
        let mut containers = if single_orchestrator_app {
            vec![orchestrator_app_id(package_id).to_string()]
        } else {
            get_containers_for_app(package_id).await?
        };
        if containers.is_empty() {
            // A stack whose containers were all removed (quadlet stop) can
            // still be restarted: resurrect it member-by-member, same as
            // package.start's no-live-containers fallback.
            let members = super::dependencies::stack_member_app_ids(package_id);
            if members.is_empty() {
                tracing::warn!("package.restart {}: no containers found", package_id);
                return Err(anyhow::anyhow!("No containers found for {}", package_id));
            }
            containers = members.iter().map(|s| s.to_string()).collect();
        }

        let package_id_owned = package_id.to_string();
        let companion_app_id = package_id_owned.clone();
        let to_restart = if single_orchestrator_app {
            vec![orchestrator_app_id(package_id).to_string()]
        } else if let Some(members) =
            orchestrator_stack_members(self.orchestrator.is_some(), package_id)
        {
            // Restart stacks via member APP ids: restarting by live container
            // name podman-stops the quadlet container (systemd --rm removes
            // it) and the start half then finds no such container — a 5-min
            // outage + RESTART FAIL on immich (gate 2026-07-09).
            members
        } else {
            ordered_containers_for_start(package_id).await?
        };
        let state_manager = Arc::clone(&self.state_manager);
        let orchestrator = self.orchestrator.clone();
        validate_package_start(
            orchestrator.as_deref(),
            &self.config.data_dir,
            package_id,
            &to_restart,
        )
        .await?;

        install_log(&format!(
            "RESTART: {} (containers: {:?})",
            package_id_owned, containers
        ))
        .await;

        let op_lock = app_op_lock(package_id);
        let data_dir = self.config.data_dir.clone();
        tokio::spawn(async move {
            let (_turn, _lifecycle_guard) = match admission.into_guard().await {
                Ok(held) => held,
                Err(e) => {
                    tracing::error!("package.restart {} failed: {:#}", package_id_owned, e);
                    install_log(&format!("RESTART FAIL: {} — {:#}", package_id_owned, e)).await;
                    return;
                }
            };
            let _op_guard = op_lock.lock().await;
            if let Err(e) = validate_package_start(
                orchestrator.as_deref(),
                &data_dir,
                &package_id_owned,
                &to_restart,
            )
            .await
            {
                install_log(&format!("RESTART REFUSED: {} — {e:#}", package_id_owned)).await;
                return;
            }
            clear_package_user_stopped(&data_dir, &package_id_owned, &to_restart).await;
            let pre_state =
                flip_package_state(&state_manager, &package_id_owned, PackageState::Restarting)
                    .await;
            let result = if let Some(orchestrator) = orchestrator.as_ref() {
                do_orchestrator_package_restart(orchestrator.as_ref(), &to_restart, &data_dir).await
            } else {
                do_package_restart(&containers).await
            };
            match result {
                Ok(()) => {
                    reconcile_companions_for(&companion_app_id, &data_dir).await;
                    set_package_state(&state_manager, &package_id_owned, PackageState::Running)
                        .await;
                    cascade_restart_address_caching_dependents(
                        orchestrator.as_ref(),
                        &state_manager,
                        &data_dir,
                        &package_id_owned,
                    )
                    .await;
                }
                Err(e) => {
                    tracing::error!("package.restart {} failed: {:#}", package_id_owned, e);
                    install_log(&format!("RESTART FAIL: {} — {:#}", package_id_owned, e)).await;
                    if let Some(prev) = pre_state {
                        set_package_state(&state_manager, &package_id_owned, prev).await;
                    }
                }
            }
        });

        Ok(serde_json::json!({ "status": "restarting" }))
    }

    /// Uninstall a package: stop and remove all related containers, clean data.
    pub(in crate::api::rpc) async fn handle_package_uninstall(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.ok_or_else(|| anyhow::anyhow!("Missing params"))?;
        let package_id = params
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing package id"))?;
        validate_app_id(package_id)?;
        let lifecycle_guard = crate::container::update_transaction::Guard::acquire_waiting(
            &self.config.data_dir,
            crate::container::update_transaction::BACKGROUND_LOCK_WAIT,
        )
        .await?;
        lifecycle_guard.require_clear()?;
        lifecycle_guard.require_unheld(&super::config::all_container_names(package_id))?;
        let preserve_data = params
            .get("preserve_data")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        // Validate cleanup targets before stopping services. A bad target must
        // leave the running app intact.
        let data_dirs = if preserve_data {
            Vec::new()
        } else {
            get_data_dirs_for_app(package_id)
                .iter()
                .map(|path| {
                    crate::container::data_manager::app_cleanup_target(
                        self.config.runtime_data_dir(),
                        &self.config.data_dir,
                        path,
                    )
                })
                .collect::<Result<Vec<_>>>()?
        };
        self.set_uninstall_stage(package_id, "Stopping app services")
            .await;

        // Disable + remove Quadlet companion units BEFORE the rm loop.
        // Otherwise systemd's Restart=always will respawn each companion
        // within ~10s of `podman rm`, leaving them orphaned post-uninstall.
        crate::container::companion::remove_for(package_id).await;

        // Keep the production reconciler from recreating an app immediately
        // after uninstall. The reconciler owns a manifest map independent of
        // podman state, so a raw `podman rm` alone is not enough.
        if let Some(orchestrator) = &self.orchestrator {
            let mut teardown_errors = Vec::new();
            for app_id in orchestrator_uninstall_app_ids(package_id) {
                if let Err(err) = orchestrator.remove(&app_id, preserve_data).await {
                    teardown_errors.push(format!("{app_id}: {err:#}"));
                }
            }
            if !teardown_errors.is_empty() {
                return Err(anyhow::anyhow!(
                    "Uninstall {} aborted: failed to remove declarative app unit(s): {}",
                    package_id,
                    teardown_errors.join("; ")
                ));
            }
        }

        let containers_to_remove = get_containers_for_app(package_id).await?;
        if containers_to_remove.is_empty() {
            tracing::warn!("Uninstall {}: no containers found", package_id);
        }
        let total = containers_to_remove.len();

        let mut stopped = 0u32;
        let mut removed = 0u32;
        // Two distinct failure classes, kept separate so they don't get
        // conflated (the old single `errors` vec did, which caused the "ghost in
        // My Apps" bug): `container_errors` means a container could NOT be
        // removed (force-rm failed too) — the app is genuinely still present, so
        // we keep its state entry and surface a hard error. `cleanup_errors`
        // means volume/network/data-dir teardown left residue — the containers
        // are already gone, so the app IS uninstalled and MUST disappear from My
        // Apps; the residue is logged but never ghosts the app.
        let mut container_errors: Vec<String> = Vec::new();
        let mut cleanup_errors: Vec<String> = Vec::new();

        self.set_uninstall_stage(
            package_id,
            &if total > 0 {
                format!("Stopping containers (0/{})", total)
            } else {
                "Cleaning up".to_string()
            },
        )
        .await;

        for (i, name) in containers_to_remove.iter().enumerate() {
            self.set_uninstall_stage(
                package_id,
                &format!("Stopping containers ({}/{})", i + 1, total),
            )
            .await;
            tracing::info!("Uninstall {}: stopping container {}", package_id, name);
            let stop_out = podman_control(&["stop", "-t", stop_timeout_secs(name), name]).await;
            match stop_out {
                Ok(o) if o.status.success() => stopped += 1,
                Ok(o) => {
                    let stderr = String::from_utf8_lossy(&o.stderr);
                    tracing::warn!(
                        "Uninstall {}: stop {} failed: {}",
                        package_id,
                        name,
                        stderr.trim()
                    );
                }
                Err(e) => {
                    tracing::warn!("Uninstall {}: stop {} error: {}", package_id, name, e);
                }
            }

            // Remove container (without -f to respect graceful shutdown above)
            tracing::info!("Uninstall {}: removing container {}", package_id, name);
            let rm_out = podman_control(&["rm", name]).await;
            match rm_out {
                Ok(o) if o.status.success() => removed += 1,
                Ok(o) => {
                    // If normal rm fails (e.g., still running/stopping/removing),
                    // force with targeted cleanup fallbacks. This is deliberately
                    // container-scoped; never prune the store during uninstall.
                    let stderr = String::from_utf8_lossy(&o.stderr);
                    tracing::warn!(
                        "Uninstall {}: rm {} failed ({}), trying force",
                        package_id,
                        name,
                        stderr.trim()
                    );
                    match force_remove_runtime_container(name).await {
                        Ok(()) => removed += 1,
                        Err(e) => {
                            let msg =
                                format!("Failed to remove {}: {}; {}", name, stderr.trim(), e);
                            tracing::error!("Uninstall {}: {}", package_id, msg);
                            container_errors.push(msg);
                        }
                    }
                }
                Err(e) => match force_remove_runtime_container(name).await {
                    Ok(()) => removed += 1,
                    Err(force_err) => {
                        let msg = format!("Failed to remove {}: {}; {}", name, e, force_err);
                        tracing::error!("Uninstall {}: {}", package_id, msg);
                        container_errors.push(msg);
                    }
                },
            }
        }

        // A container that survived even force-remove means the app is NOT
        // actually uninstalled — keep its state entry and fail so the spawned
        // task reverts it to its prior state (and the user can retry), rather
        // than orphaning a live container that's missing from My Apps.
        if !container_errors.is_empty() {
            tracing::error!(
                "Uninstall {}: containers could not be removed: {:?}",
                package_id,
                container_errors
            );
            return Err(anyhow::anyhow!(
                "Uninstall {} failed: {}",
                package_id,
                container_errors.join("; ")
            ));
        }

        self.set_uninstall_stage(package_id, "Releasing app resources")
            .await;
        // Avoid global Podman volume prune on production nodes: store-wide
        // Podman cleanup commands can block app health under load. App data is
        // removed explicitly below when preserve_data=false.
        tracing::info!(
            package_id = %package_id,
            "Skipping global podman volume prune during uninstall"
        );

        // Clean up app-specific networks (only if no other containers use them)
        let app_networks: Vec<&str> = match package_id {
            "immich" | "immich_server" => vec!["immich-net"],
            "penpot" | "penpot-frontend" => vec!["penpot-net"],
            "indeedhub" | "indeedhub-api" => vec!["indeedhub-net"],
            _ => vec![],
        };
        for net in &app_networks {
            let _ = podman_control(&["network", "rm", net]).await;
        }

        // Release port allocation
        {
            let mut allocator = self.port_allocator.lock().await;
            let _ = allocator.release(package_id).await;
            if package_id == "nginx-proxy-manager" {
                let _ = allocator.release("nginx-proxy-manager-http").await;
                let _ = allocator.release("nginx-proxy-manager-https").await;
            }
        }

        // Clean data directories unless preserve_data
        if !preserve_data {
            self.set_uninstall_stage(package_id, "Removing app data")
                .await;
            for dir in &data_dirs {
                tracing::info!("Uninstall {}: removing data {}", package_id, dir.display());
                let rm_out = tokio::process::Command::new("sudo")
                    .args(["rm", "-rf", "--"])
                    .arg(dir)
                    .output()
                    .await;
                match rm_out {
                    Ok(o) if !o.status.success() => {
                        let stderr = String::from_utf8_lossy(&o.stderr);
                        let msg =
                            format!("Failed to remove data {}: {}", dir.display(), stderr.trim());
                        tracing::error!("Uninstall {}: {}", package_id, msg);
                        cleanup_errors.push(msg);
                    }
                    Err(e) => {
                        let msg = format!("Failed to remove data {}: {}", dir.display(), e);
                        tracing::error!("Uninstall {}: {}", package_id, msg);
                        cleanup_errors.push(msg);
                    }
                    _ => {}
                }
            }
        }

        // Keep the Removing entry visible until every cleanup attempt finishes.
        self.state_manager
            .mutate_data(|data| finish_uninstall_state(data, package_id, &cleanup_errors))
            .await;
        if !cleanup_errors.is_empty() {
            tracing::error!(
                "Uninstall {} removed but left cleanup residue: {:?}",
                package_id,
                cleanup_errors
            );
        }

        tracing::info!(
            "Uninstall {} complete: stopped={}, removed={}, cleanup_errors={}",
            package_id,
            stopped,
            removed,
            cleanup_errors.len()
        );

        Ok(serde_json::json!({
            "status": "uninstalled",
            "stopped": stopped,
            "removed": removed,
            "cleanup_warnings": cleanup_errors,
        }))
    }

    /// Start a bundled app (create container from pre-loaded image if needed).
    pub(in crate::api::rpc) async fn handle_bundled_app_start(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.ok_or_else(|| anyhow::anyhow!("Missing params"))?;
        let app_id = params
            .get("app_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing app_id"))?;
        validate_app_id(app_id)?;
        let image = params
            .get("image")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing image"))?;
        if !is_valid_docker_image(image) {
            return Err(anyhow::anyhow!("Invalid Docker image format"));
        }
        let ports = params
            .get("ports")
            .and_then(|v| v.as_array())
            .ok_or_else(|| anyhow::anyhow!("Missing ports"))?;
        let volumes = params
            .get("volumes")
            .and_then(|v| v.as_array())
            .ok_or_else(|| anyhow::anyhow!("Missing volumes"))?;

        let check_output = podman_control(&[
            "ps",
            "-a",
            "--format",
            "{{.Names}}",
            "--filter",
            &format!("name={}", app_id),
        ])
        .await
        .context("Failed to check container")?;

        let existing = String::from_utf8_lossy(&check_output.stdout);

        if existing.trim().is_empty() {
            let mut cmd = tokio::process::Command::new("podman");
            cmd.args(["run", "-d", "--name", app_id]);

            for port in ports {
                if let (Some(host), Some(container)) = (
                    port.get("host").and_then(|v| v.as_u64()),
                    port.get("container").and_then(|v| v.as_u64()),
                ) {
                    cmd.arg("-p").arg(format!("{}:{}", host, container));
                }
            }

            for volume in volumes {
                if let (Some(host), Some(container)) = (
                    volume.get("host").and_then(|v| v.as_str()),
                    volume.get("container").and_then(|v| v.as_str()),
                ) {
                    // Validate host path: must be under /var/lib/archipelago/
                    if !host.starts_with("/var/lib/archipelago/")
                        || host.contains("..")
                        || host.contains('\0')
                    {
                        return Err(anyhow::anyhow!(
                            "Volume host path must be under /var/lib/archipelago/ \
                             and cannot contain path traversal"
                        ));
                    }
                    if container.contains("..") || container.contains('\0') {
                        return Err(anyhow::anyhow!("Invalid container mount path"));
                    }
                    let _ = tokio::process::Command::new("sudo")
                        .args(["mkdir", "-p", host])
                        .output()
                        .await;
                    cmd.arg("-v").arg(format!("{}:{}", host, container));
                }
            }

            cmd.arg(image);

            let output = command_with_timeout(cmd, PODMAN_CONTROL_TIMEOUT, "podman run").await?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(anyhow::anyhow!("Failed to create container: {}", stderr));
            }
        } else {
            let output = podman_control(&["start", app_id])
                .await
                .context("Failed to start container")?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(anyhow::anyhow!("Failed to start container: {}", stderr));
            }
        }

        Ok(serde_json::json!({ "status": "started", "app_id": app_id }))
    }

    /// Stop a bundled app.
    pub(in crate::api::rpc) async fn handle_bundled_app_stop(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = params.ok_or_else(|| anyhow::anyhow!("Missing params"))?;
        let app_id = params
            .get("app_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing app_id"))?;
        validate_app_id(app_id)?;

        let output = podman_control(&["stop", "-t", stop_timeout_secs(app_id), app_id])
            .await
            .context("Failed to stop container")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(anyhow::anyhow!("Failed to stop container: {}", stderr));
        }

        Ok(serde_json::json!({ "status": "stopped", "app_id": app_id }))
    }
}

// ---------------------------------------------------------------------------
// Background workers for async package lifecycle RPCs.
//
// Extracted from the pre-async RPC handlers so the transitional state is
// visible to the UI immediately. Each worker is pure IO over podman + the
// crash_recovery helpers — no StateManager access here so we don't need
// a handler reference. The caller does state flipping before/after.
// ---------------------------------------------------------------------------

/// Start containers in dependency order. Includes the post-start 3s wait +
/// exit-check verification from the original synchronous handler (critical
/// for catching "podman start succeeded but container immediately exited"
/// failure modes).
async fn validate_package_start(
    orchestrator: Option<&dyn crate::container::traits::ContainerOrchestrator>,
    data_dir: &Path,
    package_id: &str,
    targets: &[String],
) -> Result<()> {
    crate::crash_recovery::start_installation_recorded(data_dir, package_id).await?;
    for target in targets {
        let installed =
            crate::crash_recovery::start_installation_recorded(data_dir, target).await?;
        if let Some(orchestrator) = orchestrator {
            orchestrator.validate_start(target).await?;
        } else {
            anyhow::ensure!(
                installed || inspect_runtime_container_state(target).await?.is_some(),
                "App {package_id} is not installed; use package.install explicitly"
            );
        }
    }
    Ok(())
}

async fn do_package_start(to_start: &[String]) -> Result<()> {
    let mut errors = Vec::new();
    for (i, name) in to_start.iter().enumerate() {
        if i > 0 {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
        if let Err(e) = ensure_startable_container_state(name).await {
            tracing::error!(container = %name, error = %e, "container is not startable");
            errors.push(format!("{}: {}", name, e));
            continue;
        }
        match inspect_runtime_container_state(name).await {
            Ok(Some(state)) if state == "running" => {
                tracing::debug!(container = %name, "container already running during package start");
                continue;
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(container = %name, error = %e, "failed to re-inspect before package start")
            }
        }
        repair_before_package_start(name).await;
        wait_before_package_start(name).await;
        tracing::info!("Starting container: {}", name);
        let out = podman_start_container(name)
            .await
            .context(format!("Failed to exec podman start {}", name))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            tracing::error!("Failed to start {}: {}", name, stderr);
            cleanup_start_conflict(name, &stderr).await;
            install_log(&format!("START FAIL: {} — {}", name, stderr)).await;
            errors.push(format!("{}: {}", name, stderr));
        }
    }
    if !errors.is_empty() {
        return Err(anyhow::anyhow!("Start failed: {}", errors.join("; ")));
    }

    // Post-start exit verification (podman start can succeed even if the
    // container exits immediately after).
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    for name in to_start {
        let status = podman_control(&["inspect", name, "--format", "{{.State.Status}}"]).await;
        if let Ok(o) = status {
            let state = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if state == "exited" {
                let logs =
                    podman_with_timeout(&["logs", "--tail", "5", name], PODMAN_LOG_TIMEOUT).await;
                let log_text = logs
                    .map(|o| {
                        let combined = format!(
                            "{}{}",
                            String::from_utf8_lossy(&o.stdout),
                            String::from_utf8_lossy(&o.stderr)
                        );
                        combined.chars().take(200).collect::<String>()
                    })
                    .unwrap_or_default();
                tracing::error!("Container {} exited after start: {}", name, log_text);
                install_log(&format!("START EXITED: {} — {}", name, log_text)).await;
                errors.push(format!("{}: exited after start", name));
            }
        }
    }
    if !errors.is_empty() {
        return Err(anyhow::anyhow!(
            "Containers exited after start: {}",
            errors.join("; ")
        ));
    }

    for name in to_start {
        ensure_runtime_host_port_listener(name).await?;
    }
    if to_start.iter().any(|name| name == "indeedhub") {
        super::install::patch_indeedhub_nostr_provider().await;
    }
    Ok(())
}

async fn do_orchestrator_package_start(
    orchestrator: &dyn crate::container::traits::ContainerOrchestrator,
    to_start: &[String],
    data_dir: &std::path::Path,
) -> Result<()> {
    for name in to_start {
        orchestrator.validate_start(name).await?;
    }
    let mut errors = Vec::new();
    for (i, name) in to_start.iter().enumerate() {
        if i > 0 {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
        let managed =
            crate::container::supervised_update::installed_unit(data_dir, name)?.is_some();
        if !managed {
            repair_before_package_start(name).await;
            wait_before_package_start(name).await;
        }
        match orchestrator.start(name).await {
            Ok(()) => wait_after_orchestrator_start(name).await,
            Err(e) if !managed && is_unknown_app_id_error(&e) => {
                // Collect instead of `?`: aborting here skipped every later
                // stack member (mempool gate flakes #73/#74 — see
                // order_present_containers).
                if let Err(e) = do_package_start(&[name.clone()]).await {
                    tracing::error!(container = %name, error = %e, "fallback container start failed");
                    errors.push(format!("{}: {:#}", name, e));
                }
            }
            Err(e) => {
                tracing::error!(container = %name, error = %e, "orchestrator start failed");
                install_log(&format!("START FAIL: {} — {:#}", name, e)).await;
                errors.push(format!("{}: {:#}", name, e));
            }
        }
    }
    if !errors.is_empty() {
        Err(anyhow::anyhow!("Start failed: {}", errors.join("; ")))
    } else {
        for name in to_start {
            if crate::container::supervised_update::installed_unit(data_dir, name)?.is_none() {
                ensure_runtime_host_port_listener(name).await?;
            }
        }
        Ok(())
    }
}

async fn wait_after_orchestrator_start(name: &str) {
    let delay = match name {
        "archy-btcpay-db" => 5,
        "archy-nbxplorer" => 8,
        _ => 0,
    };
    if delay > 0 {
        tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
    }
}

async fn podman_control(args: &[&str]) -> Result<Output> {
    podman_with_timeout(args, podman_control_timeout(args)).await
}

async fn force_remove_runtime_container(container_name: &str) -> Result<()> {
    for args in [
        vec!["rm", "-f", container_name],
        vec!["rm", "-f", "--time", "0", container_name],
    ] {
        let output = podman_control(&args).await?;
        if output.status.success()
            || is_missing_container_error(&String::from_utf8_lossy(&output.stderr))
        {
            return Ok(());
        }
    }

    let _ = podman_control(&["container", "cleanup", container_name]).await;
    let output = podman_control(&["rm", "-f", container_name]).await?;
    if output.status.success()
        || is_missing_container_error(&String::from_utf8_lossy(&output.stderr))
    {
        return Ok(());
    }

    Err(anyhow::anyhow!(
        "force remove failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

async fn force_stop_runtime_container(container_name: &str) -> Result<()> {
    for args in [
        vec!["stop", "-t", "0", container_name],
        vec!["kill", container_name],
    ] {
        let output = podman_control(&args).await?;
        if output.status.success()
            || is_missing_container_error(&String::from_utf8_lossy(&output.stderr))
        {
            return Ok(());
        }
    }

    for _ in 0..15 {
        match inspect_runtime_container_state(container_name).await? {
            None => return Ok(()),
            Some(state) if matches!(state.as_str(), "exited" | "stopped" | "configured") => {
                return Ok(())
            }
            Some(_) => tokio::time::sleep(Duration::from_secs(2)).await,
        }
    }

    Err(anyhow::anyhow!(
        "container did not reach stopped state after force stop"
    ))
}

async fn ensure_startable_container_state(container_name: &str) -> Result<()> {
    let Some(state) = inspect_runtime_container_state(container_name).await? else {
        return Ok(());
    };

    match state.as_str() {
        "configured" | "created" | "exited" | "stopped" | "running" | "paused" => Ok(()),
        "removing" => {
            wait_for_container_absent_or_startable(container_name, Duration::from_secs(60)).await
        }
        other => Err(anyhow::anyhow!(
            "container is in unsupported state before start: {}",
            other
        )),
    }
}

async fn wait_for_container_absent_or_startable(
    container_name: &str,
    timeout: Duration,
) -> Result<()> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match inspect_runtime_container_state(container_name).await? {
            None => return Ok(()),
            Some(state)
                if matches!(
                    state.as_str(),
                    "configured" | "created" | "exited" | "stopped" | "running" | "paused"
                ) =>
            {
                return Ok(())
            }
            Some(state) if state == "removing" && std::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            Some(state) if state == "removing" => {
                force_remove_runtime_container(container_name).await?;
                return Ok(());
            }
            Some(state) => {
                return Err(anyhow::anyhow!(
                    "container is in unsupported state before start: {}",
                    state
                ))
            }
        }
    }
}

async fn inspect_runtime_container_state(container_name: &str) -> Result<Option<String>> {
    let output = podman_with_timeout(
        &["inspect", container_name, "--format", "{{.State.Status}}"],
        Duration::from_secs(10),
    )
    .await?;
    if output.status.success() {
        return Ok(Some(
            String::from_utf8_lossy(&output.stdout).trim().to_string(),
        ));
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if is_missing_container_error(&stderr) {
        Ok(None)
    } else {
        Err(anyhow::anyhow!("inspect failed: {}", stderr.trim()))
    }
}

fn is_missing_container_error(stderr: &str) -> bool {
    stderr.contains("no such container")
        || stderr.contains("no container with name")
        // podman 5.x `inspect` phrasing: `Error: no such object: "name"`
        || stderr.contains("no such object")
        || stderr.contains("does not exist")
        || stderr.contains("not found")
}

fn podman_control_timeout(args: &[&str]) -> Duration {
    args.windows(2)
        .find_map(|pair| {
            (pair[0] == "-t")
                .then(|| pair[1].parse::<u64>().ok())
                .flatten()
        })
        .map(|secs| Duration::from_secs(secs.saturating_add(30)))
        .unwrap_or(PODMAN_CONTROL_TIMEOUT)
}

fn podman_start_timeout(container_name: &str) -> Duration {
    match container_name {
        "immich_server" | "netbird-server" => Duration::from_secs(120),
        _ => PODMAN_CONTROL_TIMEOUT,
    }
}

async fn podman_with_timeout(args: &[&str], timeout: Duration) -> Result<Output> {
    let mut cmd = tokio::process::Command::new("podman");
    cmd.args(args);
    command_with_timeout(cmd, timeout, &format!("podman {}", args.join(" "))).await
}

async fn command_with_timeout(
    mut cmd: tokio::process::Command,
    timeout: Duration,
    description: &str,
) -> Result<Output> {
    cmd.kill_on_drop(true);
    tokio::time::timeout(timeout, cmd.output())
        .await
        .with_context(|| format!("{} timed out after {}s", description, timeout.as_secs()))?
        .with_context(|| format!("Failed to exec {}", description))
}

async fn podman_start_container(container_name: &str) -> Result<Output> {
    if !runtime_host_ports(container_name).is_empty() {
        let mut cmd = tokio::process::Command::new("systemd-run");
        cmd.args([
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            "podman",
            "start",
        ])
        .arg(container_name);
        let scoped = command_with_timeout(
            cmd,
            podman_start_timeout(container_name),
            &format!("systemd-run --user --scope podman start {container_name}"),
        )
        .await;
        if scoped.as_ref().is_ok_and(|out| out.status.success()) {
            return scoped;
        }
        if let Err(err) = &scoped {
            tracing::warn!(
                container = %container_name,
                error = %err,
                "scoped podman start failed; falling back to direct podman start"
            );
        }
    }
    podman_with_timeout(
        &["start", container_name],
        podman_start_timeout(container_name),
    )
    .await
}

async fn do_orchestrator_package_stop(
    orchestrator: &dyn crate::container::traits::ContainerOrchestrator,
    containers: &[String],
    data_dir: &std::path::Path,
) -> Result<()> {
    let mut errors = Vec::new();
    for name in containers {
        let managed =
            crate::container::supervised_update::installed_unit(data_dir, name)?.is_some();
        match orchestrator.stop(name).await {
            Ok(()) => {}
            Err(e) if !managed && is_unknown_app_id_error(&e) => {
                if let Err(e) = do_package_stop(&[name.clone()]).await {
                    errors.push(format!("{}: {:#}", name, e));
                }
            }
            // A member whose container is already gone IS stopped: quadlet
            // stop removes the --rm container before the orchestrator's
            // defensive `podman stop` fallback probes it, and a stack member
            // can be absent outright (stopped earlier, or never revived).
            Err(e) if !managed && is_missing_container_error(&format!("{:#}", e)) => {
                tracing::debug!(container = %name, error = %e, "stop: container already absent — treating as stopped");
            }
            Err(e) => {
                tracing::error!(container = %name, error = %e, "orchestrator stop failed");
                errors.push(format!("{}: {:#}", name, e));
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(anyhow::anyhow!("Stop failed: {}", errors.join("; ")))
    }
}

/// Clear the user-stopped markers package.stop sets for `package_id`: the
/// package id, `names` (what is being started), and every container name in
/// the package's list. Stop marks live container names, which for some stacks
/// differ from the member app ids start works with (podsteadr-app vs
/// podsteadr, immich_server vs immich); a marker left behind keeps the
/// reconcile guard and crash recovery from ever bringing that member back.
async fn clear_package_user_stopped(data_dir: &Path, package_id: &str, names: &[String]) {
    crate::crash_recovery::clear_user_stopped(data_dir, package_id).await;
    for name in names.iter().cloned().chain(all_container_names(package_id)) {
        crate::crash_recovery::clear_user_stopped(data_dir, &name).await;
    }
}

fn orchestrator_app_id(package_id: &str) -> &str {
    match package_id {
        "electrs" | "mempool-electrs" => "electrumx",
        "home-assistant" => "homeassistant",
        _ => package_id,
    }
}

/// Member APP ids (start order) for an orchestrator-managed stack, or None
/// when there's no orchestrator / the id isn't a known stack. Lifecycle ops
/// on stacks must address members by app id so the orchestrator drives the
/// quadlet .service; addressing live container names falls through the
/// unknown-app-id fallback to raw podman stop/start, which races systemd's
/// --rm cleanup (the container is removed on stop, the start half then finds
/// nothing — immich restart, gate 2026-07-09).
fn orchestrator_stack_members(has_orchestrator: bool, package_id: &str) -> Option<Vec<String>> {
    if !has_orchestrator {
        return None;
    }
    let members = super::dependencies::stack_member_app_ids(package_id);
    if members.is_empty() {
        None
    } else {
        Some(members.iter().map(|s| s.to_string()).collect())
    }
}

/// See crate::app_ops::address_caching_dependents — shared with the
/// reconciler, which cascades after its own recreates.
fn address_caching_dependents(package_id: &str) -> &'static [&'static str] {
    crate::app_ops::address_caching_dependents(package_id)
}

/// After a backend start/restart lands, bounce its address-caching dependents
/// (see above). Runs inside the backend worker's op-lock scope and takes each
/// dependent's own op lock — lock order is always backend → dependent, and no
/// dependent op takes a backend lock, so the nesting cannot deadlock.
async fn cascade_restart_address_caching_dependents(
    orchestrator: Option<&Arc<dyn crate::container::traits::ContainerOrchestrator>>,
    state_manager: &crate::state::StateManager,
    data_dir: &std::path::Path,
    backend_id: &str,
) {
    for dep in address_caching_dependents(backend_id) {
        // A user-stopped or not-running dependent holds no live connection —
        // starting it here would override an explicit operator decision.
        if crate::crash_recovery::load_user_stopped(data_dir)
            .await
            .contains(*dep)
        {
            continue;
        }
        let running = match podman_control(&["ps", "--format", "{{.Names}}"]).await {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
                .lines()
                .any(|l| l.trim() == *dep),
            _ => false,
        };
        if !running {
            continue;
        }
        install_log(&format!(
            "CASCADE RESTART: {dep} (backend {backend_id} restarted; {dep} caches its resolved address)"
        ))
        .await;
        let op_lock = app_op_lock(dep);
        let _op_guard = op_lock.lock().await;
        let prev = flip_package_state(state_manager, dep, PackageState::Restarting).await;
        let target = vec![dep.to_string()];
        let result = if let Some(orch) = orchestrator {
            do_orchestrator_package_restart(orch.as_ref(), &target, data_dir).await
        } else {
            do_package_restart(&target).await
        };
        match result {
            Ok(()) => {
                reconcile_companions_for(dep, data_dir).await;
                set_package_state(state_manager, dep, PackageState::Running).await;
            }
            Err(e) => {
                tracing::error!(dependent = %dep, backend = %backend_id, error = %e, "cascade restart failed");
                install_log(&format!("CASCADE RESTART FAIL: {dep} — {e:#}")).await;
                if let Some(prev) = prev {
                    set_package_state(state_manager, dep, prev).await;
                }
            }
        }
    }
}

/// Per-app lifecycle-operation locks. package.start/stop/restart reply
/// immediately and run their multi-container sequences in spawned tasks;
/// unserialized, back-to-back RPCs interleave those sequences (gate run D,
/// 2026-07-09: package.start's member bring-up raced the still-running
/// package.stop's member shutdown — archy-mempool-db was stopped 2 seconds
/// after it started and the mempool stack finished with zero containers).
/// Workers take the app's lock as their first await; tokio's Mutex is fair
/// (FIFO), so queued operations run in RPC arrival order and the final
/// state matches the last request.
/// Registry lives in crate::app_ops so background actors (reconciler) can
/// probe in-flight ops without an api ↔ container dependency cycle.
fn app_op_lock(package_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    crate::app_ops::op_lock(orchestrator_app_id(package_id))
}

fn uses_single_orchestrator_app(package_id: &str) -> bool {
    startup_order(package_id).is_empty()
        && matches!(
            package_id,
            "bitcoin-ui"
                | "electrs-ui"
                | "lnd-ui"
                | "bitcoin-core"
                | "bitcoin-knots"
                | "lnd"
                | "fedimint"
                | "fedimint-gateway"
                | "filebrowser"
                | "electrumx"
                | "electrs"
                | "mempool-electrs"
                | "homeassistant"
                | "home-assistant"
                | "nextcloud"
                | "vaultwarden"
                | "jellyfin"
                | "photoprism"
                | "uptime-kuma"
                | "gitea"
                | "portainer"
                | "meshtastic"
                | "botfights"
        )
}

async fn do_orchestrator_package_restart(
    orchestrator: &dyn crate::container::traits::ContainerOrchestrator,
    to_restart: &[String],
    data_dir: &std::path::Path,
) -> Result<()> {
    for name in to_restart {
        orchestrator.validate_start(name).await?;
    }
    for name in to_restart {
        orchestrator.prepare_restart(name).await?;
    }
    let stop_order: Vec<String> = to_restart.iter().rev().cloned().collect();
    do_orchestrator_package_stop(orchestrator, &stop_order, data_dir).await?;
    do_orchestrator_package_start(orchestrator, to_restart, data_dir).await
}

/// Stop all containers with their per-container graceful-shutdown timeout.
async fn do_package_stop(containers: &[String]) -> Result<()> {
    let mut errors = Vec::new();
    for name in containers {
        match inspect_runtime_container_state(name).await {
            Ok(None) => {
                tracing::debug!(container = %name, "container already absent during stop");
                continue;
            }
            Ok(Some(state)) if matches!(state.as_str(), "exited" | "stopped" | "configured") => {
                tracing::debug!(container = %name, state = %state, "container already stopped");
                continue;
            }
            Ok(Some(_)) => {}
            Err(e) => {
                tracing::warn!(container = %name, error = %e, "failed to inspect before stop")
            }
        }
        tracing::info!(
            "Stopping container: {} (timeout: {}s)",
            name,
            stop_timeout_secs(name)
        );
        let out = match podman_control(&["stop", "-t", stop_timeout_secs(name), name]).await {
            Ok(out) => out,
            Err(e) => {
                tracing::warn!(
                        container = %name,
                        error = %e,
                    "podman stop errored, trying force stop"
                );
                match force_stop_runtime_container(name).await {
                    Ok(()) => {
                        tracing::info!(container = %name, "force stop after stop error succeeded");
                        continue;
                    }
                    Err(force_err) => {
                        tracing::error!(
                            "Failed to stop {}: {}; force stop failed: {}",
                            name,
                            e,
                            force_err
                        );
                        errors.push(format!("{}: {}; force stop failed: {}", name, e, force_err));
                        continue;
                    }
                }
            }
        };
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if is_missing_companion_ok(name, &stderr) {
                tracing::debug!(container = %name, "companion already absent during stop");
                continue;
            }
            tracing::warn!("Failed to stop {}: {}, trying force stop", name, stderr);
            match force_stop_runtime_container(name).await {
                Ok(()) => {
                    tracing::info!(container = %name, "force stop after stop failure succeeded")
                }
                Err(e) => {
                    tracing::error!(
                        "Failed to stop {}: {}; force stop failed: {}",
                        name,
                        stderr,
                        e
                    );
                    errors.push(format!("{}: {}; force stop failed: {}", name, stderr, e));
                }
            }
        }
    }
    if !errors.is_empty() {
        return Err(anyhow::anyhow!("Stop failed: {}", errors.join("; ")));
    }
    Ok(())
}

/// Restart via `podman restart`, falling back to stop+start when restart
/// fails (rootless podman loopback issues).
async fn do_package_restart(containers: &[String]) -> Result<()> {
    let mut errors = Vec::new();
    for name in containers {
        tracing::info!("Restarting container: {}", name);
        repair_before_package_start(name).await;
        wait_before_package_start(name).await;
        let out = podman_control(&["restart", "-t", stop_timeout_secs(name), name])
            .await
            .context(format!("Failed to exec podman restart {}", name))?;

        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if is_missing_companion_ok(name, &stderr) {
                tracing::debug!(container = %name, "companion absent during restart; reconcile will recreate it");
                continue;
            }
            tracing::warn!(
                "podman restart {} failed: {}, trying stop+start",
                name,
                stderr
            );
            // Fallback: stop then start
            let _ = podman_control(&["stop", "-t", stop_timeout_secs(name), name]).await;
            wait_before_package_start(name).await;
            let start_out = podman_start_container(name)
                .await
                .context(format!("Failed to exec podman start {}", name))?;
            if !start_out.status.success() {
                let start_err = String::from_utf8_lossy(&start_out.stderr)
                    .trim()
                    .to_string();
                cleanup_start_conflict(name, &start_err).await;
                if is_missing_companion_ok(name, &start_err) {
                    tracing::debug!(container = %name, "companion absent during restart fallback; reconcile will recreate it");
                    continue;
                }
                tracing::error!("stop+start {} also failed: {}", name, start_err);
                errors.push(format!("{}: {}", name, start_err));
            } else {
                tracing::info!("Restarted {} via stop+start fallback", name);
            }
        }
        ensure_runtime_host_port_listener(name).await?;
    }
    if containers.iter().any(|name| name == "indeedhub") {
        super::install::patch_indeedhub_nostr_provider().await;
    }
    if !errors.is_empty() {
        return Err(anyhow::anyhow!("Restart failed: {}", errors.join("; ")));
    }
    Ok(())
}

fn is_unknown_app_id_error(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|cause| cause.to_string().contains("unknown app_id"))
}

async fn repair_before_package_start(container_name: &str) {
    match container_name {
        "btcpay-server" | "archy-nbxplorer" => repair_btcpay_dirs().await,
        "indeedhub" => repair_indeedhub_network().await,
        "immich_server" => repair_immich_dirs().await,
        "netbird" => repair_netbird_network().await,
        "grafana" => {
            repair_grafana_dirs().await;
        }
        "nextcloud" => {
            repair_nextcloud_dirs().await;
        }
        "nginx-proxy-manager" => repair_nginx_proxy_manager_container().await,
        _ => {}
    }
    // Reap this app's ghost containers before anything tries to start it.
    // A ghost (process tree alive, podman record gone) still owns the
    // published port and the data-dir file locks, so the replacement either
    // fails to bind (`address already in use`) or starts and dies on the
    // lock — and `Restart=always` loops it there forever. Ordered before
    // starting the replacement. A port sweep cannot distinguish a ghost
    // from the dashboard gate or another live app and must never kill it.
    crate::container::ghost_reaper::reap_for_app(container_name).await;
}

async fn wait_before_package_start(container_name: &str) {
    match container_name {
        "indeedhub" => wait_for_indeedhub_dependency_dns().await,
        "immich_server" => wait_for_immich_dependencies().await,
        "netbird" => wait_for_netbird_dependency_dns().await,
        _ => {}
    }
}

async fn wait_for_indeedhub_dependency_dns() {
    for _ in 0..30 {
        if indeedhub_frontend_dependencies_running().await {
            super::stacks::repair_indeedhub_network_aliases().await;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }

    for _ in 0..30 {
        let ready = podman_with_timeout(
            &["exec", "indeedhub-minio", "getent", "hosts", "minio"],
            Duration::from_secs(5),
        )
        .await
        .map(|out| out.status.success())
        .unwrap_or(false);
        if ready {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
}

async fn indeedhub_frontend_dependencies_running() -> bool {
    for container in ["indeedhub-minio", "indeedhub-redis", "indeedhub-api"] {
        if !container_is_running(container).await {
            return false;
        }
    }
    true
}

async fn container_is_running(container: &str) -> bool {
    let Ok(output) = podman_with_timeout(
        &["inspect", container, "--format", "{{.State.Status}}"],
        Duration::from_secs(5),
    )
    .await
    else {
        return false;
    };

    output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == "running"
}

async fn wait_for_netbird_dependency_dns() {
    for _ in 0..30 {
        if container_is_running("netbird-server").await
            && container_is_running("netbird-dashboard").await
        {
            super::stacks::repair_netbird_network_aliases().await;
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            return;
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
}

async fn wait_for_immich_dependencies() {
    for _ in 0..60 {
        if immich_postgres_ready().await && immich_redis_ready().await {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
}

async fn immich_postgres_ready() -> bool {
    if container_health_is_healthy("immich_postgres").await {
        return true;
    }

    let Ok(output) = podman_with_timeout(
        &[
            "exec",
            "immich_postgres",
            "pg_isready",
            "-U",
            "postgres",
            "-d",
            "immich",
        ],
        Duration::from_secs(5),
    )
    .await
    else {
        return false;
    };
    output.status.success()
}

async fn immich_redis_ready() -> bool {
    if container_health_is_healthy("immich_redis").await {
        return true;
    }

    let Ok(output) = podman_with_timeout(
        &["exec", "immich_redis", "valkey-cli", "ping"],
        Duration::from_secs(5),
    )
    .await
    else {
        return false;
    };
    output.status.success() && String::from_utf8_lossy(&output.stdout).contains("PONG")
}

async fn container_health_is_healthy(container: &str) -> bool {
    let Ok(output) = podman_with_timeout(
        &[
            "inspect",
            container,
            "--format",
            "{{if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}}",
        ],
        Duration::from_secs(5),
    )
    .await
    else {
        return false;
    };

    output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == "healthy"
}

async fn repair_netbird_network() {
    super::stacks::repair_netbird_network_aliases().await;
}

async fn repair_nginx_proxy_manager_container() {
    // Quadlet owns managed containers; its backed-up reconciliation applies
    // port and mount changes. Never remove a systemd-owned container here.
    if crate::container::quadlet::unit_exists("nginx-proxy-manager").await {
        return;
    }
    // Serialize repair so a second caller cannot overlap a replacement.
    static REPAIR: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _repair = REPAIR.lock().await;
    if !nginx_proxy_manager_has_legacy_admin_port().await {
        return;
    }
    if let Err(error) = repair_legacy_nginx_proxy_manager().await {
        tracing::warn!(error = %error, "NPM legacy repair failed; persistent state preserved");
    }
}

const NPM_PREVIOUS_CONTAINER: &str = "archy-npm-upgrade-previous";

async fn restore_failed_npm_repair() -> Result<()> {
    let removed = podman_control(&["rm", "-f", "--ignore", "nginx-proxy-manager"]).await?;
    anyhow::ensure!(
        removed.status.success(),
        "cannot remove failed NPM replacement; previous container retained"
    );
    let renamed =
        podman_control(&["rename", NPM_PREVIOUS_CONTAINER, "nginx-proxy-manager"]).await?;
    anyhow::ensure!(
        renamed.status.success(),
        "cannot restore previous NPM container name"
    );
    let started = podman_control(&["start", "nginx-proxy-manager"]).await?;
    anyhow::ensure!(
        started.status.success(),
        "previous NPM container restored but failed to start"
    );
    Ok(())
}

async fn repair_legacy_nginx_proxy_manager() -> Result<()> {
    let previous = podman_control(&["container", "exists", NPM_PREVIOUS_CONTAINER]).await?;
    anyhow::ensure!(previous.status.code() == Some(1),
        "NPM previous-container slot is occupied or cannot be inspected; preserve it and review interrupted repair before proceeding");
    let inspection = podman_control(&[
        "inspect",
        "nginx-proxy-manager",
        "--format",
        "{{json .Config.Env}}",
    ])
    .await?;
    anyhow::ensure!(
        inspection.status.success(),
        "cannot preserve NPM environment before repair"
    );
    let environment: Vec<String> =
        serde_json::from_slice(&inspection.stdout).context("invalid original NPM environment")?;
    let environment = npm_repair_environment(&environment)?;
    let storage = crate::container::npm::resolve_storage().await?;
    let mut manifest: archipelago_container::AppManifest = serde_yaml::from_str(include_str!(
        "../../../../../../apps/nginx-proxy-manager/manifest.yml"
    ))?;
    storage.apply(&mut manifest)?;
    let stopped = podman_control(&["stop", "--time", "30", "nginx-proxy-manager"]).await?;
    anyhow::ensure!(
        stopped.status.success(),
        "could not stop NPM for a consistent backup"
    );
    if let Err(error) = crate::container::migration_backup::snapshot(
        &manifest,
        std::path::Path::new("/var/lib/archipelago"),
        None,
    )
    .await
    {
        let _ = podman_control(&["start", "nginx-proxy-manager"]).await;
        return Err(error);
    }
    // Keep the original runtime definition for rollback, including its operator
    // options. Never delete it before the replacement has become ready.
    let renamed = podman_control(&["rename", "nginx-proxy-manager", NPM_PREVIOUS_CONTAINER]).await;
    if !renamed.as_ref().is_ok_and(|out| out.status.success()) {
        let _ = podman_control(&["start", "nginx-proxy-manager"]).await;
        anyhow::bail!("could not retain legacy NPM runtime; state backup preserved, inspect both container names before retrying");
    }
    let replacement = async {
        recreate_nginx_proxy_manager_container(&storage, &environment).await?;
        anyhow::ensure!(
            wait_for_runtime_host_port("nginx-proxy-manager", 8081, 180).await,
            "replacement NPM admin listener did not become ready"
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if let Err(error) = replacement {
        restore_failed_npm_repair()
            .await
            .context("restoring previous NPM after replacement failure")?;
        return Err(error);
    }
    let removed = podman_control(&["rm", NPM_PREVIOUS_CONTAINER]).await?;
    anyhow::ensure!(
        removed.status.success(),
        "replacement ready but previous NPM cleanup failed; rollback container retained"
    );
    Ok(())
}

async fn nginx_proxy_manager_has_legacy_admin_port() -> bool {
    if let Ok(output) = podman_control(&["port", "nginx-proxy-manager", "81/tcp"]).await {
        if output.status.success()
            && String::from_utf8_lossy(&output.stdout).lines().any(|line| {
                line.rsplit(':')
                    .next()
                    .is_some_and(|port| port.trim() == "81")
            })
        {
            return true;
        }
    }

    let Ok(output) = podman_control(&[
        "ps",
        "-a",
        "--format",
        "{{.Ports}}",
        "--filter",
        "name=^nginx-proxy-manager$",
    ])
    .await
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let ports = String::from_utf8_lossy(&output.stdout);
    ports.contains(":81->81/tcp") || ports.contains(":8443->443/tcp")
}

fn npm_repair_environment(values: &[String]) -> Result<Vec<(String, String)>> {
    values.iter().map(|value| {
        let (key, value) = value.split_once('=').context("invalid NPM environment entry")?;
        anyhow::ensure!(!key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
            "unsupported NPM environment name; original container preserved");
        anyhow::ensure!(!value.contains(['\n', '\r', '\0']),
            "NPM environment requires explicit migration of a multiline value; original container preserved");
        Ok((key.to_owned(), value.to_owned()))
    }).collect()
}

struct NpmRepairEnvironmentFile(std::path::PathBuf);

impl NpmRepairEnvironmentFile {
    fn create(environment: &[(String, String)]) -> Result<Self> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let path = std::env::temp_dir().join(format!(".archy-npm-env-{}", uuid::Uuid::new_v4()));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let guard = Self(path);
        for (key, value) in environment {
            writeln!(file, "{key}={value}")?;
        }
        file.sync_all()?;
        Ok(guard)
    }
}

impl Drop for NpmRepairEnvironmentFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn recreate_nginx_proxy_manager_container(
    storage: &crate::container::npm::Storage,
    environment: &[(String, String)],
) -> Result<()> {
    // Existing directories and ownership came from the active runtime. Never
    // create a second database tree or recursively rewrite data permissions.
    for directory in [&storage.data, &storage.certificates] {
        anyhow::ensure!(
            std::path::Path::new(directory).is_dir(),
            "NPM persistent directory is missing"
        );
    }

    // This repair changes connectivity, not NPM's application version. Keep
    // the exact old image so rollback never starts an older binary against a
    // database that an incidental mutable-tag update may have migrated.
    let image_output =
        podman_control(&["inspect", NPM_PREVIOUS_CONTAINER, "--format", "{{.Image}}"]).await?;
    anyhow::ensure!(
        image_output.status.success(),
        "cannot resolve original NPM image for repair"
    );
    let image = String::from_utf8(image_output.stdout)?.trim().to_string();
    anyhow::ensure!(!image.is_empty(), "original NPM image is missing");
    let mut args = vec![
        "run".to_string(),
        "-d".to_string(),
        "--name".to_string(),
        "nginx-proxy-manager".to_string(),
        "--restart=unless-stopped".to_string(),
        "--network=slirp4netns:allow_host_loopback=true,cidr=169.254.1.0/24".to_string(),
        "--cap-drop=ALL".to_string(),
        "--security-opt=no-new-privileges:true".to_string(),
        "--pids-limit=4096".to_string(),
    ];
    args.extend(get_app_capabilities("nginx-proxy-manager"));
    args.extend([
        "-p".to_string(),
        "127.0.0.1:8081:81".to_string(),
        "-p".to_string(),
        "127.0.0.1:8088:80".to_string(),
        "-p".to_string(),
        "127.0.0.1:8444:443".to_string(),
        "-v".to_string(),
        format!("{}:/data", storage.data),
        "-v".to_string(),
        format!("{}:/etc/letsencrypt", storage.certificates),
        "--memory".to_string(),
        get_memory_limit("nginx-proxy-manager").to_string(),
        "--cpus=2".to_string(),
    ]);
    args.extend(get_health_check_args("nginx-proxy-manager", ""));
    // Keep values out of argv/logs AND out of Podman's host environment
    // (a container's PATH or LD_PRELOAD must never alter the host command).
    let env_file = NpmRepairEnvironmentFile::create(environment)?;
    args.extend([
        "--env-file".to_string(),
        env_file.0.to_string_lossy().into_owned(),
    ]);
    args.push(image);

    let mut command = tokio::process::Command::new("podman");
    command.args(&args);
    let output = command_with_timeout(command, Duration::from_secs(120), "NPM replacement").await?;
    if !output.status.success() {
        anyhow::bail!(
            "podman run nginx-proxy-manager failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

async fn ensure_runtime_host_port_listener(container_name: &str) -> Result<()> {
    let Some(port) = runtime_host_ports(container_name).into_iter().next() else {
        return Ok(());
    };

    if wait_for_runtime_host_port(container_name, port, 10).await {
        return Ok(());
    }

    install_log(&format!(
        "START REPAIR: {} — host port {} missing after start; restarting container",
        container_name, port
    ))
    .await;
    let output = podman_control(&["restart", container_name])
        .await
        .context("failed to restart container after missing host port")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow::anyhow!(
            "Container {} host port {} was not listening and restart failed: {}",
            container_name,
            port,
            stderr.trim()
        ));
    }

    if wait_for_runtime_host_port(container_name, port, 60).await {
        install_log(&format!(
            "START REPAIR OK: {} — host port {} is listening after restart",
            container_name, port
        ))
        .await;
        return Ok(());
    }

    Err(anyhow::anyhow!(
        "Container {} is running but host port {} is not listening",
        container_name,
        port
    ))
}

fn runtime_host_ports(container_name: &str) -> Vec<u16> {
    let manifest_ports = manifest_host_ports(container_name);
    if !manifest_ports.is_empty() {
        return with_legacy_extra_ports(container_name, manifest_ports);
    }

    let ports = match container_name {
        "grafana" => vec![3000],
        "homeassistant" | "home-assistant" => vec![8123],
        "jellyfin" => vec![8096],
        "searxng" => vec![8888],
        "uptime-kuma" => vec![3002],
        "vaultwarden" => vec![8082],
        "gitea" => vec![3001, 2222, 3000],
        "nextcloud" => vec![8085],
        "nginx-proxy-manager" => vec![8081, 8088, 8444],
        _ => Vec::new(),
    };
    ports
}

fn with_legacy_extra_ports(container_name: &str, mut ports: Vec<u16>) -> Vec<u16> {
    if container_name == "gitea" && !ports.contains(&3000) {
        ports.push(3000);
    }
    if container_name == "nginx-proxy-manager" {
        for port in [8088, 8444] {
            if !ports.contains(&port) {
                ports.push(port);
            }
        }
    }
    ports
}

fn manifest_host_ports(container_name: &str) -> Vec<u16> {
    for apps_dir in manifest_apps_dirs() {
        let Ok(entries) = std::fs::read_dir(apps_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path().join("manifest.yml");
            let Ok(contents) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(manifest) = AppManifest::parse(&contents) else {
                continue;
            };
            if manifest_container_name(&manifest) == container_name {
                return manifest.app.ports.iter().map(|p| p.host).collect();
            }
        }
    }
    Vec::new()
}

pub(super) fn manifest_apps_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::new();
    if let Some(root) = std::env::var_os("ARCHIPELAGO_APPS_DIR") {
        dirs.push(root.into());
    }
    // Cargo exposes this at compile time, not when an already-built isolated
    // test executable is launched from a different working directory.
    dirs.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps"));
    dirs.extend([
        Path::new("apps").to_path_buf(),
        Path::new("/opt/archipelago/apps").to_path_buf(),
        Path::new("/opt/archipelago/web-ui/archipelago-runtime/apps").to_path_buf(),
    ]);
    dirs
}

fn manifest_container_name(manifest: &AppManifest) -> String {
    if let Some(v) = manifest.app.extensions.get("container_name") {
        if let Some(s) = v.as_str() {
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    match manifest.app.id.as_str() {
        "bitcoin-ui" | "electrs-ui" | "lnd-ui" => format!("archy-{}", manifest.app.id),
        id => id.to_string(),
    }
}

async fn wait_for_runtime_host_port(container_name: &str, port: u16, timeout_secs: u64) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);
    loop {
        let ready = match container_name {
            "uptime-kuma" => http_host_port_ready(port, "/").await,
            "nginx-proxy-manager" => http_host_port_ready(port, "/api/").await,
            _ => tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .is_ok(),
        };
        if ready {
            return true;
        }

        if std::time::Instant::now() >= deadline {
            return false;
        }

        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

async fn http_host_port_ready(port: u16, path: &str) -> bool {
    let Ok(Ok(mut stream)) = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        tokio::net::TcpStream::connect(("127.0.0.1", port)),
    )
    .await
    else {
        return false;
    };

    let request = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    if stream.write_all(request.as_bytes()).await.is_err() {
        return false;
    }

    let mut buf = [0u8; 128];
    let Ok(Ok(n)) =
        tokio::time::timeout(std::time::Duration::from_secs(3), stream.read(&mut buf)).await
    else {
        return false;
    };
    if n == 0 {
        return false;
    }
    let head = String::from_utf8_lossy(&buf[..n]);
    head.starts_with("HTTP/1.1 2")
        || head.starts_with("HTTP/1.1 3")
        || head.starts_with("HTTP/1.0 2")
        || head.starts_with("HTTP/1.0 3")
}

async fn repair_btcpay_dirs() {
    let _ = tokio::process::Command::new("sudo")
        .args([
            "mkdir",
            "-p",
            "/var/lib/archipelago/btcpay/Main",
            "/var/lib/archipelago/nbxplorer/Main",
        ])
        .output()
        .await;
    for dir in [
        "/var/lib/archipelago/btcpay",
        "/var/lib/archipelago/nbxplorer",
    ] {
        let _ = tokio::process::Command::new("sudo")
            .args(["chown", "-R", "1000:1000", dir])
            .output()
            .await;
    }
    repair_btcpay_database_password().await;
}

async fn repair_grafana_dirs() {
    let _ = tokio::process::Command::new("sudo")
        .args(["mkdir", "-p", "/var/lib/archipelago/grafana"])
        .output()
        .await;
    let podman_chown = podman_control(&[
        "unshare",
        "chown",
        "-R",
        "472:472",
        "/var/lib/archipelago/grafana",
    ])
    .await;
    if !podman_chown.as_ref().is_ok_and(|o| o.status.success()) {
        let _ = tokio::process::Command::new("sudo")
            .args([
                "chown",
                "-R",
                "100471:100471",
                "/var/lib/archipelago/grafana",
            ])
            .output()
            .await;
    }
}

async fn repair_nextcloud_dirs() {
    let _ = tokio::process::Command::new("sudo")
        .args(["mkdir", "-p", "/var/lib/archipelago/nextcloud"])
        .output()
        .await;
    let podman_chown = podman_control(&[
        "unshare",
        "chown",
        "-R",
        "33:33",
        "/var/lib/archipelago/nextcloud",
    ])
    .await;
    if !podman_chown.as_ref().is_ok_and(|o| o.status.success()) {
        let _ = tokio::process::Command::new("sudo")
            .args([
                "chown",
                "-R",
                "100032:100032",
                "/var/lib/archipelago/nextcloud",
            ])
            .output()
            .await;
    }
}

async fn repair_immich_dirs() {
    let _ = tokio::process::Command::new("sudo")
        .args(["mkdir", "-p", "/var/lib/archipelago/immich"])
        .output()
        .await;
    let podman_chown = podman_control(&[
        "unshare",
        "chown",
        "-R",
        "0:0",
        "/var/lib/archipelago/immich",
    ])
    .await;
    if !podman_chown.as_ref().is_ok_and(|o| o.status.success()) {
        let _ = tokio::process::Command::new("sudo")
            .args(["chown", "-R", "1000:1000", "/var/lib/archipelago/immich"])
            .output()
            .await;
    }
}

async fn repair_btcpay_database_password() {
    let Ok(db_pass) =
        tokio::fs::read_to_string("/var/lib/archipelago/secrets/btcpay-db-password").await
    else {
        return;
    };
    let db_pass = db_pass.trim();
    if db_pass.is_empty() {
        return;
    }

    let _ = podman_control(&["start", "archy-btcpay-db"]).await;
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;

    let escaped = db_pass.replace('\'', "''");
    let sql = format!("ALTER USER btcpay WITH PASSWORD '{}';", escaped);
    let _ = podman_control(&[
        "exec",
        "archy-btcpay-db",
        "psql",
        "-U",
        "btcpay",
        "-d",
        "btcpay",
        "-c",
        &sql,
    ])
    .await;
    let _ = podman_control(&[
        "exec",
        "archy-btcpay-db",
        "createdb",
        "-U",
        "btcpay",
        "nbxplorer",
    ])
    .await;
}

async fn repair_indeedhub_network() {
    super::stacks::repair_indeedhub_network_aliases().await;
}

async fn cleanup_start_conflict(container_name: &str, stderr: &str) {
    if !stderr.contains("address already in use") && !stderr.contains("pasta failed") {
        return;
    }

    // Only reap processes proven to belong to an absent container. The app
    // gate shares the app's port on other addresses and lives in this daemon;
    // killing port owners (or matching argv with pkill) kills the dashboard.
    crate::container::ghost_reaper::reap_for_app(container_name).await;
}

pub(super) fn is_missing_companion_ok(name: &str, stderr: &str) -> bool {
    matches!(
        name,
        "archy-bitcoin-ui" | "archy-lnd-ui" | "archy-electrs-ui"
    ) && stderr.contains("no container with name or ID")
}

/// Flip the primary package entry's state and return the pre-transition
/// state for revert on error. Mirrors `transitional::flip_to_transitional`
/// but lives here because the package path keys by `package_id` (which may
/// differ from the container name used by orchestrator-level entries).
async fn flip_package_state(
    state_manager: &crate::state::StateManager,
    package_id: &str,
    transitional: PackageState,
) -> Option<PackageState> {
    state_manager
        .mutate_data(|data| {
            let prev = data.package_data.get(package_id).map(|e| e.state.clone());
            if let Some(entry) = data.package_data.get_mut(package_id) {
                entry.ui_ready = Some(false);
                entry.state = transitional;
            }
            prev
        })
        .await
}

/// Write the package entry's final state. No-op if the entry has since
/// been removed (uninstall race).
async fn set_package_state(
    state_manager: &crate::state::StateManager,
    package_id: &str,
    new_state: PackageState,
) {
    state_manager
        .mutate_data(|data| {
            if let Some(entry) = data.package_data.get_mut(package_id) {
                if entry.state != new_state {
                    if new_state != PackageState::Running {
                        entry.ui_ready = Some(false);
                    }
                    entry.state = new_state;
                }
            }
        })
        .await
}

pub(super) async fn reconcile_companions_for(package_id: &str, data_dir: &Path) {
    let app_ids = match package_id {
        "bitcoin" | "bitcoin-core" => vec!["bitcoin-core".to_string(), "bitcoin-ui".to_string()],
        "bitcoin-knots" => vec!["bitcoin-knots".to_string(), "bitcoin-ui".to_string()],
        "lnd" => vec!["lnd".to_string(), "lnd-ui".to_string()],
        "electrumx" | "electrs" | "mempool-electrs" => {
            vec!["electrumx".to_string(), "electrs-ui".to_string()]
        }
        _ => return,
    };
    for (companion, err) in crate::container::companion::reconcile(&app_ids, data_dir).await {
        tracing::warn!(companion = %companion, error = %err, "companion reconcile failed");
    }
}

pub(super) fn orchestrator_uninstall_app_ids(package_id: &str) -> Vec<String> {
    match package_id {
        "bitcoin" | "bitcoin-core" => vec!["bitcoin-core".into(), "bitcoin-ui".into()],
        "bitcoin-knots" => vec!["bitcoin-knots".into(), "bitcoin-ui".into()],
        "lnd" => vec!["lnd".into(), "lnd-ui".into()],
        "electrumx" | "electrs" | "mempool-electrs" => {
            vec!["electrumx".into(), "electrs-ui".into()]
        }
        "mempool" | "mempool-web" => vec![
            "mempool-api".into(),
            "archy-mempool-web".into(),
            "archy-mempool-db".into(),
        ],
        "btcpay-server" | "btcpayserver" | "btcpay" => vec![
            "btcpay-server".into(),
            "archy-nbxplorer".into(),
            "archy-btcpay-db".into(),
        ],
        "fedimint" => vec!["fedimint".into(), "fedimint-gateway".into()],
        // IndeedHub: 7-container stack; same rationale as immich below —
        // without this, uninstalling "indeedhub" leaves the six companions
        // enabled for the reconciler to resurrect forever.
        "indeedhub" => vec![
            "indeedhub-postgres".into(),
            "indeedhub-redis".into(),
            "indeedhub-minio".into(),
            "indeedhub-relay".into(),
            "indeedhub-api".into(),
            "indeedhub-ffmpeg".into(),
            "indeedhub".into(),
        ],
        // Immich: multi-container stack, mirrors `immich_stack_app_ids` in
        // stacks.rs. Without this, uninstalling "immich" only disabled the
        // orchestrator-tracked "immich" app_id — "immich-postgres" and
        // "immich-redis" stayed enabled, so the boot reconciler kept
        // restarting their leftover stopped containers forever after the
        // generic uninstall path stopped them (`.198`, 2026-07-01).
        "immich" => vec![
            "immich-postgres".into(),
            "immich-redis".into(),
            "immich".into(),
        ],
        // podsteadr: 4-member stack; same rationale as immich — without this,
        // uninstalling "podsteadr" leaves blossom, mediamtx and the player
        // enabled for the reconciler to resurrect forever.
        "podsteadr" => vec![
            "podsteadr-blossom".into(),
            "podsteadr-mediamtx".into(),
            "podsteadr-player".into(),
            "podsteadr".into(),
        ],
        _ => vec![package_id.to_string()],
    }
}

/// Publish residual cleanup failures in the same revision that removes the app.
fn finish_uninstall_state(
    data: &mut crate::data_model::DataModel,
    package_id: &str,
    cleanup_errors: &[String],
) {
    let names = super::config::all_container_names(package_id);
    data.package_data.retain(|key, _| {
        key != package_id
            && !names
                .iter()
                .any(|name| name.strip_prefix("archy-").unwrap_or(name) == key.as_str())
    });
    if !cleanup_errors.is_empty() {
        data.notifications.push(crate::data_model::Notification {
            id: format!("uninstall-cleanup-{package_id}"),
            level: crate::data_model::NotificationLevel::Error,
            title: format!("{package_id} cleanup incomplete"),
            message: cleanup_errors.join("\n"),
            timestamp: chrono::Utc::now().to_rfc3339(),
            app_id: Some(package_id.to_string()),
        });
        let excess = data.notifications.len().saturating_sub(20);
        data.notifications.drain(..excess);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn uninstall_cleanup_error_reaches_notifications() {
        let mut data = crate::data_model::DataModel::new();
        super::finish_uninstall_state(&mut data, "searxng", &[]);
        assert!(data.notifications.is_empty());
        super::finish_uninstall_state(&mut data, "searxng", &["Could not remove app data".into()]);
        let notification = data.notifications.last().unwrap();
        assert_eq!(notification.app_id.as_deref(), Some("searxng"));
        assert_eq!(
            notification.level,
            crate::data_model::NotificationLevel::Error
        );
        assert_eq!(notification.message, "Could not remove app data");
    }

    #[tokio::test]
    async fn lifecycle_admission_queued_start_rechecks_uninstall_before_markers() {
        use crate::container::update_transaction::Guard;
        let dir = tempfile::tempdir().unwrap();
        let id = "queued-installation-proof";
        let targets = vec![id.to_owned()];
        crate::crash_recovery::mark_installed(dir.path(), id).await;
        crate::crash_recovery::mark_user_stopped(dir.path(), id).await;
        super::validate_package_start(None, dir.path(), id, &targets)
            .await
            .unwrap();
        let uninstall = Guard::acquire(dir.path()).unwrap();
        let queued = super::admit_within(dir.path(), id, Duration::from_millis(1))
            .await
            .unwrap();
        assert!(matches!(queued, super::Admission::Deferred(..)));
        crate::crash_recovery::mark_user_uninstalled(dir.path(), id).await;
        crate::crash_recovery::clear_installed(dir.path(), id).await;
        let stopped = tokio::fs::read(dir.path().join("user-stopped.json"))
            .await
            .unwrap();
        let removed = tokio::fs::read(dir.path().join("user-uninstalled.json"))
            .await
            .unwrap();
        drop(uninstall);
        let _held = queued.into_guard().await.unwrap();
        assert!(
            super::validate_package_start(None, dir.path(), id, &targets)
                .await
                .unwrap_err()
                .to_string()
                .contains("uninstalled")
        );
        assert_eq!(
            tokio::fs::read(dir.path().join("user-stopped.json"))
                .await
                .unwrap(),
            stopped
        );
        assert_eq!(
            tokio::fs::read(dir.path().join("user-uninstalled.json"))
                .await
                .unwrap(),
            removed
        );
    }

    #[tokio::test]
    async fn start_clears_stop_markers_on_container_names_that_differ_from_app_ids() {
        let dir = tempfile::tempdir().unwrap();
        // What package.stop marks for podsteadr: the package id, the live
        // container names, and the stack's member app ids.
        for name in [
            "podsteadr",
            "podsteadr-app",
            "podsteadr-player",
            "podsteadr-mediamtx",
            "podsteadr-blossom",
            "unrelated-app",
        ] {
            crate::crash_recovery::mark_user_stopped(dir.path(), name).await;
        }
        // package.start works with member app ids only.
        let members: Vec<String> = [
            "podsteadr-blossom",
            "podsteadr-mediamtx",
            "podsteadr-player",
            "podsteadr",
        ]
        .map(String::from)
        .to_vec();
        super::clear_package_user_stopped(dir.path(), "podsteadr", &members).await;
        let left = crate::crash_recovery::load_user_stopped(dir.path()).await;
        assert_eq!(
            left,
            std::collections::HashSet::from(["unrelated-app".to_string()])
        );
    }
    #[test]
    fn npm_environment_backup_is_private_exact_and_removed_on_drop() {
        use std::os::unix::fs::PermissionsExt;
        let values = vec![
            "DB_PASSWORD=fixture=a b".to_string(),
            "PATH=/container/only".to_string(),
        ];
        let parsed = super::npm_repair_environment(&values).unwrap();
        let host_path = std::env::var_os("PATH");
        let path = {
            let file = super::NpmRepairEnvironmentFile::create(&parsed).unwrap();
            assert_eq!(
                std::fs::metadata(&file.0).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                std::fs::read_to_string(&file.0).unwrap(),
                "DB_PASSWORD=fixture=a b\nPATH=/container/only\n"
            );
            assert_eq!(std::env::var_os("PATH"), host_path);
            file.0.clone()
        };
        assert!(!path.exists());
        for value in [
            "INVALID",
            "=empty key",
            "KEY=value\nINJECTED=true",
            "--env=value",
        ] {
            assert!(super::npm_repair_environment(&[value.to_string()]).is_err());
        }
    }
    use super::*;

    #[tokio::test]
    async fn busy_lifecycle_lock_defers_the_command_to_its_background_task() {
        use crate::container::update_transaction::Guard;
        let dir = tempfile::tempdir().unwrap();
        let wait = Duration::from_millis(100);

        // Free lock: admitted on the spot.
        assert!(matches!(
            super::admit_within(dir.path(), "podsteadr", wait)
                .await
                .unwrap(),
            super::Admission::Now(..)
        ));

        // Held past the short wait: still accepted, deferred.
        let held = Guard::acquire(dir.path()).unwrap();
        let admission = super::admit_within(dir.path(), "podsteadr", wait)
            .await
            .unwrap();
        assert!(matches!(admission, super::Admission::Deferred(..)));

        // The background task gets the lock once the holder lets go.
        let task = tokio::spawn(async move { admission.into_guard().await.map(drop) });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!task.is_finished());
        drop(held);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("deferred command never got the lock")
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_command_sent_after_a_deferred_one_runs_after_it() {
        use crate::container::update_transaction::Guard;
        let dir = tempfile::tempdir().unwrap();
        let wait = Duration::from_millis(100);
        let app = "op-order-test";
        let ran = Arc::new(std::sync::Mutex::new(Vec::new()));

        // A reconcile step holds the lifecycle lock: the Stop is deferred.
        let held = Guard::acquire(dir.path()).unwrap();
        let stop = super::admit_within(dir.path(), app, wait).await.unwrap();
        assert!(matches!(stop, super::Admission::Deferred(..)));
        let log = ran.clone();
        let stop_task = tokio::spawn(async move {
            let _held = stop.into_guard().await.unwrap();
            log.lock().unwrap().push("stop");
            tokio::time::sleep(Duration::from_millis(200)).await;
        });

        // The Start sent next must queue behind it, not race it for the lock.
        let start = super::admit_within(dir.path(), app, wait).await.unwrap();
        assert!(matches!(start, super::Admission::Queued(..)));
        let log = ran.clone();
        let start_task = tokio::spawn(async move {
            let _held = start.into_guard().await.unwrap();
            log.lock().unwrap().push("start");
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(held);
        tokio::time::timeout(Duration::from_secs(5), async {
            stop_task.await.unwrap();
            start_task.await.unwrap();
        })
        .await
        .expect("queued commands never ran");
        assert_eq!(*ran.lock().unwrap(), vec!["stop", "start"]);

        // Once both are done the next command is admitted directly again.
        assert!(matches!(
            super::admit_within(dir.path(), app, wait).await.unwrap(),
            super::Admission::Now(..)
        ));
    }

    #[tokio::test]
    async fn queued_commands_preserve_admission_order_when_workers_start_reversed() {
        let dir = tempfile::tempdir().unwrap();
        let wait = Duration::from_millis(10);
        let app = "reversed-worker-order-test";
        let first = super::admit_within(dir.path(), app, wait).await.unwrap();
        let second = super::admit_within(dir.path(), app, wait).await.unwrap();
        let third = super::admit_within(dir.path(), app, wait).await.unwrap();
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let third_log = log.clone();
        let third_task = tokio::spawn(async move {
            let _held = third.into_guard().await.unwrap();
            third_log.lock().unwrap().push(3);
        });
        // Poll the later worker first while the first admission holds the turn.
        tokio::task::yield_now().await;
        drop(first);
        tokio::task::yield_now().await;
        assert!(
            !third_task.is_finished(),
            "third command overtook unstarted second worker"
        );
        let second_log = log.clone();
        let second_task = tokio::spawn(async move {
            let _held = second.into_guard().await.unwrap();
            second_log.lock().unwrap().push(2);
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            second_task.await.unwrap();
            third_task.await.unwrap();
        })
        .await
        .unwrap();
        assert_eq!(*log.lock().unwrap(), vec![2, 3]);
    }

    #[tokio::test]
    async fn port_conflict_cleanup_preserves_live_host_listener() {
        // The previous ss|kill sweep terminated the daemon's app gate on a
        // restart. Keep a real listening socket owned by this test process.
        let listener = tokio::net::TcpListener::bind("127.0.0.2:2342")
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        cleanup_start_conflict("photoprism", "address already in use").await;
        let client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let _connection = listener.accept().await.unwrap();
        drop(client);
    }

    #[test]
    fn missing_container_classifier_covers_podman5_phrasings() {
        // Regression (.228 gate 2026-07-08): podman 5.x `inspect` on a missing
        // container says `Error: no such object: "mempool"` — the classifier
        // missed it, so a plain missing container surfaced as a hard inspect
        // error and package.start aborted instead of proceeding to recreate.
        assert!(is_missing_container_error(
            "Error: no such object: \"mempool\""
        ));
        assert!(is_missing_container_error(
            "Error: no such container mempool"
        ));
        assert!(is_missing_container_error(
            "Error: no container with name or id \"x\" found"
        ));
        assert!(!is_missing_container_error("Error: OCI runtime error"));
    }

    #[test]
    fn single_app_uninstall_targets_its_declarative_unit() {
        assert_eq!(orchestrator_uninstall_app_ids("cuprate"), vec!["cuprate"]);
    }

    #[test]
    fn runtime_host_ports_are_manifest_derived_for_public_apps() {
        assert_eq!(runtime_host_ports("photoprism"), vec![2342]);
        assert_eq!(runtime_host_ports("jellyfin"), vec![8096]);
        assert_eq!(runtime_host_ports("uptime-kuma"), vec![3002]);
    }

    #[test]
    fn runtime_host_ports_preserve_legacy_extra_ports() {
        assert_eq!(runtime_host_ports("gitea"), vec![3001, 2222, 3000]);
    }

    #[test]
    fn indeedhub_uninstall_covers_every_sibling_orchestrator_app_id() {
        let ids = orchestrator_uninstall_app_ids("indeedhub");
        for expected in [
            "indeedhub-postgres",
            "indeedhub-redis",
            "indeedhub-minio",
            "indeedhub-relay",
            "indeedhub-api",
            "indeedhub-ffmpeg",
            "indeedhub",
        ] {
            assert!(
                ids.iter().any(|id| id == expected),
                "missing {expected} in {ids:?}"
            );
        }
    }

    #[test]
    fn immich_uninstall_covers_every_sibling_orchestrator_app_id() {
        // Regression: uninstalling "immich" used to only disable the
        // "immich" app_id itself, leaving immich-postgres/immich-redis
        // enabled — the boot reconciler kept restarting their leftover
        // stopped containers forever (.198, 2026-07-01).
        let ids = orchestrator_uninstall_app_ids("immich");
        for expected in ["immich-postgres", "immich-redis", "immich"] {
            assert!(
                ids.iter().any(|id| id == expected),
                "missing {expected} in {ids:?}"
            );
        }
    }
}
