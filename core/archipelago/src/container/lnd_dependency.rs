//! Narrow legacy LND dependency migration. The retained D09 recipe path never
//! calls this module. No catalog presence, tag or local image is qualification.
use super::*;

// Exported/reimported linux/amd64 OCI artifact, transport-qualified 2026-11-01.
// Published in the operator's package namespace with the same verified digest.
// Image qualification does not substitute for protected-runtime/node acceptance.
// Archive SHA256: 67996c86b00d4191607c69118059e4a47143c8f09dfee462ca45f1c374dcacf7
const QUALIFIED_X86_64_IMAGES: &[&str] = &[
    "source.archipelago-foundation.org/chaum/lnd-tor@sha256:f939e2e18f44fbcd547102e349e575ca70cb8de53716719e7e464ebb774e3904",
];
// Native ARM64 Tor 0.4.9.17, signed Alpine packages, configuration and bootstrap
// qualified 2026-11-17. The fleet-signed ARM-only index binds the qualified
// transport child b5a0d809959a5a4bd4ae9a8d0f8ed16b7815f66cba5700e3f200bc67aa6113d9.
// No tag, arbitrary catalog entry, or other architecture grants admission.
const QUALIFIED_AARCH64_IMAGES: &[&str] = &[
    "source.archipelago-foundation.org/lfg2025/lnd-tor@sha256:516de7c9c85e839cd845439b67addf3ec0a8d79d7bd0943aeb0cc7a0f349d1a5",
];

fn qualified_images_for_arch(architecture: &str) -> &'static [&'static str] {
    match architecture {
        "x86_64" => QUALIFIED_X86_64_IMAGES,
        "aarch64" => QUALIFIED_AARCH64_IMAGES,
        _ => &[],
    }
}

#[cfg(test)]
tokio::task_local! {
    // Synthetic admission scoped to one test future, never a runtime setting.
    pub(super) static TEST_QUALIFIED_IMAGE: String;
}

pub(super) fn qualified_image(manifest: &AppManifest) -> Result<String> {
    let Some(ResolvedSource::Pull { image, .. }) = manifest.app.container.resolve() else {
        anyhow::bail!("LND Tor requires a qualified immutable image, not a local build");
    };
    #[cfg(test)]
    if let Ok(qualified) = TEST_QUALIFIED_IMAGE.try_with(Clone::clone) {
        require_qualified_image(&image, &[qualified.as_str()])?;
        return Ok(image);
    }
    require_qualified_image(&image, qualified_images_for_arch(std::env::consts::ARCH))?;
    Ok(image)
}

fn require_qualified_image(image: &str, qualified: &[&str]) -> Result<()> {
    let digest = image.rsplit_once("@sha256:").map(|(_, digest)| digest);
    anyhow::ensure!(
        digest.is_some_and(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()))
            && qualified.contains(&image),
        "LND Tor image has no reviewed immutable qualification; dependency acquisition blocked"
    );
    Ok(())
}

/// Only explicit lifecycle acquisition calls this bounded readiness wait.
/// `false` means still bootstrapping; lifecycle/identity/probe errors abort.
pub(super) async fn wait_for_tor_bootstrap<F, Fut>(
    budget: std::time::Duration,
    interval: std::time::Duration,
    mut probe: F,
) -> Result<()>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<bool>>,
{
    let deadline = tokio::time::Instant::now() + budget;
    loop {
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!("LND Tor bootstrap timed out; dependency preserved for retry");
        }
        match tokio::time::timeout_at(deadline, probe()).await {
            Ok(Ok(true)) => return Ok(()),
            Ok(Ok(false)) => {}
            Ok(Err(error)) => return Err(error),
            Err(_) => anyhow::bail!("LND Tor bootstrap timed out; dependency preserved for retry"),
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!("LND Tor bootstrap timed out; dependency preserved for retry");
        }
        tokio::time::sleep_until((tokio::time::Instant::now() + interval).min(deadline)).await;
    }
}

