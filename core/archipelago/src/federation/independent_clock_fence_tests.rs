//! Disposable Unix socket/file tests, authored but not run by this worker.
//! Same-process peers deliberately test transport mechanics; they do NOT count
//! as installed UID isolation. Production constructors still reject same-UID app
//! channels. Storage tests require the adopted capacity floor in the sandbox.
use super::service::{AuthorityService, AuthorityStore, RecoveryAuthorization, Session};
use super::*;
use std::os::fd::FromRawFd;
use std::os::unix::fs::PermissionsExt;
use std::thread;

fn binding() -> Binding {
    Binding {
        local_identity: [1; 32],
        incarnation: [2; 32],
        reader_schema: PROTECTED_SCHEMA,
        writer_schema: PROTECTED_SCHEMA,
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
    let mut fds = [-1; 2];
    assert_eq!(
        unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                0,
                fds.as_mut_ptr(),
            )
        },
        0
    );
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}
fn channel(fd: OwnedFd) -> Channel {
    Channel {
        fd,
        peer: peer(),
        binding: binding(),
        session: [3; 32],
        sequence: 0,
        poisoned: false,
    }
}
fn handles(fd: OwnedFd) -> (IndependentRecovery, IndependentFence) {
    let channel = Rc::new(RefCell::new(channel(fd)));
    (
        IndependentRecovery {
            channel: Rc::clone(&channel),
            attempted: false,
            domain: None,
            recovery: None,
            last_monotonic: None,
            require_live_epoch: false,
            epoch_authorization: None,
            last_live_check: Cell::new(None),
            boottime_reader: monotonic_now,
            model_reader: super::super::read_observation,
            last_raw_check: Cell::new(None),
            last_sample_raw: None,
        },
        IndependentFence {
            channel,
            reserved: None,
        },
    )
}
fn anchor(revision: u64, watermark: u64) -> Anchor {
    Anchor {
        incarnation: binding().incarnation,
        revision,
        watermark,
        digest: [5; 32],
    }
}
fn response(bytes: &[u8], reply: Reply) -> Response {
    let request: Request = serde_json::from_slice(bytes).unwrap();
    Response {
        version: WIRE_VERSION,
        binding: request.binding,
        session: request.session,
        sequence: request.sequence,
        request_sha256: Sha256::digest(bytes).into(),
        reply,
    }
}
fn loaded(reply: Reply) -> Result<Option<Anchor>> {
    match reply {
        Reply::Loaded { anchor } => Ok(anchor),
        _ => anyhow::bail!("unexpected fixture reply"),
    }
}
fn observation() -> Observation {
    Observation {
        raw: None,
        platform: super::super::Platform::Linux,
        wall: Duration::from_secs(1000),
        before: Duration::from_secs(10),
        after: Duration::from_secs(10),
        boot_id: Some([6; 16]),
    }
}
fn recovery() -> ExplicitRecovery {
    ExplicitRecovery {
        domain: [7; 16],
        boot_id: [6; 16],
        wall: Duration::from_secs(1000),
        monotonic: Duration::from_secs(10),
        max_bracket: Duration::from_millis(5),
        uncertainty: Duration::ZERO,
        max_elapsed_error_ppb: 0,
    }
}
fn directory() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}
fn service(dir: &tempfile::TempDir) -> AuthorityService {
    AuthorityService::new(AuthorityStore::provision(dir.path(), [9; 32], binding()).unwrap())
}

#[test]
fn real_peer_credentials_are_checked_and_same_uid_is_not_production_authority() {
    let (client, _server) = pair();
    assert!(from_launcher(client, peer(), binding()).is_err());
    let (client, _server) = pair();
    let mut client = channel(client);
    client.check_peer().unwrap();
    client.peer.pid = client.peer.pid.checked_add(1).unwrap();
    assert!(client.check_peer().is_err());
    client.peer = peer();
    client.peer.uid ^= 1;
    assert!(client.check_peer().is_err());
    client.peer = peer();
    client.peer.gid ^= 1;
    assert!(client.check_peer().is_err());
    let (stream, _other) = std::os::unix::net::UnixStream::pair().unwrap();
    assert!(channel(stream.into()).check_peer().is_err());
}

#[test]
fn delayed_daemon_reply_succeeds_and_sequence_advances_without_retrying_request() {
    let (client, server) = pair();
    let worker = thread::spawn(move || {
        for sequence in 1..=2 {
            let end = deadline().unwrap();
            let bytes = receive_packet(&server, end).unwrap();
            let request: Request = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(request.sequence, sequence);
            thread::sleep(Duration::from_millis(20));
            let receipt = response(&bytes, Reply::Loaded { anchor: None });
            send_packet(&server, &serde_json::to_vec(&receipt).unwrap(), end).unwrap();
        }
    });
    let mut client = channel(client);
    assert!(client.transact(Operation::Load, loaded).unwrap().is_none());
    assert!(client.transact(Operation::Load, loaded).unwrap().is_none());
    assert_eq!(client.sequence, 2);
    assert!(!client.poisoned);
    worker.join().unwrap();
}

