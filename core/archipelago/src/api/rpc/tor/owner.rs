//! Finite startup Tor authority. The supervisor supplies retained directories and
//! a separate bounded lifecycle transport; this is never a two-second FD6 job.
//! No operation deletes, renames, opens or replaces an onion private key.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::future::Future;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;
use std::pin::Pin;
use std::sync::OnceLock;
use std::time::Duration;

/// Unlike std::time::Instant on Linux, this operation clock includes suspend.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Instant(u64);
impl Instant {
    fn now() -> Self {
        let mut time: libc::timespec = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut time) },
            0
        );
        Self(time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64)
    }
}
impl std::ops::Add<Duration> for Instant {
    type Output = Self;
    fn add(self, duration: Duration) -> Self {
        Self(
            self.0
                .checked_add(u64::try_from(duration.as_nanos()).expect("finite Tor duration"))
                .expect("finite Tor deadline"),
        )
    }
}

#[path = "owner_transport.rs"]
pub(crate) mod transport;

const LIMIT: u64 = 65536;
pub(crate) const BUDGET: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum Operation {
    /// Repair only the historical generated, unbindable secondary SOCKS listener.
    /// Never reconstruct configuration from an absent/malformed app services.json.
    Heal,
    /// Validate and reload the existing configuration, only if already active.
    Reload,
    RetireAppRoute {
        name: String,
    },
    Export,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Outcome {
    pub changed: bool,
    pub reloaded: bool,
    pub active: bool,
    pub exported: usize,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    sequence: u64,
    operation: Operation,
    outcome: Option<Outcome>,
}

type TransportFuture = Pin<Box<dyn Future<Output = Result<Outcome>> + Send>>;
type Transport = fn(Operation) -> TransportFuture;
static TRANSPORT: OnceLock<Transport> = OnceLock::new();

/// Install only from the authenticated separate lifecycle-channel installer.
pub(crate) fn install_transport(transport: Transport) -> Result<()> {
    TRANSPORT
        .set(transport)
        .map_err(|_| anyhow::anyhow!("Tor transport already installed"))
}

pub(crate) async fn request(operation: Operation) -> Result<Outcome> {
    let transport = TRANSPORT
        .get()
        .context("Tor lifecycle transport not integrated")?;
    // A timeout is uncertain, not permission to resubmit. The durable owner keeps
    // the intent; transport loss must not kill ownership or redispatch effects.
    tokio::time::timeout(BUDGET + Duration::from_secs(5), transport(operation))
        .await
        .context("Tor lifecycle outcome unknown; do not retry")?
}

fn open(dir: &File, name: &str, flags: i32, mode: u32) -> Result<File> {
    ensure!(
        !name.is_empty() && !name.contains('/') && name != "." && name != "..",
        "invalid owner component"
    );
    let name = std::ffi::CString::new(name)?;
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            mode,
        )
    };
    ensure!(
        fd >= 0,
        "Tor owner open failed: {}",
        std::io::Error::last_os_error()
    );
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn read(file: &File, bound: u64) -> Result<Vec<u8>> {
    let before = file.metadata()?;
    ensure!(
        before.is_file() && before.nlink() == 1 && before.len() <= bound,
        "Tor owner requires bounded single-link regular file"
    );
    let mut bytes = Vec::new();
    file.take(bound + 1).read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    ensure!(
        bytes.len() as u64 == before.len()
            && before.len() == after.len()
            && (
                before.mtime(),
                before.mtime_nsec(),
                before.ctime(),
                before.ctime_nsec()
            ) == (
                after.mtime(),
                after.mtime_nsec(),
                after.ctime(),
                after.ctime_nsec()
            ),
        "Tor file changed during read"
    );
    Ok(bytes)
}

fn directory(file: &File, root_owned: bool) -> Result<()> {
    let m = file.metadata()?;
    ensure!(
        m.is_dir() && m.mode() & 0o022 == 0 && (!root_owned || m.uid() == 0),
        "unsafe Tor owner directory"
    );
    Ok(())
}

fn missing(dir: &File, name: &str) -> Result<bool> {
    let name = std::ffi::CString::new(name)?;
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    if unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            st.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } == 0
    {
        return Ok(false);
    }
    ensure!(
        std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT),
        "Tor public entry lookup failed"
    );
    Ok(true)
}

