//! Authored runtime vectors. NOT EXECUTED by the source-only lane.
use super::*;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};

#[test]
fn bounded_refence_never_repeats_effect_or_extends_horizon() {
    let mut clock = engine(
        1000,
        vec![
            sample(1000, 0),
            sample(1000, 0),
            sample(1001, 1),
            sample(1001, 1),
            sample(1001, 1),
        ],
    )
    .unwrap();
    let mut effects = 0;
    clock
        .at_final_live_effect_refenced(OriginalHorizon::from_signed_origin(1000).unwrap(), || {
            effects += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(effects, 1);
    let horizon = OriginalHorizon::from_signed_origin(1000).unwrap();
    let h = horizon.horizon();
    let mut clock = engine(h, vec![sample(h, 0), sample(h, 0), sample(h + 1, 1)]).unwrap();
    assert_eq!(
        clock.at_final_live_effect_refenced(horizon, || {
            effects += 1;
            Ok(())
        }),
        Err(Fault::Expired)
    );
    assert_eq!(effects, 1);
}

#[test]
fn admission_time_commits_floor_but_crossed_second_is_not_a_permit() {
    let mut clock = engine(
        1000,
        vec![
            sample(1000, 0),
            sample(1001, 1),
            sample(1002, 2),
            sample(1002, 2),
            sample(1002, 2),
        ],
    )
    .unwrap();
    assert_eq!(clock.validated_time(), Err(Fault::RefenceRequired));
    assert_eq!(clock.durable_watermark().seconds(), 1001);
    assert_eq!(clock.validated_time(), Ok(1002));
    assert_eq!(clock.fence.writes, vec![(1000, 1001), (1001, 1002)]);
}

#[test]
fn admission_observations_do_not_reanchor_tolerated_drift() {
    let mut clock = engine(
        1000,
        vec![
            sample(1000, 0),
            sample(1300, 0),
            sample(1300, 0),
            sample(1600, 0),
        ],
    )
    .unwrap();
    assert_eq!(clock.validated_time(), Ok(1000));
    assert_eq!(clock.validated_time(), Err(Fault::ClockDiscontinuity));
    assert!(clock.is_frozen());
}

#[test]
fn effect_then_panic_freezes_and_refuses_subsequent_calls() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    let mut clock = engine(1000, vec![sample(1000, 0); 7]).unwrap();
    let mut effects = 0;
    let panic = catch_unwind(AssertUnwindSafe(|| {
        clock.at_final_live_effect(origin, || {
            effects += 1;
            panic!("effect committed before unwind");
        })
    }));
    assert!(panic.is_err());
    assert_eq!(effects, 1);
    assert!(clock.is_frozen());
    let remaining = clock.clock.samples.len();
    assert_eq!(
        clock.at_final_live_effect(origin, || {
            effects += 1;
            Ok(())
        }),
        Err(Fault::Frozen)
    );
    assert_eq!(
        clock.at_final_prune(origin, false, || {
            effects += 1;
            Ok(())
        }),
        Err(Fault::Frozen)
    );
    assert_eq!(effects, 1);
    assert_eq!(clock.clock.samples.len(), remaining);
    assert_eq!(clock.fence.writes, vec![(1000, 1000)]);
}

#[test]
fn prune_then_panic_freezes_and_refuses_subsequent_calls() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    let after = origin.retain_through() + 1;
    let mut clock = engine(after, vec![sample(after, 0); 7]).unwrap();
    let mut deletions = 0;
    let panic = catch_unwind(AssertUnwindSafe(|| {
        clock.at_final_prune(origin, false, || {
            deletions += 1;
            panic!("prune committed before unwind");
        })
    }));
    assert!(panic.is_err());
    assert_eq!(deletions, 1);
    assert!(clock.is_frozen());
    let remaining = clock.clock.samples.len();
    assert_eq!(
        clock.at_final_prune(origin, false, || {
            deletions += 1;
            Ok(())
        }),
        Err(Fault::Frozen)
    );
    assert_eq!(
        clock.at_final_live_effect(origin, || {
            deletions += 1;
            Ok(())
        }),
        Err(Fault::Frozen)
    );
    assert_eq!(deletions, 1);
    assert_eq!(clock.clock.samples.len(), remaining);
    assert_eq!(clock.fence.writes, vec![(after, after)]);
}