#[test]
fn stale_sequence_foreign_binding_and_wrong_digest_each_freeze_shared_handles() {
    for mutation in 0..3 {
        let (client, server) = pair();
        let worker = thread::spawn(move || {
            let end = deadline().unwrap();
            let bytes = receive_packet(&server, end).unwrap();
            let mut receipt = response(&bytes, Reply::Loaded { anchor: None });
            match mutation {
                0 => receipt.sequence += 1,
                1 => receipt.binding.incarnation = [8; 32],
                _ => receipt.request_sha256 = [0; 32],
            }
            send_packet(&server, &serde_json::to_vec(&receipt).unwrap(), end).unwrap();
        });
        let (mut clock, mut fence) = handles(client);
        assert!(fence.load().is_err());
        assert!(fence.channel.borrow().poisoned);
        assert!(clock
            .recover(Watermark::from_seconds(0), &observation())
            .is_err());
        assert!(fence.load().is_err());
        worker.join().unwrap();
    }
}

#[test]
fn absent_and_oversized_packets_are_bounded_refusals() {
    let (client, _silent_server) = pair();
    let end = monotonic_now().unwrap() + Duration::from_millis(20);
    assert!(receive_packet(&client, end).is_err());
    assert!(monotonic_now().unwrap() >= end);
    let (client, server) = pair();
    let oversized = [b'x'; PACKET_BYTES + 1];
    assert_eq!(
        unsafe {
            libc::send(
                server.as_raw_fd(),
                oversized.as_ptr().cast(),
                oversized.len(),
                libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
            )
        },
        oversized.len() as isize
    );
    assert!(receive_packet(&client, deadline().unwrap()).is_err());
}

#[test]
fn uncertain_cas_reply_freezes_client_but_independent_commit_survives_restart() {
    let dir = directory();
    let mut service = service(&dir);
    let (client, server) = pair();
    let target = anchor(1, 1000);
    let expected = target.clone();
    let worker = thread::spawn(move || {
        let mut session = Session::fixture(server, peer(), binding()).unwrap();
        service.serve_one(&mut session).unwrap(); // real preflight request
                                                  // Fault injection is AFTER real durable CAS but BEFORE delivery of its
                                                  // receipt. The next process must discover the independent committed fact.
        let bytes = receive_packet(&session_fd(&session), deadline().unwrap()).unwrap();
        let request: Request = serde_json::from_slice(&bytes).unwrap();
        assert!(matches!(
            service
                .execute_fixture(session.fixture_owner(), request.operation)
                .unwrap(),
            Reply::Advanced { .. }
        ));
        drop(session);
        drop(service);
    });
    let (mut clock, mut fence) = handles(client);
    fence.preflight(&target).unwrap();
    assert!(fence.compare_and_advance(None, &target).is_err());
    assert!(fence.channel.borrow().poisoned);
    assert!(clock
        .recover(Watermark::from_seconds(1000), &observation())
        .is_err());
    worker.join().unwrap();
    let store = AuthorityStore::recover(dir.path(), [9; 32], binding()).unwrap();
    let mut recovered = AuthorityService::new(store);
    let reply = recovered.execute_fixture([4; 32], Operation::Load).unwrap();
    assert_eq!(loaded(reply).unwrap(), Some(expected));
    assert!(recovered
        .execute_fixture(
            [4; 32],
            Operation::Recover {
                minimum: 1000,
                observation: observation()
            }
        )
        .is_err());
}

// A test-only duplicate is solely for fault injection on the server side; no
// production API exposes a clone or client capability. CLOEXEC is retained.
fn session_fd(session: &Session) -> OwnedFd {
    session.duplicate_fixture_fd()
}

#[test]
fn concurrent_owners_cannot_borrow_reservations_or_overwrite_a_newer_anchor() {
    let dir = directory();
    let mut service = service(&dir);
    let target = anchor(1, 1000);
    service
        .execute_fixture(
            [1; 32],
            Operation::Preflight {
                next: target.clone(),
            },
        )
        .unwrap();
    assert!(service
        .execute_fixture(
            [2; 32],
            Operation::Preflight {
                next: target.clone()
            }
        )
        .is_err());
    assert!(service
        .execute_fixture(
            [2; 32],
            Operation::CompareAndAdvance {
                expected: None,
                next: target.clone()
            }
        )
        .is_err());
    service
        .execute_fixture(
            [1; 32],
            Operation::CompareAndAdvance {
                expected: None,
                next: target.clone(),
            },
        )
        .unwrap();
    assert!(service
        .execute_fixture(
            [2; 32],
            Operation::CompareAndAdvance {
                expected: None,
                next: target.clone()
            }
        )
        .is_err());
    assert_eq!(
        loaded(service.execute_fixture([2; 32], Operation::Load).unwrap()).unwrap(),
        Some(target)
    );
}

