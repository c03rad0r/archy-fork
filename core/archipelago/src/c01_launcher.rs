//! Finite supervisor protocol. FD 3 is only consulted on an explicit invocation;
//! its exact root-parent credentials, not the CLI selector, carry authority.
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::io::{Read, Seek};
use std::os::unix::fs::MetadataExt;
use crate::federation::platform_clock::independent_driver::{Binding, PeerIdentity, service};

mod isolation;
mod stage;

pub(crate) fn application_listening() -> Result<()> { stage::application_listening() }

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Peer { pid: i32, uid: u32, gid: u32 }
impl Peer {
    fn identity(&self) -> PeerIdentity { PeerIdentity { pid: self.pid, uid: self.uid, gid: self.gid } }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyFile { device: u64, inode: u64 }

struct StorageKey([u8; 32]);
impl Drop for StorageKey {
    fn drop(&mut self) { zeroize::Zeroize::zeroize(&mut self.0); }
}
impl StorageKey {
    fn copy_for_owner(&self) -> [u8; 32] { self.0 }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    version: u32,
    role: String,
    process_id: u32,
    data_dir: PathBuf,
    #[serde(default)]
    runtime_data_dir: Option<PathBuf>,
    store_dir: PathBuf,
    binding: Binding,
    key_file: KeyFile,
    peer: Peer,
    admin: Option<Peer>,
    provision: bool,
    // A live root-supervisor attestation, never a persisted application marker.
    old_writers_excluded: bool,
    #[serde(default)]
    staged_recovery: bool,
}

fn storage_key(capability: OwnedFd, binding: &KeyFile) -> Result<StorageKey> {
    let flags = unsafe { libc::fcntl(capability.as_raw_fd(), libc::F_GETFL) };
    ensure!(flags >= 0 && flags & libc::O_ACCMODE == libc::O_RDONLY && flags & libc::O_PATH == 0,
        "C01 storage key requires a read-only capability");
    let mut file = std::fs::File::from(capability);
    let before = file.metadata()?;
    ensure!(before.is_file() && before.uid() == 0 && matches!(before.mode() & 0o7777, 0o400 | 0o600) &&
        before.nlink() == 1 && before.len() == 32 && before.dev() == binding.device && before.ino() == binding.inode,
        "C01 storage key capability mismatch");
    ensure!(file.stream_position()? == 0, "C01 storage key capability already consumed");
    let mut key = StorageKey([0; 32]);
    file.read_exact(&mut key.0)?;
    let mut extra = zeroize::Zeroizing::new([0u8; 1]);
    ensure!(file.read(&mut *extra)? == 0, "C01 storage key changed during read");
    let after = file.metadata()?;
    ensure!(key.0 != [0; 32] && before.dev() == after.dev() && before.ino() == after.ino() &&
        before.uid() == after.uid() && before.gid() == after.gid() && before.mode() == after.mode() &&
        before.nlink() == after.nlink() && before.len() == after.len() &&
        before.mtime() == after.mtime() && before.mtime_nsec() == after.mtime_nsec() &&
        before.ctime() == after.ctime() && before.ctime_nsec() == after.ctime_nsec(),
        "C01 storage key changed or is empty");
    Ok(key)
}

fn inherited(number: i32) -> Result<OwnedFd> {
    // Duplicate instead of assuming ownership of a potentially absent raw FD.
    let fd = unsafe { libc::fcntl(number, libc::F_DUPFD_CLOEXEC, 10) };
    ensure!(fd >= 0, "C01 inherited capability missing");
    unsafe { libc::close(number); }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}
fn grant(role: &str) -> Result<(Grant, StorageKey, OwnedFd)> {
    ensure!(std::env::args_os().len() == 2, "C01 launch accepts no additional arguments");
    // Check the kernel state before receiving any key. Non-root euid alone does
    // not exclude a saved root ID, capabilities, or a subsequent setuid exec.
    isolation::require_unprivileged()?;
    if role == "application" {
        // Exact embedded, statically linked relay only. Interpreters and old
        // backends cannot execute with this principal's private-data access.
        isolation::restrict_execution_to_proxy(&inherited(8)?)?;
    }
    // A normal exec resets dumpability. Disable it here, before private grants
    // arrive, rather than relying on the supervisor's pre-exec process state.
    ensure!(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } == 0,
        "C01 process inspection exclusion failed");
    let fd = inherited(3)?;
    let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    ensure!(unsafe { libc::getsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED,
        &mut peer as *mut _ as *mut _, &mut size) } == 0
        && size as usize == std::mem::size_of::<libc::ucred>()
        && peer.uid == 0 && peer.gid == 0 && peer.pid == unsafe { libc::getppid() }
        && peer.pid > 1, "C01 supervisor credentials refused");
    let mut kind: libc::c_int = 0;
    let mut size = std::mem::size_of_val(&kind) as libc::socklen_t;
    ensure!(unsafe { libc::getsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, libc::SO_TYPE,
        &mut kind as *mut _ as *mut _, &mut size) } == 0 && kind == libc::SOCK_SEQPACKET,
        "C01 supervisor packet capability required");
    let mut poll = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    ensure!(unsafe { libc::poll(&mut poll, 1, 2000) } == 1, "C01 supervisor unavailable");
    let mut bytes = zeroize::Zeroizing::new(vec![0u8; 8192]);
    let count = unsafe { libc::recv(fd.as_raw_fd(), bytes.as_mut_ptr() as *mut _, bytes.len(),
        libc::MSG_TRUNC | libc::MSG_DONTWAIT) };
    ensure!(count > 0 && count as usize <= bytes.len(), "C01 supervisor grant size");
    let grant: Grant = serde_json::from_slice(&bytes[..count as usize])?;
    ensure!(grant.version == 3 && grant.role == role && grant.process_id == std::process::id()
        && grant.old_writers_excluded
        && grant.binding.local_identity != [0; 32] && grant.binding.incarnation != [0; 32]
        && grant.binding.reader_schema == crate::federation::platform_clock::independent_driver::PROTECTED_SCHEMA
        && grant.binding.writer_schema == crate::federation::platform_clock::independent_driver::PROTECTED_SCHEMA,
        "C01 supervisor grant refused");
    ensure!(grant.peer.pid > 0 && grant.peer.pid != unsafe { libc::getpid() }
        && grant.peer.uid != 0 && grant.peer.gid != 0
        && grant.peer.uid != unsafe { libc::geteuid() }, "C01 independent principal required");
    ensure!(grant.data_dir.is_absolute() && grant.data_dir.canonicalize()? == grant.data_dir
        && grant.store_dir.is_absolute() && grant.store_dir.canonicalize()? == grant.store_dir
        && grant.data_dir.is_dir() && grant.store_dir.is_dir()
        && !grant.store_dir.starts_with(&grant.data_dir), "C01 canonical protected path required");
    // The supervisor opens but never reads these keys. It can fork the fresh
    // NTS administrator late without copying storage-key bytes into that child.
    // Read only after kernel confinement and the authenticated grant have passed.
    let key = storage_key(inherited(9)?, &grant.key_file)?;
    Ok((grant, key, fd))
}