#[test]
fn committed_fence_then_panic_freezes_and_refuses_subsequent_calls() {
    struct CommitThenPanic {
        watermark: Watermark,
        writes: usize,
    }
    impl DurableFence for CommitThenPanic {
        fn recover(&mut self) -> Result<Watermark, Fault> {
            Ok(self.watermark)
        }
        fn compare_and_commit(
            &mut self,
            expected: Watermark,
            next: Watermark,
        ) -> Result<Watermark, Fault> {
            assert_eq!(expected, self.watermark);
            self.watermark = next;
            self.writes += 1;
            panic!("fixture durable commit before receipt unwind");
        }
    }
    // Exercise the shared commit boundary through BOTH public entry points.
    for prune in [false, true] {
        let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
        let start = if prune { origin.retain_through() } else { 1000 };
        let mut samples = vec![sample(start, 0)];
        samples.extend(vec![sample(start + 1, 1); 6]);
        let mut clock = ClockFence::recover(
            FixtureClock {
                samples: samples.into(),
            },
            CommitThenPanic {
                watermark: Watermark::from_seconds(start),
                writes: 0,
            },
        )
        .unwrap();
        let mut effects = 0;
        let panic = catch_unwind(AssertUnwindSafe(|| {
            if prune {
                clock.at_final_prune(origin, false, || {
                    effects += 1;
                    Ok(())
                })
            } else {
                clock.at_final_live_effect(origin, || {
                    effects += 1;
                    Ok(())
                })
            }
        }));
        assert!(panic.is_err());
        assert!(clock.is_frozen());
        assert_eq!(clock.fence.watermark.seconds(), start + 1);
        // The local watermark remains the last acknowledged receipt, not proof
        // that no higher durable write happened before the unwind.
        assert_eq!(clock.durable_watermark().seconds(), start);
        let remaining = clock.clock.samples.len();
        assert_eq!(
            clock.at_final_live_effect(origin, || {
                effects += 1;
                Ok(())
            }),
            Err(Fault::Frozen)
        );
        assert_eq!(
            clock.at_final_prune(origin, false, || {
                effects += 1;
                Ok(())
            }),
            Err(Fault::Frozen)
        );
        assert_eq!(effects, 0);
        assert_eq!(clock.fence.writes, 1);
        assert_eq!(clock.clock.samples.len(), remaining);
    }
}

#[test]
fn verified_success_clears_poison_for_repeated_same_second_operations() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    for prune in [false, true] {
        let now = if prune {
            origin.retain_through() + 1
        } else {
            origin.horizon()
        };
        let mut clock = engine(now, vec![sample(now, 0); 5]).unwrap();
        let mut effects = 0;
        for _ in 0..2 {
            let result = if prune {
                clock.at_final_prune(origin, false, || {
                    effects += 1;
                    Ok(())
                })
            } else {
                clock.at_final_live_effect(origin, || {
                    effects += 1;
                    Ok(())
                })
            };
            assert_eq!(result, Ok(()));
            assert!(!clock.is_frozen());
        }
        assert_eq!(effects, 2);
        assert_eq!(clock.fence.writes, vec![(now, now), (now, now)]);
    }
}

#[test]
fn returned_prune_error_still_freezes_and_refuses_retry() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    let after = origin.retain_through() + 1;
    let mut clock = engine(after, vec![sample(after, 0); 5]).unwrap();
    assert_eq!(
        clock.at_final_prune(origin, false, || Err(Fault::FenceUnavailable)),
        Err(Fault::EffectUncertain)
    );
    assert!(clock.is_frozen());
    assert_eq!(
        clock.at_final_prune(origin, false, || panic!("retry")),
        Err(Fault::Frozen)
    );
    assert_eq!(clock.fence.writes, vec![(after, after)]);
}