#[test]
fn missing_corrupt_foreign_and_interrupted_reservation_never_recover_as_empty() {
    let dir = directory();
    assert!(AuthorityStore::recover(dir.path(), [9; 32], binding()).is_err());
    let mut service = service(&dir);
    assert!(AuthorityStore::recover(dir.path(), [9; 32], binding()).is_err()); // exclusive owner
    service
        .execute_fixture(
            [1; 32],
            Operation::Preflight {
                next: anchor(1, 1000),
            },
        )
        .unwrap();
    drop(service);
    assert!(AuthorityStore::recover(dir.path(), [9; 32], binding()).is_err()); // preserved reserved file
    assert!(dir.path().join("reserved").exists());

    let dir = directory();
    drop(AuthorityStore::provision(dir.path(), [9; 32], binding()).unwrap());
    assert!(AuthorityStore::recover(dir.path(), [8; 32], binding()).is_err());
    let mut foreign = binding();
    foreign.writer_schema += 1;
    assert!(AuthorityStore::recover(dir.path(), [9; 32], foreign).is_err());
    std::fs::write(dir.path().join("anchor"), [0u8; 8192]).unwrap();
    assert!(AuthorityStore::recover(dir.path(), [9; 32], binding()).is_err());
}

#[test]
fn refence_service_binds_immutable_digest_and_consumes_exact_reservation() {
    let dir = directory();
    let mut service = service(&dir);
    let original = anchor(1, 1000);
    service
        .execute_fixture(
            [1; 32],
            Operation::Preflight {
                next: original.clone(),
            },
        )
        .unwrap();
    service
        .execute_fixture(
            [1; 32],
            Operation::CompareAndAdvance {
                expected: None,
                next: original.clone(),
            },
        )
        .unwrap();
    let next = anchor(1, 1002);
    let mut substituted = next.clone();
    substituted.digest[0] ^= 1;
    assert!(service
        .execute_fixture([1; 32], Operation::Preflight { next: substituted })
        .is_err());
    assert!(service
        .execute_fixture(
            [1; 32],
            Operation::Preflight {
                next: anchor(1, 999)
            }
        )
        .is_err());
    service
        .execute_fixture([1; 32], Operation::Preflight { next: next.clone() })
        .unwrap();
    assert!(service
        .execute_fixture(
            [2; 32],
            Operation::CompareAndAdvance {
                expected: Some(original.clone()),
                next: next.clone()
            }
        )
        .is_err());
    service
        .execute_fixture(
            [1; 32],
            Operation::CompareAndAdvance {
                expected: Some(original.clone()),
                next: next.clone(),
            },
        )
        .unwrap();
    assert!(service
        .execute_fixture(
            [1; 32],
            Operation::CompareAndAdvance {
                expected: Some(original),
                next: next.clone()
            }
        )
        .is_err());
    drop(service);
    let mut service =
        AuthorityService::new(AuthorityStore::recover(dir.path(), [9; 32], binding()).unwrap());
    assert_eq!(
        loaded(service.execute_fixture([1; 32], Operation::Load).unwrap()).unwrap(),
        Some(next)
    );
}

#[test]
fn final_sampling_uses_immutable_authenticated_mapping_without_ipc_wait() {
    let (client, server) = pair();
    let worker = thread::spawn(move || {
        let end = deadline().unwrap();
        let bytes = receive_packet(&server, end).unwrap();
        send_packet(
            &server,
            &serde_json::to_vec(&response(
                &bytes,
                Reply::Clock {
                    recovery: recovery(),
                },
            ))
            .unwrap(),
            end,
        )
        .unwrap();
        // Deliberately no server remains to answer final sample RPCs.
    });
    let (mut authority, _fence) = handles(client);
    let domain = authority
        .recover(Watermark::from_seconds(1000), &observation())
        .unwrap();
    worker.join().unwrap();
    let mut next = observation();
    next.before += Duration::from_secs(20);
    next.after = next.before;
    next.wall += Duration::from_secs(20);
    assert_eq!(authority.qualify_sample(&next, domain).unwrap(), domain);
    assert_eq!(
        authority.recovered_wall(&next).unwrap(),
        Duration::from_secs(1020)
    );
    // Exactly 300 is admitted; a fractional excess never rounds down.
    next.wall += Duration::from_secs(300);
    assert!(authority.qualify_sample(&next, domain).is_ok());
    next.wall += Duration::from_nanos(1);
    assert!(authority.qualify_sample(&next, domain).is_err());
    next.wall -= Duration::from_nanos(1);
    assert_eq!(authority.qualify_sample(&next, domain), Err(Fault::Frozen));
}

