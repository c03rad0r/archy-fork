//! Finite host operations. This module is reachable only through the authenticated
//! lifetime-bound host channel. It never accepts executable, argv, path, shell,
//! environment, unit name, configuration text or a bootstrap/promotion request.
use super::{now, open_at, MAX_SECRET};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::Duration;
#[path = "host_fips_facts.rs"]
pub(crate) mod fips_facts;
#[path = "host_firewall.rs"]
mod firewall;
#[path = "host_gate_facts.rs"]
pub(crate) mod gate_facts;
#[path = "host_settings.rs"]
mod settings;
pub(crate) use settings::{DisplayPreset, GraphicsMode};

/// No effect was attempted (or a read-only child was reaped with failure).
/// Distinct from an uncertain mutation, which must retire the channel.
#[derive(Debug)]
pub(super) struct Unavailable;
impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("finite host operation unavailable")
    }
}
impl std::error::Error for Unavailable {}
#[derive(Debug)]
struct ChildFailed;
impl std::fmt::Display for ChildFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("finite host child failed")
    }
}
impl std::error::Error for ChildFailed {}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum Operation {
    Qualify,
    FipsPublicFacts,
    GatePublicFacts,
    SystemPoweroff,
    WifiRadio {
        enabled: bool,
    },
    FipsPeers,
    FipsConnect {
        key: [u8; 32],
        address: SocketAddr,
        transport: Transport,
    },
    FipsService {
        unit: FipsUnit,
        action: ServiceAction,
    },
    JournalUsage,
    JournalVacuum {
        size: JournalSize,
    },
    KioskDisplay {
        preset: Option<DisplayPreset>,
        graphics: Option<GraphicsMode>,
    },
    WebsitePorts {
        mask: u32,
    },
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) enum Transport {
    Tcp,
    Udp,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) enum FipsUnit {
    Managed,
    Upstream,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) enum ServiceAction {
    Stop,
    TryRestart,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) enum JournalSize {
    MiB256,
    MiB512,
    GiB1,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) enum OnionService {
    Archipelago,
    Bitcoin,
    BitcoinCore,
    BitcoinKnots,
    Electrs,
    Electrumx,
    Lnd,
    Btcpay,
    BtcpayServer,
    Btcpayserver,
    Mempool,
    Fedimint,
    NostrRelay,
    NostrRsRelay,
    Searxng,
    Ollama,
    Filebrowser,
    Grafana,
    HomeAssistant,
    Immich,
    Photoprism,
    Penpot,
    NginxProxyManager,
    Vaultwarden,
    Indeehub,
    LndUi,
    BitcoinUi,
}
impl OnionService {
    pub(crate) fn filename(self) -> &'static str {
        match self {
            Self::Archipelago => "archipelago",
            Self::Bitcoin => "bitcoin",
            Self::BitcoinCore => "bitcoin-core",
            Self::BitcoinKnots => "bitcoin-knots",
            Self::Electrs => "electrs",
            Self::Electrumx => "electrumx",
            Self::Lnd => "lnd",
            Self::Btcpay => "btcpay",
            Self::BtcpayServer => "btcpay-server",
            Self::Btcpayserver => "btcpayserver",
            Self::Mempool => "mempool",
            Self::Fedimint => "fedimint",
            Self::NostrRelay => "nostr-relay",
            Self::NostrRsRelay => "nostr-rs-relay",
            Self::Searxng => "searxng",
            Self::Ollama => "ollama",
            Self::Filebrowser => "filebrowser",
            Self::Grafana => "grafana",
            Self::HomeAssistant => "home-assistant",
            Self::Immich => "immich",
            Self::Photoprism => "photoprism",
            Self::Penpot => "penpot",
            Self::NginxProxyManager => "nginx-proxy-manager",
            Self::Vaultwarden => "vaultwarden",
            Self::Indeehub => "indeedhub",
            Self::LndUi => "lnd-ui",
            Self::BitcoinUi => "bitcoin-ui",
        }
    }
    pub(crate) fn parse(value: &str) -> Result<Self> {
        [
            Self::Archipelago,
            Self::Bitcoin,
            Self::BitcoinCore,
            Self::BitcoinKnots,
            Self::Electrs,
            Self::Electrumx,
            Self::Lnd,
            Self::Btcpay,
            Self::BtcpayServer,
            Self::Btcpayserver,
            Self::Mempool,
            Self::Fedimint,
            Self::NostrRelay,
            Self::NostrRsRelay,
            Self::Searxng,
            Self::Ollama,
            Self::Filebrowser,
            Self::Grafana,
            Self::HomeAssistant,
            Self::Immich,
            Self::Photoprism,
            Self::Penpot,
            Self::NginxProxyManager,
            Self::Vaultwarden,
            Self::Indeehub,
            Self::LndUi,
            Self::BitcoinUi,
        ]
        .into_iter()
        .find(|service| service.filename() == value)
        .context("unsupported Tor hostname capability")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Capability {
    LoginPassword,
    SystemPoweroff,
    WifiRadio,
    FipsPeers,
    FipsConnect,
    FipsService,
    Journal,
    KioskDisplay,
    WebsitePorts,
}

/// A fresh owner-side executable measurement, NOT whole-system admission. Calling
/// code must still prove routing, service/config authority, deployment and actual
/// normal start. There is deliberately no `ready`/`admitted` boolean.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Qualification {
    pub version: u32,
    pub executable_capabilities: Vec<Capability>,
    pub missing_executable_capabilities: Vec<Capability>,
}