fn replace(dir: &File, name: &str, bytes: &[u8], owner: (u32, u32, u32)) -> Result<()> {
    let temporary = format!(".tor-owner-{}", uuid::Uuid::new_v4());
    let mut file = open(
        dir,
        &temporary,
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        0o600,
    )?;
    let result = (|| {
        file.write_all(bytes)?;
        ensure!(
            unsafe { libc::fchown(file.as_raw_fd(), owner.0, owner.1) } == 0,
            "Tor owner preservation failed"
        );
        ensure!(
            unsafe { libc::fchmod(file.as_raw_fd(), owner.2 & 0o777) } == 0,
            "Tor mode preservation failed"
        );
        file.sync_all()?;
        let from = std::ffi::CString::new(temporary.as_str())?;
        let to = std::ffi::CString::new(name)?;
        ensure!(
            unsafe { libc::renameat(dir.as_raw_fd(), from.as_ptr(), dir.as_raw_fd(), to.as_ptr()) }
                == 0,
            "Tor atomic replacement failed"
        );
        dir.sync_all()?;
        Ok(())
    })();
    let temporary = std::ffi::CString::new(temporary)?;
    unsafe {
        libc::unlinkat(dir.as_raw_fd(), temporary.as_ptr(), 0);
    }
    result
}

/// Effect interface is owner-internal, never serialized. Production uses the
/// pinned executables below; fixtures run a real private Tor daemon instead.
pub(crate) trait Daemon {
    fn active(&mut self, deadline: Instant) -> Result<bool>;
    fn verify(&mut self, config: &File, deadline: Instant) -> Result<()>;
    fn reload(&mut self, deadline: Instant) -> Result<()>;
    fn bindable(&self, address: std::net::IpAddr) -> bool {
        std::net::TcpListener::bind((address, 0)).is_ok()
    }
}

/// Retained root capabilities, appointed by the owner, not application paths.
/// `config`=/etc/tor, `keys`=/var/lib/tor, `exports`=FD5/tor-hostnames,
/// `journal`=/var/lib/archipelago-c01/tor. The lifecycle service must have the
/// actual host net namespace/system bus. No app writer may access these dirs.
pub(crate) struct Executor {
    config: File,
    keys: File,
    exports: File,
    journal: File,
}

impl Executor {
    fn status(&self) -> Result<Option<Record>> {
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe {
            libc::fstatat(
                self.journal.as_raw_fd(),
                c"state".as_ptr(),
                st.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } < 0
        {
            ensure!(
                std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT),
                "Tor state lookup failed"
            );
            return Ok(None);
        }
        Ok(Some(serde_json::from_slice(&read(
            &open(&self.journal, "state", libc::O_RDONLY, 0)?,
            1024,
        )?)?))
    }
    pub(crate) fn new(config: File, keys: File, exports: File, journal: File) -> Result<Self> {
        for dir in [&config, &exports, &journal] {
            directory(dir, true)?;
        }
        directory(&keys, false)?; // distro Tor data directory belongs to debian-tor
        Ok(Self {
            config,
            keys,
            exports,
            journal,
        })
    }