#[test]
fn recovery_floor_domain_bracket_and_recovery_replay_faults_are_sticky() {
    let grant = recovery();
    let mut o = observation();
    o.boot_id = Some([1; 16]);
    assert!(grant.qualify(&o).is_err());
    o = observation();
    o.after += Duration::from_millis(6);
    assert!(grant.qualify(&o).is_err());
    o = observation();
    o.before -= Duration::from_nanos(1);
    assert!(grant.qualify(&o).is_err());
    for floor in [999, 1001] {
        let (client, server) = pair();
        let worker = thread::spawn(move || {
            let end = deadline().unwrap();
            let bytes = receive_packet(&server, end).unwrap();
            send_packet(
                &server,
                &serde_json::to_vec(&response(
                    &bytes,
                    Reply::Clock {
                        recovery: recovery(),
                    },
                ))
                .unwrap(),
                end,
            )
            .unwrap();
        });
        let (mut authority, mut fence) = handles(client);
        assert_eq!(
            authority
                .recover(Watermark::from_seconds(floor), &observation())
                .is_ok(),
            floor == 999
        );
        assert!(authority
            .recover(Watermark::from_seconds(floor), &observation())
            .is_err());
        assert!(fence.load().is_err());
        worker.join().unwrap();
    }
}

#[test]
fn authenticated_admin_challenge_is_required_and_recovery_is_consumed_once() {
    let dir = directory();
    let mut service = service(&dir);
    let (admin, authorizer) = pair();
    let worker = thread::spawn(move || {
        let end = deadline().unwrap();
        let challenge = receive_packet(&authorizer, end).unwrap();
        // Fixture explicitly acts as the authenticated administrative source.
        // Production never creates recovery authority from this raw OS reading.
        let o = super::super::read_observation().unwrap();
        let recovery = ExplicitRecovery {
            domain: [7; 16],
            boot_id: o.boot_id.unwrap(),
            wall: o.wall,
            monotonic: o.before,
            max_bracket: Duration::from_secs(1),
            uncertainty: Duration::ZERO,
            max_elapsed_error_ppb: 0,
        };
        let authorization = RecoveryAuthorization {
            version: WIRE_VERSION,
            binding: binding(),
            challenge: challenge.try_into().unwrap(),
            recovery,
        };
        send_packet(
            &authorizer,
            &serde_json::to_vec(&authorization).unwrap(),
            end,
        )
        .unwrap();
    });
    service.authorize_recovery(admin, peer()).unwrap();
    worker.join().unwrap();
    let o = super::super::read_observation().unwrap();
    assert!(matches!(
        service
            .execute_fixture(
                [1; 32],
                Operation::Recover {
                    minimum: 0,
                    observation: o
                }
            )
            .unwrap(),
        Reply::Clock { .. }
    ));
    assert!(service
        .execute_fixture(
            [2; 32],
            Operation::Recover {
                minimum: 0,
                observation: o
            }
        )
        .is_err());

    let (admin, authorizer) = pair();
    let worker = thread::spawn(move || {
        let end = deadline().unwrap();
        let _challenge = receive_packet(&authorizer, end).unwrap();
        let stale = RecoveryAuthorization {
            version: WIRE_VERSION,
            binding: binding(),
            challenge: [0; 32],
            recovery: recovery(),
        };
        send_packet(&authorizer, &serde_json::to_vec(&stale).unwrap(), end).unwrap();
    });
    assert!(service.authorize_recovery(admin, peer()).is_err());
    worker.join().unwrap();
}

#[test]
fn service_rejects_duplicate_request_sequence_and_freezes_that_connection() {
    let dir = directory();
    let mut service = service(&dir);
    let (client, server) = pair();
    let worker = thread::spawn(move || {
        let request = Request {
            version: WIRE_VERSION,
            binding: binding(),
            session: [3; 32],
            sequence: 1,
            operation: Operation::Load,
        };
        let bytes = serde_json::to_vec(&request).unwrap();
        send_packet(&client, &bytes, deadline().unwrap()).unwrap();
        receive_packet(&client, deadline().unwrap()).unwrap();
        send_packet(&client, &bytes, deadline().unwrap()).unwrap();
    });
    let mut session = Session::fixture(server, peer(), binding()).unwrap();
    service.serve_one(&mut session).unwrap();
    assert!(service.serve_one(&mut session).is_err());
    assert!(service.serve_one(&mut session).is_err());
    worker.join().unwrap();
}

#[test]
fn duplicate_and_unknown_receipt_fields_do_not_create_authority() {
    for key in ["sequence", "unrecognized"] {
        let (client, server) = pair();
        let worker = thread::spawn(move || {
            let end = deadline().unwrap();
            let bytes = receive_packet(&server, end).unwrap();
            let encoded =
                serde_json::to_string(&response(&bytes, Reply::Loaded { anchor: None })).unwrap();
            let malformed = format!("{{\"{}\":1,{}", key, &encoded[1..]);
            send_packet(&server, malformed.as_bytes(), end).unwrap();
        });
        let mut client = channel(client);
        assert!(client.transact(Operation::Load, loaded).is_err());
        assert!(client.poisoned);
        worker.join().unwrap();
    }
}

