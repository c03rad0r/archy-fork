//! Finite privilege boundary for legacy fresh installations. No caller paths,
//! configuration, shell commands, socket overrides or arbitrary units are accepted.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    os::fd::AsRawFd,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    process::Stdio,
};
use tokio::{io::AsyncWriteExt, process::Command};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum Request {
    Install {
        secret: String,
    },
    Service {
        action: String,
        unit: String,
    },
    Cleanup,
    SshRule {
        enabled: bool,
        sources: Vec<String>,
    },
    SshAccess {
        operation: serde_json::Value,
    },
    Peers,
    Connect {
        public: String,
        address: std::net::SocketAddr,
        transport: String,
    },
}

fn validate(request: &Request) -> Result<()> {
    match request {
        Request::Install { secret } => {
            nostr_sdk::SecretKey::parse(secret.trim()).context("invalid FIPS identity")?;
        }
        Request::Service { action, unit } => {
            ensure!(
                matches!(
                    unit.as_str(),
                    super::SERVICE_UNIT | super::UPSTREAM_SERVICE_UNIT
                ),
                "unknown FIPS unit"
            );
            ensure!(
                matches!(
                    action.as_str(),
                    "unmask" | "enable" | "start" | "stop" | "restart" | "disable" | "mask"
                ),
                "unknown FIPS action"
            );
        }
        Request::Connect {
            public,
            address,
            transport,
        } => {
            nostr_sdk::PublicKey::parse(public).context("invalid FIPS peer")?;
            ensure!(
                address.port() != 0
                    && !address.ip().is_unspecified()
                    && !address.ip().is_multicast(),
                "invalid FIPS endpoint"
            );
            ensure!(
                matches!(transport.as_str(), "tcp" | "udp"),
                "unknown FIPS transport"
            );
        }
        Request::SshRule { sources, .. } => {
            ensure!(sources.len() <= 64, "too many SSH mesh sources");
            super::ssh_mesh::validate_sources(sources)?;
        }
        Request::SshAccess { operation } => {
            ensure!(
                operation.is_object(),
                "SSH settings request must be an object"
            );
        }
        Request::Cleanup | Request::Peers => {}
    }
    Ok(())
}

