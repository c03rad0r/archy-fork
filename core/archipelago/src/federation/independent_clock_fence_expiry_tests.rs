//! Deterministic time seams around REAL packet transport and actual consumers.
//! No clock setting, sleep operation, or numerical platform qualification.
use super::super::{Platform, PlatformClock};
use super::*;
use crate::federation::clock_fence::{ClockFence, DurableFence, OriginalHorizon, QualifiedClock};
use std::collections::VecDeque;
use std::os::fd::FromRawFd;
use std::os::unix::fs::PermissionsExt;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    mpsc, Arc,
};
use std::thread;

thread_local! {
    static NOW: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    static STEPS: RefCell<VecDeque<Duration>> = RefCell::new(VecDeque::new());
    static READING: Cell<Option<Observation>> = const { Cell::new(None) };
    static AFTER_READ: Cell<Option<Duration>> = const { Cell::new(None) };
    static READS: Cell<usize> = const { Cell::new(0) };
}
fn set_now(now: Duration) {
    NOW.with(|c| c.set(now));
    STEPS.with(|c| c.borrow_mut().clear());
}
fn fixture_now() -> Result<Duration> {
    if let Some(next) = STEPS.with(|c| c.borrow_mut().pop_front()) {
        NOW.with(|c| c.set(next));
    }
    Ok(NOW.with(Cell::get))
}
fn fixture_read() -> std::result::Result<Observation, Fault> {
    READS.with(|c| c.set(c.get() + 1));
    let value = READING.with(Cell::get).expect("fixture reading");
    if let Some(next) = AFTER_READ.with(|c| c.take()) {
        set_now(next);
    }
    Ok(value)
}
fn binding() -> Binding {
    Binding {
        local_identity: [1; 32],
        incarnation: [2; 32],
        reader_schema: 2,
        writer_schema: 2,
    }
}
fn peer() -> PeerIdentity {
    PeerIdentity {
        pid: unsafe { libc::getpid() },
        uid: unsafe { libc::geteuid() },
        gid: unsafe { libc::getegid() },
    }
}
fn pair() -> (OwnedFd, OwnedFd) {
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
    unsafe { (OwnedFd::from_raw_fd(f[0]), OwnedFd::from_raw_fd(f[1])) }
}
fn grant(epoch_number: u64) -> epoch::EpochAuthorization {
    let start = Duration::from_secs(10 + epoch_number);
    let max_awake = Duration::from_millis(100);
    let domain = epoch::epoch_domain(&binding(), [3; 32], epoch_number, [6; 16]);
    epoch::EpochAuthorization {
        version: epoch::EPOCH_VERSION,
        challenge: epoch::EpochChallenge {
            version: epoch::EPOCH_VERSION,
            binding: binding(),
            delegation_id: [3; 32],
            application_owner: [4; 32],
            epoch: epoch_number,
            cause: epoch::RecoveryCause::Wake,
            boot_id: [6; 16],
            not_before: start - Duration::from_secs(1),
            max_awake,
            characterized: None,
            barrier_raw: None,
            domain,
            nonce: [5; 32],
        },
        recovery: ExplicitRecovery {
            domain,
            boot_id: [6; 16],
            wall: Duration::from_millis(1_000_500 + epoch_number * 1000),
            monotonic: start,
            max_bracket: Duration::from_millis(1),
            uncertainty: Duration::ZERO,
            max_elapsed_error_ppb: 0,
        },
        reference_wall: Duration::from_millis(1_000_500 + epoch_number * 1000),
        expires_at: start + max_awake,
        raw_anchor: None,
    }
}
fn observation(g: &epoch::EpochAuthorization, at: Duration) -> Observation {
    Observation {
        raw: None,
        platform: Platform::Linux,
        wall: g.recovery.wall + at.checked_sub(g.recovery.monotonic).unwrap(),
        before: at,
        after: at,
        boot_id: Some(g.recovery.boot_id),
    }
}
fn handles(fd: OwnedFd, epoch_mode: bool) -> (IndependentRecovery, IndependentFence) {
    let channel = Rc::new(RefCell::new(Channel {
        fd,
        peer: peer(),
        binding: binding(),
        session: [22; 32],
        sequence: 0,
        poisoned: false,
    }));
    (
        IndependentRecovery {
            channel: Rc::clone(&channel),
            attempted: false,
            domain: None,
            recovery: None,
            last_monotonic: None,
            require_live_epoch: epoch_mode,
            epoch_authorization: None,
            last_live_check: Cell::new(None),
            boottime_reader: fixture_now,
            model_reader: fixture_read,
            last_raw_check: Cell::new(None),
            last_sample_raw: None,
        },
        IndependentFence {
            channel,
            reserved: None,
        },
    )
}
struct StalledOwner {
    release: mpsc::Sender<()>,
    worker: Option<thread::JoinHandle<()>>,
    alias: OwnedFd,
}
impl Drop for StalledOwner {
    fn drop(&mut self) {
        let _ = self.release.send(());
        if let Some(t) = self.worker.take() {
            t.join().unwrap();
        }
    }
}
fn fixture(
    reply: Reply,
    epoch_mode: bool,
) -> (IndependentRecovery, IndependentFence, StalledOwner) {
    let (client, server) = pair();
    let alias = server.try_clone().unwrap();
    let (tx, rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let end = deadline().unwrap();
        let raw = receive_packet(&server, end).unwrap();
        let request: Request = serde_json::from_slice(&raw).unwrap();
        let response = Response {
            version: WIRE_VERSION,
            binding: request.binding,
            session: request.session,
            sequence: request.sequence,
            request_sha256: Sha256::digest(&raw).into(),
            reply,
        };
        send_packet(&server, &serde_json::to_vec(&response).unwrap(), end).unwrap();
        rx.recv().unwrap(); // Remains alive/open but never answers a sample RPC.
    });
    let (c, f) = handles(client, epoch_mode);
    (
        c,
        f,
        StalledOwner {
            release: tx,
            worker: Some(worker),
            alias,
        },
    )
}
fn recovered(
    g: &epoch::EpochAuthorization,
) -> (IndependentRecovery, IndependentFence, StalledOwner) {
    set_now(g.recovery.monotonic);
    let (mut c, f, s) = fixture(
        Reply::EpochClock {
            authorization: g.clone(),
        },
        true,
    );
    c.recover(
        Watermark::from_seconds(0),
        &observation(g, g.recovery.monotonic),
    )
    .unwrap();
    (c, f, s)
}

