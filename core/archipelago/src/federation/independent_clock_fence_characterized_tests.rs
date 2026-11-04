//! Actual native owner/issuer/app processes and guarded sinks in the isolated
//! runner. The issuer is an explicitly SYNTHETIC fixture, never live NTS/profile
//! qualification. Historical records are replayed only as offline math inputs.
use super::super::{
    characterized::{CharacterizedModel, PlatformIdentity},
    Platform, PlatformClock, RawWitness,
};
use super::*;
use crate::federation::clock_fence::{ClockFence, DurableFence, OriginalHorizon, LIFETIME_SECONDS};
use std::os::fd::FromRawFd;
use std::os::unix::{fs::PermissionsExt, process::CommandExt};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

fn binding() -> Binding {
    Binding {
        local_identity: [1; 32],
        incarnation: [2; 32],
        reader_schema: 2,
        writer_schema: 2,
    }
}
fn identity() -> PlatformIdentity {
    PlatformIdentity {
        kernel: [1; 32],
        clocksource: [2; 32],
        hardware: [3; 32],
    }
}
fn model(id: PlatformIdentity) -> CharacterizedModel {
    CharacterizedModel {
        identity: id,
        evidence_sha256: [4; 32],
        additive: Duration::from_nanos(80_727_399),
        rate_numerator: 39_838_449,
        rate_denominator: 225_169_318_399,
        max_raw_holdover: Duration::from_secs(10),
        max_reference_age: Duration::from_secs(8),
        max_adjustment: Duration::from_secs(1),
        association_multiplier: 2,
    }
}
fn raw(t: u64, id: PlatformIdentity) -> RawWitness {
    RawWitness {
        before: Duration::from_secs(t),
        after: Duration::from_secs(t),
        identity: id,
    }
}
fn point(b: u64, r: u64, id: PlatformIdentity) -> Observation {
    Observation {
        platform: Platform::Linux,
        before: Duration::from_secs(b),
        after: Duration::from_secs(b),
        wall: Duration::from_secs(1000 + b),
        boot_id: Some([6; 16]),
        raw: Some(raw(r, id)),
    }
}
#[test]
fn characterized_additive_at_zero_and_outward_rational_rate_are_not_pure_ppb() {
    let m = model(identity());
    assert_eq!(m.raw_error(Duration::ZERO).unwrap(), m.additive);
    assert_eq!(
        m.raw_error(Duration::from_secs(2)).unwrap(),
        Duration::from_nanos(81_081_253)
    );
    let a = raw(10, identity());
    let p = point(20, 10, identity());
    assert_eq!(
        m.error(
            &a,
            Duration::from_secs(20),
            &p,
            Duration::ZERO,
            Duration::ZERO
        )
        .unwrap(),
        m.additive
    );
}
#[test]
fn characterized_raw_identity_adjustment_expiry_and_overflow_refuse() {
    let mut m = model(identity());
    m.max_adjustment = Duration::from_millis(1);
    let a = raw(10, identity());
    let p = point(21, 11, identity());
    m.error(
        &a,
        Duration::from_secs(20),
        &p,
        Duration::ZERO,
        Duration::ZERO,
    )
    .unwrap();
    let mut bad = p;
    bad.raw.as_mut().unwrap().identity.kernel = [9; 32];
    assert!(m
        .error(
            &a,
            Duration::from_secs(20),
            &bad,
            Duration::ZERO,
            Duration::ZERO
        )
        .is_err());
    let mut common = p;
    common.before += Duration::from_millis(20);
    common.after = common.before;
    common.wall += Duration::from_millis(20);
    assert!(m
        .error(
            &a,
            Duration::from_secs(20),
            &common,
            Duration::ZERO,
            Duration::ZERO
        )
        .is_err());
    let slow = point(21, 20, identity());
    assert!(m
        .error(
            &a,
            Duration::from_secs(20),
            &slow,
            Duration::ZERO,
            Duration::ZERO
        )
        .is_err());
    m.rate_denominator = 0;
    assert!(m.raw_error(Duration::ZERO).is_err());
    m = model(identity());
    m.additive = Duration::MAX;
    assert!(m.raw_error(Duration::from_secs(1)).is_err());
    assert!(m
        .reference_raw_age(Duration::from_secs(10), Duration::ZERO, Duration::ZERO)
        .is_err());
}