pub(crate) async fn qualify(required: &[Capability]) -> Result<Qualification> {
    let bytes = super::execute(Operation::Qualify).await?;
    let measured: Qualification = serde_json::from_slice(&bytes)?;
    ensure!(measured.version == 1, "unknown host qualification version");
    ensure!(
        required
            .iter()
            .all(|c| measured.executable_capabilities.contains(c)),
        "required finite host executable capability unavailable"
    );
    Ok(measured)
}

#[derive(Clone, Copy)]
enum Program {
    Chpasswd,
    Wg,
    Nmcli,
    Fipsctl,
    Systemctl,
    Journalctl,
    Nft,
}
impl Program {
    fn components(self) -> &'static [&'static str] {
        match self {
            Self::Chpasswd => &["usr", "sbin", "chpasswd"],
            Self::Wg => &["usr", "bin", "wg"],
            Self::Nmcli => &["usr", "bin", "nmcli"],
            Self::Fipsctl => &["usr", "bin", "fipsctl"],
            Self::Systemctl => &["usr", "bin", "systemctl"],
            Self::Journalctl => &["usr", "bin", "journalctl"],
            Self::Nft => &["usr", "sbin", "nft"],
        }
    }
}

fn protected(metadata: &std::fs::Metadata) -> bool {
    metadata.uid() == 0 && metadata.gid() == 0 && metadata.mode() & 0o022 == 0
}

fn executable(program: Program) -> Result<File> {
    let mut file = File::open("/")?;
    ensure!(protected(&file.metadata()?), "unprotected executable root");
    let components = program.components();
    for (index, component) in components.iter().enumerate() {
        file = open_at(&file, component, index + 1 < components.len())?;
        ensure!(
            protected(&file.metadata()?),
            "unprotected host executable ancestry"
        );
    }
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1 && metadata.mode() & 0o111 != 0,
        "host executable is not a private regular executable"
    );
    let mut magic = [0; 4];
    (&file).read_exact(&mut magic)?;
    ensure!(
        &magic == b"\x7fELF",
        "host executable must be ELF, not an interpreter script"
    );
    Ok(file)
}

fn program(capability: Capability) -> Program {
    match capability {
        Capability::LoginPassword => Program::Chpasswd,
        Capability::WifiRadio => Program::Nmcli,
        Capability::FipsPeers | Capability::FipsConnect => Program::Fipsctl,
        Capability::FipsService | Capability::KioskDisplay | Capability::SystemPoweroff => {
            Program::Systemctl
        }
        Capability::Journal => Program::Journalctl,
        Capability::WebsitePorts => Program::Nft,
    }
}