pub(crate) struct ApplicationLaunch {
    grant: Grant,
    key: StorageKey,
    channel: OwnedFd,
}

impl ApplicationLaunch {
    pub(crate) fn data_dir(&self) -> &Path { &self.grant.data_dir }
    pub(crate) fn runtime_data_dir(&self) -> Result<&Path> {
        self.grant.runtime_data_dir.as_deref().context("C01 application runtime data binding missing")
    }
}

/// Consume/authenticate launch capabilities before configuration creates paths
/// or startup schedules any host operation. Private keys stay in this owner.
pub(crate) fn prepare_application() -> Result<Option<ApplicationLaunch>> {
    if std::env::args().nth(1).as_deref() != Some("c01-managed-v3") { return Ok(None); }
    let (grant, key, control) = grant("application")?;
    ensure!(grant.runtime_data_dir.is_some(), "C01 application runtime data binding missing");
    ensure!(!grant.provision && grant.admin.is_none(), "C01 application grant mismatch");
    let channel = inherited(4)?;
    crate::federation::platform_clock::independent_driver::check_peer(&channel, grant.peer.identity())?;
    // Fixed host-operation capability is independent of the clock/fence channel.
    // Consume it before Tokio can reuse FD6. No generic sudo fallback in this mode.
    crate::host_access::install(inherited(6)?)?;
    if grant.staged_recovery { stage::install_application(control)?; }
    Ok(Some(ApplicationLaunch { grant, key, channel }))
}