#[test]
fn characterized_setup_composition_does_not_extend_an_admitted_holdover() {
    let m = model(identity());
    let a = raw(10, identity());
    let p = point(45, 35, identity());
    assert!(m
        .error(
            &a,
            Duration::from_secs(20),
            &p,
            Duration::ZERO,
            Duration::ZERO
        )
        .is_err());
    let setup = m
        .barrier_error(
            &a,
            Duration::from_secs(20),
            &p,
            Duration::ZERO,
            Duration::ZERO,
        )
        .unwrap();
    assert_eq!(
        setup,
        m.raw_error(Duration::from_secs(25)).unwrap() + m.additive * 2 + Duration::from_nanos(2)
    );
}

thread_local! {
    static CURRENT_MODEL_SAMPLE: Cell<Option<Observation>> = const { Cell::new(None) };
}
fn current_model_sample() -> std::result::Result<Observation, Fault> {
    CURRENT_MODEL_SAMPLE
        .with(Cell::get)
        .ok_or(Fault::ClockUnavailable)
}
fn current_model_boot() -> Result<Duration> {
    Ok(current_model_sample()
        .map_err(|_| anyhow::anyhow!("fixture missing"))?
        .after)
}
fn cached_model_clock() -> (IndependentRecovery, OwnedFd) {
    let mut p = point(10, 100, identity());
    p.wall += Duration::from_millis(500);
    CURRENT_MODEL_SAMPLE.with(|s| s.set(Some(p)));
    let mut m = model(identity());
    m.max_adjustment = Duration::from_millis(1);
    let domain = epoch::epoch_domain(&binding(), [3; 32], 1, [6; 16]);
    let authorization = epoch::EpochAuthorization {
        version: epoch::EPOCH_VERSION,
        challenge: epoch::EpochChallenge {
            version: epoch::EPOCH_VERSION,
            binding: binding(),
            delegation_id: [3; 32],
            application_owner: [4; 32],
            epoch: 1,
            cause: epoch::RecoveryCause::Restart,
            boot_id: [6; 16],
            not_before: Duration::from_secs(9),
            max_awake: Duration::from_secs(5),
            characterized: Some(m),
            barrier_raw: Some(raw(99, identity())),
            domain,
            nonce: [5; 32],
        },
        recovery: ExplicitRecovery {
            domain,
            boot_id: [6; 16],
            wall: p.wall,
            monotonic: p.before,
            max_bracket: Duration::from_millis(1),
            uncertainty: Duration::ZERO,
            max_elapsed_error_ppb: 0,
        },
        reference_wall: p.wall,
        expires_at: Duration::from_secs(15),
        raw_anchor: p.raw,
    };
    authorization.validate_expiry_binding(&binding()).unwrap();
    let mut f = [-1; 2];
    assert_eq!(
        unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                0,
                f.as_mut_ptr(),
            )
        },
        0
    );
    let (fd, held) = unsafe { (OwnedFd::from_raw_fd(f[0]), OwnedFd::from_raw_fd(f[1])) };
    let channel = Rc::new(RefCell::new(Channel {
        fd,
        peer: PeerIdentity {
            pid: unsafe { libc::getpid() },
            uid: unsafe { libc::geteuid() },
            gid: unsafe { libc::getegid() },
        },
        binding: binding(),
        session: [8; 32],
        sequence: 1,
        poisoned: false,
    }));
    (
        IndependentRecovery {
            channel,
            attempted: true,
            domain: Some(domain),
            recovery: Some(authorization.recovery.clone()),
            last_monotonic: Some(p.after),
            require_live_epoch: true,
            epoch_authorization: Some(authorization),
            last_live_check: Cell::new(None),
            boottime_reader: current_model_boot,
            model_reader: current_model_sample,
            last_raw_check: Cell::new(None),
            last_sample_raw: p.raw,
        },
        held,
    )
}

