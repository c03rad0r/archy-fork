//! Disposable service-backed setup. The client uses production from_launcher,
//! the service runs as a DIFFERENT UID/PID and uses its real encrypted durable
//! store, and recovery goes through the actual challenge-bound admin channel.
//! Only admitted isolated, root-capable test runners may launch this fixture.
//! Time uses a synthetic whole-second timeline, anchored across service restart.
//! This fixture does not qualify kernel timing; service admin admission and
//! transport deadlines still use the real kernel clock.
use super::*;
use crate::federation::platform_clock::independent_driver::{
    service::{AuthorityService, AuthorityStore, RecoveryAuthorization, Session},
    ExplicitRecovery, PROTECTED_SCHEMA, WIRE_VERSION,
};
use crate::federation::platform_clock::{Observation, Platform};
use crate::federation::protected_storage::{self as storage, Fence};
use std::collections::HashMap;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::{fs::PermissionsExt, process::CommandExt};
use std::process::{Child, Command as ProcessCommand, Stdio};
use std::time::Duration;

const SERVICE_UID: u32 = 65534;
static OWNERS: OnceLock<Mutex<HashMap<PathBuf, Arc<Owner>>>> = OnceLock::new();
thread_local! { static ACTIVE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) }; }
thread_local! { static SYNTHETIC_TIME: std::cell::Cell<Option<Observation>> = const { std::cell::Cell::new(None) }; }

fn synthetic_observation() -> std::result::Result<Observation, crate::federation::clock_fence::Fault>
{
    use crate::federation::clock_fence::Fault;
    let seed = SYNTHETIC_TIME
        .with(|time| time.get())
        .ok_or(Fault::ClockUnavailable)?;
    // Other positive helpers create real-timestamped commands/events. Advance
    // this synthetic timeline with their whole seconds, rather than freezing
    // them into the future. Both coordinates advance from the ORIGINAL seed;
    // no per-read reanchor, production rounding, uncertainty retry or tolerance.
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| Fault::ClockUnavailable)?
        .as_secs();
    let elapsed = Duration::from_secs(
        seconds
            .checked_sub(seed.wall.as_secs())
            .ok_or(Fault::MonotonicRegression)?,
    );
    let before = seed
        .before
        .checked_add(elapsed)
        .ok_or(Fault::ArithmeticOverflow)?;
    Ok(Observation {
        wall: seed
            .wall
            .checked_add(elapsed)
            .ok_or(Fault::ArithmeticOverflow)?,
        before,
        after: before,
        ..seed
    })
}

pub(super) struct ServiceProcess {
    child: Child,
    directories: Option<tempfile::TempDir>,
    parent_lifetime: Option<mpsc::Sender<()>>,
    parent_thread: Option<std::thread::JoinHandle<()>>,
}
impl Drop for ServiceProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.parent_lifetime.take();
        if let Some(parent) = self.parent_thread.take() {
            let _ = parent.join();
        }
    }
}
pub(super) fn lookup(path: &Path) -> Option<Arc<Owner>> {
    let path = path.canonicalize().ok()?;
    let mut map = OWNERS.get_or_init(Default::default).lock().ok()?;
    map.retain(|path, _| path.exists());
    let owner = map.get(&path)?.clone();
    ACTIVE.with(|active| *active.borrow_mut() = Some(path));
    Some(owner)
}
pub(super) fn active() -> Option<Arc<Owner>> {
    let path = ACTIVE.with(|active| active.borrow().clone())?;
    lookup(&path)
}
pub(crate) fn select(path: &Path) -> bool {
    lookup(path).is_some()
}

pub(crate) fn kill_service(path: &Path) {
    let owner = lookup(path).expect("fixture owner missing");
    let process = owner
        .fixture_process
        .as_ref()
        .expect("fixture service missing");
    assert_eq!(
        unsafe { libc::kill(process.child.id() as libc::pid_t, libc::SIGKILL) },
        0
    );
}

pub(crate) async fn stop_after(path: &Path, point: storage_bridge::PreparationFault) -> Result<()> {
    call(path, move |bridge| {
        bridge.fixture_stop_after(point);
        Ok(())
    })
    .await
}