#[test]
fn fence_wait_crossing_horizon_cannot_run_the_final_effect() {
    use crate::federation::clock_fence::{
        ClockFence, ClockSample, DurableFence, OriginalHorizon, QualifiedClock,
    };
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    };
    let horizon = OriginalHorizon::from_signed_origin(1000).unwrap();
    let seconds = horizon.horizon();
    let elapsed = Arc::new(AtomicU64::new(0));
    struct FixtureClock {
        elapsed: Arc<AtomicU64>,
        wall: u64,
    }
    impl QualifiedClock for FixtureClock {
        fn recover(&mut self, _: Watermark) -> Result<ClockSample, Fault> {
            self.sample()
        }
        fn sample(&mut self) -> Result<ClockSample, Fault> {
            let delta = self.elapsed.load(Ordering::SeqCst);
            Ok(ClockSample {
                wall: Duration::from_secs(self.wall + delta),
                monotonic: Duration::from_secs(10 + delta),
                domain: [7; 16],
            })
        }
    }
    // This is explicitly a helper-integration fixture, not a replacement for
    // the real authoritative snapshot bridge. Its independent CAS uses real IPC
    // and the source service's actual durable filesystem implementation.
    struct FixtureDurable {
        fence: IndependentFence,
        floor: Watermark,
    }
    impl DurableFence for FixtureDurable {
        fn recover(&mut self) -> Result<Watermark, Fault> {
            Ok(self.floor)
        }
        fn compare_and_commit(
            &mut self,
            expected: Watermark,
            next: Watermark,
        ) -> Result<Watermark, Fault> {
            if expected != self.floor {
                return Err(Fault::FenceUnavailable);
            }
            let target = anchor(1, next.seconds());
            self.fence
                .preflight(&target)
                .map_err(|_| Fault::FenceUnavailable)?;
            self.fence
                .compare_and_advance(None, &target)
                .map_err(|_| Fault::FenceUnavailable)?;
            self.floor = next;
            Ok(next)
        }
    }
    let dir = directory();
    let mut service = service(&dir);
    let (client, server) = pair();
    let advanced = Arc::clone(&elapsed);
    let worker = thread::spawn(move || {
        let mut session = Session::fixture(server, peer(), binding()).unwrap();
        service.serve_one(&mut session).unwrap();
        // Move time across H before the CAS reply reaches the final sampler.
        advanced.store(1, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(20));
        service.serve_one(&mut session).unwrap();
    });
    let (_, fence) = handles(client);
    let mut clock = ClockFence::recover(
        FixtureClock {
            elapsed,
            wall: seconds,
        },
        FixtureDurable {
            fence,
            floor: Watermark::from_seconds(seconds),
        },
    )
    .unwrap();
    let mut effected = false;
    assert_eq!(
        clock.at_final_live_effect(horizon, || {
            effected = true;
            Ok(())
        }),
        Err(Fault::Expired)
    );
    assert!(!effected);
    worker.join().unwrap();
}

// Compose the real socket client, authority service/store and protected store.
// Same-process fixture credentials still do not qualify installed isolation.
fn storage_service(store: AuthorityStore) -> (IndependentFence, thread::JoinHandle<()>) {
    let (client, server) = pair();
    let worker = thread::spawn(move || {
        let mut service = AuthorityService::new(store);
        let mut session = Session::fixture(server, peer(), binding()).unwrap();
        // Dropping the sole client ends this bounded session. Any earlier
        // service refusal is observed as a failed client operation below.
        while service.serve_one(&mut session).is_ok() {}
    });
    (handles(client).1, worker)
}

