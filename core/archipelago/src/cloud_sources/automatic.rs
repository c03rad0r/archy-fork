//! Owner-requested discovery of installed file apps. Authorization is minted
//! inside the verified runtime, never by guessing a password or bypassing HTTP.
use super::{
    store, ConfiguredSource, InstalledTarget, SourceCredential, SourceIdentity, SourceKind,
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Serialize)]
pub(crate) struct SetupIssue {
    pub kind: SourceKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    pub message: &'static str,
}

async fn provision(target: &InstalledTarget) -> Result<SourceCredential> {
    let mut command = tokio::process::Command::new("podman");
    // Execute through the same local rootless engine used for installed-runtime
    // verification. A local CLI exec inherits the system manager's cgroup and
    // cannot move its payload into the app's delegated user-service cgroup.
    // Explicit remote mode also prevents environment-selected remote contexts
    // or a silent fallback to a different local container store.
    // SAFETY: geteuid only reads this service's operating-system identity.
    let uid = unsafe { libc::geteuid() };
    let endpoint = format!("unix:///run/user/{uid}/podman/podman.sock");
    command.args(["--remote", "--url", &endpoint, "exec", "-i"]);
    let script = match target.kind {
        SourceKind::Nextcloud => {
            command.args([
                "--user",
                "www-data",
                "--workdir",
                "/var/www/html",
                &target.runtime_id,
                "php",
            ]);
            include_str!("provision/nextcloud.php")
        }
        SourceKind::Immich => {
            command.args([
                "--workdir",
                "/usr/src/app/server",
                &target.runtime_id,
                "node",
            ]);
            include_str!("provision/immich.cjs")
        }
    };
    command
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    tokio::time::timeout(Duration::from_secs(45), async {
        let mut child = command
            .spawn()
            .context("Cloud authorization service unavailable")?;
        let mut input = child
            .stdin
            .take()
            .context("Cloud authorization input unavailable")?;
        input.write_all(script.as_bytes()).await?;
        drop(input);
        let mut output = zeroize::Zeroizing::new(Vec::new());
        child
            .stdout
            .take()
            .context("Cloud authorization output unavailable")?
            .take(65537)
            .read_to_end(&mut output)
            .await?;
        ensure!(
            output.len() <= 65536,
            "Invalid Cloud authorization response"
        );
        ensure!(
            child.wait().await?.success(),
            "App account setup is required"
        );
        serde_json::from_slice(&output)
            .map_err(|_| anyhow::anyhow!("Invalid Cloud authorization response"))
    })
    .await
    .context("Cloud authorization timed out")?
}

async fn verify(target: InstalledTarget, credential: &SourceCredential) -> Result<SourceIdentity> {
    match credential {
        SourceCredential::Nextcloud { login, password } => {
            Ok(super::NextcloudAdapter::connect(target, login, password)
                .await?
                .identity()
                .clone())
        }
        SourceCredential::Immich { key } => Ok(super::ImmichAdapter::connect(target, key)
            .await?
            .identity()
            .clone()),
    }
}

fn same_saved_account(saved: &SourceIdentity, current: &SourceIdentity) -> bool {
    saved.kind == current.kind
        && saved.installation == current.installation
        && saved.account_id == current.account_id
}