pub(crate) fn uninstall(path: &Path) {
    let path = path.canonicalize().unwrap();
    OWNERS
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .remove(&path);
    ACTIVE.with(|active| {
        let matches = active.borrow().as_ref() == Some(&path);
        if matches {
            *active.borrow_mut() = None;
        }
    });
}

pub(crate) async fn seed(path: &Path, file: &PendingRequestsFile) -> Result<()> {
    let file = file.clone();
    call(path, move |bridge| bridge.fixture_seed(file)).await
}

pub(crate) async fn snapshot(path: &Path) -> Result<PendingRequestsFile> {
    call(path, |bridge| bridge.snapshot()).await
}

pub(crate) async fn bytes(path: &Path) -> Result<Vec<u8>> {
    let revision = call(path, |bridge| bridge.fixture_revision()).await?;
    Ok(tokio::fs::read(path.join(format!(
        "federation/protected-pending/snapshot.{}",
        revision % 3
    )))
    .await?)
}

#[derive(Serialize, Deserialize)]
struct Launch {
    binding: Binding,
    socket: PathBuf,
    authority: PathBuf,
    parent: i32,
    recover: bool,
    observation: Observation,
}

fn sockaddr(path: &Path) -> (libc::sockaddr_un, libc::socklen_t) {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    assert!(bytes.len() < address.sun_path.len());
    address.sun_family = libc::AF_UNIX as _;
    for (dst, src) in address.sun_path.iter_mut().zip(bytes) {
        *dst = *src as _;
    }
    (address, std::mem::size_of::<libc::sockaddr_un>() as _)
}
fn socket() -> OwnedFd {
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
    assert!(fd >= 0);
    unsafe { OwnedFd::from_raw_fd(fd) }
}
fn credentials(fd: &OwnedFd) -> PeerIdentity {
    let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of_val(&peer) as libc::socklen_t;
    assert_eq!(
        unsafe {
            libc::getsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut peer as *mut libc::ucred).cast(),
                &mut len,
            )
        },
        0
    );
    PeerIdentity {
        pid: peer.pid,
        uid: peer.uid,
        gid: peer.gid,
    }
}
fn packet(fd: &OwnedFd) -> Vec<u8> {
    let mut poll = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    assert_eq!(
        unsafe { libc::poll(&mut poll, 1, 5000) },
        1,
        "fixture packet timeout"
    );
    let mut bytes = vec![0; 8192];
    let n = unsafe {
        libc::recv(
            fd.as_raw_fd(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            libc::MSG_TRUNC,
        )
    };
    assert!(n > 0 && n <= bytes.len() as isize);
    bytes.truncate(n as usize);
    bytes
}
fn send(fd: &OwnedFd, bytes: &[u8]) {
    assert_eq!(
        unsafe {
            libc::send(
                fd.as_raw_fd(),
                bytes.as_ptr().cast(),
                bytes.len(),
                libc::MSG_NOSIGNAL,
            )
        },
        bytes.len() as isize
    );
}
fn explicit_test_recovery(observation: Observation) -> ExplicitRecovery {
    ExplicitRecovery {
        domain: *uuid::Uuid::new_v4().as_bytes(),
        boot_id: observation.boot_id.unwrap(),
        monotonic: observation.before,
        wall: observation.wall,
        max_bracket: Duration::from_millis(50),
        uncertainty: Duration::ZERO,
        max_elapsed_error_ppb: 0,
    }
}

// Invoked only by the parent fixture via current_exe --exact. It is not a
// permissive test constructor or a replacement authority implementation.
#[test]
fn authority_child() {
    let Some(config) = std::env::var_os("ARCHY_C01_DISPOSABLE_SERVICE") else {
        return;
    };
    assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
    assert_eq!(unsafe { libc::geteuid() }, SERVICE_UID);
    let launch: Launch = serde_json::from_slice(&std::fs::read(config).unwrap()).unwrap();
    assert_eq!(
        unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) },
        0
    );
    assert_eq!(unsafe { libc::getppid() }, launch.parent);
    let store = if launch.recover {
        AuthorityStore::recover(&launch.authority, [9; 32], launch.binding.clone()).unwrap()
    } else {
        AuthorityStore::provision(&launch.authority, [9; 32], launch.binding.clone()).unwrap()
    };
    let mut service = AuthorityService::new(store);
    // Separate authenticated administrator connection, challenge never bypassed.
    let mut pair = [-1; 2];
    assert_eq!(
        unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                0,
                pair.as_mut_ptr(),
            )
        },
        0
    );
    let (admin, receiver) =
        unsafe { (OwnedFd::from_raw_fd(pair[0]), OwnedFd::from_raw_fd(pair[1])) };
    let peer = credentials(&receiver);
    let binding = launch.binding.clone();
    let administrator = std::thread::spawn(move || {
        let challenge: [u8; 32] = packet(&admin).try_into().unwrap();
        send(
            &admin,
            &serde_json::to_vec(&RecoveryAuthorization {
                version: WIRE_VERSION,
                binding,
                challenge,
                recovery: explicit_test_recovery(launch.observation),
            })
            .unwrap(),
        );
    });
    service.authorize_recovery(receiver, peer).unwrap();
    administrator.join().unwrap();
    let fd = socket();
    let (address, len) = sockaddr(&launch.socket);
    assert_eq!(
        unsafe {
            libc::connect(
                fd.as_raw_fd(),
                (&address as *const libc::sockaddr_un).cast(),
                len,
            )
        },
        0
    );
    let peer = credentials(&fd);
    assert_eq!(peer.pid, launch.parent);
    assert_eq!(peer.uid, 0);
    let raw = fd.as_raw_fd();
    let mut session = Session::from_launcher(fd, peer, launch.binding).unwrap();
    loop {
        // Waiting for work is distinct from the service's bounded transaction.
        let mut poll = libc::pollfd {
            fd: raw,
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut poll, 1, -1) } != 1 || poll.revents & libc::POLLHUP != 0 {
            break;
        }
        if service.serve_one(&mut session).is_err() {
            break;
        }
    }
}