#[test]
fn immutable_expiry_owner_alive_but_stalled_all_cached_use_paths_refuse_at_boundary() {
    for path in 0..3 {
        let g = grant(1);
        let (mut c, mut fence, owner) = recovered(&g);
        let early = g.expires_at - Duration::from_nanos(1);
        set_now(early);
        let o = observation(&g, early);
        assert!(c.qualify_sample(&o, g.recovery.domain).is_ok());
        assert!(c.recovered_wall(&o).is_ok());
        assert!(c.uncertainty(&o).is_ok());
        set_now(g.expires_at);
        let refused = match path {
            0 => c.qualify_sample(&o, g.recovery.domain).is_err(),
            1 => c.recovered_wall(&o).is_err(),
            _ => c.uncertainty(&o).is_err(),
        };
        assert!(refused);
        assert!(!owner.worker.as_ref().unwrap().is_finished());
        set_now(early);
        assert!(c.qualify_sample(&o, g.recovery.domain).is_err());
        assert!(fence.load().is_err());
    }
}

#[test]
fn immutable_expiry_rechecked_after_each_local_calculation() {
    for path in 0..3 {
        let g = grant(1);
        let (mut c, _f, _s) = recovered(&g);
        let early = g.expires_at - Duration::from_nanos(1);
        let o = observation(&g, early);
        STEPS.with(|q| *q.borrow_mut() = vec![early, g.expires_at].into());
        let refused = match path {
            0 => c.qualify_sample(&o, g.recovery.domain).is_err(),
            1 => c.recovered_wall(&o).is_err(),
            _ => c.uncertainty(&o).is_err(),
        };
        assert!(refused);
        assert!(c.channel.borrow().poisoned);
    }
}

#[test]
fn immutable_expiry_checked_before_and_after_platform_observation() {
    for cross_during_read in [false, true] {
        let g = grant(1);
        set_now(g.recovery.monotonic);
        let (c, _f, _s) = fixture(
            Reply::EpochClock {
                authorization: g.clone(),
            },
            true,
        );
        READING.with(|r| r.set(Some(observation(&g, g.recovery.monotonic))));
        let mut clock = PlatformClock::with_recovery(c);
        clock.reader = fixture_read;
        clock.recover(Watermark::from_seconds(0)).unwrap();
        READS.with(|n| n.set(0));
        let early = g.expires_at - Duration::from_nanos(1);
        READING.with(|r| r.set(Some(observation(&g, early))));
        set_now(if cross_during_read {
            early
        } else {
            g.expires_at
        });
        AFTER_READ.with(|c| c.set(cross_during_read.then_some(g.expires_at)));
        assert!(clock.sample().is_err());
        assert_eq!(READS.with(Cell::get), usize::from(cross_during_read));
        assert!(clock.sample().is_err());
    }
}