fn qualification() -> Qualification {
    let mut result = Qualification {
        version: 1,
        executable_capabilities: vec![],
        missing_executable_capabilities: vec![],
    };
    for capability in [
        Capability::LoginPassword,
        Capability::SystemPoweroff,
        Capability::WifiRadio,
        Capability::FipsPeers,
        Capability::FipsConnect,
        Capability::FipsService,
        Capability::Journal,
        Capability::KioskDisplay,
        Capability::WebsitePorts,
    ] {
        if executable(program(capability)).is_ok() {
            result.executable_capabilities.push(capability);
        } else {
            result.missing_executable_capabilities.push(capability);
        }
    }
    result
}

fn plan(operation: Operation) -> Result<(Program, Vec<String>)> {
    let (program, args): (_, Vec<String>) = match operation {
        // PID1 accepts the request before the manager goes away. Normal unit
        // stop ordering/timeouts still apply; never force or bypass inhibitors.
        Operation::SystemPoweroff => (
            Program::Systemctl,
            ["--no-ask-password", "--when=+5s", "poweroff"]
                .map(String::from)
                .to_vec(),
        ),
        Operation::Qualify | Operation::FipsPublicFacts | Operation::GatePublicFacts => {
            anyhow::bail!("observation is not a caller command")
        }
        Operation::WebsitePorts { .. } => {
            anyhow::bail!("website ports require a bounded transaction")
        }
        Operation::KioskDisplay { .. } => (
            Program::Systemctl,
            vec![
                "--no-ask-password".into(),
                "try-restart".into(),
                "archipelago-kiosk.service".into(),
            ],
        ),
        Operation::WifiRadio { enabled } => (
            Program::Nmcli,
            [
                "--wait",
                "1",
                "radio",
                "wifi",
                if enabled { "on" } else { "off" },
            ]
            .map(String::from)
            .to_vec(),
        ),
        Operation::FipsPeers => (Program::Fipsctl, vec!["show".into(), "peers".into()]),
        Operation::FipsConnect {
            key,
            address,
            transport,
        } => {
            use nostr_sdk::ToBech32;
            let key = nostr_sdk::PublicKey::from_slice(&key)?.to_bech32()?;
            ensure!(
                address.port() != 0
                    && !address.ip().is_unspecified()
                    && !address.ip().is_multicast(),
                "invalid FIPS endpoint"
            );
            (
                Program::Fipsctl,
                vec![
                    "connect".into(),
                    key,
                    address.to_string(),
                    match transport {
                        Transport::Tcp => "tcp",
                        Transport::Udp => "udp",
                    }
                    .into(),
                ],
            )
        }
        Operation::FipsService { unit, action } => (
            Program::Systemctl,
            vec![
                "--no-ask-password".into(),
                match action {
                    ServiceAction::Stop => "stop",
                    ServiceAction::TryRestart => "try-restart",
                }
                .into(),
                match unit {
                    FipsUnit::Managed => "archipelago-fips.service",
                    FipsUnit::Upstream => "fips.service",
                }
                .into(),
            ],
        ),
        Operation::JournalUsage => (Program::Journalctl, vec!["--disk-usage".into()]),
        Operation::JournalVacuum { size } => (
            Program::Journalctl,
            vec![match size {
                JournalSize::MiB256 => "--vacuum-size=256M",
                JournalSize::MiB512 => "--vacuum-size=512M",
                JournalSize::GiB1 => "--vacuum-size=1G",
            }
            .into()],
        ),
    };
    Ok((program, args))
}

// Failure kills the actual retained child, never a guessed PID. The outer root
// supervisor owns the worker cgroup and adopted-child reaping on owner failure.
struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.try_wait();
    }
}