pub(crate) async fn request(request: Request) -> Result<Vec<u8>> {
    validate(&request)?;
    let bytes = zeroize::Zeroizing::new(serde_json::to_vec(&request)?);
    ensure!(bytes.len() <= 4096, "FIPS request too large");
    let mut child = Command::new("/usr/bin/sudo")
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LANG", "C")
        .args(["-n", "/usr/local/bin/archipelago", "fips-owner-v1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("start FIPS owner")?;
    let mut input = child.stdin.take().context("FIPS owner stdin")?;
    input.write_all(&bytes).await?;
    drop(input);
    let output = tokio::time::timeout(std::time::Duration::from_secs(30), child.wait_with_output())
        .await??;
    ensure!(
        output.status.success(),
        "FIPS owner refused operation: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output.stdout)
}

fn trusted_directory(path: &std::path::Path) -> Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_dir() && metadata.uid() == 0 && metadata.mode() & 0o022 == 0,
        "untrusted FIPS directory"
    );
    Ok(())
}

fn check_targets() -> Result<()> {
    trusted_directory(std::path::Path::new("/etc"))?;
    for directory in ["/etc/fips", "/etc/fips/fips.d"] {
        match std::fs::symlink_metadata(directory) {
            Ok(_) => trusted_directory(std::path::Path::new(directory))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(directory)?;
                trusted_directory(std::path::Path::new(directory))?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    // The root-owned baseline includes this directory. Never reload nftables
    // through a pre-existing daemon-writable drop-in or a linked include.
    let mut includes = 0;
    for entry in std::fs::read_dir("/etc/fips/fips.d")? {
        includes += 1;
        ensure!(includes <= 128, "too many FIPS firewall includes");
        let metadata = std::fs::symlink_metadata(entry?.path())?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == 0
                && metadata.mode() & 0o022 == 0
                && metadata.nlink() == 1,
            "untrusted FIPS firewall include"
        );
    }
    for file in [
        "fips.key",
        "fips.pub",
        "fips.yaml",
        "fips.nft",
        "fips.d/80-web-ui.nft",
        "fips.d/85-app-ports.nft",
        "fips.d/90-ssh.nft",
    ] {
        match std::fs::symlink_metadata(std::path::Path::new("/etc/fips").join(file)) {
            Ok(metadata) => ensure!(
                metadata.is_file()
                    && metadata.uid() == 0
                    && metadata.mode() & 0o022 == 0
                    && metadata.nlink() == 1,
                "untrusted FIPS target"
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

pub(crate) fn run() -> Result<()> {
    ensure!(
        std::env::args().count() == 2 && unsafe { libc::geteuid() } == 0,
        "FIPS owner requires root and no arguments"
    );
    let mut input = zeroize::Zeroizing::new(Vec::new());
    std::io::stdin().take(4097).read_to_end(&mut input)?;
    ensure!(input.len() <= 4096, "FIPS request too large");
    let request: Request = serde_json::from_slice(&input).context("invalid FIPS request")?;
    validate(&request)?;
    // The legacy manager keeps /run read-only, but permits fixed /etc writes.
    check_targets()?;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open("/etc/fips/.archipelago-owner.lock")?;
    let metadata = lock.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == 0
            && metadata.mode() & 0o077 == 0
            && metadata.nlink() == 1,
        "untrusted FIPS lock"
    );
    if !matches!(&request, Request::Peers | Request::Connect { .. }) {
        ensure!(
            unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
            "FIPS owner busy; retry"
        );
    }
    // sudo resets the environment; explicitly pin executable lookup for existing
    // fixed-command implementation as well. Never use caller-selected programs.
    std::env::set_var("PATH", "/usr/sbin:/usr/bin:/sbin:/bin");
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            match request {
                Request::Install { secret } => {
                    check_targets()?;
                    let secret = zeroize::Zeroizing::new(secret);
                    let key = nostr_sdk::SecretKey::parse(secret.trim())?;
                    let keys = nostr_sdk::Keys::new(key);
                    let staging = tempfile::tempdir_in("/etc/fips")?;
                    let key_path = staging.path().join("fips_key");
                    use nostr_sdk::ToBech32;
                    let text = zeroize::Zeroizing::new(keys.secret_key().to_bech32()?);
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::write(&key_path, text.as_bytes())?;
                    std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600))?;
                    std::fs::write(
                        staging.path().join("fips_key.pub"),
                        keys.public_key().to_bytes(),
                    )?;
                    super::config::install_as_owner(staging.path()).await?;
                }
                Request::Service { action, unit } => {
                    super::service::sudo_systemctl(&action, &unit).await?;
                }
                Request::Cleanup => {
                    super::service::kill_stale_daemons().await?;
                }
                Request::SshRule { enabled, sources } => {
                    check_targets()?;
                    let result =
                        super::ssh_mesh::reconcile_as_owner(super::ssh_mesh::SshMeshState {
                            enabled,
                            sources,
                        })
                        .await?;
                    use std::io::Write;
                    std::io::stdout().write_all(&serde_json::to_vec(&result)?)?;
                }
                Request::SshAccess { operation } => {
                    let mut child = Command::new("/usr/bin/python3")
                        .env_clear()
                        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
                        .args([
                            "-I",
                            "-c",
                            include_str!("../../../../scripts/ssh-access-owner.py"),
                        ])
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .kill_on_drop(true)
                        .spawn()?;
                    let mut input = child.stdin.take().context("SSH owner stdin")?;
                    input.write_all(&serde_json::to_vec(&operation)?).await?;
                    drop(input);
                    let result = tokio::time::timeout(
                        std::time::Duration::from_secs(25),
                        child.wait_with_output(),
                    )
                    .await??;
                    ensure!(
                        result.status.success(),
                        "SSH settings refused: {}",
                        String::from_utf8_lossy(&result.stderr).trim()
                    );
                    use std::io::Write;
                    std::io::stdout().write_all(&result.stdout)?;
                }
                Request::Peers => {
                    output(&["show", "peers"]).await?;
                }
                Request::Connect {
                    public,
                    address,
                    transport,
                } => {
                    use nostr_sdk::ToBech32;
                    let public = nostr_sdk::PublicKey::parse(&public)?.to_bech32()?;
                    output(&["connect", &public, &address.to_string(), &transport]).await?;
                }
            }
            Ok(())
        })
}

async fn output(args: &[&str]) -> Result<()> {
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        Command::new("/usr/bin/fipsctl")
            .env_clear()
            .env("LANG", "C")
            .args(args)
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    ensure!(
        result.status.success(),
        "FIPS daemon command failed: {}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    use std::io::Write;
    std::io::stdout().write_all(&result.stdout)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_arbitrary_units_actions_and_extra_fields() {
        for (action, unit) in [
            ("start", "sshd.service"),
            ("edit", super::super::SERVICE_UNIT),
            ("--root=/tmp", super::super::SERVICE_UNIT),
        ] {
            assert!(validate(&Request::Service {
                action: action.into(),
                unit: unit.into()
            })
            .is_err());
        }
        assert!(serde_json::from_str::<Request>(r#"{"Peers":{"socket":"/tmp/socket"}}"#).is_err());
        assert!(serde_json::from_str::<Request>(
            r#"{"Install":{"secret":"bad","path":"/etc/shadow"}}"#
        )
        .is_err());
        assert!(validate(&Request::Install {
            secret: "bad".into()
        })
        .is_err());
    }
    #[test]
    fn rejects_ssh_firewall_text_injection() {
        assert!(validate(&Request::SshRule {
            enabled: true,
            sources: vec!["::1; accept".into()]
        })
        .is_err());
        validate(&Request::SshRule {
            enabled: true,
            sources: vec!["fd00::1".into()],
        })
        .unwrap();
    }
    #[test]
    fn admits_only_fixed_service_actions() {
        for action in [
            "unmask", "enable", "start", "stop", "restart", "disable", "mask",
        ] {
            for unit in [
                super::super::SERVICE_UNIT,
                super::super::UPSTREAM_SERVICE_UNIT,
            ] {
                validate(&Request::Service {
                    action: action.into(),
                    unit: unit.into(),
                })
                .unwrap();
            }
        }
    }
}