    pub(crate) fn execute(
        &self,
        sequence: u64,
        operation: Operation,
        daemon: &mut impl Daemon,
    ) -> Result<Outcome> {
        let deadline = Instant::now() + BUDGET;
        let lock = open(&self.journal, "lock", libc::O_RDWR | libc::O_CREAT, 0o600)?;
        let lm = lock.metadata()?;
        ensure!(
            lm.is_file() && lm.nlink() == 1 && lm.uid() == 0 && lm.mode() & 0o077 == 0,
            "unsafe Tor lifecycle lock"
        );
        ensure!(
            unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
            "Tor operation already in flight"
        );
        // A persisted uncertain intent is never replayed, even after owner death.
        // Completion records are replaced only after all effects and fsyncs finish.
        let state = match open(&self.journal, "state", libc::O_RDONLY, 0) {
            Ok(file) => Some(read(&file, 1024)?),
            Err(_) => {
                // Distinguish missing from a symlink or unreadable existing entry.
                let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
                let rc = unsafe {
                    libc::fstatat(
                        self.journal.as_raw_fd(),
                        c"state".as_ptr(),
                        st.as_mut_ptr(),
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                };
                ensure!(
                    rc < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT),
                    "unsafe Tor lifecycle state"
                );
                None
            }
        };
        if let Some(state) = state {
            let record: Record = serde_json::from_slice(&state)?;
            let outcome = record
                .outcome
                .context("Tor outcome uncertain; external reconciliation required")?;
            if sequence == record.sequence {
                ensure!(
                    operation == record.operation,
                    "Tor transaction changed during replay"
                );
                return Ok(outcome);
            }
            ensure!(
                record.sequence.checked_add(1) == Some(sequence),
                "Tor lifecycle sequence mismatch"
            );
        } else {
            ensure!(sequence == 1, "Tor lifecycle must begin at sequence one");
        }
        let live = open(&self.config, "torrc", libc::O_RDONLY, 0)?;
        let m = live.metadata()?;
        ensure!(
            m.uid() == 0 && m.mode() & 0o7022 == 0,
            "unsafe torrc ownership/mode"
        );
        let original = read(&live, LIMIT)?;
        let text = std::str::from_utf8(&original)?;
        let proposed = match &operation {
            Operation::Heal => repair(text, daemon)?,
            Operation::RetireAppRoute { name } => super::without_installer_route(text, name)?,
            _ => text.to_owned(),
        };
        let changed = proposed.as_bytes() != original;
        let active = daemon.active(deadline)?;
        // Repair the recognized persisted regression even when Tor could not
        // start. A stopped/uninstalled daemon is never activated by this repair.
        let change = changed;
        let reload = active && (change || matches!(operation, Operation::Reload));
        let hostnames = self.hostnames(&proposed)?; // validate all exports before mutation
                                                    // Verify before changing the live file. The anonymous candidate cannot
                                                    // replace or truncate a preexisting staging pathname.
        let candidate_fd = unsafe {
            libc::memfd_create(
                c"tor-config-candidate".as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            )
        };
        ensure!(candidate_fd >= 0, "Tor candidate memfd unavailable");
        let mut candidate = unsafe { File::from_raw_fd(candidate_fd) };
        candidate.write_all(proposed.as_bytes())?;
        ensure!(
            unsafe {
                libc::fcntl(
                    candidate_fd,
                    libc::F_ADD_SEALS,
                    libc::F_SEAL_SEAL
                        | libc::F_SEAL_WRITE
                        | libc::F_SEAL_GROW
                        | libc::F_SEAL_SHRINK,
                )
            } == 0,
            "Tor candidate sealing failed"
        );
        if change || reload {
            daemon.verify(&candidate, deadline)?;
        }
        let mut record = Record {
            sequence,
            operation,
            outcome: None,
        };
        replace(
            &self.journal,
            "state",
            &serde_json::to_vec(&record)?,
            (0, 0, 0o600),
        )?;
        if change {
            // Keep the exact old bytes durably for reconciliation. Never overwrite
            // an operator backup and never automatically roll back after reload.
            replace(&self.journal, "preimage", &original, (0, 0, 0o600))?;
            let check = open(&self.config, "torrc", libc::O_RDONLY, 0)?;
            let cm = check.metadata()?;
            ensure!(
                (cm.dev(), cm.ino(), cm.uid(), cm.gid(), cm.mode())
                    == (m.dev(), m.ino(), m.uid(), m.gid(), m.mode())
                    && read(&check, LIMIT)? == original,
                "operator changed torrc during reconciliation"
            );
            replace(
                &self.config,
                "torrc",
                proposed.as_bytes(),
                (m.uid(), m.gid(), m.mode()),
            )?;
        }
        if reload {
            // Recheck stops immediately before effect. Reload cannot start a unit.
            ensure!(
                daemon.active(deadline)?,
                "Tor stopped during reconciliation"
            );
            daemon.reload(deadline)?;
        }
        for (name, address) in &hostnames {
            ensure!(Instant::now() < deadline, "Tor lifecycle deadline exceeded");
            // Refuse aliases at destination too. No private-key filename is ever opened.
            let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
            let c = std::ffi::CString::new(name.as_str())?;
            let rc = unsafe {
                libc::fstatat(
                    self.exports.as_raw_fd(),
                    c.as_ptr(),
                    st.as_mut_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if rc == 0 {
                let old = open(&self.exports, name, libc::O_RDONLY, 0)?;
                read(&old, 128)?;
            } else {
                ensure!(
                    std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT),
                    "Tor export stat failed"
                );
            }
            replace(&self.exports, name, address, (0, 0, 0o644))?;
        }
        ensure!(Instant::now() < deadline, "Tor lifecycle deadline exceeded");
        let outcome = Outcome {
            changed: change,
            reloaded: reload,
            active: daemon.active(deadline)?,
            exported: hostnames.len(),
        };
        record.outcome = Some(outcome.clone());
        replace(
            &self.journal,
            "state",
            &serde_json::to_vec(&record)?,
            (0, 0, 0o600),
        )?;
        Ok(outcome)
    }

    fn hostnames(&self, text: &str) -> Result<Vec<(String, Vec<u8>)>> {
        let mut result = Vec::new();
        for line in text.lines() {
            let mut words = line.split_whitespace();
            if words.next() != Some("HiddenServiceDir") {
                continue;
            }
            let Some(path) = words.next() else {
                continue;
            };
            let Some(name) = path.strip_prefix("/var/lib/tor/hidden_service_") else {
                continue;
            };
            let Ok(service) = crate::host_access::capabilities::OnionService::parse(name) else {
                continue;
            };
            ensure!(words.next().is_none(), "ambiguous hidden service path");
            let name = service.filename();
            ensure!(
                !result.iter().any(|(old, _)| old == name),
                "duplicate hidden service directory"
            );
            let directory_name = format!("hidden_service_{name}");
            // Tor may have failed before first key creation. Repairing its
            // config does not authorize us to manufacture a missing identity.
            if missing(&self.keys, &directory_name)? {
                continue;
            }
            let dir = open(
                &self.keys,
                &directory_name,
                libc::O_RDONLY | libc::O_DIRECTORY,
                0,
            )?;
            directory(&dir, false)?;
            if missing(&dir, "hostname")? {
                continue;
            }
            let hostname = open(&dir, "hostname", libc::O_RDONLY, 0)?;
            let address = read(&hostname, 128)?;
            let trimmed = std::str::from_utf8(&address)?.trim();
            ensure!(valid_onion(trimmed), "invalid public Tor hostname");
            result.push((name.to_owned(), format!("{trimmed}\n").into_bytes()));
        }
        Ok(result)
    }
}

fn valid_onion(s: &str) -> bool {
    s.len() == 62
        && s.ends_with(".onion")
        && s.as_bytes()[..56]
            .iter()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(b))
}