#[test]
fn immutable_expiry_backward_clock_old_samples_and_second_recovery_are_sticky() {
    for attack in 0..3 {
        let g = grant(1);
        let (mut c, _f, _s) = recovered(&g);
        let later = g.recovery.monotonic + Duration::from_millis(20);
        set_now(later);
        c.qualify_sample(&observation(&g, later), g.recovery.domain)
            .unwrap();
        let old = g.recovery.monotonic + Duration::from_millis(10);
        match attack {
            0 => {
                set_now(old);
                assert!(c.recovered_wall(&observation(&g, later)).is_err());
            }
            1 => assert!(c.uncertainty(&observation(&g, old)).is_err()),
            _ => assert!(c
                .recover(Watermark::from_seconds(0), &observation(&g, later))
                .is_err()),
        }
        set_now(later);
        assert!(c
            .qualify_sample(&observation(&g, later), g.recovery.domain)
            .is_err());
    }
}

#[test]
fn immutable_expiry_legacy_wrong_version_overflow_reanchored_and_inactive_refuse() {
    for attack in 0..6 {
        let mut g = grant(1);
        set_now(g.recovery.monotonic);
        let o = observation(&g, g.recovery.monotonic);
        let reply = match attack {
            0 => Reply::Clock {
                recovery: g.recovery.clone(),
            },
            1 => {
                g.version = 1;
                Reply::EpochClock { authorization: g }
            }
            2 => {
                g.expires_at += Duration::from_nanos(1);
                Reply::EpochClock { authorization: g }
            }
            3 => {
                g.challenge.max_awake = Duration::MAX;
                Reply::EpochClock { authorization: g }
            }
            4 => {
                g.challenge.epoch += 1;
                Reply::EpochClock { authorization: g }
            }
            _ => {
                g.challenge.max_awake = Duration::ZERO;
                Reply::EpochClock { authorization: g }
            }
        };
        let (mut c, _f, _s) = fixture(reply, true);
        assert!(c.recover(Watermark::from_seconds(0), &o).is_err());
        assert!(c.qualify_sample(&o, o.boot_id.unwrap()).is_err());
    }
    let g = grant(1);
    let (fd, _server) = pair();
    let (c, _f) = handles(fd, true);
    assert!(c
        .uncertainty(&observation(&g, g.recovery.monotonic))
        .is_err());
    let (mut c, _f, _s) = fixture(
        Reply::EpochClock {
            authorization: g.clone(),
        },
        false,
    );
    assert!(c
        .recover(
            Watermark::from_seconds(0),
            &observation(&g, g.recovery.monotonic)
        )
        .is_err());
}

#[test]
fn immutable_expiry_cancellation_and_fresh_different_epoch_do_not_renew_old_handle() {
    let first = grant(1);
    let (mut old, _f, owner) = recovered(&first);
    assert_eq!(
        unsafe { libc::shutdown(owner.alias.as_raw_fd(), libc::SHUT_RDWR) },
        0
    );
    assert!(old
        .qualify_sample(
            &observation(&first, first.recovery.monotonic),
            first.recovery.domain
        )
        .is_err());
    let second = grant(2);
    let (mut new, _f, _s) = recovered(&second);
    assert_ne!(first.recovery.domain, second.recovery.domain);
    assert!(new
        .qualify_sample(
            &observation(&second, second.recovery.monotonic),
            second.recovery.domain
        )
        .is_ok());
    assert!(old
        .recover(
            Watermark::from_seconds(0),
            &observation(&second, second.recovery.monotonic)
        )
        .is_err());
    assert_eq!(
        old.epoch_authorization.as_ref().unwrap().expires_at,
        first.expires_at
    );
}

struct CommitThenAdvanceClock {
    fence: IndependentFence,
    committed: Option<Anchor>,
    jump: Option<Duration>,
    commits: Arc<AtomicUsize>,
}
impl DurableFence for CommitThenAdvanceClock {
    fn recover(&mut self) -> std::result::Result<Watermark, Fault> {
        self.committed = self.fence.load().map_err(|_| Fault::FenceUnavailable)?;
        Ok(Watermark::from_seconds(
            self.committed.as_ref().map_or(0, |a| a.watermark),
        ))
    }
    fn compare_and_commit(
        &mut self,
        expected: Watermark,
        next: Watermark,
    ) -> std::result::Result<Watermark, Fault> {
        assert_eq!(
            expected.seconds(),
            self.committed.as_ref().map_or(0, |a| a.watermark)
        );
        let a = Anchor {
            incarnation: binding().incarnation,
            revision: 1,
            watermark: next.seconds(),
            digest: [7; 32],
        };
        self.fence
            .preflight(&a)
            .map_err(|_| Fault::FenceUnavailable)?;
        self.fence
            .compare_and_advance(self.committed.as_ref(), &a)
            .map_err(|_| Fault::FenceUnavailable)?;
        self.committed = Some(a);
        self.commits.fetch_add(1, Ordering::SeqCst);
        if let Some(jump) = self.jump {
            set_now(jump);
        }
        Ok(next)
    }
}