#[test]
fn characterized_cached_consumer_refuses_adjustment_raw_expiry_and_identity_even_with_live_socket()
{
    for mutation in 0..4 {
        let (mut c, _held) = cached_model_clock();
        let original = current_model_sample().unwrap();
        c.qualify_sample(&original, c.domain.unwrap()).unwrap();
        let mut next = point(11, 101, identity());
        next.wall += Duration::from_millis(500);
        match mutation {
            0 => {
                next.before += Duration::from_millis(20);
                next.after = next.before;
                next.wall += Duration::from_millis(20);
            }
            1 => next.raw = Some(raw(110, identity())),
            2 => next.raw.as_mut().unwrap().identity.clocksource = [9; 32],
            _ => next.raw = None,
        }
        assert!(next.after < c.epoch_authorization.as_ref().unwrap().expires_at);
        CURRENT_MODEL_SAMPLE.with(|s| s.set(Some(next)));
        assert!(c.qualify_sample(&next, c.domain.unwrap()).is_err());
        CURRENT_MODEL_SAMPLE.with(|s| s.set(Some(original)));
        assert!(c.uncertainty(&original).is_err());
    }
}

#[test]
fn characterized_replayed_raw_sample_refuses_even_when_current_raw_clock_is_forward() {
    let (mut c, _held) = cached_model_clock();
    let mut previous = point(11, 101, identity());
    previous.wall += Duration::from_millis(500);
    CURRENT_MODEL_SAMPLE.with(|s| s.set(Some(previous)));
    c.qualify_sample(&previous, c.domain.unwrap()).unwrap();
    let mut current = previous;
    current.before += Duration::from_micros(3);
    current.after = current.before;
    current.wall += Duration::from_micros(3);
    current.raw.as_mut().unwrap().before += Duration::from_micros(3);
    current.raw.as_mut().unwrap().after += Duration::from_micros(3);
    CURRENT_MODEL_SAMPLE.with(|s| s.set(Some(current)));
    let mut stale = previous;
    stale.before += Duration::from_nanos(1);
    stale.after = stale.before;
    stale.raw.as_mut().unwrap().before -= Duration::from_nanos(1000);
    stale.raw.as_mut().unwrap().after -= Duration::from_nanos(1000);
    assert!(c.qualify_sample(&stale, c.domain.unwrap()).is_err());
    assert!(c.channel.borrow().poisoned);
}

#[test]
#[ignore = "requires private characterized data; explicitly executed by qualification runner"]
fn characterized_retained_data_replay_matches_native_enforcement() {
    #[derive(Deserialize)]
    struct Row {
        model: CharacterizedModel,
        anchor: RawWitness,
        anchor_boot: Duration,
        observation: Observation,
        anchor_error: Duration,
        reference_age: Duration,
        expected_error: Option<Duration>,
    }
    assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
    let path = std::env::var("C01_CHARACTERIZED_ROWS").unwrap();
    let bytes = std::fs::read(path).unwrap();
    assert!(bytes.len() < 32 * 1024 * 1024);
    let rows: Vec<Row> = serde_json::from_slice(&bytes).unwrap();
    assert!(rows.len() > 2000);
    for (i, row) in rows.iter().enumerate() {
        let actual = row.model.error(
            &row.anchor,
            row.anchor_boot,
            &row.observation,
            row.anchor_error,
            row.reference_age,
        );
        match row.expected_error {
            Some(expected) => assert_eq!(actual.unwrap(), expected, "row {i}"),
            None => assert!(actual.is_err(), "row {i}"),
        }
    }
    eprintln!("NATIVE_CHARACTERIZED_REPLAY_ROWS={}", rows.len());
}

