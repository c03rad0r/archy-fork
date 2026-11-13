//! Narrow legacy LND dependency migration. The retained D09 recipe path never
//! calls this module. No catalog presence, tag or local image is qualification.
use super::*;

// Exported/reimported linux/amd64 OCI artifact, transport-qualified 2026-11-01.
// Published in the operator's package namespace with the same verified digest.
// Image qualification does not substitute for protected-runtime/node acceptance.
// Archive SHA256: 67996c86b00d4191607c69118059e4a47143c8f09dfee462ca45f1c374dcacf7
const QUALIFIED_IMAGES: &[&str] = &[
    "source.archipelago-foundation.org/chaum/lnd-tor@sha256:f939e2e18f44fbcd547102e349e575ca70cb8de53716719e7e464ebb774e3904",
];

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
    require_qualified_image(&image, QUALIFIED_IMAGES)?;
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
        let status = self.runtime.get_container_status(&name).await?;
        anyhow::ensure!(
            matches!(status.state, ContainerState::Running),
            "LND Tor is not running"
        );
        self.runtime
            .verify_container_image(&status.id, &name, &image)
            .await?;
        self.lnd_tor_ready(parent, &name, &image).await
    }

    async fn lnd_tor_ready(&self, parent: &LoadedManifest, name: &str, image: &str) -> Result<()> {
        // Bootstrap completion is necessary in addition to a listening SOCKS
        // socket. Logs alone do not establish request-network reachability.
        let logs = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::process::Command::new("podman")
                .args(["logs", "--tail", "100", name])
                .kill_on_drop(true)
                .output(),
        )
        .await??;
        anyhow::ensure!(
            logs.status.success()
                && (String::from_utf8_lossy(&logs.stdout).contains("Bootstrapped 100%")
                    || String::from_utf8_lossy(&logs.stderr).contains("Bootstrapped 100%")),
            "LND Tor has not completed bootstrap"
        );
        let parent_name = compute_container_name(&parent.manifest);
        let inventory = self.runtime.list_containers().await?;
        let running = inventory.iter().any(|c| {
            c.name.trim_start_matches('/') == parent_name
                && matches!(c.state, ContainerState::Running)
        });
        let mut command = tokio::process::Command::new("podman");
        // Running LND: probe from its actual request namespace. Before creation:
        // use the same declared network, then recheck in LND after activation.
        if running {
            command.args(["exec", &parent_name, "/bin/sh", "-c"]);
        } else {
            anyhow::ensure!(
                parent.manifest.app.container.network.as_deref() == Some("archy-net"),
                "LND Tor requires reviewed archy-net request network"
            );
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
        let probe = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            command
                .arg("printf '\\005\\001\\000' | nc -w 2 lnd-tor 9050")
                .kill_on_drop(true)
                .output(),
        )
        .await??;
        anyhow::ensure!(
            probe.status.success() && probe.stdout == [5, 0],
            "LND request namespace cannot negotiate Tor SOCKS5"
        );
        Ok(())
    }
}