struct FixtureClock {
    samples: VecDeque<Result<ClockSample, Fault>>,
}
impl QualifiedClock for FixtureClock {
    fn recover(&mut self, _: Watermark) -> Result<ClockSample, Fault> {
        self.sample()
    }
    fn sample(&mut self) -> Result<ClockSample, Fault> {
        self.samples.pop_front().expect("fixture sample exhausted")
    }
}
struct FixtureFence {
    watermark: Watermark,
    writes: Vec<(u64, u64)>,
    fail: bool,
}
impl DurableFence for FixtureFence {
    fn recover(&mut self) -> Result<Watermark, Fault> {
        Ok(self.watermark)
    }
    fn compare_and_commit(
        &mut self,
        expected: Watermark,
        next: Watermark,
    ) -> Result<Watermark, Fault> {
        self.writes.push((expected.seconds(), next.seconds()));
        if self.fail || expected != self.watermark {
            return Err(Fault::FenceUnavailable);
        }
        self.watermark = next;
        Ok(next)
    }
}
fn sample(wall: u64, mono: u64) -> Result<ClockSample, Fault> {
    Ok(ClockSample {
        wall: Duration::from_secs(wall),
        monotonic: Duration::from_secs(mono),
        domain: [7; 16],
    })
}
fn engine(
    w: u64,
    samples: Vec<Result<ClockSample, Fault>>,
) -> Result<ClockFence<FixtureClock, FixtureFence>, Fault> {
    ClockFence::recover(
        FixtureClock {
            samples: samples.into(),
        },
        FixtureFence {
            watermark: Watermark::from_seconds(w),
            writes: vec![],
            fail: false,
        },
    )
}

#[test]
fn serialization_is_exact_versioned_and_bounded() {
    for value in [0, 1, u64::MAX] {
        let w = Watermark::from_seconds(value);
        assert_eq!(Watermark::decode(&w.encode()), Ok(w));
        assert_eq!(w.encode().len(), 16);
    }
    assert_eq!(Watermark::decode(&[]), Err(Fault::InvalidEncoding));
    let mut corrupt = Watermark::from_seconds(7).encode();
    corrupt[7] = 2;
    assert_eq!(Watermark::decode(&corrupt), Err(Fault::InvalidEncoding));
    let mut extra = Watermark::from_seconds(7).encode().to_vec();
    extra.push(0);
    assert_eq!(Watermark::decode(&extra), Err(Fault::InvalidEncoding));
}

#[test]
fn prune_only_strictly_after_margin_and_never_unresolved() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    let r = origin.retain_through();
    let mut clock = engine(
        r,
        vec![
            sample(r, 0),
            sample(r, 0),
            sample(r + 1, 1),
            sample(r + 1, 1),
        ],
    )
    .unwrap();
    assert_eq!(
        clock.at_final_prune(origin, false, || panic!("retained")),
        Err(Fault::Retained)
    );
    assert_eq!(
        clock.at_final_prune(origin, true, || panic!("unresolved")),
        Err(Fault::UnresolvedEffects)
    );
    assert_eq!(clock.at_final_prune(origin, false, || Ok(())), Ok(()));
    assert_eq!(clock.fence.writes, vec![(r, r + 1)]);
}

#[test]
fn original_origin_not_receipt_or_retry_time_controls_expiry() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    let h = origin.horizon();
    let mut clock = engine(h, vec![sample(h, 0), sample(h + 1, 1)]).unwrap();
    assert_eq!(
        clock.at_final_live_effect(origin, || panic!("expired")),
        Err(Fault::Expired)
    );
    assert!(clock.fence.writes.is_empty());
}

