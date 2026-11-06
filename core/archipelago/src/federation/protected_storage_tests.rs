use super::*;
use serde_json::json;
use std::os::unix::fs::PermissionsExt;

// Test-only authority, deliberately not exported as a production Fence.
#[derive(Default)]
struct TestFence {
    value: Option<Anchor>,
    fail_advance: bool,
}
impl Fence for TestFence {
    fn preflight(&mut self, _: &Anchor) -> Result<()> {
        Ok(())
    }
    fn load(&mut self) -> Result<Option<Anchor>> {
        Ok(self.value.clone())
    }
    fn compare_and_advance(&mut self, expected: Option<&Anchor>, next: &Anchor) -> Result<()> {
        ensure!(!self.fail_advance, "injected fence failure");
        ensure!(self.value.as_ref() == expected, "fence CAS mismatch");
        self.value = Some(next.clone());
        Ok(())
    }
}

fn fixture() -> (tempfile::TempDir, TestFence, ProtectedStore) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let first = Prepared::new(empty(), [3; 32], 1, 20, &[7; 32]).unwrap();
    let mut fence = TestFence::default();
    let store = ProtectedStore::provision(dir.path(), [7; 32], first, &mut fence).unwrap();
    (dir, fence, store)
}

#[test]
fn dropped_store_releases_lock_with_inherited_open_description() {
    let (dir, mut fence, store) = fixture();
    let anchor = store.current().clone();
    let before = std::fs::read(dir.path().join(slot(&anchor))).unwrap();
    // dup and fork share the same open file description/flock. Hold that
    // reference deterministically instead of racing a parallel child's exec.
    let inherited = store.dir.try_clone().unwrap();
    assert!(ProtectedStore::recover(dir.path(), [7; 32], &mut fence).is_err());
    drop(store);
    let (recovered, snapshot) = ProtectedStore::recover(dir.path(), [7; 32], &mut fence).unwrap();
    assert_eq!(recovered.current(), &anchor);
    assert!(snapshot.known.is_empty());
    assert_eq!(
        std::fs::read(dir.path().join(slot(&anchor))).unwrap(),
        before
    );
    assert!(ProtectedStore::recover(dir.path(), [7; 32], &mut fence).is_err());
    drop(inherited);
    assert!(ProtectedStore::recover(dir.path(), [7; 32], &mut fence).is_err());
    drop(recovered);
    assert!(ProtectedStore::recover(dir.path(), [7; 32], &mut fence).is_ok());
}

#[test]
fn durable_rotations_keep_only_current_and_prior() {
    let (dir, mut fence, mut store) = fixture();
    for revision in 2..8 {
        let prepared = store.prepare(empty(), 20).unwrap();
        assert_eq!(prepared.anchor().revision, revision);
        store.commit(prepared, &mut fence).unwrap();
        let names = inventory(&store.dir).unwrap();
        assert_eq!(
            names.iter().filter(|n| SLOTS.contains(&n.as_str())).count(),
            2
        );
        assert!(!names.iter().any(|n| n == TEMP));
    }
    drop(store);
    let (store, snapshot) = ProtectedStore::recover(dir.path(), [7; 32], &mut fence).unwrap();
    assert_eq!(store.current().revision, 7);
    assert!(snapshot.known.is_empty());
}

#[test]
fn verified_cache_rechecks_current_and_prior_bytes_before_commit() {
    for corrupt_prior in [false, true] {
        let (dir, mut fence, mut store) = fixture();
        let previous = store.current().clone();
        let prepared = store.prepare(empty(), 21).unwrap();
        store.commit(prepared, &mut fence).unwrap();
        let current = store.current().clone();
        let target = if corrupt_prior { &previous } else { &current };
        assert!(store.verified.contains(target));
        let path = dir.path().join(slot(target));
        let mut raw = std::fs::read(&path).unwrap();
        *raw.last_mut().unwrap() ^= 1;
        std::fs::write(&path, &raw).unwrap(); // Same size and same inode.
        let prepared = store.prepare(empty(), 22).unwrap();
        assert!(store.commit(prepared, &mut fence).is_err());
        assert_eq!(fence.value.as_ref(), Some(&current));
        assert_eq!(std::fs::read(&path).unwrap(), raw);
        assert!(store.verified.len() <= 3);
    }
}

#[test]
fn fully_written_intent_recovers_without_rollback() {
    let (dir, mut fence, mut store) = fixture();
    let prepared = store.prepare(empty(), 21).unwrap();
    fence.fail_advance = true;
    assert!(store.commit(prepared, &mut fence).is_err());
    assert!(store.prepare(empty(), 21).is_err());
    drop(store);
    fence.fail_advance = false;
    let (store, _) = ProtectedStore::recover(dir.path(), [7; 32], &mut fence).unwrap();
    assert_eq!(store.current().revision, 2);
    assert_eq!(store.current().watermark, 21);
}

