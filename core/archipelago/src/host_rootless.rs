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

/// Legacy manifests used host IDs for subordinate owners. Resolve those IDs
/// through this runtime's real maps; never assume a fleet-wide subordinate base.
fn inverse_id_map(host: u32, map: &str) -> Result<u16> {
    let mut found = None;
    for line in map.lines() {
        let fields = line
            .split_whitespace()
            .map(str::parse::<u32>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        ensure!(fields.len() == 3 && fields[2] > 0, "invalid runtime ID map");
        let (inside, outside, count) = (fields[0], fields[1], fields[2]);
        let end = outside
            .checked_add(count)
            .context("runtime ID map overflow")?;
        inside
            .checked_add(count)
            .context("runtime ID map overflow")?;
        if host >= outside && host < end {
            ensure!(found.is_none(), "ambiguous runtime ID map");
            found = Some(
                u16::try_from(inside + (host - outside))
                    .context("mapped container ID out of range")?,
            );
        }
    }
    found.context("legacy host owner is not mapped by this runtime; external migration required")
}

pub(crate) async fn resolve_owner(value: &str, allow_legacy: bool) -> Result<ContainerOwner> {
    if let Ok(owner) = ContainerOwner::parse(value) {
        return Ok(owner);
    }
    ensure!(
        allow_legacy,
        "legacy host owner requires explicit runtime mapping"
    );
    let (uid, gid) = value.split_once(':').context("owner must be uid:gid")?;
    ensure!(
        !uid.is_empty()
            && !gid.is_empty()
            && uid.bytes().all(|b| b.is_ascii_digit())
            && gid.bytes().all(|b| b.is_ascii_digit()),
        "owner must contain decimal IDs"
    );
    let uid: u32 = uid.parse()?;
    let gid: u32 = gid.parse()?;
    async fn resolve(id: u32, path: &str) -> Result<u16> {
        let output = Command::new("podman")
            .args(["unshare", "cat", path])
            .kill_on_drop(true)
            .output()
            .await
            .context("read runtime ID map")?;
        ensure!(
            output.status.success(),
            "runtime ID map unavailable; refusing host-root fallback"
        );
        inverse_id_map(id, std::str::from_utf8(&output.stdout)?)
    }
    Ok(ContainerOwner {
        uid: resolve(uid, "/proc/self/uid_map").await?,
        gid: resolve(gid, "/proc/self/gid_map").await?,
    })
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
    #[tokio::test]
    async fn rootless_commands_preserve_namespace_and_never_call_sudo() {
        const CHILD: &str = "ARCHY_ROOTLESS_FIXTURE_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let owner = resolve_owner("500001:700002", true).await.unwrap();
            assert_eq!(owner.value(), "102:103");
            assert_eq!(
                resolve_owner("500001:2000", true).await.unwrap().value(),
                "102:0"
            );
            assert!(resolve_owner("100101:100101", true).await.is_err());
            assert!(resolve_owner("500001:700002", false).await.is_err());
            create_dir_all(Path::new("/fixture/wallet")).await.unwrap();
            chown(Path::new("/fixture/wallet"), owner).await.unwrap();
            chown(
                Path::new("/fixture/lnd"),
                ContainerOwner::parse("0:0").unwrap(),
            )
            .await
            .unwrap();
            assert!(create_dir_all(Path::new("/fixture/denied")).await.is_err());
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let podman = dir.path().join("podman");
        std::fs::write(&podman, r#"#!/usr/bin/python3
import sys,os,json
args=sys.argv[1:]
with open(os.environ['ARCHY_ROOTLESS_FIXTURE_LOG'],'a') as f:f.write(json.dumps(args)+'\n')
assert args[0]=='unshare'
if args[1]=='cat':
 print('0 2000 1\n1 300000 100\n101 '+('500000' if args[2].endswith('uid_map') else '700000')+' 65435')
elif args[1]=='stat':sys.exit(1)
elif args[1]=='mkdir':sys.exit(1 if args[-1].endswith('denied') else 0)
elif args[1]=='chown':pass
else:sys.exit(99)
"#).unwrap();
        std::fs::set_permissions(&podman, std::fs::Permissions::from_mode(0o755)).unwrap();
        let log = dir.path().join("commands.jsonl");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "host_access::rootless::tests::rootless_commands_preserve_namespace_and_never_call_sudo", "--nocapture"])
            .env(CHILD, "1").env("ARCHY_ROOTLESS_FIXTURE_LOG", &log).env("PATH", dir.path())
            .output().unwrap();
        assert!(
            output.status.success(),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let records = std::fs::read_to_string(log).unwrap();
        let commands: Vec<Vec<String>> = records
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(commands.contains(
            &[
                "unshare",
                "chown",
                "-h",
                "-R",
                "-P",
                "--",
                "102:103",
                "/fixture/wallet"
            ]
            .map(str::to_string)
            .to_vec()
        ));
        assert!(commands.contains(
            &[
                "unshare",
                "chown",
                "-h",
                "-R",
                "-P",
                "--",
                "0:0",
                "/fixture/lnd"
            ]
            .map(str::to_string)
            .to_vec()
        ));
        assert!(commands.iter().all(|args| args[0] == "unshare"));
    }
    #[test]
    fn legacy_owner_uses_actual_nonstandard_and_segmented_maps() {
        let map = "0 2000 1\n1 300000 100\n101 500000 65435\n";
        assert_eq!(inverse_id_map(500001, map).unwrap(), 102);
        assert_eq!(inverse_id_map(300099, map).unwrap(), 100);
        assert!(inverse_id_map(100101, map).is_err());
        assert!(inverse_id_map(300100, map).is_err());
        assert!(inverse_id_map(500001, "0 500000 10\n10 500000 20").is_err());
        assert!(inverse_id_map(1, "0 4294967295 2").is_err());
        assert!(inverse_id_map(1, "invalid").is_err());
    }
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