#[test]
fn c01_review_committed_intent_recovery_consumes_real_reservation() {
    use crate::federation::protected_storage::{Prepared, ProtectedStore, Snapshot};
    struct CutAfterAdvance {
        inner: IndependentFence,
        cut: bool,
    }
    impl Fence for CutAfterAdvance {
        fn load(&mut self) -> Result<Option<Anchor>> {
            self.inner.load()
        }
        fn preflight(&mut self, next: &Anchor) -> Result<()> {
            self.inner.preflight(next)
        }
        fn compare_and_advance(&mut self, old: Option<&Anchor>, next: &Anchor) -> Result<()> {
            self.inner.compare_and_advance(old, next)?;
            ensure!(!self.cut, "fixture cut after durable authority advance");
            Ok(())
        }
    }
    fn snapshot() -> Snapshot {
        Snapshot {
            known: vec![],
            payloads: vec![],
            unknown: vec![],
            metadata: serde_json::json!({}),
        }
    }
    for floor_only in [false, true] {
        let authority_dir = directory();
        let app_dir = directory();
        let authority =
            AuthorityStore::provision(authority_dir.path(), [9; 32], binding()).unwrap();
        let (inner, worker) = storage_service(authority);
        let mut fence = CutAfterAdvance { inner, cut: false };
        let first = Prepared::new(snapshot(), binding().incarnation, 1, 1000, &[8; 32]).unwrap();
        let mut store =
            ProtectedStore::provision(app_dir.path(), [8; 32], first, &mut fence).unwrap();
        fence.cut = true;
        let error = if floor_only {
            store.refence(1001, &mut fence).unwrap_err()
        } else {
            let next = store.prepare(snapshot(), 1001).unwrap();
            store.commit(next, &mut fence).unwrap_err()
        };
        assert!(error
            .to_string()
            .contains("fixture cut after durable authority advance"));
        let committed = fence.load().unwrap().unwrap();
        assert_eq!(committed.watermark, 1001);
        assert!(!authority_dir.path().join("reserved").exists());
        drop(store);
        drop(fence);
        worker.join().unwrap();

        // Reopen BOTH engines at the post-CAS/pre-local-finalization cut.
        let authority = AuthorityStore::recover(authority_dir.path(), [9; 32], binding()).unwrap();
        let (mut fence, worker) = storage_service(authority);
        let (mut store, _) = ProtectedStore::recover(app_dir.path(), [8; 32], &mut fence).unwrap();
        assert_eq!(store.current(), &committed);
        assert!(
            fence.reserved.is_none(),
            "recovery leaked the client reservation"
        );
        assert!(
            !authority_dir.path().join("reserved").exists(),
            "recovery leaked durable reservation"
        );
        let next = store.refence(1002, &mut fence).unwrap();
        assert_eq!(next.digest, committed.digest);
        assert_eq!(next.revision, committed.revision);
        drop(store);
        drop(fence);
        worker.join().unwrap();

        // A further authority restart and write must remain possible.
        let authority = AuthorityStore::recover(authority_dir.path(), [9; 32], binding()).unwrap();
        let (mut fence, worker) = storage_service(authority);
        let (mut store, _) = ProtectedStore::recover(app_dir.path(), [8; 32], &mut fence).unwrap();
        assert_eq!(store.current(), &next);
        let prepared = store.prepare(snapshot(), 1003).unwrap();
        store.commit(prepared, &mut fence).unwrap();
        assert!(!authority_dir.path().join("reserved").exists());
        drop(store);
        drop(fence);
        worker.join().unwrap();
    }
}

#[test]
fn c01_review_platform_recovery_uses_authenticated_floor() {
    use super::super::PlatformClock;
    use crate::federation::clock_fence::QualifiedClock;
    // These are deterministic authenticated-transport fixtures, not real UTC
    // authorization. The production wrapper and independent adapter are real.
    for inverse in [false, true] {
        let (client, server) = pair();
        let mut grant = recovery();
        grant.wall = Duration::from_millis(if inverse { 999_900 } else { 1_000_100 });
        let expected = grant.wall;
        let worker = thread::spawn(move || {
            let end = deadline().unwrap();
            let Ok(bytes) = receive_packet(&server, end) else {
                return false;
            };
            let request: Request = serde_json::from_slice(&bytes).unwrap();
            assert!(matches!(
                request.operation,
                Operation::Recover { minimum: 1000, .. }
            ));
            send_packet(
                &server,
                &serde_json::to_vec(&response(&bytes, Reply::Clock { recovery: grant })).unwrap(),
                end,
            )
            .unwrap();
            true
        });
        let (authority, mut fence) = handles(client);
        let mut clock = PlatformClock::with_recovery(authority);
        clock.reader = if inverse {
            || {
                let mut o = observation();
                o.wall = Duration::from_millis(1_000_100);
                Ok(o)
            }
        } else {
            || {
                let mut o = observation();
                o.wall = Duration::from_millis(999_900);
                Ok(o)
            }
        };
        let result = clock.recover(Watermark::from_seconds(1000));
        let consulted = worker.join().unwrap();
        assert!(
            consulted,
            "raw OS wall vetoed recovery before consulting authority"
        );
        if inverse {
            assert!(
                result.is_err(),
                "raw wall cannot lift authenticated UTC below W"
            );
            assert!(matches!(clock.sample(), Err(Fault::Frozen)));
            assert!(fence.load().is_err());
        } else {
            let recovered = result.unwrap();
            assert_eq!(recovered.wall, expected);
            assert_eq!(recovered.domain, [7; 16]);
            // Final sampling qualifies locally even after the server exits.
            assert!(clock.sample().is_ok());
        }
        assert!(matches!(
            clock.recover(Watermark::from_seconds(1000)),
            Err(Fault::Frozen)
        ));
        assert!(matches!(clock.sample(), Err(Fault::Frozen)));
    }
}

fn python_recovery_packet(wall: Duration) -> ExplicitRecovery {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/regression/c01-recovery-wire.py");
    let output = std::process::Command::new("/usr/bin/python3")
        .arg("-B")
        .arg(fixture)
        .arg(wall.as_nanos().to_string())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let packet: RecoveryAuthorization = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(packet.version, WIRE_VERSION);
    assert_eq!(packet.binding, binding());
    assert_eq!(packet.challenge, [42; 32]);
    assert_eq!(packet.recovery.uncertainty, Duration::from_millis(100));
    assert_eq!(packet.recovery.max_elapsed_error_ppb, 10);
    packet.recovery
}