pub(crate) fn start_background(data_dir: &Path, launch: Option<ApplicationLaunch>) -> Result<()> {
    let Some(ApplicationLaunch { grant, key, channel: fd }) = launch else { return Ok(()); };
    ensure!(data_dir == grant.data_dir && data_dir.canonicalize()? == grant.data_dir,
        "C01 application grant mismatch");
    crate::c01_migration_control::recovering(grant.data_dir.clone())?;
    // No blocking authority IPC on the startup executor. The node can display
    // migration status while all new handshake effects remain gated.
    std::thread::Builder::new().name("c01-startup".into()).spawn(move || {
        let result = (|| -> Result<()> {
            use nostr_sdk::prelude::FromBech32;
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            let identity = runtime.block_on(crate::nostr_handshake::own_npub(
                &grant.data_dir.join("identity")))?.context("C01 local identity unavailable")?;
            ensure!(nostr_sdk::prelude::PublicKey::from_bech32(&identity)?.to_hex()
                == hex::encode(grant.binding.local_identity), "C01 launcher identity mismatch");
            crate::federation::pending::correlation::protected_owner::install_from_launcher(
             grant.data_dir.clone(), grant.store_dir.clone(), key.copy_for_owner(), fd,
            grant.peer.identity(), grant.binding.clone())
        })();
        crate::c01_migration_control::finished(result.is_ok());
        if stage::application_recovered(result.is_ok()).is_err() {
            // Lost supervisor acknowledgment is a failed protected launch, not
            // permission to keep serving under a detached parent.
            std::process::exit(111);
        }
        if result.is_err() { tracing::warn!("C01 startup blocked; protected recovery requires attention"); }
    }).inspect_err(|_| crate::c01_migration_control::finished(false))?;
    Ok(())
}