#[test]
fn final_effect_rechecks_after_durable_write_crosses_horizon() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    let h = origin.horizon();
    let mut clock = engine(h, vec![sample(h, 0), sample(h, 0), sample(h + 1, 1)]).unwrap();
    assert_eq!(
        clock.at_final_live_effect(origin, || panic!("late effect")),
        Err(Fault::Expired)
    );
    assert_eq!(clock.durable_watermark().seconds(), h);
}

#[test]
fn second_advanced_during_fsync_requires_refence_not_stale_authority() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    let mut clock = engine(
        1000,
        vec![
            sample(1000, 0),
            sample(1001, 1),
            sample(1002, 2),
            sample(1002, 2),
            sample(1002, 2),
        ],
    )
    .unwrap();
    assert_eq!(
        clock.at_final_live_effect(origin, || panic!("stale W")),
        Err(Fault::RefenceRequired)
    );
    assert_eq!(clock.at_final_live_effect(origin, || Ok(())), Ok(()));
    assert_eq!(clock.fence.writes, vec![(1000, 1001), (1001, 1002)]);
}

#[test]
fn future_origin_has_zero_allowance_even_with_tolerated_wall_drift() {
    let mut clock = engine(1000, vec![sample(1000, 0), sample(1300, 0)]).unwrap();
    let origin = OriginalHorizon::from_signed_origin(1001).unwrap();
    assert_eq!(
        clock.at_final_live_effect(origin, || panic!("future")),
        Err(Fault::FutureOrigin)
    );
    assert!(clock.fence.writes.is_empty());
}

#[test]
fn exactly_positive_and_negative_300_are_tolerated_without_moving_anchor() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    for wall in [710, 1310] {
        let mut clock = engine(
            1000,
            vec![sample(1000, 0), sample(wall, 10), sample(wall, 10)],
        )
        .unwrap();
        assert_eq!(clock.at_final_live_effect(origin, || Ok(())), Ok(()));
        assert_eq!(clock.durable_watermark().seconds(), 1010);
        assert_eq!(clock.anchor.wall, Duration::from_secs(1000));
    }
}

#[test]
fn drift_above_300_freezes_before_any_write_and_remains_frozen() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    for wall in [709, 1311] {
        let mut clock = engine(
            1000,
            vec![sample(1000, 0), sample(wall, 10), sample(1010, 10)],
        )
        .unwrap();
        assert_eq!(
            clock.at_final_live_effect(origin, || panic!("drift")),
            Err(Fault::ClockDiscontinuity)
        );
        assert!(clock.is_frozen());
        assert_eq!(
            clock.at_final_live_effect(origin, || panic!("auto thaw")),
            Err(Fault::Frozen)
        );
        assert!(clock.fence.writes.is_empty());
    }
}

#[test]
fn fractional_drift_above_300_is_not_truncated_to_tolerance() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    let mut bad = sample(1300, 0).unwrap();
    bad.wall += Duration::from_nanos(1);
    let mut clock = engine(1000, vec![sample(1000, 0), Ok(bad)]).unwrap();
    assert_eq!(
        clock.at_final_live_effect(origin, || panic!("fractional drift")),
        Err(Fault::ClockDiscontinuity)
    );
}

#[test]
fn repeated_tolerated_jumps_cannot_ratchet_original_anchor() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    let mut clock = engine(
        1000,
        vec![
            sample(1000, 0),
            sample(1210, 10),
            sample(1210, 10),
            sample(1420, 20),
        ],
    )
    .unwrap();
    assert_eq!(clock.at_final_live_effect(origin, || Ok(())), Ok(()));
    assert_eq!(
        clock.at_final_live_effect(origin, || panic!("ratchet")),
        Err(Fault::ClockDiscontinuity)
    );
    assert_eq!(clock.fence.writes, vec![(1000, 1010)]);
}