pub(super) fn execute(operation: Operation, end: Duration) -> Result<Vec<u8>> {
    ensure!(now()? < end, "host operation expired before execution");
    if matches!(operation, Operation::GatePublicFacts) {
        return (|| -> Result<Vec<u8>> {
            let bytes = run(
                executable(Program::Systemctl)?,
                [
                    "show",
                    "archipelago-c01-network.service",
                    "--property=MainPID",
                    "--value",
                ]
                .map(String::from)
                .to_vec(),
                end,
            )?;
            gate_facts::capture(std::str::from_utf8(&bytes)?.trim().parse()?, end)
        })()
        .map_err(|_| Unavailable.into());
    }
    if matches!(operation, Operation::FipsPublicFacts) {
        return (|| -> Result<Vec<u8>> {
            let units = run(
                executable(Program::Systemctl)?,
                [
                    "show",
                    "--property=Id,ActiveState,LoadState",
                    "archipelago-fips.service",
                    "fips.service",
                ]
                .map(String::from)
                .to_vec(),
                end,
            )?;
            let version = executable(Program::Fipsctl)
                .and_then(|file| run(file, vec!["--version".into()], end))
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .map(|s| s.trim().trim_start_matches("fipsctl ").to_owned());
            let facts = fips_facts::capture(std::str::from_utf8(&units)?, version)?;
            ensure!(now()? < end, "FIPS observation expired");
            Ok(serde_json::to_vec(&facts)?)
        })()
        .map_err(|_| Unavailable.into());
    }
    if matches!(operation, Operation::Qualify) {
        return Ok(serde_json::to_vec(&qualification())?);
    }
    if let Operation::WebsitePorts { mask } = operation {
        firewall::reconcile(mask, end)?;
        return Ok(b"ok".to_vec());
    }
    let (program, args) = plan(operation).map_err(|_| Unavailable)?;
    let file = executable(program).map_err(|_| Unavailable)?;
    if let Operation::KioskDisplay { preset, graphics } = operation {
        settings::update(preset, graphics, end)?;
    }
    match run(file, args, end) {
        Err(error)
            if matches!(operation, Operation::FipsPeers | Operation::JournalUsage)
                && error.is::<ChildFailed>() =>
        {
            Err(Unavailable.into())
        }
        result => result,
    }
}

pub(super) fn fips_wg_probe(
    probe: crate::fips::config::protected_owner::Probe,
    pin: &str,
    end: Duration,
) -> Result<Vec<u8>> {
    use crate::fips::config::protected_owner::Probe;
    use sha2::{Digest, Sha256};
    use std::io::{Read, Seek, SeekFrom};
    ensure!(now()? < end, "FIPS/WG probe expired");
    let here = std::fs::metadata("/proc/self/ns/net")?;
    let host = std::fs::metadata("/proc/1/ns/net")?;
    ensure!(
        (here.dev(), here.ino()) == (host.dev(), host.ino()),
        "FIPS/WG owner in wrong network namespace"
    );
    let (program, args) = match probe {
        Probe::FipsActive => (
            Program::Systemctl,
            vec!["is-active", "archipelago-fips.service"],
        ),
        Probe::WgPublic => (Program::Wg, vec!["show", "wg0", "public-key"]),
        Probe::WgAllowed => (Program::Wg, vec!["show", "wg0", "allowed-ips"]),
    };
    let mut file = executable(program)?;
    // executable() has consumed the ELF magic. The appointment hashes the
    // complete file, not the suffix beginning at byte four.
    file.seek(SeekFrom::Start(0))?;
    ensure!(
        file.metadata()?.len() <= 64 * 1024 * 1024,
        "owner ELF exceeds bound"
    );
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        ensure!(now()? < end, "owner ELF pin expired");
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    ensure!(
        format!("{:x}", hash.finalize()) == pin,
        "owner ELF pin mismatch"
    );
    file.seek(SeekFrom::Start(0))?;
    run(file, args.into_iter().map(str::to_owned).collect(), end)
}

fn run(file: File, args: Vec<String>, end: Duration) -> Result<Vec<u8>> {
    run_with_input(file, args, None, end)
}

pub(super) fn set_login_password(
    hash: &super::login::PasswordHash,
    end: Duration,
) -> Result<Vec<u8>> {
    ensure!(now()? < end, "login password update expired");
    let input = hash.input()?;
    run_with_input(
        executable(Program::Chpasswd)?,
        vec!["--encrypted".into()],
        Some(input.as_bytes()),
        end,
    )
}