fn address(path: &Path) -> libc::sockaddr_un {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    assert!(bytes.len() < 108);
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as _;
    for (dst, src) in addr.sun_path.iter_mut().zip(bytes) {
        *dst = *src as _;
    }
    addr
}
fn socket() -> OwnedFd {
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
    assert!(fd >= 0);
    unsafe { OwnedFd::from_raw_fd(fd) }
}
fn listen(path: &Path) -> OwnedFd {
    let fd = socket();
    let addr = address(path);
    assert_eq!(
        unsafe {
            libc::bind(
                fd.as_raw_fd(),
                (&addr as *const libc::sockaddr_un).cast(),
                std::mem::size_of_val(&addr) as _,
            )
        },
        0
    );
    assert_eq!(unsafe { libc::listen(fd.as_raw_fd(), 4) }, 0);
    fd
}
fn connect(path: &Path) -> OwnedFd {
    let fd = socket();
    let addr = address(path);
    for _ in 0..200 {
        if unsafe {
            libc::connect(
                fd.as_raw_fd(),
                (&addr as *const libc::sockaddr_un).cast(),
                std::mem::size_of_val(&addr) as _,
            )
        } == 0
        {
            return fd;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("fixture connection timeout")
}
fn accept(fd: &OwnedFd) -> OwnedFd {
    let fd = unsafe {
        libc::accept4(
            fd.as_raw_fd(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            libc::SOCK_CLOEXEC,
        )
    };
    assert!(fd >= 0);
    unsafe { OwnedFd::from_raw_fd(fd) }
}
fn child_test(name: &str) -> String {
    format!(
        "{}::{name}",
        module_path!()
            .strip_prefix("archipelago::")
            .unwrap_or(module_path!())
    )
}
const UID: u32 = 61022;

#[test]
#[ignore = "native subprocess entry, executed by parent integration test"]
fn characterized_automatic_issuer_process() {
    assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
    let root = std::path::PathBuf::from(std::env::var("C01_MODEL_ROOT").unwrap());
    let fd = connect(&root.join("ipc/admin"));
    let end = deadline().unwrap();
    let c: epoch::EpochChallenge =
        serde_json::from_slice(&receive_packet(&fd, end).unwrap()).unwrap();
    // Synthetic reference becomes newer than the conservative barrier envelope.
    thread::sleep(Duration::from_millis(200));
    let o = super::super::read_observation().unwrap();
    let grant = epoch::EpochAuthorization {
        version: epoch::EPOCH_VERSION,
        expires_at: o.before + c.max_awake,
        raw_anchor: o.raw,
        reference_wall: o.wall,
        recovery: ExplicitRecovery {
            domain: c.domain,
            boot_id: c.boot_id,
            wall: o.wall,
            monotonic: o.before,
            max_bracket: Duration::from_secs(1),
            uncertainty: Duration::from_millis(1),
            max_elapsed_error_ppb: 0,
        },
        challenge: c,
    };
    send_packet(&fd, &serde_json::to_vec(&grant).unwrap(), end).unwrap();
}

#[test]
#[ignore = "native subprocess entry, executed by parent integration test"]
fn characterized_authority_process() {
    assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
    assert_eq!(unsafe { libc::geteuid() }, UID);
    let root = std::path::PathBuf::from(std::env::var("C01_MODEL_ROOT").unwrap());
    let pid = std::env::var("C01_MODEL_PARENT_PID")
        .unwrap()
        .parse()
        .unwrap();
    let app_listener = listen(&root.join("ipc/app"));
    let ctrl_listener = listen(&root.join("ipc/control"));
    let admin_listener = listen(&root.join("ipc/admin"));
    let control = accept(&ctrl_listener);
    check_peer(
        &control,
        PeerIdentity {
            pid,
            uid: 0,
            gid: 0,
        },
    )
    .unwrap();
    let identity = super::super::characterized::platform_identity().unwrap();
    let mut owner = service::AuthorityService::with_epoch_store(
        service::AuthorityStore::provision(&root.join("anchor"), [9; 32], binding()).unwrap(),
        epoch::EpochStore::provision(
            &root.join("epoch"),
            [8; 32],
            binding(),
            epoch::IssuerDelegation {
                id: [3; 32],
                allow_wake: false,
                allow_refresh: true,
                max_awake: Duration::from_millis(750),
                characterized: Some(model(identity)),
            },
        )
        .unwrap(),
    )
    .unwrap();
    let mut domains = Vec::new();
    for cycle in 0..2 {
        let app = accept(&app_listener);
        let mut session = service::Session::from_launcher(
            app,
            PeerIdentity {
                pid,
                uid: 0,
                gid: 0,
            },
            binding(),
        )
        .unwrap();
        let context = owner.prepare_epoch_recovery(&session).unwrap();
        domains.push(context.domain);
        let mut issuer = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &child_test("characterized_automatic_issuer_process"),
                "--ignored",
                "--test-threads=1",
            ])
            .spawn()
            .unwrap();
        let admin = accept(&admin_listener);
        owner
            .authorize_epoch_recovery(
                admin,
                PeerIdentity {
                    pid: issuer.id() as _,
                    uid: UID,
                    gid: UID,
                },
                &session,
            )
            .unwrap();
        assert!(issuer.wait().unwrap().success());
        loop {
            let mut p = [
                libc::pollfd {
                    fd: control.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: -1,
                    events: 0,
                    revents: 0,
                },
            ];
            // Retain the readiness duplicate, not a recycled integer descriptor.
            let ready = session.duplicate_fixture_fd();
            p[1].fd = ready.as_raw_fd();
            p[1].events = libc::POLLIN;
            assert!(unsafe { libc::poll(p.as_mut_ptr(), 2, -1) } > 0);
            if p[0].revents & libc::POLLIN != 0 {
                let cmd = receive_packet(&control, deadline().unwrap()).unwrap();
                let saved = match owner
                    .execute_fixture(session.fixture_owner(), Operation::Load)
                    .unwrap()
                {
                    Reply::Loaded { anchor } => anchor.unwrap(),
                    _ => panic!("anchor"),
                };
                if cycle == 0 {
                    assert_eq!(cmd, b"REFRESH");
                    owner.retire_for_refresh(&session).unwrap();
                } else {
                    assert_eq!(cmd, b"FINISH");
                    assert_ne!(domains[0], domains[1]);
                }
                send_packet(
                    &control,
                    &serde_json::to_vec(&saved).unwrap(),
                    deadline().unwrap(),
                )
                .unwrap();
                break;
            }
            owner.serve_one(&mut session).unwrap();
        }
    }
}

struct GuardedChild(std::process::Child);
impl Drop for GuardedChild {
    fn drop(&mut self) {
        if self.0.try_wait().unwrap().is_none() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}
struct AppFence {
    inner: IndependentFence,
    current: Option<Anchor>,
}
impl DurableFence for AppFence {
    fn recover(&mut self) -> std::result::Result<Watermark, Fault> {
        self.current = self.inner.load().map_err(|_| Fault::FenceUnavailable)?;
        Ok(Watermark::from_seconds(
            self.current.as_ref().map_or(0, |a| a.watermark),
        ))
    }
    fn compare_and_commit(
        &mut self,
        expected: Watermark,
        next: Watermark,
    ) -> std::result::Result<Watermark, Fault> {
        assert_eq!(
            expected.seconds(),
            self.current.as_ref().map_or(0, |a| a.watermark)
        );
        let a = Anchor {
            incarnation: binding().incarnation,
            revision: self.current.as_ref().map_or(1, |a| a.revision + 1),
            watermark: next.seconds(),
            digest: [7; 32],
        };
        self.inner
            .preflight(&a)
            .map_err(|_| Fault::FenceUnavailable)?;
        self.inner
            .compare_and_advance(self.current.as_ref(), &a)
            .map_err(|_| Fault::FenceUnavailable)?;
        self.current = Some(a);
        Ok(next)
    }
}
#[test]
fn characterized_disposable_native_processes_refresh_without_container_or_app_restart() {
    assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
    assert_eq!(unsafe { libc::geteuid() }, 0);
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o711)).unwrap();
    for name in ["anchor", "epoch", "ipc"] {
        let p = root.path().join(name);
        std::fs::create_dir(&p).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
        let c = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::chown(c.as_ptr(), UID, UID) }, 0);
    }
    let binary = root.path().join("native-tests");
    std::fs::copy(std::env::current_exe().unwrap(), &binary).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut command = std::process::Command::new(&binary);
    command
        .args([
            "--exact",
            &child_test("characterized_authority_process"),
            "--ignored",
            "--test-threads=1",
        ])
        .env("C01_MODEL_ROOT", root.path())
        .env("C01_MODEL_PARENT_PID", std::process::id().to_string());
    unsafe {
        command.pre_exec(|| {
            if libc::setgroups(0, std::ptr::null()) != 0
                || libc::setgid(UID) != 0
                || libc::setuid(UID) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = GuardedChild(command.spawn().unwrap());
    let pid = child.0.id() as i32;
    let control = connect(&root.path().join("ipc/control"));
    let effects = AtomicUsize::new(0);
    let mut old_horizon = None;
    let mut old_w = 0;
    for cycle in 0..2 {
        let fd = connect(&root.path().join("ipc/app"));
        let (clock, fence) = from_epoch_launcher(
            fd,
            PeerIdentity {
                pid,
                uid: UID,
                gid: UID,
            },
            binding(),
        )
        .unwrap();
        let mut guard = ClockFence::recover(
            PlatformClock::with_recovery(clock),
            AppFence {
                inner: fence,
                current: None,
            },
        )
        .unwrap();
        assert!(guard.durable_watermark().seconds() >= old_w);
        let utc = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let horizon = OriginalHorizon::from_signed_origin(utc - LIFETIME_SECONDS + 1).unwrap();
        let mut accepted = false;
        for _ in 0..20 {
            let result = guard.at_final_live_effect_refenced(horizon, || {
                effects.fetch_add(1, Ordering::SeqCst);
                Ok(())
            });
            if result.is_ok() {
                accepted = true;
                break;
            }
            assert_eq!(result, Err(Fault::ClockUncertain));
            thread::sleep(Duration::from_millis(10));
        }
        assert!(accepted);
        assert_eq!(effects.load(Ordering::SeqCst), cycle + 1);
        if cycle == 0 {
            old_horizon = Some(horizon);
            old_w = guard.durable_watermark().seconds();
            thread::sleep(Duration::from_millis(800));
            assert!(guard
                .at_final_live_effect(horizon, || {
                    effects.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
                .is_err());
            while std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs()
                <= horizon.horizon()
            {
                thread::sleep(Duration::from_millis(20));
            }
            send_packet(&control, b"REFRESH", deadline().unwrap()).unwrap();
        } else {
            let result = guard.at_final_live_effect(old_horizon.unwrap(), || {
                effects.fetch_add(1, Ordering::SeqCst);
                Ok(())
            });
            assert!(result.is_err());
            assert_eq!(effects.load(Ordering::SeqCst), 2);
            send_packet(&control, b"FINISH", deadline().unwrap()).unwrap();
        }
        let saved: Anchor =
            serde_json::from_slice(&receive_packet(&control, deadline().unwrap()).unwrap())
                .unwrap();
        assert_eq!(saved.watermark, guard.durable_watermark().seconds());
        assert_eq!(child.0.id() as i32, pid); // Same authority and application processes.
    }
    assert!(child.0.wait().unwrap().success());
}