fn repair(text: &str, daemon: &impl Daemon) -> Result<String> {
    // This precise provenance is emitted by the legacy generator. Operator
    // torrcs are not normalized or rewritten. Even in generated files all other
    // lines, comments, policy, hidden-service paths and settings remain byte exact.
    if !text.starts_with("# Auto-generated by Archipelago — do not edit manually\n") {
        return Ok(text.to_owned());
    }
    let mut output = String::new();
    let lines: Vec<_> = text.split_inclusive('\n').collect();
    for (index, line) in lines.iter().enumerate() {
        let words: Vec<_> = line.split_whitespace().collect();
        let remove = if words.len() == 2 && words[0] == "SocksPort" {
            if let Ok(address) = words[1].parse::<std::net::SocketAddr>() {
                address.port() == 9050
                    && address.ip().is_ipv4()
                    && !address.ip().is_loopback()
                    && !address.ip().is_unspecified()
                    && index > 0
                    && lines[index - 1] == "SocksPort 9050\n"
                    && lines.get(index + 1) == Some(&"SocksPolicy accept 127.0.0.1/32\n")
                    && lines.get(index + 3) == Some(&"SocksPolicy reject *\n")
                    && lines.get(index + 2).is_some_and(|line| {
                        let Some(cidr) = line
                            .strip_prefix("SocksPolicy accept ")
                            .and_then(|s| s.strip_suffix('\n'))
                        else {
                            return false;
                        };
                        let Some((network, prefix)) = cidr.split_once('/') else {
                            return false;
                        };
                        let (Ok(network), Ok(prefix)) =
                            (network.parse::<std::net::Ipv4Addr>(), prefix.parse::<u32>())
                        else {
                            return false;
                        };
                        let std::net::IpAddr::V4(ip) = address.ip() else {
                            return false;
                        };
                        prefix > 0
                            && prefix <= 32
                            && (u32::from(network) >> (32 - prefix))
                                == (u32::from(ip) >> (32 - prefix))
                    })
                    && !daemon.bindable(address.ip())
            } else {
                false
            }
        } else {
            false
        };
        if !remove {
            output.push_str(line);
        }
    }
    Ok(output)
}