#[test]
fn monotonic_regression_relative_to_last_sample_freezes() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    let mut clock = engine(
        1000,
        vec![
            sample(1000, 0),
            sample(1010, 10),
            sample(1010, 10),
            sample(1009, 9),
        ],
    )
    .unwrap();
    assert_eq!(clock.at_final_live_effect(origin, || Ok(())), Ok(()));
    assert_eq!(
        clock.at_final_live_effect(origin, || panic!("regression")),
        Err(Fault::MonotonicRegression)
    );
}

#[test]
fn reboot_domain_change_freezes_instead_of_reanchoring() {
    let mut changed = sample(1000, 0).unwrap();
    changed.domain = [8; 16];
    let mut clock = engine(1000, vec![sample(1000, 0), Ok(changed)]).unwrap();
    assert_eq!(
        clock.at_final_live_effect(
            OriginalHorizon::from_signed_origin(1000).unwrap(),
            || panic!("reboot")
        ),
        Err(Fault::ClockDomainChanged)
    );
}

#[test]
fn recovery_below_durable_watermark_refuses() {
    assert!(matches!(
        engine(1001, vec![sample(1000, 0)]),
        Err(Fault::RecoveryBelowWatermark)
    ));
}

#[test]
fn clock_failure_freezes_and_cannot_publish() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    let mut clock = engine(1000, vec![sample(1000, 0), Err(Fault::ClockUnavailable)]).unwrap();
    assert_eq!(
        clock.at_final_live_effect(origin, || panic!("no clock")),
        Err(Fault::ClockUnavailable)
    );
    assert!(clock.is_frozen());
    assert!(clock.fence.writes.is_empty());
}

#[test]
fn uncertain_commit_never_calls_effect_and_latches_freeze() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    let mut clock = engine(1000, vec![sample(1000, 0), sample(1001, 1)]).unwrap();
    clock.fence.fail = true;
    assert_eq!(
        clock.at_final_live_effect(origin, || panic!("uncommitted")),
        Err(Fault::FenceUnavailable)
    );
    assert_eq!(clock.durable_watermark().seconds(), 1000);
    assert!(clock.is_frozen());
}

#[test]
fn post_commit_clock_discontinuity_blocks_effect() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    let mut clock = engine(
        1000,
        vec![sample(1000, 0), sample(1001, 1), sample(1302, 1)],
    )
    .unwrap();
    assert_eq!(
        clock.at_final_live_effect(origin, || panic!("post fsync jump")),
        Err(Fault::ClockDiscontinuity)
    );
    assert_eq!(clock.durable_watermark().seconds(), 1001);
}

#[test]
fn suspend_elapsed_time_expires_not_renews_request() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    let after = origin.horizon() + 1;
    let mut clock = engine(
        1000,
        vec![sample(1000, 0), sample(after, LIFETIME_SECONDS + 1)],
    )
    .unwrap();
    assert_eq!(
        clock.at_final_live_effect(origin, || panic!("expired in suspend")),
        Err(Fault::Expired)
    );
}

#[test]
fn all_horizon_arithmetic_is_checked_before_effects() {
    assert_eq!(
        OriginalHorizon::from_signed_origin(u64::MAX),
        Err(Fault::ArithmeticOverflow)
    );
    assert_eq!(
        OriginalHorizon::from_signed_origin(u64::MAX - LIFETIME_SECONDS),
        Err(Fault::ArithmeticOverflow)
    );
    assert!(
        OriginalHorizon::from_signed_origin(u64::MAX - LIFETIME_SECONDS - RETENTION_SECONDS)
            .is_ok()
    );
}

#[test]
fn trajectory_overflow_freezes() {
    let mut clock = engine(u64::MAX, vec![sample(u64::MAX, 0), sample(u64::MAX, 1)]).unwrap();
    assert_eq!(clock.observe(), Err(Fault::ArithmeticOverflow));
    assert!(clock.is_frozen());
}

