//! App data preparation belongs to the ordinary runtime's Podman user namespace,
//! not HostOwner. Protected command execution routes to the existing runtime
//! proxy; no host-root fallback or guessed host subuid mapping is permitted.
use anyhow::{ensure, Context, Result};
use std::path::{Component, Path};
use tokio::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ContainerOwner {
    uid: u16,
    gid: u16,
}
impl ContainerOwner {
    pub(crate) fn parse(value: &str) -> Result<Self> {
        let (uid, gid) = value
            .split_once(':')
            .context("container owner must be uid:gid")?;
        ensure!(
            !uid.is_empty()
                && !gid.is_empty()
                && uid.bytes().all(|b| b.is_ascii_digit())
                && gid.bytes().all(|b| b.is_ascii_digit()),
            "container owner must contain decimal IDs"
        );
        Ok(Self {
            uid: uid.parse()?,
            gid: gid.parse()?,
        })
    }
    fn value(self) -> String {
        format!("{}:{}", self.uid, self.gid)
    }
}

fn data_path(path: &Path) -> Result<&str> {
    ensure!(
        path.is_absolute()
            && path != Path::new("/")
            && path
                .components()
                .all(|c| matches!(c, Component::RootDir | Component::Normal(_))),
        "runtime data path must be an absolute leaf without parent traversal"
    );
    let value = path.to_str().context("runtime data path must be UTF-8")?;
    ensure!(
        !value.contains('\0') && value.len() <= 4096,
        "invalid runtime data path"
    );
    Ok(value)
}

pub(crate) async fn create_dir_all(path: &Path) -> Result<()> {
    let path = data_path(path)?;
    let status = Command::new("podman")
        .args(["unshare", "mkdir", "-p", "--", path])
        .kill_on_drop(true)
        .status()
        .await
        .context("rootless runtime data directory creation")?;
    ensure!(
        status.success(),
        "runtime data directory requires externally admitted ownership migration"
    );
    Ok(())
}

/// Caller must supply its app-owned volume path and must not run this against a
/// running database. Physical traversal (-P) and no-dereference (-h) preserve
/// symlink targets. The retained runtime principal supplies its real UID map.
pub(crate) async fn chown(path: &Path, owner: ContainerOwner) -> Result<()> {
    let path = data_path(path)?;
    let owner = owner.value();
    let probe = Command::new("podman")
        .args(["unshare", "stat", "-c", "%u:%g", "--", path])
        .kill_on_drop(true)
        .output()
        .await?;
    if probe.status.success() && std::str::from_utf8(&probe.stdout)?.trim() == owner {
        return Ok(());
    }
    let status = Command::new("podman")
        .args(["unshare", "chown", "-h", "-R", "-P", "--", &owner, path])
        .kill_on_drop(true)
        .status()
        .await
        .context("rootless container ownership repair")?;
    ensure!(
        status.success(),
        "rootless ownership repair failed; external ownership migration required, no root fallback"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn namespace_owner_rejects_host_mapped_and_ambiguous_ids() {
        for invalid in [
            "-1:0",
            "100999:100999",
            "999",
            "x:1",
            "1:2:3",
            ":",
            " 1:2",
            "1:+2",
        ] {
            assert!(ContainerOwner::parse(invalid).is_err(), "{invalid}");
        }
        assert_eq!(ContainerOwner::parse("999:999").unwrap().value(), "999:999");
        assert_eq!(ContainerOwner::parse("0:0").unwrap().value(), "0:0");
    }
    #[test]
    fn rootless_path_refuses_root_relative_and_parent_traversal() {
        for invalid in ["/", "relative", "/var/lib/../etc", "/tmp/\0"] {
            assert!(data_path(Path::new(invalid)).is_err());
        }
        assert!(data_path(Path::new("/var/lib/archipelago/app/data")).is_ok());
    }
}