pub(crate) fn run_authority() -> Result<()> {
    let (grant, key, control) = grant("authority")?;
    let app = inherited(4)?;
    let readiness = app.try_clone()?;
    let admin_capability = inherited(5)?;
    if grant.staged_recovery {
        ensure!(!grant.provision && grant.admin.is_none(), "C01 staged authority cannot provision");
        stage::require_listener(&admin_capability)?;
    } else {
        // Invalid channels must not provision even an empty authority store.
        let peer = grant.admin.as_ref().context("C01 recovery administrator required")?;
        stage::check_admin(peer)?;
        crate::federation::platform_clock::independent_driver::check_peer(&admin_capability, peer.identity())?;
    }
    let mut session = service::Session::from_launcher(app, grant.peer.identity(), grant.binding.clone())?;
    let store = if grant.provision {
        service::AuthorityStore::provision(&grant.store_dir, key.copy_for_owner(), grant.binding.clone())?
    } else {
        service::AuthorityStore::recover(&grant.store_dir, key.copy_for_owner(), grant.binding.clone())?
    };
    let mut authority = service::AuthorityService::new(store);
    let (admin, admin_peer) = if grant.staged_recovery {
        // STORE_READY follows durable disk recovery. Only after this packet does
        // the root parent collect NTS and fork the keyless administrator.
        stage::send(&control, b"STORE_READY")?;
        stage::accept_administrator(&control, admin_capability)?
    } else {
        (admin_capability, grant.admin.context("C01 recovery administrator required")?)
    };
    authority.authorize_recovery(admin, admin_peer.identity())?;
    if grant.staged_recovery { stage::send(&control, b"AUTHORIZED")?; }
    loop {
        // Wait for work outside serve_one's bounded transaction. An idle node
        // is not an incompatible node and does not consume a recovery grant.
        let mut poll = libc::pollfd { fd: readiness.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let ready = unsafe { libc::poll(&mut poll, 1, -1) };
        if ready < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        ensure!(ready == 1 && poll.revents & libc::POLLIN != 0, "C01 application disconnected");
        authority.serve_one(&mut session)?;
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn key_file(bytes: &[u8]) -> (tempfile::TempDir, std::fs::File, KeyFile) {
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        assert_eq!(unsafe { libc::geteuid() }, 0);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("fixture.key");
        std::fs::write(&path, bytes).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let file = std::fs::File::open(path).unwrap();
        let metadata = file.metadata().unwrap();
        (directory, file, KeyFile { device: metadata.dev(), inode: metadata.ino() })
    }

    #[test]
    fn consumes_exact_root_key_capability_once() {
        let (_directory, mut file, identity) = key_file(&[17; 32]);
        let key = storage_key(file.try_clone().unwrap().into(), &identity).unwrap();
        assert_eq!(key.0, [17; 32]);
        assert_eq!(file.stream_position().unwrap(), 32);
        assert!(storage_key(file.try_clone().unwrap().into(), &identity).is_err());
    }

    #[test]
    fn rejects_foreign_public_writable_aliased_and_empty_key_sources() {
        for case in ["binding", "public", "owner", "writable", "hardlink", "empty", "short"] {
            let bytes = if case == "empty" { vec![0; 32] } else if case == "short" { vec![17; 31] } else { vec![17; 32] };
            let (directory, mut file, mut identity) = key_file(&bytes);
            let path = directory.path().join("fixture.key");
            match case {
                "binding" => identity.inode += 1,
                "public" => std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap(),
                "owner" => assert_eq!(unsafe { libc::fchown(file.as_raw_fd(), 65534, 65534) }, 0),
                "writable" => file = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap(),
                "hardlink" => std::fs::hard_link(&path, directory.path().join("alias")).unwrap(),
                _ => {}
            }
            assert!(storage_key(file.try_clone().unwrap().into(), &identity).is_err(), "{case}");
            if case != "empty" { assert_eq!(file.stream_position().unwrap(), 0, "{case}"); }
        }
    }

    #[test]
    fn rejects_serialized_key_bytes_in_capability_grant() {
        let identity = [1u8; 32];
        let incarnation = [2u8; 32];
        let mut value = serde_json::json!({"version":3,"role":"application","process_id":42,
            "data_dir":"/fixture/data","runtime_data_dir":"/fixture/runtime","store_dir":"/fixture/store", "key_file":{"device":1,"inode":2},
            "binding":{"local_identity":identity,"incarnation":incarnation,"reader_schema":2,"writer_schema":2},
            "peer":{"pid":43,"uid":65533,"gid":65533},"admin":null,"provision":false,"old_writers_excluded":true});
        assert!(serde_json::from_value::<Grant>(value.clone()).is_ok());
        value["key"] = serde_json::json!(vec![9u8; 32]);
        assert!(serde_json::from_value::<Grant>(value).is_err());
    }
}

#[cfg(test)]
mod startup_tests {
    #[test]
    #[ignore = "requires isolated root/PID/run namespace and static C compiler"]
    fn runtime_command_delegation_isolated() {
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        assert_eq!(unsafe { libc::getpid() }, 1);
        assert_eq!(unsafe { libc::geteuid() }, 0);
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/regression/runtime-delegation.py");
        let directory = tempfile::tempdir().unwrap();
        let proxy = directory.path().join("embedded-runtime-proxy");
        std::fs::write(&proxy, crate::runtime_proxy::BYTES).unwrap();
        assert!(std::process::Command::new("/usr/bin/python3").arg("-B").arg(fixture).arg(proxy)
            .status().unwrap().success(), "runtime delegation fixture failed");
    }

    #[test]
    #[ignore = "requires a fresh non-test binary and ARCHY_TEST_C01_STARTUP isolation"]
    fn rejected_startups_have_no_side_effects() {
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        assert_eq!(std::env::var("ARCHY_TEST_C01_STARTUP").as_deref(), Ok("1"));
        assert_eq!(unsafe { libc::getpid() }, 1, "requires the runner's fresh PID namespace");
        assert_eq!(unsafe { libc::geteuid() }, 0);
        let binary = std::env::var_os("ARCHY_TEST_C01_BINARY").expect("fresh non-test binary required");
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/regression/c01-startup.py");
        let status = std::process::Command::new("/usr/bin/python3")
            .arg("-B").arg(fixture).arg(binary).status().unwrap();
        assert!(status.success(), "C01 production startup fixture failed");
    }
}