thread_local! {
    static UNCERTAIN_OBSERVATIONS: RefCell<std::collections::VecDeque<Observation>> = RefCell::new(Default::default());
}
fn uncertain_observation() -> std::result::Result<Observation, Fault> {
    UNCERTAIN_OBSERVATIONS.with(|rows| {
        Ok(rows
            .borrow_mut()
            .pop_front()
            .expect("uncertainty fixture exhausted"))
    })
}
fn uncertain_clock(
    grant: ExplicitRecovery,
    samples: Vec<Observation>,
) -> (
    super::super::PlatformClock<IndependentRecovery>,
    thread::JoinHandle<()>,
) {
    UNCERTAIN_OBSERVATIONS.with(|rows| *rows.borrow_mut() = samples.into());
    let (client, server) = pair();
    let worker = thread::spawn(move || {
        let end = deadline().unwrap();
        let bytes = receive_packet(&server, end).unwrap();
        send_packet(
            &server,
            &serde_json::to_vec(&response(&bytes, Reply::Clock { recovery: grant })).unwrap(),
            end,
        )
        .unwrap();
    });
    let (authority, _) = handles(client);
    let mut clock = super::super::PlatformClock::with_recovery(authority);
    clock.reader = uncertain_observation;
    (clock, worker)
}

#[test]
fn nts_uncertainty_python_wire_survives_watermark_and_clock_wrappers() {
    use crate::federation::clock_fence::QualifiedClock;
    let wall = Duration::from_millis(1_000_050);
    let grant = python_recovery_packet(wall);
    let mut sample = observation();
    sample.wall = wall;
    let (mut clock, worker) = uncertain_clock(grant, vec![sample]);
    assert!(clock.recover(Watermark::from_seconds(1000)).is_err());
    worker.join().unwrap();
    assert!(matches!(clock.sample(), Err(Fault::Frozen)));
}

#[test]
fn nts_uncertainty_python_wire_enforces_final_effect_retention_and_drift() {
    use crate::federation::clock_fence::{ClockFence, DurableFence, OriginalHorizon};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    struct Floor {
        value: Watermark,
        writes: Arc<AtomicUsize>,
    }
    impl DurableFence for Floor {
        fn recover(&mut self) -> std::result::Result<Watermark, Fault> {
            Ok(self.value)
        }
        fn compare_and_commit(
            &mut self,
            old: Watermark,
            next: Watermark,
        ) -> std::result::Result<Watermark, Fault> {
            assert_eq!(old, self.value);
            self.writes.fetch_add(1, Ordering::SeqCst);
            self.value = next;
            Ok(next)
        }
    }
    let grant = python_recovery_packet(Duration::from_millis(1_000_500));
    let horizon = OriginalHorizon::from_signed_origin(1000).unwrap();
    let mut initial = observation();
    initial.wall = grant.wall;
    // Actual Python packet -> serde -> independent adapter -> platform wrapper
    // -> final ClockFence consumer. The floor here is a counted fixture only.
    for (prune, seconds, fraction, expected) in [
        (false, horizon.horizon(), 500, Ok(())),
        (false, horizon.horizon(), 950, Err(Fault::ClockUncertain)),
        (false, horizon.horizon() + 1, 500, Err(Fault::Expired)),
        (
            true,
            horizon.retain_through(),
            950,
            Err(Fault::ClockUncertain),
        ),
        (
            true,
            horizon.retain_through() + 1,
            50,
            Err(Fault::ClockUncertain),
        ),
        (true, horizon.retain_through() + 1, 500, Ok(())),
    ] {
        let target = Duration::from_secs(seconds) + Duration::from_millis(fraction);
        let mut next = initial;
        next.wall = target;
        next.before += target - grant.wall;
        next.after = next.before;
        let (clock, worker) = uncertain_clock(grant.clone(), vec![initial, next, next]);
        let writes = Arc::new(AtomicUsize::new(0));
        let mut engine = ClockFence::recover(
            clock,
            Floor {
                value: Watermark::from_seconds(1000),
                writes: writes.clone(),
            },
        )
        .unwrap();
        worker.join().unwrap();
        let mut effects = 0;
        let result = if prune {
            engine.at_final_prune(horizon, false, || {
                effects += 1;
                Ok(())
            })
        } else {
            engine.at_final_live_effect(horizon, || {
                effects += 1;
                Ok(())
            })
        };
        assert_eq!(result, expected);
        assert_eq!(effects, usize::from(expected.is_ok()));
        assert_eq!(writes.load(Ordering::SeqCst), usize::from(expected.is_ok()));
        assert!(!engine.is_frozen());
    }
    // Even after a successful durable floor write, uncertainty on the final
    // sample cannot authorize an effect. A later sample uses the same anchor.
    let mut first = initial;
    first.wall = Duration::from_secs(horizon.horizon()) + Duration::from_millis(500);
    first.before += first.wall - grant.wall;
    first.after = first.before;
    let mut ambiguous = first;
    ambiguous.wall += Duration::from_millis(450);
    ambiguous.before += Duration::from_millis(450);
    ambiguous.after = ambiguous.before;
    let mut expired = first;
    expired.wall += Duration::from_secs(1);
    expired.before += Duration::from_secs(1);
    expired.after = expired.before;
    let (clock, worker) = uncertain_clock(grant.clone(), vec![initial, first, ambiguous, expired]);
    let writes = Arc::new(AtomicUsize::new(0));
    let mut engine = ClockFence::recover(
        clock,
        Floor {
            value: Watermark::from_seconds(1000),
            writes: writes.clone(),
        },
    )
    .unwrap();
    worker.join().unwrap();
    assert_eq!(
        engine.at_final_live_effect(horizon, || panic!("uncertain final effect")),
        Err(Fault::ClockUncertain)
    );
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    assert!(!engine.is_frozen());
    assert_eq!(
        engine.at_final_live_effect(horizon, || panic!("expired after uncertainty")),
        Err(Fault::Expired)
    );
    for negative in [false, true] {
        for millis in [299_900, 299_950] {
            let mut sample = initial;
            sample.wall = if negative {
                sample.wall - Duration::from_millis(millis)
            } else {
                sample.wall + Duration::from_millis(millis)
            };
            let (clock, worker) = uncertain_clock(grant.clone(), vec![initial, sample, sample]);
            let writes = Arc::new(AtomicUsize::new(0));
            let mut engine = ClockFence::recover(
                clock,
                Floor {
                    value: Watermark::from_seconds(1000),
                    writes: writes.clone(),
                },
            )
            .unwrap();
            worker.join().unwrap();
            let result = engine.at_final_live_effect(horizon, || Ok(()));
            assert_eq!(result.is_ok(), millis == 299_900);
            assert_eq!(engine.is_frozen(), millis == 299_950);
            assert_eq!(
                writes.load(Ordering::SeqCst),
                usize::from(millis == 299_900)
            );
        }
    }
}

