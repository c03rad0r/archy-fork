//! Admission of externally provisioned FIPS/WG state through the finite host owner.
//! No private key, path, unit, argv or configuration text crosses this interface.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{future::Future, net::Ipv4Addr, pin::Pin, sync::OnceLock};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum Operation {
    StartupPolicy,
    FipsIdentity { public: [u8; 32] },
    FipsActive,
    WgActive,
    WgPeer { public: [u8; 32], address: Ipv4Addr },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Disposition {
    Running,
    Stopped,
    Uninstalled,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StartupPolicy {
    version: u32,
    pub fips: Disposition,
    pub wg: Disposition,
}

pub(crate) async fn startup_policy() -> Result<StartupPolicy> {
    let bytes =
        TRANSPORT
            .get()
            .context("protected FIPS/WG owner not integrated")?(Operation::StartupPolicy)
        .await
        .context("protected FIPS/WG startup inventory refused")?;
    let policy: StartupPolicy = serde_json::from_slice(&bytes)?;
    ensure!(policy.version == 1, "unknown FIPS/WG startup policy");
    Ok(policy)
}
type Reply = Pin<Box<dyn Future<Output = Result<Vec<u8>>> + Send>>;
static TRANSPORT: OnceLock<fn(Operation) -> Reply> = OnceLock::new();

pub(crate) fn install_transport(transport: fn(Operation) -> Reply) -> Result<()> {
    TRANSPORT
        .set(transport)
        .map_err(|_| anyhow::anyhow!("FIPS/WG transport already installed"))
}

pub(crate) async fn request(operation: Operation) -> Result<()> {
    let reply = TRANSPORT
        .get()
        .context("protected FIPS/WG owner not integrated")?(operation)
    .await
    .with_context(|| format!("protected FIPS/WG verification refused: {operation:?}"))?;
    ensure!(reply == b"ok", "FIPS/WG owner did not verify actual state");
    Ok(())
}

pub(crate) async fn peer(public: &str, address: &str) -> Result<()> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD.decode(public)?;
    let public: [u8; 32] = bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid WG public key"))?;
    ensure!(public != [0; 32], "invalid WG public key");
    let address: Ipv4Addr = address
        .strip_suffix("/32")
        .context("WG peer must be a host /32")?
        .parse()?;
    let octets = address.octets();
    ensure!(
        octets[..3] == [10, 44, 0] && (2..=254).contains(&octets[3]),
        "WG peer outside managed range"
    );
    request(Operation::WgPeer { public, address }).await
}

/// The lead's existing bounded retained-ELF executor maps these three probes to
/// compiled argv. Reads only; no additional HostWatch time or mutation authority.
#[derive(Clone, Copy)]
pub(crate) enum Probe {
    FipsActive,
    WgPublic,
    WgAllowed,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    version: u32,
    assets: std::collections::BTreeMap<String, String>,
    programs: std::collections::BTreeMap<String, String>,
    fips: String,
    wg: String,
    peers: Vec<Peer>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Peer {
    public_key: String,
    ip: String,
}

const ASSETS: &[(&str, &str)] = &[
    ("fips.yaml", "etc/fips/fips.yaml"),
    ("fips.key", "etc/fips/fips.key"),
    ("fips.pub", "etc/fips/fips.pub"),
    ("fips.nft", "etc/fips/fips.nft"),
    ("80-web-ui.nft", "etc/fips/fips.d/80-web-ui.nft"),
    ("85-app-ports.nft", "etc/fips/fips.d/85-app-ports.nft"),
    ("90-ssh.nft", "etc/fips/fips.d/90-ssh.nft"),
    ("wg.public", "etc/archipelago-fips-wg/wg.public"),
];

fn read(root: &std::fs::File, path: &str, secret: bool) -> Result<zeroize::Zeroizing<Vec<u8>>> {
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::MetadataExt;
    let mut file = root.try_clone()?;
    let parts: Vec<_> = path.split('/').collect();
    for (i, component) in parts.iter().enumerate() {
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_dir() && metadata.uid() == 0 && metadata.mode() & 0o022 == 0,
            "unprotected owner ancestry"
        );
        let component = std::ffi::CString::new(*component)?;
        let fd = unsafe {
            libc::openat(
                file.as_raw_fd(),
                component.as_ptr(),
                libc::O_RDONLY
                    | libc::O_CLOEXEC
                    | libc::O_NOFOLLOW
                    | if i + 1 < parts.len() {
                        libc::O_DIRECTORY
                    } else {
                        libc::O_NONBLOCK
                    },
            )
        };
        ensure!(fd >= 0, "protected FIPS/WG asset unavailable");
        file = unsafe { std::fs::File::from_raw_fd(fd) };
    }
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == 0
            && metadata.nlink() == 1
            && metadata.mode() & 0o022 == 0,
        "unprotected FIPS/WG asset"
    );
    ensure!(!secret || metadata.mode() & 0o077 == 0, "exposed FIPS key");
    let mut bytes = zeroize::Zeroizing::new(Vec::new());
    file.take(65537).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 65536, "FIPS/WG asset exceeds bound");
    Ok(bytes)
}