async fn tor_bootstrapped(name: &str) -> Result<bool> {
    let logs = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::process::Command::new("podman")
            .args(["logs", "--tail", "100", name])
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    anyhow::ensure!(logs.status.success(), "LND Tor bootstrap logs unavailable");
    Ok(
        String::from_utf8_lossy(&logs.stdout).contains("Bootstrapped 100%")
            || String::from_utf8_lossy(&logs.stderr).contains("Bootstrapped 100%"),
    )
}

/// A legacy system-service caller needs a user scope to enter a container
/// owned by user@.service. Protected callers already relay to the separate
/// ordinary runtime; do not bypass its command boundary with systemd-run.
pub(super) fn tor_request_probe(
    running: bool,
    parent_name: &str,
    image: &str,
    protected: bool,
) -> tokio::process::Command {
    let mut command = if running && !protected {
        let mut scoped = tokio::process::Command::new("systemd-run");
        scoped.args(["--user", "--scope", "--quiet", "--collect", "podman"]);
        scoped
    } else {
        tokio::process::Command::new("podman")
    };
    if running {
        command.args(["exec", parent_name, "/bin/sh", "-c"]);
    } else {
        command.args([
            "run",
            "--rm",
            "--pull=never",
            "--network=archy-net",
            "--entrypoint=/bin/sh",
            image,
            "-c",
        ]);
    }
    command.arg("printf '\\005\\001\\000' | nc -w 2 lnd-tor 9050");
    command
}

impl ProdContainerOrchestrator {
    pub(super) async fn lnd_dependency_intent(
        &self,
        lm: &LoadedManifest,
    ) -> Result<Option<String>> {
        let id = &lm.manifest.app.id;
        let name = compute_container_name(&lm.manifest);
        for marker in ["user-stopped.json", "user-uninstalled.json"] {
            if super::super::staged_update::marked(&self.data_dir, marker, id, &name).await? {
                return Ok(Some(marker.trim_end_matches(".json").to_owned()));
            }
        }
        if self.state.read().await.disabled.contains(id)
            || super::super::staged_update::load(&self.data_dir, id)
                .await?
                .is_some()
            || super::super::supervised_update::installed_unit(&self.data_dir, &name)?.is_some()
            || super::super::update_transaction::is_held(&self.data_dir, &name)?
        {
            return Ok(Some("dependency-lifecycle-owned".into()));
        }
        Ok(None)
    }

    pub(super) async fn observe_lnd_tor(&self, lm: &LoadedManifest) -> Result<ReconcileAction> {
        if let Some(reason) = self.lnd_dependency_intent(lm).await? {
            return Ok(ReconcileAction::Left(reason));
        }
        let name = compute_container_name(&lm.manifest);
        let inventory = self.runtime.list_containers().await?;
        Ok(
            if inventory.iter().any(|c| {
                c.name.trim_start_matches('/') == name && matches!(c.state, ContainerState::Running)
            }) {
                ReconcileAction::NoOp
            } else {
                ReconcileAction::Left("dependency-not-running".into())
            },
        )
    }