#[test]
fn nts_uncertainty_growth_rounds_outward_and_legacy_packets_refuse() {
    let mut grant = recovery();
    grant.uncertainty = Duration::from_nanos(10);
    grant.max_elapsed_error_ppb = 1;
    let mut sample = observation();
    sample.before += Duration::from_nanos(1);
    sample.after = sample.before + Duration::from_nanos(2);
    assert_eq!(
        grant.error_bound(&sample).unwrap(),
        Duration::from_nanos(13)
    );
    let mut old = serde_json::to_value(&grant).unwrap();
    old.as_object_mut().unwrap().remove("uncertainty");
    assert!(serde_json::from_value::<ExplicitRecovery>(old).is_err());
    let mut old = serde_json::to_value(&grant).unwrap();
    old.as_object_mut().unwrap().remove("max_elapsed_error_ppb");
    assert!(serde_json::from_value::<ExplicitRecovery>(old).is_err());
}

#[test]
fn one_shot_wire_upgrade_preserves_sealed_v3_authority_anchor_without_protocol_downgrade() {
    let dir = directory();
    let original = anchor(1, 12345);
    // Independently construct the exact previously shipped-to-source record
    // format, not the current encoder. Real AEAD and padded on-disk envelope.
    let plain = serde_json::to_vec(&serde_json::json!({"version": 3,
        "binding": binding(), "anchor": original}))
    .unwrap();
    let sealed = crate::storage_crypto::seal(&plain, &[9; 32]).unwrap();
    let mut bytes = vec![0; 8192];
    bytes[..4].copy_from_slice(&(sealed.len() as u32).to_be_bytes());
    bytes[4..4 + sealed.len()].copy_from_slice(&sealed);
    let path = dir.path().join("anchor");
    std::fs::write(&path, &bytes).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut service =
        AuthorityService::new(AuthorityStore::recover(dir.path(), [9; 32], binding()).unwrap());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(
        loaded(service.execute_fixture([1; 32], Operation::Load).unwrap()).unwrap(),
        Some(original.clone())
    );
    let (client, server) = pair();
    let old = Request {
        version: 3,
        binding: binding(),
        session: [3; 32],
        sequence: 1,
        operation: Operation::Load,
    };
    send_packet(
        &client,
        &serde_json::to_vec(&old).unwrap(),
        deadline().unwrap(),
    )
    .unwrap();
    let mut session = Session::fixture(server, peer(), binding()).unwrap();
    assert!(service.serve_one(&mut session).is_err());
    let mut next = original.clone();
    next.watermark += 1;
    service
        .execute_fixture([1; 32], Operation::Preflight { next: next.clone() })
        .unwrap();
    service
        .execute_fixture(
            [1; 32],
            Operation::CompareAndAdvance {
                expected: Some(original),
                next: next.clone(),
            },
        )
        .unwrap();
    drop(service);
    let mut service =
        AuthorityService::new(AuthorityStore::recover(dir.path(), [9; 32], binding()).unwrap());
    assert_eq!(
        loaded(service.execute_fixture([1; 32], Operation::Load).unwrap()).unwrap(),
        Some(next)
    );
}