#[test]
fn refence_preserves_snapshot_bytes_and_recovers_the_higher_floor() {
    let (dir, mut fence, mut store) = fixture();
    let original = store.current().clone();
    let bytes = std::fs::read(dir.path().join(slot(&original))).unwrap();
    let next = store.refence(25, &mut fence).unwrap();
    assert_eq!(next.revision, original.revision);
    assert_eq!(next.digest, original.digest);
    assert_eq!(next.watermark, 25);
    assert_eq!(std::fs::read(dir.path().join(slot(&next))).unwrap(), bytes);
    assert!(store.refence(24, &mut fence).is_err());
    let mut substituted = next.clone();
    substituted.digest[0] ^= 1;
    assert!(validate_transition(Some(&next), &substituted).is_err());
    drop(store);
    let (mut store, _) = ProtectedStore::recover(dir.path(), [7; 32], &mut fence).unwrap();
    assert_eq!(store.current(), &next);
    assert!(store.prepare(empty(), 24).is_err());
    let prepared = store.prepare(empty(), 25).unwrap();
    assert_eq!(prepared.anchor().revision, original.revision + 1);
    store.commit(prepared, &mut fence).unwrap();
}

#[test]
fn interrupted_refence_recovers_exact_digest_without_rewriting_payload() {
    for committed_before_loss in [false, true] {
        struct InterruptedFence {
            inner: TestFence,
            after: bool,
        }
        impl Fence for InterruptedFence {
            fn load(&mut self) -> Result<Option<Anchor>> {
                self.inner.load()
            }
            fn preflight(&mut self, next: &Anchor) -> Result<()> {
                self.inner.preflight(next)
            }
            fn compare_and_advance(
                &mut self,
                expected: Option<&Anchor>,
                next: &Anchor,
            ) -> Result<()> {
                if self.after {
                    self.inner.compare_and_advance(expected, next)?;
                }
                bail!("injected refence receipt loss")
            }
        }
        let (dir, fence, mut store) = fixture();
        let original = store.current().clone();
        let bytes = std::fs::read(dir.path().join(slot(&original))).unwrap();
        let mut interrupted = InterruptedFence {
            inner: fence,
            after: committed_before_loss,
        };
        assert!(store.refence(25, &mut interrupted).is_err());
        assert!(store.refence(25, &mut interrupted).is_err());
        drop(store);
        let (store, _) =
            ProtectedStore::recover(dir.path(), [7; 32], &mut interrupted.inner).unwrap();
        assert_eq!(store.current().watermark, 25);
        assert_eq!(store.current().digest, original.digest);
        assert_eq!(store.current().revision, original.revision);
        assert_eq!(
            std::fs::read(dir.path().join(slot(&original))).unwrap(),
            bytes
        );
    }
}

#[test]
fn refence_after_slow_durability_uses_fresh_time_and_never_extends_horizon() {
    use crate::federation::clock_fence::{
        ClockFence, ClockSample, DurableFence, Fault, OriginalHorizon, QualifiedClock, Watermark,
    };
    use std::collections::VecDeque;
    use std::time::Duration;
    struct Clock(VecDeque<ClockSample>);
    impl QualifiedClock for Clock {
        fn recover(&mut self, _: Watermark) -> std::result::Result<ClockSample, Fault> {
            self.sample()
        }
        fn sample(&mut self) -> std::result::Result<ClockSample, Fault> {
            Ok(self.0.pop_front().unwrap())
        }
    }
    struct DiskFloor(ProtectedStore, TestFence);
    impl DurableFence for DiskFloor {
        fn recover(&mut self) -> std::result::Result<Watermark, Fault> {
            Ok(Watermark::from_seconds(self.0.current().watermark))
        }
        fn compare_and_commit(
            &mut self,
            expected: Watermark,
            next: Watermark,
        ) -> std::result::Result<Watermark, Fault> {
            assert_eq!(self.0.current().watermark, expected.seconds());
            self.0
                .refence(next.seconds(), &mut self.1)
                .map_err(|_| Fault::FenceUnavailable)?;
            Ok(next)
        }
    }
    let horizon = OriginalHorizon::from_signed_origin(20).unwrap();
    for expired in [false, true] {
        let (dir, mut fence, mut store) = fixture();
        let start = if expired { horizon.horizon() } else { 20 };
        store.refence(start, &mut fence).unwrap();
        let original = store.current().clone();
        let bytes = std::fs::read(dir.path().join(slot(&original))).unwrap();
        // Deterministic two-second durable-write delay, not a wall-clock race.
        let samples = [
            (start, 0),
            (start, 0),
            (start + 2, 2),
            (start + 2, 2),
            (start + 2, 2),
        ]
        .into_iter()
        .map(|(wall, monotonic)| ClockSample {
            wall: Duration::from_secs(wall),
            monotonic: Duration::from_secs(monotonic),
            domain: [4; 16],
        })
        .collect();
        let mut clock = ClockFence::recover(Clock(samples), DiskFloor(store, fence)).unwrap();
        let mut effects = 0;
        let result = clock.at_final_live_effect_refenced(horizon, || {
            effects += 1;
            Ok(())
        });
        assert_eq!(result, if expired { Err(Fault::Expired) } else { Ok(()) });
        assert_eq!(effects, if expired { 0 } else { 1 });
        assert_eq!(
            clock.durable_watermark().seconds(),
            if expired { start } else { start + 2 }
        );
        assert_eq!(
            std::fs::read(dir.path().join(slot(&original))).unwrap(),
            bytes
        );
    }
}