    /// Ordinary manager startup validates intent but never acquires or repairs
    /// a dependency. Explicit install/start owns the qualified acquisition path.
    pub(super) async fn observe_lnd_parent(
        &self,
        parent: &LoadedManifest,
    ) -> Result<ReconcileAction> {
        if crate::app_ops::lifecycle_op_in_flight("lnd") {
            return Ok(ReconcileAction::Left("lifecycle-op-in-flight".into()));
        }
        if let Some(reason) = self.lnd_dependency_intent(parent).await? {
            return Ok(ReconcileAction::Left(reason));
        }
        let inventory = self.runtime.list_containers().await?;
        let name = compute_container_name(&parent.manifest);
        if !inventory.iter().any(|c| {
            c.name.trim_start_matches('/') == name && matches!(c.state, ContainerState::Running)
        }) {
            return Ok(ReconcileAction::Left("lnd-parent-not-running".into()));
        }
        let mut dependency = self.loaded("lnd-tor").await?;
        resolve_catalog_image(&mut dependency.manifest);
        let lock = self.app_lock("lnd-tor").await;
        let _guard = lock.lock().await;
        anyhow::ensure!(
            !crate::app_ops::lifecycle_op_in_flight("lnd-tor"),
            "LND Tor lifecycle operation in flight"
        );
        anyhow::ensure!(
            self.lnd_dependency_intent(&dependency).await?.is_none(),
            "LND Tor lifecycle intent must be resolved explicitly"
        );
        let dependency_name = compute_container_name(&dependency.manifest);
        if let Some(existing) = inventory
            .iter()
            .find(|c| c.name.trim_start_matches('/') == dependency_name)
        {
            anyhow::ensure!(
                matches!(existing.state, ContainerState::Running),
                "LND Tor is stopped or paused; preserving dependency state"
            );
            return Ok(ReconcileAction::NoOp);
        }
        anyhow::ensure!(
            !self.quadlet_unit_exists(&dependency_name).await?,
            "LND Tor saved unit requires explicit owner recovery"
        );
        qualified_image(&dependency.manifest)?;
        Ok(ReconcileAction::Left(
            "dependency-missing-explicit-install".into(),
        ))
    }

    /// Caller owns parent app lock plus the package/reconcile lifecycle lease.
    /// Never invokes public install (which clears decisions and repairs paused
    /// containers). Only a confirmed absent dependency can be created here.
    pub(super) async fn ensure_lnd_tor(&self, parent: &LoadedManifest) -> Result<()> {
        if !manifest_dependency_app_ids(&parent.manifest)
            .iter()
            .any(|id| id == "lnd-tor")
        {
            return Ok(());
        }
        anyhow::ensure!(
            self.lnd_dependency_intent(parent).await?.is_none(),
            "LND dependency migration is held by parent lifecycle intent"
        );
        let mut dependency = self.loaded("lnd-tor").await?;
        resolve_catalog_image(&mut dependency.manifest);
        let lock = self.app_lock("lnd-tor").await;
        let _guard = lock.lock().await;
        anyhow::ensure!(
            !crate::app_ops::lifecycle_op_in_flight("lnd-tor"),
            "LND Tor lifecycle operation in flight"
        );
        anyhow::ensure!(
            self.lnd_dependency_intent(&dependency).await?.is_none(),
            "LND Tor lifecycle intent must be resolved explicitly"
        );
        let name = compute_container_name(&dependency.manifest);
        let inventory = self.runtime.list_containers().await?;
        if let Some(existing) = inventory
            .iter()
            .find(|c| c.name.trim_start_matches('/') == name)
        {
            anyhow::ensure!(
                matches!(existing.state, ContainerState::Running),
                "LND Tor is stopped or paused; preserving dependency state"
            );
        } else {
            anyhow::ensure!(
                !self.quadlet_unit_exists(&name).await?,
                "LND Tor saved unit requires explicit owner recovery"
            );
            qualified_image(&dependency.manifest)?;
            // Freeze the qualified catalog resolution through pull and create.
            Box::pin(self.install_fresh_with_pin(&dependency, true)).await?;
            crate::crash_recovery::mark_installed(&self.data_dir, "lnd-tor").await;
        }
        let image = qualified_image(&dependency.manifest)?;
        wait_for_tor_bootstrap(
            std::time::Duration::from_secs(180),
            std::time::Duration::from_secs(2),
            || async {
                self.lnd_tor_startup_guard(parent, &dependency, &name, &image)
                    .await?;
                tor_bootstrapped(&name).await
            },
        )
        .await?;
        // A completed bootstrap log is necessary, never sufficient: retain the
        // full request-network probe, then recheck lifecycle and actual image.
        self.lnd_tor_ready(parent, &name, &image).await?;
        self.lnd_tor_startup_guard(parent, &dependency, &name, &image)
            .await
    }