pub(crate) async fn install(data_dir: &Path) {
    if select(data_dir) {
        return;
    }
    let data_dir = data_dir.to_owned();
    let owner = tokio::task::spawn_blocking(move || provision(&data_dir, None))
        .await
        .unwrap()
        .unwrap();
    ACTIVE.with(|active| *active.borrow_mut() = Some(owner.data_dir.clone()));
    OWNERS
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .insert(owner.data_dir.clone(), owner);
}

pub(crate) async fn restart(data_dir: &Path) -> Result<()> {
    let path = data_dir.canonicalize()?;
    let path_for_worker = path.clone();
    let owner = tokio::task::spawn_blocking(move || -> Result<Arc<Owner>> {
        let owner = OWNERS
            .get_or_init(Default::default)
            .lock()
            .unwrap()
            .remove(&path_for_worker)
            .context("fixture owner not installed")?;
        let mut owner =
            Arc::try_unwrap(owner).map_err(|_| anyhow::anyhow!("fixture owner still borrowed"))?;
        let process = owner
            .fixture_process
            .take()
            .context("fixture service missing")?;
        drop(owner); // Drain and join journal thread before recovering its exclusive directory.
        provision(&path_for_worker, Some(process))
    })
    .await??;
    OWNERS
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .insert(path.clone(), owner);
    ACTIVE.with(|active| *active.borrow_mut() = Some(path));
    Ok(())
}