#[test]
fn torn_target_freezes_instead_of_restoring_prior() {
    let (dir, mut fence, mut store) = fixture();
    let prepared = store.prepare(empty(), 21).unwrap();
    let target = slot(prepared.anchor());
    fence.fail_advance = true;
    assert!(store.commit(prepared, &mut fence).is_err());
    drop(store);
    std::fs::write(dir.path().join(target), b"torn").unwrap();
    fence.fail_advance = false;
    assert!(ProtectedStore::recover(dir.path(), [7; 32], &mut fence).is_err());
    assert_eq!(fence.value.as_ref().unwrap().revision, 1);
    assert!(dir.path().join("snapshot.1").exists());
}

#[test]
fn control_temporary_preserved_and_no_fourth_snapshot_created() {
    let (dir, mut fence, store) = fixture();
    let mut temp = at(
        &store.dir,
        TEMP,
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
    )
    .unwrap();
    temp.write_all(b"interrupted").unwrap();
    drop(store);
    assert!(ProtectedStore::recover(dir.path(), [7; 32], &mut fence).is_err());
    assert_eq!(
        std::fs::read(dir.path().join(TEMP)).unwrap(),
        b"interrupted"
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[test]
fn independent_fence_rollback_is_refused() {
    let (dir, mut fence, mut store) = fixture();
    let old = fence.value.clone();
    let prepared = store.prepare(empty(), 20).unwrap();
    store.commit(prepared, &mut fence).unwrap();
    drop(store);
    fence.value = old;
    assert!(ProtectedStore::recover(dir.path(), [7; 32], &mut fence).is_err());
}

#[test]
fn foreign_member_and_symlink_are_refused_without_cleanup() {
    let (dir, mut fence, store) = fixture();
    drop(store);
    let foreign = dir.path().join("unexpected");
    std::fs::write(&foreign, b"preserve").unwrap();
    assert!(ProtectedStore::recover(dir.path(), [7; 32], &mut fence).is_err());
    assert_eq!(std::fs::read(&foreign).unwrap(), b"preserve");
    std::fs::remove_file(&foreign).unwrap();
    std::os::unix::fs::symlink(dir.path().join("snapshot.1"), dir.path().join("snapshot.2"))
        .unwrap();
    assert!(ProtectedStore::recover(dir.path(), [7; 32], &mut fence).is_err());
    assert!(dir.path().join("snapshot.2").is_symlink());
}

#[test]
fn oversized_sparse_snapshot_is_refused_before_read_allocation() {
    let (dir, mut fence, store) = fixture();
    let file = at(&store.dir, "snapshot.1", libc::O_WRONLY).unwrap();
    file.set_len(SNAPSHOT_BYTES as u64 + 1).unwrap();
    drop(store);
    assert!(ProtectedStore::recover(dir.path(), [7; 32], &mut fence).is_err());
}

#[test]
fn duplicate_owner_and_watermark_regression_refused() {
    let (dir, mut fence, store) = fixture();
    assert!(ProtectedStore::recover(dir.path(), [7; 32], &mut fence).is_err());
    assert!(store.prepare(empty(), 19).is_err());
    assert!(store.prepare(empty(), 20).is_ok());
}

#[test]
fn committed_corruption_or_wrong_key_is_not_empty_state() {
    let (dir, mut fence, store) = fixture();
    drop(store);
    assert!(ProtectedStore::recover(dir.path(), [8; 32], &mut fence).is_err());
    let path = dir.path().join("snapshot.1");
    let mut bytes = std::fs::read(&path).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(&path, bytes).unwrap();
    assert!(ProtectedStore::recover(dir.path(), [7; 32], &mut fence).is_err());
}

#[test]
fn lost_fence_reply_recovers_the_same_target() {
    let (dir, mut fence, mut store) = fixture();
    let prepared = store.prepare(empty(), 21).unwrap();
    let next = prepared.anchor().clone();
    fence.fail_advance = true;
    assert!(store.commit(prepared, &mut fence).is_err());
    drop(store);
    // Emulate the separately durable fence having committed before reply loss.
    fence.value = Some(next.clone());
    fence.fail_advance = false;
    let (store, _) = ProtectedStore::recover(dir.path(), [7; 32], &mut fence).unwrap();
    assert_eq!(store.current(), &next);
}

#[test]
fn transition_blocks_are_reserved_for_actual_serialized_bytes() {
    let (_dir, _fence, store) = fixture();
    let file = at(&store.dir, "snapshot.1", libc::O_RDONLY).unwrap();
    let metadata = file.metadata().unwrap();
    assert!(metadata.blocks() * 512 >= metadata.len());
    assert!(reserve_file(&file, 0).is_err());
    assert!(reserve_file(&file, SNAPSHOT_BYTES + 1).is_err());
}

fn empty() -> Snapshot {
    Snapshot {
        known: vec![],
        payloads: vec![],
        unknown: vec![],
        metadata: json!({}),
    }
}

#[test]
fn actual_serialization_counts_escaping_and_delimiters() {
    let mut state = empty();
    state.known.push(json!({"id": "\"\\\n"}));
    let sizes = state.account().unwrap();
    assert_eq!(sizes.known, serde_json::to_vec(&state.known).unwrap().len());
    assert!(sizes.known > 3);
}

#[test]
fn slots_include_terminal_resource_holders() {
    let mut state = empty();
    state.payloads = vec![json!({"terminal":true,"unresolved":true}); 1024];
    assert!(state.account().is_ok());
    state.payloads.push(json!({"terminal":true}));
    assert!(state.account().is_err());
}

#[test]
fn independent_unknown_pool_cannot_borrow_known_capacity() {
    let mut state = empty();
    state.unknown = vec![json!({}); 513];
    assert!(state.account().is_err());
}

#[test]
fn exact_record_limit_includes_array_delimiter_reservation() {
    let mut state = empty();
    // JSON string quotes plus one reserved separator must fit 2048.
    state.known.push(json!("x".repeat(2045)));
    assert!(state.account().is_ok());
    state.known[0] = json!("x".repeat(2046));
    assert!(state.account().is_err());
}

#[test]
fn raw_event_objects_are_not_escaped_event_strings() {
    let state = Snapshot {
        payloads: vec![json!({"proof":{"content":"quoted \""}})],
        ..empty()
    };
    let prepared = Prepared::new(state, [3; 32], 1, 20, &[7; 32]).unwrap();
    let bytes = crate::storage_crypto::open(&prepared.encrypted, &[7; 32]).unwrap();
    let decoded: Envelope = serde_json::from_slice(&bytes).unwrap();
    assert!(decoded.snapshot.payloads[0]["proof"].is_object());
    assert_eq!(prepared.encrypted.len(), bytes.len() + 28);
    assert!(crate::storage_crypto::open(&prepared.encrypted, &[8; 32]).is_err());
}

#[test]
fn capacity_gate_requires_both_bytes_and_inodes() {
    assert!(check_capacity(FLOOR_BYTES, FLOOR_INODES).is_ok());
    assert!(check_capacity(FLOOR_BYTES - 1, FLOOR_INODES).is_err());
    assert!(check_capacity(FLOOR_BYTES, FLOOR_INODES - 1).is_err());
}

#[test]
fn bounded_serializer_refuses_before_growing_past_limit() {
    let mut writer = Bounded(Vec::new(), 4);
    assert!(std::io::Write::write_all(&mut writer, b"1234").is_ok());
    assert!(std::io::Write::write_all(&mut writer, b"5").is_err());
    assert_eq!(writer.0.len(), 4);
}

#[test]
fn maximum_policy_pools_leave_envelope_budget() {
    assert_eq!(
        KNOWN_COUNT * COMPACT_BYTES
            + PAYLOAD_COUNT * PAYLOAD_BYTES
            + UNKNOWN_COUNT * COMPACT_BYTES
            + ENVELOPE_BYTES,
        PLAINTEXT_BYTES
    );
    assert_eq!(SNAPSHOT_BYTES, PLAINTEXT_BYTES + 28);
    assert!(3 * SNAPSHOT_BYTES + CONTROL_BYTES < FLOOR_BYTES as usize);
}