fn run_with_input(
    file: File,
    args: Vec<String>,
    input: Option<&[u8]>,
    end: Duration,
) -> Result<Vec<u8>> {
    ensure!(
        input.is_none_or(|bytes| bytes.len() <= 256),
        "host input exceeds bound"
    );
    let parent = unsafe { libc::getpid() };
    let mut command = Command::new(format!("/proc/self/fd/{}", file.as_raw_fd()));
    command
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/usr/sbin")
        .env("LANG", "C")
        .env("LC_ALL", "C")
        .current_dir("/")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0
                || libc::getppid() != parent
            {
                return Err(std::io::Error::other("host command lifetime changed"));
            }
            Ok(())
        });
    }
    ensure!(now()? < end, "host operation expired before spawn");
    let mut child = Running(
        command
            .spawn()
            .context("finite host executable unavailable")?,
    );
    if let Some(input) = input {
        let mut stdin = child.0.stdin.take().context("missing host input pipe")?;
        let fd = stdin.as_raw_fd();
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        ensure!(
            flags >= 0 && unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == 0,
            "host input pipe cannot be bounded"
        );
        ensure!(now()? < end, "host input expired");
        // Less than PIPE_BUF, one write to a fresh pipe. Never block the owner.
        ensure!(stdin.write(input)? == input.len(), "incomplete host input");
    }
    let mut stdout = child.0.stdout.take().context("missing host output pipe")?;
    let fd = stdout.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    ensure!(
        flags >= 0 && unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == 0,
        "host output pipe cannot be bounded"
    );
    let mut output = zeroize::Zeroizing::new(Vec::with_capacity(MAX_SECRET));
    let mut eof = false;
    loop {
        ensure!(
            now()? < end,
            "host operation outcome unknown after deadline"
        );
        let mut buffer = [0; 1024];
        match stdout.read(&mut buffer) {
            Ok(0) => eof = true,
            Ok(count) => {
                ensure!(
                    output.len() + count <= MAX_SECRET,
                    "host output exceeds bound"
                );
                output.extend_from_slice(&buffer[..count]);
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e.into()),
        }
        if eof {
            if let Some(status) = child.0.try_wait()? {
                if !status.success() {
                    return Err(ChildFailed.into());
                }
                ensure!(now()? < end, "host result expired");
                if output.is_empty() {
                    output.extend_from_slice(b"ok");
                }
                return Ok(std::mem::take(&mut *output));
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires ARCHY_TEST_LOGIN_PASSWORD=1 and the isolated empty /etc mount"]
    fn login_password_owner_fixture() {
        use std::ffi::CString;
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        assert_eq!(
            std::env::var("ARCHY_TEST_LOGIN_PASSWORD").as_deref(),
            Ok("1")
        );
        assert_eq!(unsafe { libc::geteuid() }, 0);
        let path = CString::new("/etc").unwrap();
        let mut filesystem = std::mem::MaybeUninit::<libc::statfs>::uninit();
        assert_eq!(
            unsafe { libc::statfs(path.as_ptr(), filesystem.as_mut_ptr()) },
            0
        );
        assert_eq!(
            unsafe { filesystem.assume_init() }.f_type,
            libc::TMPFS_MAGIC
        );
        // Refuse any nonempty fixture; accidental host account access is fatal.
        assert_eq!(std::fs::read_dir("/etc").unwrap().count(), 0);
        std::fs::write("/etc/passwd", "root:x:0:0:root:/root:/bin/bash\narchipelago:x:1000:1000:Owner:/home/archipelago:/bin/bash\n").unwrap();
        std::fs::write(
            "/etc/shadow",
            "root:!:20000:0:99999:7:::\narchipelago:!:20000:0:99999:7:::\n",
        )
        .unwrap();
        std::fs::set_permissions("/etc/shadow", std::fs::Permissions::from_mode(0o600)).unwrap();
        let hash = format!("$6$fixturesalt${}", "a".repeat(86));
        let value = super::super::login::PasswordHash::try_from(hash.clone()).unwrap();
        set_login_password(&value, now().unwrap() + Duration::from_secs(2)).unwrap();
        let shadow = std::fs::read_to_string("/etc/shadow").unwrap();
        assert!(shadow.lines().any(|s| s == "root:!:20000:0:99999:7:::"));
        assert!(shadow
            .lines()
            .any(|s| s.starts_with(&format!("archipelago:{hash}:"))));
        assert!(set_login_password(&value, Duration::ZERO).is_err());
        assert_eq!(std::fs::read_to_string("/etc/shadow").unwrap(), shadow);
    }
    #[test]
    fn wire_cannot_select_root_code_paths_units_or_journal_sizes() {
        for raw in [
            r#"{"Execute":{"argv":["sh"]}}"#,
            r#"{"FipsService":{"unit":"archipelago.service","action":"Restart"}}"#,
            r#"{"WifiRadio":{"enabled":true,"command":"id"}}"#,
            r#"{"JournalVacuum":{"size":"0"}}"#,
            r#"{"SystemPoweroff":{"force":true}}"#,
        ] {
            assert!(serde_json::from_str::<Operation>(raw).is_err(), "{raw}");
        }
        assert!(serde_json::from_str::<Operation>(r#"{"WifiRadio":{"enabled":false}}"#).is_ok());
    }
    #[test]
    fn shutdown_preserves_pid1_graceful_stop_and_has_no_caller_arguments() {
        let (_, args) = plan(Operation::SystemPoweroff).unwrap();
        assert_eq!(args, ["--no-ask-password", "--when=+5s", "poweroff"]);
        assert!(serde_json::from_str::<Operation>(r#""SystemPoweroff""#).is_ok());
        assert!(execute(Operation::SystemPoweroff, Duration::ZERO).is_err());
    }
    #[test]
    fn stop_decisions_and_manager_authority_cannot_be_overridden() {
        for action in [ServiceAction::Stop, ServiceAction::TryRestart] {
            for unit in [FipsUnit::Managed, FipsUnit::Upstream] {
                let (_, args) = plan(Operation::FipsService { unit, action }).unwrap();
                assert!(!args.iter().any(|v| [
                    "start",
                    "restart",
                    "unmask",
                    "enable",
                    "archipelago.service"
                ]
                .contains(&v.as_str())));
            }
        }
        assert!(execute(Operation::WifiRadio { enabled: false }, Duration::ZERO).is_err());
    }
    #[test]
    fn connect_rejects_non_destination_addresses() {
        for address in ["0.0.0.0:1", "224.0.0.1:1", "127.0.0.1:0", "[::]:1"] {
            assert!(plan(Operation::FipsConnect {
                key: [1; 32],
                address: address.parse().unwrap(),
                transport: Transport::Tcp
            })
            .is_err());
        }
        let (_, args) = plan(Operation::FipsConnect {
            key: [1; 32],
            address: "127.0.0.1:8443".parse().unwrap(),
            transport: Transport::Tcp,
        })
        .unwrap();
        assert_eq!(args.len(), 4);
        assert_eq!(args[2], "127.0.0.1:8443");
    }
    #[test]
    fn qualification_reports_observation_not_admission() {
        let value = serde_json::to_value(qualification()).unwrap();
        assert!(value.get("ready").is_none());
        assert_eq!(
            value["executable_capabilities"].as_array().unwrap().len()
                + value["missing_executable_capabilities"]
                    .as_array()
                    .unwrap()
                    .len(),
            9
        );
    }
    #[test]
    fn retained_executable_execution_bounds_output_and_failed_outcomes() {
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        let printf = || File::open("/usr/bin/printf").unwrap();
        assert_eq!(
            run(
                printf(),
                vec!["%s".into(), "fixture-ok".into()],
                now().unwrap() + super::super::WAIT
            )
            .unwrap(),
            b"fixture-ok"
        );
        assert!(run(
            printf(),
            vec!["%s".into(), "x".repeat(MAX_SECRET + 1)],
            now().unwrap() + super::super::WAIT
        )
        .is_err());
        assert!(run(
            File::open("/usr/bin/false").unwrap(),
            vec![],
            now().unwrap() + super::super::WAIT
        )
        .is_err());
        assert!(run(
            File::open("/usr/bin/sleep").unwrap(),
            vec!["10".into()],
            now().unwrap() + Duration::from_millis(30)
        )
        .is_err());
        // Only the fixed environment is visible; credentials/proxy/grant env do
        // not leak into root children. This operation is fixture-only.
        let env = run(
            File::open("/usr/bin/env").unwrap(),
            vec![],
            now().unwrap() + super::super::WAIT,
        )
        .unwrap();
        let env = String::from_utf8(env).unwrap();
        let mut lines: Vec<_> = env.lines().collect();
        lines.sort_unstable();
        assert_eq!(lines, ["LANG=C", "LC_ALL=C", "PATH=/usr/bin:/usr/sbin"]);
    }
}