fn provision(data_dir: &Path, previous: Option<ServiceProcess>) -> Result<Arc<Owner>> {
    anyhow::ensure!(
        std::env::var("ARCHY_TEST_ISOLATED").as_deref() == Ok("1")
            && unsafe { libc::geteuid() } == 0,
        "C01 service fixture requires root-capable isolated backend runner"
    );
    let data_dir = data_dir.canonicalize()?;
    let keys = nostr_sdk::prelude::Keys::parse(
        std::fs::read_to_string(data_dir.join("identity/nostr_secret"))?.trim(),
    )?;
    let recover = previous.is_some();
    let directories = if let Some(mut previous) = previous {
        let _ = previous.child.kill();
        let _ = previous.child.wait();
        previous
            .directories
            .take()
            .context("fixture service directories missing")?
    } else {
        tempfile::tempdir()?
    };
    let binding = if recover {
        let previous: Launch =
            serde_json::from_slice(&std::fs::read(directories.path().join("launch.json"))?)?;
        anyhow::ensure!(
            previous.binding.local_identity == keys.public_key().to_bytes(),
            "fixture recovery identity changed"
        );
        previous.binding
    } else {
        let mut incarnation = [0; 32];
        crate::entropy::draw_key_bytes(&mut rand::rngs::OsRng, &mut incarnation)
            .map_err(|_| anyhow::anyhow!("fixture incarnation entropy unavailable"))?;
        Binding {
            local_identity: keys.public_key().to_bytes(),
            incarnation,
            reader_schema: PROTECTED_SCHEMA,
            writer_schema: PROTECTED_SCHEMA,
        }
    };
    std::fs::set_permissions(directories.path(), std::fs::Permissions::from_mode(0o711))?;
    let authority = directories.path().join("authority");
    if !recover {
        std::fs::create_dir(&authority)?;
    }
    std::fs::set_permissions(&authority, std::fs::Permissions::from_mode(0o700))?;
    let name = std::ffi::CString::new(authority.as_os_str().as_encoded_bytes())?;
    anyhow::ensure!(
        unsafe { libc::chown(name.as_ptr(), SERVICE_UID, SERVICE_UID) } == 0,
        "fixture service chown failed"
    );
    let socket_path = directories.path().join("service");
    if recover {
        std::fs::remove_file(&socket_path)?;
    }
    let listener = socket();
    let (address, len) = sockaddr(&socket_path);
    anyhow::ensure!(
        unsafe {
            libc::bind(
                listener.as_raw_fd(),
                (&address as *const libc::sockaddr_un).cast(),
                len,
            )
        } == 0,
        "fixture bind failed"
    );
    std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o666))?;
    anyhow::ensure!(
        unsafe { libc::listen(listener.as_raw_fd(), 1) } == 0,
        "fixture listen failed"
    );
    let config = directories.path().join("launch.json");
    let observation = if recover {
        let previous: Launch = serde_json::from_slice(&std::fs::read(&config)?)?;
        previous.observation
    } else {
        // Seed once near current protocol timestamps for the explicit
        // synthetic timeline. Never round or replace a production observation.
        // The real service still checks boot/domain and the recovery trajectory
        // against its kernel observation when admitting the admin receipt.
        let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
        let mut monotonic: libc::timespec = unsafe { std::mem::zeroed() };
        anyhow::ensure!(
            unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut monotonic) } == 0,
            "fixture seed BOOTTIME unavailable"
        );
        let monotonic = Duration::new(monotonic.tv_sec as u64, monotonic.tv_nsec as u32);
        Observation {
            platform: Platform::Linux,
            // Preserve the seed's fractional phase: forcing a midpoint could
            // put real admin recovery below an already committed second on
            // restart. Only subsequent elapsed time is synthetic whole seconds.
            wall: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?,
            before: monotonic,
            after: monotonic,
            boot_id: Some(*uuid::Uuid::parse_str(boot.trim())?.as_bytes()),
            raw: None,
        }
    };
    if recover {
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::write(
        &config,
        serde_json::to_vec(&Launch {
            binding: binding.clone(),
            socket: socket_path,
            authority,
            parent: unsafe { libc::getpid() },
            recover,
            observation,
        })?,
    )?;
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o444))?;
    // Open before dropping UID: no need to make the source/home tree traversable
    // to the service UID or copy a large test binary for every fixture.
    let executable = std::fs::File::open(std::env::current_exe()?)?;
    let mut command = ProcessCommand::new(format!("/proc/self/fd/{}", executable.as_raw_fd()));
    command
        .args([
            "--exact",
            "federation::pending::correlation::protected_owner::fixture::authority_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("ARCHY_C01_DISPOSABLE_SERVICE", config)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    // Only async-signal-safe credential syscalls between fork and exec. Clear
    // supplementary groups before dropping UID; no inherited root group access.
    unsafe {
        command.pre_exec(|| {
            if libc::setgroups(0, std::ptr::null()) != 0
                || libc::setgid(SERVICE_UID) != 0
                || libc::setuid(SERVICE_UID) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    // Linux PDEATHSIG tracks the creating THREAD, not just getppid(). A Tokio
    // blocking worker may retire while the journal is busy with a large snapshot.
    // Retain the actual spawning thread until this service has been reaped.
    let (spawned, child) = mpsc::sync_channel(1);
    let (parent_lifetime, stopped) = mpsc::channel();
    let parent_thread = std::thread::Builder::new()
        .name("c01-fixture-parent".into())
        .spawn(move || {
            let _ = spawned.send(command.spawn());
            let _ = stopped.recv();
        })?;
    let child = child
        .recv()
        .context("fixture parent stopped before spawn")??;
    let process = ServiceProcess {
        child,
        directories: Some(directories),
        parent_lifetime: Some(parent_lifetime),
        parent_thread: Some(parent_thread),
    };
    let mut poll = libc::pollfd {
        fd: listener.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    anyhow::ensure!(
        unsafe { libc::poll(&mut poll, 1, 10000) } == 1,
        "fixture service startup timed out"
    );
    let raw = unsafe {
        libc::accept4(
            listener.as_raw_fd(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            libc::SOCK_CLOEXEC,
        )
    };
    anyhow::ensure!(raw >= 0, "fixture accept failed");
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let peer = credentials(&fd);
    anyhow::ensure!(
        peer.pid == process.child.id() as i32 && peer.uid == SERVICE_UID,
        "fixture wrong service peer"
    );
    let snapshot_dir = data_dir.join("federation/protected-pending");
    std::fs::create_dir_all(&snapshot_dir)?;
    std::fs::set_permissions(&snapshot_dir, std::fs::Permissions::from_mode(0o700))?;
    let (jobs, receive) = mpsc::sync_channel::<Option<Job>>(1);
    let (ready, result) = mpsc::sync_channel(1);
    let identity = data_dir.join("identity");
    let worker = std::thread::Builder::new()
        .name("c01-test-journal".into())
        .spawn(move || {
            SYNTHETIC_TIME.with(|time| time.set(Some(observation)));
            let recovered = (|| -> Result<Bridge> {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?;
                let (authority, mut fence) =
                    independent_driver::from_launcher(fd, peer, binding.clone())?;
                let local = hex::encode(binding.local_identity);
                if !recover {
                    let prepared = snapshot_mapping::prepare(
                        &PendingRequestsFile::default(),
                        &local,
                        binding.incarnation,
                        1,
                        0,
                        &[8; 32],
                    )?;
                    drop(storage::ProtectedStore::provision(
                        &snapshot_dir,
                        [8; 32],
                        prepared,
                        &mut fence,
                    )?);
                }
                anyhow::ensure!(
                    fence.load()?.is_some(),
                    "fixture provisioning missing anchor"
                );
                Bridge::recover(
                    &snapshot_dir,
                    [8; 32],
                    local.clone(),
                    Some(PlatformClock::with_fixture_reader(
                        authority,
                        synthetic_observation,
                    )),
                    Some(fence),
                    |file, _| {
                        runtime.block_on(migration::authenticate_journal(&identity, file, &local))
                    },
                )
                .map(|bridge| bridge.into_serial_owner())
            })();
            match recovered {
                Ok(mut bridge) => {
                    if ready.send(Ok(())).is_err() {
                        return;
                    }
                    while let Ok(Some(job)) = receive.recv() {
                        job(&mut bridge);
                    }
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            }
        })?;
    result.recv().context("fixture journal stopped")??;
    Ok(Arc::new(Owner {
        data_dir,
        jobs,
        worker: Some(worker),
        fixture_process: Some(process),
    }))
}