#[test]
fn immutable_expiry_between_real_authority_cas_and_final_effect_preserves_w_and_runs_zero_effects()
{
    use service::{AuthorityService, AuthorityStore, Session};
    for cross_expiry in [false, true] {
        let a = tempfile::tempdir().unwrap();
        let e = tempfile::tempdir().unwrap();
        for d in [&a, &e] {
            std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut owner = AuthorityService::with_epoch_store(
            AuthorityStore::provision(a.path(), [9; 32], binding()).unwrap(),
            epoch::EpochStore::provision(
                e.path(),
                [8; 32],
                binding(),
                epoch::IssuerDelegation {
                    id: [3; 32],
                    allow_wake: true,
                    max_awake: Duration::from_secs(60),
                    characterized: None,
                    allow_refresh: false,
                },
            )
            .unwrap(),
        )
        .unwrap();
        let (client, server) = pair();
        let mut session = Session::fixture(server, peer(), binding()).unwrap();
        let challenge = owner.prepare_epoch_recovery(&session).unwrap();
        let real = super::super::read_observation().unwrap();
        let mut g = grant(challenge.epoch);
        g.challenge = challenge;
        g.recovery.domain = g.challenge.domain;
        g.recovery.boot_id = g.challenge.boot_id;
        g.recovery.monotonic = real.before;
        g.recovery.wall = Duration::new(real.wall.as_secs(), 500_000_000);
        g.expires_at = real.before + g.challenge.max_awake;
        g.reference_wall = g.recovery.wall;
        let (admin, issuer) = pair();
        let issued = g.clone();
        let authorizer = thread::spawn(move || {
            let end = deadline().unwrap();
            let c: epoch::EpochChallenge =
                serde_json::from_slice(&receive_packet(&issuer, end).unwrap()).unwrap();
            assert_eq!(c, issued.challenge);
            send_packet(&issuer, &serde_json::to_vec(&issued).unwrap(), end).unwrap();
        });
        owner
            .authorize_epoch_recovery(admin, peer(), &session)
            .unwrap();
        authorizer.join().unwrap();
        let (release, wait) = mpsc::channel();
        let worker = thread::spawn(move || {
            for _ in 0..4 {
                owner.serve_one(&mut session).unwrap();
            }
            wait.recv().unwrap();
            match owner
                .execute_fixture(session.fixture_owner(), Operation::Load)
                .unwrap()
            {
                Reply::Loaded { anchor } => anchor.unwrap(),
                _ => panic!("load"),
            }
        });
        set_now(g.recovery.monotonic);
        READING.with(|r| r.set(Some(observation(&g, g.recovery.monotonic))));
        AFTER_READ.with(|c| c.set(None));
        let (c, f) = handles(client, true);
        let mut clock = PlatformClock::with_recovery(c);
        clock.reader = fixture_read;
        let commits = Arc::new(AtomicUsize::new(0));
        let effects = Cell::new(0);
        let mut guard = ClockFence::recover(
            clock,
            CommitThenAdvanceClock {
                fence: f,
                committed: None,
                jump: cross_expiry.then_some(g.expires_at),
                commits: Arc::clone(&commits),
            },
        )
        .unwrap();
        let horizon = OriginalHorizon::from_signed_origin(g.recovery.wall.as_secs()).unwrap();
        let result = guard.at_final_live_effect(horizon, || {
            effects.set(effects.get() + 1);
            Ok(())
        });
        assert_eq!(commits.load(Ordering::SeqCst), 1);
        assert_eq!(effects.get(), if cross_expiry { 0 } else { 1 });
        assert_eq!(result.is_ok(), !cross_expiry);
        assert_eq!(
            guard.durable_watermark().seconds(),
            g.recovery.wall.as_secs()
        );
        assert!(!worker.is_finished()); // Owner alive and unscheduled, socket open.
        if cross_expiry {
            set_now(g.recovery.monotonic);
            assert!(guard
                .at_final_live_effect(horizon, || {
                    effects.set(effects.get() + 1);
                    Ok(())
                })
                .is_err());
            assert_eq!(effects.get(), 0);
        }
        release.send(()).unwrap();
        let saved = worker.join().unwrap();
        assert_eq!(saved.watermark, g.recovery.wall.as_secs());
    }
}