/// Fixed production commands, executed by retained ELF FDs with bounded lifetime.
/// Construct only in the independent Tor service, in the host network namespace.
pub(crate) struct SystemDaemon {
    tor: File,
    systemctl: File,
}
impl SystemDaemon {
    pub(crate) fn new() -> Result<Self> {
        fn executable(path: &str) -> Result<File> {
            let mut dir = File::open("/")?;
            let parts: Vec<_> = path.trim_start_matches('/').split('/').collect();
            for part in &parts[..parts.len() - 1] {
                dir = open(&dir, part, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
                directory(&dir, true)?;
            }
            let file = open(&dir, parts[parts.len() - 1], libc::O_RDONLY, 0)?;
            let m = file.metadata()?;
            ensure!(
                m.is_file() && m.nlink() == 1 && m.uid() == 0 && m.mode() & 0o7022 == 0,
                "unsafe Tor executable"
            );
            let mut magic = [0u8; 4];
            (&file).read_exact(&mut magic)?;
            ensure!(&magic == b"\x7fELF", "Tor executable must be ELF");
            Ok(file)
        }
        Ok(Self {
            tor: executable("/usr/bin/tor")?,
            systemctl: executable("/usr/bin/systemctl")?,
        })
    }
    fn run(file: &File, args: &[&str], deadline: Instant) -> Result<std::process::ExitStatus> {
        Self::run_inheriting(file, args, deadline, None)
    }
    fn run_inheriting(
        file: &File,
        args: &[&str],
        deadline: Instant,
        candidate: Option<i32>,
    ) -> Result<std::process::ExitStatus> {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        ensure!(
            Instant::now() < deadline,
            "Tor deadline elapsed before exec"
        );
        let parent = unsafe { libc::getpid() };
        let mut cmd = Command::new(format!("/proc/self/fd/{}", file.as_raw_fd()));
        cmd.args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/usr/sbin")
            .env("LC_ALL", "C")
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        unsafe {
            cmd.pre_exec(move || {
                if let Some(fd) = candidate {
                    if libc::fcntl(fd, libc::F_SETFD, 0) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
                    || libc::getppid() != parent
                {
                    return Err(std::io::Error::other("Tor owner parent lost"));
                }
                Ok(())
            });
        }
        let mut child = cmd.spawn()?;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return Ok(status),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                other => {
                    let _ = child.kill();
                    let _ = child.wait();
                    anyhow::bail!("Tor child outcome uncertain: {other:?}");
                }
            }
        }
    }
}
impl Daemon for SystemDaemon {
    fn active(&mut self, deadline: Instant) -> Result<bool> {
        let status = Self::run(
            &self.systemctl,
            &["is-active", "--quiet", "tor@default.service"],
            deadline,
        )?;
        match status.code() {
            Some(0) => Ok(true),
            Some(3 | 4) => Ok(false),
            _ => anyhow::bail!("Tor active-state query failed"),
        }
    }
    fn verify(&mut self, config: &File, deadline: Instant) -> Result<()> {
        let path = format!("/proc/self/fd/{}", config.as_raw_fd());
        ensure!(
            Self::run_inheriting(
                &self.tor,
                &["--verify-config", "-f", &path],
                deadline,
                Some(config.as_raw_fd())
            )?
            .success(),
            "Tor configuration verification failed"
        );
        Ok(())
    }
    fn reload(&mut self, deadline: Instant) -> Result<()> {
        ensure!(
            Self::run(
                &self.systemctl,
                &["reload", "tor@default.service"],
                deadline
            )?
            .success(),
            "Tor reload outcome uncertain"
        );
        Ok(())
    }
}

#[cfg(test)]
#[path = "owner_tests.rs"]
mod tests;