fn wg_identity(
    root: &std::fs::File,
    pin: &str,
    probe: &mut impl FnMut(Probe, &str) -> Result<Vec<u8>>,
) -> Result<()> {
    use base64::Engine;
    let server = read(root, "etc/archipelago-fips-wg/wg.public", false)?;
    let encoded = std::str::from_utf8(&server)?.trim();
    let key = base64::engine::general_purpose::STANDARD.decode(encoded)?;
    ensure!(
        key.len() == 32
            && key.iter().any(|b| *b != 0)
            && base64::engine::general_purpose::STANDARD.encode(&key) == encoded,
        "invalid appointed WG identity"
    );
    ensure!(
        std::str::from_utf8(&probe(Probe::WgPublic, pin)?)?.trim() == encoded,
        "live WG identity mismatch"
    );
    Ok(())
}

/// Actual host executor. `root` and `probe` are owner capabilities, never wire
/// fields. The probe must enforce the existing shared absolute HostWatch deadline.
pub(crate) fn execute(
    root: &std::fs::File,
    operation: Operation,
    mut probe: impl FnMut(Probe, &str) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let plan: Plan =
        serde_json::from_slice(&read(root, "etc/archipelago-fips-wg/plan.json", false)?)?;
    ensure!(
        plan.version == 1
            && plan.assets.len() == ASSETS.len()
            && plan.programs.len() == 2
            && plan.peers.len() <= 253,
        "invalid FIPS/WG deployment inventory"
    );
    for state in [&plan.fips, &plan.wg] {
        ensure!(
            matches!(state.as_str(), "running" | "stopped" | "uninstalled"),
            "missing operator disposition"
        );
    }
    for (name, path) in ASSETS {
        let bytes = read(root, path, *name == "fips.key")?;
        let hash = format!("{:x}", Sha256::digest(&*bytes));
        ensure!(
            plan.assets.get(*name) == Some(&hash),
            "protected FIPS/WG prerequisite drift"
        );
    }
    let config: serde_yaml::Value =
        serde_yaml::from_slice(&read(root, "etc/fips/fips.yaml", false)?)?;
    ensure!(
        config["node"]["identity"]["persistent"].as_bool() == Some(true),
        "FIPS must retain the installed persistent identity"
    );
    let secret = read(root, "etc/fips/fips.key", true)?;
    let secret = nostr_sdk::SecretKey::parse(std::str::from_utf8(&secret)?.trim())
        .map_err(|_| anyhow::anyhow!("invalid protected FIPS key"))?;
    let public = nostr_sdk::Keys::new(secret).public_key().to_bytes();
    let stored_public = read(root, "etc/fips/fips.pub", false)?;
    let stored_public = if stored_public.len() == 32 {
        nostr_sdk::PublicKey::from_slice(&stored_public)?
    } else {
        nostr_sdk::PublicKey::parse(std::str::from_utf8(&stored_public)?.trim())?
    };
    ensure!(
        stored_public.to_bytes() == public,
        "protected FIPS identity mismatch"
    );
    match operation {
        Operation::StartupPolicy => {
            return Ok(serde_json::to_vec(&StartupPolicy {
                version: 1,
                fips: serde_json::from_value(serde_json::Value::String(plan.fips))?,
                wg: serde_json::from_value(serde_json::Value::String(plan.wg))?,
            })?);
        }
        Operation::FipsIdentity { public: expected } => ensure!(
            public == expected,
            "FIPS identity differs from actual node identity"
        ),
        Operation::FipsActive => {
            ensure!(plan.fips == "running", "FIPS stopped/uninstalled decision");
            let pin = plan
                .programs
                .get("systemctl")
                .context("missing systemctl pin")?;
            ensure!(
                probe(Probe::FipsActive, pin)? == b"active\n",
                "FIPS is not actually active"
            );
        }
        Operation::WgActive => {
            ensure!(plan.wg == "running", "WG stopped/uninstalled decision");
            let pin = plan.programs.get("wg").context("missing wg pin")?;
            wg_identity(root, pin, &mut probe)?;
        }
        Operation::WgPeer { public, address } => {
            ensure!(plan.wg == "running", "WG stopped/uninstalled decision");
            let octets = address.octets();
            ensure!(
                public != [0; 32] && octets[..3] == [10, 44, 0] && (2..=254).contains(&octets[3]),
                "invalid managed peer"
            );
            let key = base64::engine::general_purpose::STANDARD.encode(public);
            let address = format!("{address}/32");
            ensure!(
                plan.peers
                    .iter()
                    .any(|p| p.public_key == key && p.ip == address),
                "peer lacks external admission"
            );
            let pin = plan.programs.get("wg").context("missing wg pin")?;
            wg_identity(root, pin, &mut probe)?;
            let peers = probe(Probe::WgAllowed, pin)?;
            let found: Vec<_> = std::str::from_utf8(&peers)?
                .lines()
                .filter_map(|l| l.split_once('\t'))
                .filter(|(k, _)| *k == key)
                .collect();
            ensure!(
                found.len() == 1 && found[0].1.trim() == address,
                "WG peer restoration not verified"
            );
        }
    }
    Ok(b"ok".to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;

    fn fixture() -> (tempfile::TempDir, std::fs::File, [u8; 32]) {
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        let dir = tempfile::tempdir().unwrap();
        let secret = "0000000000000000000000000000000000000000000000000000000000000001";
        let public = nostr_sdk::Keys::new(nostr_sdk::SecretKey::parse(secret).unwrap())
            .public_key()
            .to_bytes();
        let mut hashes = std::collections::BTreeMap::new();
        for (name, path) in ASSETS {
            let bytes = match *name {
                "fips.yaml" => b"node:\n  identity:\n    persistent: true\n".to_vec(),
                "fips.key" => secret.as_bytes().to_vec(),
                "fips.pub" => public.to_vec(),
                _ => b"exact fixture input\n".to_vec(),
            };
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &bytes).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            hashes.insert(*name, format!("{:x}", Sha256::digest(&bytes)));
        }
        std::fs::write(dir.path().join("etc/archipelago-fips-wg/plan.json"), serde_json::to_vec(&serde_json::json!({
            "version": 1, "assets": hashes, "programs": {"wg": "0".repeat(64), "systemctl": "0".repeat(64)},
            "fips": "running", "wg": "stopped", "peers": []
        })).unwrap()).unwrap();
        let root = std::fs::File::open(dir.path()).unwrap();
        (dir, root, public)
    }

    #[test]
    fn startup_dispositions_are_authenticated_without_resurrecting_stopped_features() {
        let (dir, root, _) = fixture();
        let path = dir.path().join("etc/archipelago-fips-wg/plan.json");
        let mut plan: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for state in ["stopped", "uninstalled"] {
            plan["fips"] = serde_json::json!(state);
            plan["wg"] = serde_json::json!(state);
            std::fs::write(&path, serde_json::to_vec(&plan).unwrap()).unwrap();
            let raw = execute(&root, Operation::StartupPolicy, |_, _| {
                panic!("disposition read must not start/probe a stopped feature")
            })
            .unwrap();
            let policy: StartupPolicy = serde_json::from_slice(&raw).unwrap();
            assert_ne!(policy.fips, Disposition::Running);
            assert_ne!(policy.wg, Disposition::Running);
            assert!(execute(&root, Operation::FipsActive, |_, _| panic!(
                "stopped FIPS probe"
            ))
            .is_err());
            assert!(execute(&root, Operation::WgActive, |_, _| panic!(
                "stopped WG probe"
            ))
            .is_err());
        }
        plan["fips"] = serde_json::json!("ready");
        std::fs::write(&path, serde_json::to_vec(&plan).unwrap()).unwrap();
        assert!(execute(&root, Operation::StartupPolicy, |_, _| unreachable!()).is_err());
    }

    #[test]
    fn startup_policy_does_not_hide_missing_assets_or_drift() {
        let (dir, root, _) = fixture();
        std::fs::write(dir.path().join("etc/fips/fips.yaml"), b"node: {}\n").unwrap();
        assert!(execute(&root, Operation::StartupPolicy, |_, _| unreachable!()).is_err());
    }

    #[test]
    fn actual_asset_admission_and_drift_refusal() {
        let (dir, root, public) = fixture();
        assert_eq!(
            execute(&root, Operation::FipsIdentity { public }, |_, _| panic!(
                "identity check must not spawn"
            ))
            .unwrap(),
            b"ok"
        );
        let before = std::fs::read(dir.path().join("etc/fips/fips.key")).unwrap();
        assert!(execute(
            &root,
            Operation::FipsIdentity { public: [0; 32] },
            |_, _| unreachable!()
        )
        .is_err());
        std::fs::write(
            dir.path().join("etc/fips/fips.yaml"),
            b"operator modified config",
        )
        .unwrap();
        assert!(execute(
            &root,
            Operation::FipsIdentity { public },
            |_, _| unreachable!()
        )
        .is_err());
        assert!(std::fs::read(dir.path().join("etc/fips/fips.key")).unwrap() == before);
    }

    #[test]
    fn active_probe_failure_and_stopped_wg_refuse() {
        let (_dir, root, _) = fixture();
        assert!(execute(&root, Operation::FipsActive, |_, _| Ok(
            b"inactive\n".to_vec()
        ))
        .is_err());
        assert!(execute(&root, Operation::FipsActive, |_, _| anyhow::bail!(
            "bounded probe timeout"
        ))
        .is_err());
        assert_eq!(
            execute(
                &root,
                Operation::FipsActive,
                |_, _| Ok(b"active\n".to_vec())
            )
            .unwrap(),
            b"ok"
        );
        assert!(execute(
            &root,
            Operation::WgPeer {
                public: [4; 32],
                address: Ipv4Addr::new(10, 44, 0, 2)
            },
            |_, _| panic!("stopped decision must precede kernel probe")
        )
        .is_err());
    }

    #[test]
    fn enabled_wg_requires_live_identity_even_without_local_peers() {
        use base64::Engine;
        let (dir, root, _) = fixture();
        let path = dir.path().join("etc/archipelago-fips-wg/plan.json");
        let mut plan: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        plan["wg"] = serde_json::json!("running");
        std::fs::write(&path, serde_json::to_vec(&plan).unwrap()).unwrap();
        assert!(execute(&root, Operation::WgActive, |_, _| panic!(
            "invalid appointed identity must refuse first"
        ))
        .is_err());
        let public = base64::engine::general_purpose::STANDARD.encode([9u8; 32]) + "\n";
        std::fs::write(
            dir.path().join("etc/archipelago-fips-wg/wg.public"),
            &public,
        )
        .unwrap();
        plan["assets"]["wg.public"] =
            serde_json::json!(format!("{:x}", Sha256::digest(public.as_bytes())));
        std::fs::write(&path, serde_json::to_vec(&plan).unwrap()).unwrap();
        assert!(execute(&root, Operation::WgActive, |_, _| Ok(b"(none)\n".to_vec())).is_err());
        assert_eq!(
            execute(&root, Operation::WgActive, |probe, _| {
                assert!(matches!(probe, Probe::WgPublic));
                Ok(public.as_bytes().to_vec())
            })
            .unwrap(),
            b"ok"
        );
    }

    #[test]
    fn aliases_and_exposed_keys_refuse() {
        let (dir, root, public) = fixture();
        let path = dir.path().join("etc/fips/fips.key");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(execute(
            &root,
            Operation::FipsIdentity { public },
            |_, _| unreachable!()
        )
        .is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::hard_link(&path, dir.path().join("alias")).unwrap();
        assert!(execute(
            &root,
            Operation::FipsIdentity { public },
            |_, _| unreachable!()
        )
        .is_err());
    }
}