    pub(super) async fn lnd_tor_startup_guard(
        &self,
        parent: &LoadedManifest,
        dependency: &LoadedManifest,
        name: &str,
        image: &str,
    ) -> Result<()> {
        anyhow::ensure!(
            self.lnd_dependency_intent(parent).await?.is_none(),
            "LND startup cancelled by parent lifecycle intent"
        );
        anyhow::ensure!(
            self.lnd_dependency_intent(dependency).await?.is_none()
                && !crate::app_ops::lifecycle_op_in_flight("lnd-tor"),
            "LND Tor startup cancelled by dependency lifecycle intent"
        );
        let status = self.runtime.get_container_status(name).await?;
        anyhow::ensure!(
            matches!(status.state, ContainerState::Running),
            "LND Tor stopped or paused during startup; preserving dependency state"
        );
        self.runtime
            .verify_container_image(&status.id, name, image)
            .await?;
        Ok(())
    }

    async fn lnd_tor_ready(&self, parent: &LoadedManifest, name: &str, image: &str) -> Result<()> {
        // Logs alone never establish request-network reachability.
        anyhow::ensure!(
            tor_bootstrapped(name).await?,
            "LND Tor has not completed bootstrap"
        );
        let parent_name = compute_container_name(&parent.manifest);
        let inventory = self.runtime.list_containers().await?;
        let running = inventory.iter().any(|c| {
            c.name.trim_start_matches('/') == parent_name
                && matches!(c.state, ContainerState::Running)
        });
        // Running LND: probe its actual request namespace. Before creation:
        // use the same reviewed network with the already qualified image.
        if !running {
            anyhow::ensure!(
                parent.manifest.app.container.network.as_deref() == Some("archy-net"),
                "LND Tor requires reviewed archy-net request network"
            );
        }
        let mut command = tor_request_probe(
            running,
            &parent_name,
            image,
            crate::host_access::installed(),
        );
        let probe = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            command.kill_on_drop(true).output(),
        )
        .await??;
        anyhow::ensure!(
            probe.status.success() && probe.stdout == [5, 0],
            "LND request namespace cannot negotiate Tor SOCKS5"
        );
        Ok(())
    }
}

#[cfg(test)]
mod native_qualification_tests {
    use super::*;

    #[test]
    fn lnd_dependency_qualification_rejects_cross_architecture_and_unknown_targets() {
        let x86 = QUALIFIED_X86_64_IMAGES[0];
        let arm = QUALIFIED_AARCH64_IMAGES[0];
        for (architecture, accepted, rejected) in [("x86_64", x86, arm), ("aarch64", arm, x86)] {
            let qualified = qualified_images_for_arch(architecture);
            assert!(require_qualified_image(accepted, qualified).is_ok());
            assert!(require_qualified_image(rejected, qualified).is_err());
            assert!(require_qualified_image(
                "source.archipelago-foundation.org/lfg2025/lnd-tor:1.0.1",
                qualified,
            )
            .is_err());
        }
        // The approved index is the signing/architecture authority; admitting
        // its raw transport child would silently change that authority.
        assert!(require_qualified_image(
            "source.archipelago-foundation.org/lfg2025/lnd-tor@sha256:b5a0d809959a5a4bd4ae9a8d0f8ed16b7815f66cba5700e3f200bc67aa6113d9",
            qualified_images_for_arch("aarch64"),
        ).is_err());
        for architecture in ["arm", "riscv64", "", "amd64"] {
            assert!(require_qualified_image(x86, qualified_images_for_arch(architecture)).is_err());
            assert!(require_qualified_image(arm, qualified_images_for_arch(architecture)).is_err());
        }
    }
}