#[test]
fn already_committed_effect_is_not_regranted_after_expiry() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    let h = origin.horizon();
    let mut clock = engine(
        h,
        vec![sample(h, 0), sample(h, 0), sample(h, 0), sample(h + 1, 1)],
    )
    .unwrap();
    let mut grants = 0;
    assert_eq!(
        clock.at_final_live_effect(origin, || {
            grants += 1;
            Ok(())
        }),
        Ok(())
    );
    assert_eq!(
        clock.at_final_live_effect(origin, || {
            grants += 1;
            Ok(())
        }),
        Err(Fault::Expired)
    );
    assert_eq!(grants, 1);
    // Real committed-effect truth reconciliation belongs to the journal owner,
    // not a special time permission capable of running this closure again.
}

#[test]
fn uncertain_effect_freezes_instead_of_blind_retry() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    let mut clock = engine(
        1000,
        vec![sample(1000, 0), sample(1000, 0), sample(1000, 0)],
    )
    .unwrap();
    assert_eq!(
        clock.at_final_live_effect(origin, || Err(Fault::EffectUncertain)),
        Err(Fault::EffectUncertain)
    );
    assert!(clock.is_frozen());
}

#[test]
fn post_gc_restart_cannot_re_admit_the_original_generation() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    let after = origin.retain_through() + 1;
    let mut first = engine(
        after,
        vec![sample(after, 0), sample(after, 0), sample(after, 0)],
    )
    .unwrap();
    assert_eq!(first.at_final_prune(origin, false, || Ok(())), Ok(()));
    let w = first.durable_watermark().seconds();
    assert!(matches!(
        engine(w, vec![sample(1000, 0)]),
        Err(Fault::RecoveryBelowWatermark)
    ));
    let mut recovered = engine(w, vec![sample(w, 0), sample(w, 0)]).unwrap();
    assert_eq!(
        recovered.at_final_live_effect(origin, || panic!("resurrected")),
        Err(Fault::Expired)
    );
}

#[test]
fn missing_or_corrupt_fence_cannot_default_to_zero() {
    struct Missing;
    impl DurableFence for Missing {
        fn recover(&mut self) -> Result<Watermark, Fault> {
            Err(Fault::FenceUnavailable)
        }
        fn compare_and_commit(&mut self, _: Watermark, _: Watermark) -> Result<Watermark, Fault> {
            panic!("no recovery")
        }
    }
    assert!(matches!(
        ClockFence::recover(
            FixtureClock {
                samples: vec![].into()
            },
            Missing
        ),
        Err(Fault::FenceUnavailable)
    ));
}

#[test]
fn unexpected_commit_receipt_is_not_durable_authorization() {
    struct WrongReceipt;
    impl DurableFence for WrongReceipt {
        fn recover(&mut self) -> Result<Watermark, Fault> {
            Ok(Watermark::from_seconds(1000))
        }
        fn compare_and_commit(&mut self, _: Watermark, _: Watermark) -> Result<Watermark, Fault> {
            Ok(Watermark::from_seconds(999))
        }
    }
    let mut clock = ClockFence::recover(
        FixtureClock {
            samples: vec![sample(1000, 0), sample(1000, 0)].into(),
        },
        WrongReceipt,
    )
    .unwrap();
    assert_eq!(
        clock.at_final_live_effect(
            OriginalHorizon::from_signed_origin(1000).unwrap(),
            || panic!("wrong W")
        ),
        Err(Fault::FenceUnavailable)
    );
}

#[test]
fn inclusive_original_horizon_and_durable_same_second() {
    let origin = OriginalHorizon::from_signed_origin(1000).unwrap();
    let h = origin.horizon();
    let mut clock = engine(h, vec![sample(h, 0), sample(h, 0), sample(h, 0)]).unwrap();
    let mut called = false;
    assert_eq!(
        clock.at_final_live_effect(origin, || {
            called = true;
            Ok(())
        }),
        Ok(())
    );
    assert!(called);
    assert_eq!(clock.fence.writes, vec![(h, h)]);
}