pub(crate) async fn discover(
    data_dir: &Path,
    orchestrator: &dyn crate::container::ContainerOrchestrator,
    reconnect: Option<SourceKind>,
) -> Result<(Vec<ConfiguredSource>, Vec<SetupIssue>)> {
    let _mutation = super::CONNECTION_MUTATION.lock().await;
    let mut issues = Vec::new();
    for kind in [SourceKind::Nextcloud, SourceKind::Immich] {
        if reconnect.is_some_and(|selected| selected != kind) {
            continue;
        }
        if reconnect.is_none() && store::automatic_disabled(data_dir, kind).await? {
            continue;
        }
        let target = match InstalledTarget::resolve(kind, orchestrator).await {
            Ok(target) => target,
            Err(error) => {
                let updating = error.chain().any(|cause| {
                    cause
                        .to_string()
                        .contains("An app lifecycle operation is active")
                });
                let saved = store::connection_ids(data_dir).await?;
                let has_saved = async {
                    for id in saved {
                        if store::load_connection(data_dir, &id)
                            .await
                            .is_ok_and(|record| record.identity.kind == kind)
                        {
                            return true;
                        }
                    }
                    false
                }
                .await;
                if has_saved {
                    issues.push(SetupIssue {
                        kind,
                        connection_id: None,
                        message: if updating {
                            "The installed app is busy updating. Your saved connection and files are preserved; try again shortly."
                        } else {
                            "Saved app connection is unavailable. Start or repair the installed app; your saved connection and files are preserved."
                        },
                    });
                } else if updating {
                    issues.push(SetupIssue {
                        kind,
                        connection_id: None,
                        message: "The installed app is busy updating. Try again shortly.",
                    });
                } else if reconnect == Some(kind) {
                    issues.push(SetupIssue {
                        kind,
                        connection_id: None,
                        message: "Start this installed app, then try again.",
                    });
                }
                continue;
            }
        };
        let connections = store::connection_ids(data_dir).await?;
        let mut already_connected = false;
        let mut stale_connections = Vec::new();
        for id in &connections {
            if let Ok(record) = store::load_connection(data_dir, id).await {
                if record.identity.kind == kind {
                    already_connected = true;
                    // A decryptable record does not prove that its app, account,
                    // or authorization still works. Never silently mint a key
                    // for a different administrator or replace this record.
                    let healthy = record.identity.installation == target.installation
                        && tokio::time::timeout(
                            Duration::from_secs(8),
                            verify(target.clone(), &record.credential),
                        )
                        .await
                        .is_ok_and(|result| {
                            result
                                .is_ok_and(|current| same_saved_account(&record.identity, &current))
                        });
                    if !healthy {
                        stale_connections.push(id.clone());
                    }
                }
            }
        }
        for connection_id in stale_connections {
            issues.push(SetupIssue {
                kind,
                connection_id: Some(connection_id),
                message: "Could not verify the saved app connection. Try again; if this persists, use advanced setup to reconnect the same account. Your saved connection and files are preserved.",
            });
        }
        if already_connected {
            continue;
        }
        ensure!(connections.len() < 64, "Cloud source limit exceeded");
        let result: Result<()> = async {
            let credential = provision(&target).await?;
            let identity = verify(target, &credential).await?;
            store::save(
                data_dir,
                &store::ConnectionRecord::new(identity, credential),
            )
            .await?;
            store::set_automatic_disabled(data_dir, kind, false).await?;
            Ok(())
        }
        .await;
        if result.is_err() {
            issues.push(SetupIssue { kind, connection_id: None, message: "Finish account setup in this app, then reconnect. If it has multiple administrators, choose an account using advanced setup." });
        }
    }
    Ok((super::configured(data_dir).await?, issues))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_connection_requires_the_same_app_installation_and_account() {
        let saved = SourceIdentity {
            connection_id: uuid::Uuid::new_v4().to_string(),
            kind: SourceKind::Immich,
            installation: "installed-app-a".into(),
            account_id: uuid::Uuid::new_v4().to_string(),
        };
        let mut current = saved.clone();
        current.connection_id = uuid::Uuid::new_v4().to_string();
        assert!(same_saved_account(&saved, &current));
        current.installation = "installed-app-b".into();
        assert!(!same_saved_account(&saved, &current));
        current.installation = saved.installation.clone();
        current.account_id = uuid::Uuid::new_v4().to_string();
        assert!(!same_saved_account(&saved, &current));
        current.account_id = saved.account_id.clone();
        current.kind = SourceKind::Nextcloud;
        assert!(!same_saved_account(&saved, &current));
    }
}
