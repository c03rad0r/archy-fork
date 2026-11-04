use super::*;

// Test-only access to the existing observation seam. Production constructors
// always retain the kernel reader; authority and clock-fence checks still run.
impl<A: RecoveryAuthority> PlatformClock<A> {
    pub(crate) fn with_fixture_reader(
        authority: A,
        reader: fn() -> Result<Observation, Fault>,
    ) -> Self {
        let mut clock = Self::with_recovery(authority);
        clock.reader = reader;
        clock
    }
}

struct FixtureAuthority;
impl RecoveryAuthority for FixtureAuthority {
    fn recover(&mut self, _: Watermark, _: &Observation) -> Result<[u8; 16], Fault> {
        Ok([2; 16])
    }
    fn qualify_sample(&mut self, _: &Observation, domain: [u8; 16]) -> Result<[u8; 16], Fault> {
        Ok(domain)
    }
}

#[test]
fn pre_recovery_sample_refuses() {
    let mut c = PlatformClock::with_recovery(FixtureAuthority);
    c.reader = observation;
    assert!(matches!(c.sample(), Err(Fault::Frozen)));
}

#[test]
fn fixture_recovery_preserves_fractional_reading_and_rejects_reanchor() {
    let mut c = PlatformClock::with_recovery(FixtureAuthority);
    c.reader = observation;
    let anchor = c.recover(Watermark::from_seconds(1000)).unwrap();
    assert_eq!(anchor.domain, [2; 16]);
    assert_eq!(c.sample().unwrap().wall, anchor.wall);
    assert!(matches!(
        c.recover(Watermark::from_seconds(1000)),
        Err(Fault::Frozen)
    ));
}

#[test]
fn below_floor_is_not_clamped_or_recoverable_in_same_instance() {
    let mut c = PlatformClock::with_recovery(FixtureAuthority);
    c.reader = observation;
    assert!(matches!(
        c.recover(Watermark::from_seconds(1001)),
        Err(Fault::RecoveryBelowWatermark)
    ));
    assert!(matches!(c.sample(), Err(Fault::Frozen)));
}

#[test]
fn negative_or_invalid_timespec_is_never_normalized() {
    assert!(duration_parts(-1, 0).is_err());
    assert!(duration_parts(0, -1).is_err());
    assert!(duration_parts(0, 1_000_000_000).is_err());
    assert_eq!(
        duration_parts(7, 999_999_999).unwrap(),
        Duration::new(7, 999_999_999)
    );
}

#[test]
fn boot_id_parser_accepts_exact_kernel_format_only() {
    let id = b"00112233-4455-6677-8899-aabbccddeeff\n";
    assert_eq!(
        parse_boot_id(id).unwrap(),
        [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff
        ]
    );
    assert!(parse_boot_id(&id[..36]).is_err());
    let mut invalid = *id;
    invalid[8] = b'0';
    assert!(parse_boot_id(&invalid).is_err());
    invalid = *id;
    invalid[0] = b'x';
    assert!(parse_boot_id(&invalid).is_err());
    assert!(parse_boot_id(b"00000000-0000-0000-0000-000000000000\n").is_err());
}

#[test]
fn bracket_regression_and_boot_change_latch_refusal() {
    let mut c = PlatformClock::with_recovery(FixtureAuthority);
    c.reader = observation;
    c.recover(Watermark::from_seconds(1)).unwrap();
    c.reader = || {
        let mut o = observation()?;
        o.boot_id = Some([3; 16]);
        Ok(o)
    };
    assert!(matches!(c.sample(), Err(Fault::ClockDomainChanged)));
    c.reader = observation;
    assert!(matches!(c.sample(), Err(Fault::Frozen)));
    let mut c = PlatformClock::with_recovery(FixtureAuthority);
    c.reader = || {
        let mut o = observation()?;
        o.after = Duration::from_secs(9);
        Ok(o)
    };
    assert!(matches!(
        c.recover(Watermark::from_seconds(1)),
        Err(Fault::MonotonicRegression)
    ));
}

#[test]
fn unqualified_android_domain_remains_unavailable() {
    let mut c = PlatformClock::with_recovery(UnavailableRecovery);
    c.reader = || {
        let mut o = observation()?;
        o.platform = Platform::Android;
        o.boot_id = None;
        Ok(o)
    };
    assert!(matches!(
        c.recover(Watermark::from_seconds(1)),
        Err(Fault::ClockUnavailable)
    ));
}

#[test]
fn authority_unwind_cannot_leave_clock_reusable() {
    struct Panics;
    impl RecoveryAuthority for Panics {
        fn recover(&mut self, _: Watermark, _: &Observation) -> Result<[u8; 16], Fault> {
            panic!("fixture")
        }
        fn qualify_sample(&mut self, _: &Observation, _: [u8; 16]) -> Result<[u8; 16], Fault> {
            unreachable!()
        }
    }
    let mut c = PlatformClock::with_recovery(Panics);
    c.reader = observation;
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        || c.recover(Watermark::from_seconds(0))
    ))
    .is_err());
    assert!(matches!(c.sample(), Err(Fault::Frozen)));
}

#[test]
fn per_sample_qualification_cannot_be_skipped_or_change_domain() {
    struct Changed;
    impl RecoveryAuthority for Changed {
        fn recover(&mut self, _: Watermark, _: &Observation) -> Result<[u8; 16], Fault> {
            Ok([2; 16])
        }
        fn qualify_sample(&mut self, _: &Observation, _: [u8; 16]) -> Result<[u8; 16], Fault> {
            Ok([3; 16])
        }
    }
    let mut c = PlatformClock::with_recovery(Changed);
    c.reader = observation;
    c.recover(Watermark::from_seconds(1)).unwrap();
    assert!(matches!(c.sample(), Err(Fault::ClockDomainChanged)));
    assert!(matches!(c.sample(), Err(Fault::Frozen)));
}

#[test]
fn os_reader_failure_after_recovery_freezes_without_fallback() {
    let mut c = PlatformClock::with_recovery(FixtureAuthority);
    c.reader = observation;
    c.recover(Watermark::from_seconds(1)).unwrap();
    c.reader = || Err(Fault::ClockUnavailable);
    assert!(matches!(c.sample(), Err(Fault::ClockUnavailable)));
    c.reader = observation;
    assert!(matches!(c.sample(), Err(Fault::Frozen)));
}

#[test]
fn sample_authority_unwind_is_sticky() {
    struct PanicsOnSample;
    impl RecoveryAuthority for PanicsOnSample {
        fn recover(&mut self, _: Watermark, _: &Observation) -> Result<[u8; 16], Fault> {
            Ok([2; 16])
        }
        fn qualify_sample(&mut self, _: &Observation, _: [u8; 16]) -> Result<[u8; 16], Fault> {
            panic!("fixture sample")
        }
    }
    let mut c = PlatformClock::with_recovery(PanicsOnSample);
    c.reader = observation;
    c.recover(Watermark::from_seconds(1)).unwrap();
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.sample())).is_err());
    assert!(matches!(c.sample(), Err(Fault::Frozen)));
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn actual_os_read_smoke_is_not_suspend_or_recovery_qualification() {
    let o = read_observation()
        .expect("admitted test environment must expose required clock facilities");
    assert!(o.after >= o.before);
    #[cfg(target_os = "linux")]
    assert!(o.boot_id.is_some());
    #[cfg(target_os = "android")]
    assert!(o.boot_id.is_none());
    let mut clock = PlatformClock::with_recovery(UnavailableRecovery);
    assert!(matches!(
        clock.recover(Watermark::from_seconds(0)),
        Err(Fault::ClockUnavailable)
    ));
}

#[test]
fn unavailable_independent_fence_blocks_before_os_clock_recovery() {
    use super::super::clock_fence::{ClockFence, DurableFence};
    struct MissingFence;
    impl DurableFence for MissingFence {
        fn recover(&mut self) -> Result<Watermark, Fault> {
            Err(Fault::FenceUnavailable)
        }
        fn compare_and_commit(&mut self, _: Watermark, _: Watermark) -> Result<Watermark, Fault> {
            panic!("no commit permitted without independent recovery")
        }
    }
    let mut c = PlatformClock::with_recovery(UnavailableRecovery);
    c.reader = || panic!("clock must not run when W is unavailable");
    assert!(matches!(
        ClockFence::recover(c, MissingFence),
        Err(Fault::FenceUnavailable)
    ));
}

fn observation() -> Result<Observation, Fault> {
    Ok(Observation {
        raw: None,
        platform: Platform::Linux,
        wall: Duration::new(1000, 123),
        before: Duration::from_secs(10),
        after: Duration::from_secs(10),
        boot_id: Some([1; 16]),
    })
}

#[test]
fn missing_trusted_recovery_cannot_turn_os_time_into_authority() {
    let mut clock = PlatformClock::with_recovery(UnavailableRecovery);
    clock.reader = observation;
    assert!(matches!(
        clock.recover(Watermark::from_seconds(900)),
        Err(Fault::ClockUnavailable)
    ));
    assert!(matches!(clock.sample(), Err(Fault::Frozen)));
    assert!(matches!(
        clock.recover(Watermark::from_seconds(900)),
        Err(Fault::Frozen)
    ));
}

#[test]
fn c01_review_unavailable_authority_is_consulted_even_below_raw_floor() {
    let mut clock = PlatformClock::with_recovery(UnavailableRecovery);
    clock.reader = observation;
    assert!(matches!(
        clock.recover(Watermark::from_seconds(1001)),
        Err(Fault::ClockUnavailable)
    ));
    assert!(matches!(clock.sample(), Err(Fault::Frozen)));
    assert!(matches!(
        clock.recover(Watermark::from_seconds(1001)),
        Err(Fault::Frozen)
    ));
}
