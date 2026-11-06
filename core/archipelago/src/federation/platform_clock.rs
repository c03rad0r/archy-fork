//! OS-backed QualifiedClock adapter; platform qualification is still required.
//! Uses the existing libc dependency, with no network, clock-setting or writes.
//! Independent authority transport is in `independent_driver`. A platform reading is NOT a
//! trusted RTC, authenticated local recovery, independent fence or attestation.
use super::clock_fence::{ClockSample, Fault, QualifiedClock, Watermark};
use std::time::Duration;

#[path = "characterized_clock.rs"]
pub(crate) mod characterized;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawWitness {
    pub before: Duration,
    pub after: Duration,
    pub identity: characterized::PlatformIdentity,
}

#[cfg(target_os = "linux")]
#[path = "independent_clock_fence.rs"]
pub(crate) mod independent_driver;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Platform {
    Linux,
    Android,
}

/// REALTIME read bracketed by BOOTTIME reads. This is an uncertainty interval,
/// not an atomic pair. No midpoint, rounding, invented tolerance or clamp.
/// An authority must qualify the exact (wall,before) representative and its
/// precision/error for the helper's strict >300-second drift and L2 boundaries.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub platform: Platform,
    pub wall: Duration,
    pub before: Duration,
    pub after: Duration,
    /// Linux discriminator only: readable boot_id is not authenticated time.
    /// Android intentionally does not assume procfs boot_id access/SELinux rules.
    pub boot_id: Option<[u8; 16]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<RawWitness>,
}

/// Local integration port for the EXISTING QualifiedClock recovery obligations,
/// not a new credential format or policy approval. An implementer must independently authenticate persistent time
/// or explicit local recovery >= minimum, bind identity/fence/clock incarnation,
/// qualify suspend behavior AND this bracket/representative, and reject replay.
/// Recovery may perform bounded blocking authentication on the storage owner.
/// Sample qualification must be synchronous, narrow, nonblocking and fail closed.
/// Slow authentication/setup happens before the final sampling path; freshness
/// and scheduler/preemption behavior still require integration qualification.
/// Domain must come from the qualified incarnation, never random/process IDs.
/// On Android this includes an authenticated boot/domain signal outside procfs.
pub trait RecoveryAuthority {
    fn renewal_due(&self) -> Result<bool, Fault> {
        Ok(false)
    }
    /// Nonblocking local epoch validity check before starting a new observation.
    /// Does not renew, reanchor, contact an issuer, or supply a clock reading.
    fn before_observation(&self) -> Result<(), Fault> {
        Ok(())
    }
    fn recover(&mut self, minimum: Watermark, observation: &Observation)
        -> Result<[u8; 16], Fault>;
    /// Revalidate current domain and sample coherence/error. Do not reanchor,
    /// reset W, renew a recovery grant, or infer trust just because wall >= W.
    fn qualify_sample(
        &mut self,
        observation: &Observation,
        expected_domain: [u8; 16],
    ) -> Result<[u8; 16], Fault>;
    /// Explicit recovery may supply an authenticated monotonic trajectory instead
    /// of trusting the raw OS wall. Called only once after successful recovery.
    /// Must preserve the original authenticated anchor, not clamp to minimum.
    fn recovered_wall(&self, observation: &Observation) -> Result<Duration, Fault> {
        Ok(observation.wall)
    }
    fn uncertainty(&self, _: &Observation) -> Result<Duration, Fault> {
        Ok(Duration::ZERO)
    }
}

/// Deliberate integration blocker, not a fake successful production authority.
pub struct UnavailableRecovery;
impl RecoveryAuthority for UnavailableRecovery {
    fn recover(&mut self, _: Watermark, _: &Observation) -> Result<[u8; 16], Fault> {
        Err(Fault::ClockUnavailable)
    }
    fn qualify_sample(&mut self, _: &Observation, _: [u8; 16]) -> Result<[u8; 16], Fault> {
        Err(Fault::ClockUnavailable)
    }
}

// Not Clone/Serialize. No default or public raw-reader injection constructor.
// Ownership/lifecycle must also be enforced by the existing identity manager;
// constructing another adapter must not bypass authenticated recovery.
pub struct PlatformClock<A> {
    authority: A,
    reader: fn() -> Result<Observation, Fault>,
    attempted: bool,
    frozen: bool,
    recovered: Option<(Observation, [u8; 16])>,
}
impl<A: RecoveryAuthority> PlatformClock<A> {
    pub fn with_recovery(authority: A) -> Self {
        Self {
            authority,
            reader: read_observation,
            attempted: false,
            frozen: true,
            recovered: None,
        }
    }
}
impl<A: RecoveryAuthority> QualifiedClock for PlatformClock<A> {
    fn renewal_due(&self) -> Result<bool, Fault> {
        self.authority.renewal_due()
    }
    fn recover(&mut self, minimum: Watermark) -> Result<ClockSample, Fault> {
        if self.attempted {
            self.frozen = true;
            return Err(Fault::Frozen);
        }
        // Poison before OS/authority code; even a caught unwind cannot retry.
        self.attempted = true;
        self.frozen = true;
        let observation = (self.reader)()?;
        validate_bracket(&observation)?;
        let domain = self.authority.recover(minimum, &observation)?;
        let recovered_wall = self.authority.recovered_wall(&observation)?;
        // The floor constrains authenticated recovery time, not the raw OS
        // wall used to qualify its trajectory. Default/raw authorities still
        // fail below W; no clamping or fallback is permitted.
        let lower = recovered_wall
            .checked_sub(self.authority.uncertainty(&observation)?)
            .ok_or(Fault::RecoveryBelowWatermark)?;
        if lower < Duration::from_secs(minimum.seconds()) {
            return Err(Fault::RecoveryBelowWatermark);
        }
        self.recovered = Some((observation, domain));
        self.frozen = false;
        Ok(ClockSample {
            wall: recovered_wall,
            monotonic: observation.before,
            domain,
        })
    }
    fn sample(&mut self) -> Result<ClockSample, Fault> {
        if self.frozen {
            return Err(Fault::Frozen);
        }
        self.frozen = true;
        let (previous, domain) = self.recovered.ok_or(Fault::Frozen)?;
        self.authority.before_observation()?;
        let observation = (self.reader)()?;
        validate_bracket(&observation)?;
        if observation.platform != previous.platform || observation.boot_id != previous.boot_id {
            return Err(Fault::ClockDomainChanged);
        }
        if observation.before < previous.after {
            return Err(Fault::MonotonicRegression);
        }
        let observed_domain = self.authority.qualify_sample(&observation, domain)?;
        if observed_domain != domain {
            return Err(Fault::ClockDomainChanged);
        }
        self.recovered = Some((observation, domain));
        self.frozen = false;
        Ok(as_sample(observation, domain))
    }
    fn uncertainty(&self, sample: &ClockSample) -> Result<Duration, Fault> {
        let (observation, domain) = self.recovered.ok_or(Fault::Frozen)?;
        if self.frozen || sample.monotonic != observation.before || sample.domain != domain {
            return Err(Fault::Frozen);
        }
        self.authority.uncertainty(&observation)
    }
}

fn as_sample(o: Observation, domain: [u8; 16]) -> ClockSample {
    ClockSample {
        wall: o.wall,
        monotonic: o.before,
        domain,
    }
}
fn validate_bracket(o: &Observation) -> Result<(), Fault> {
    if o.after < o.before {
        return Err(Fault::MonotonicRegression);
    }
    match (o.platform, o.boot_id) {
        (Platform::Linux, None) | (Platform::Android, Some(_)) => Err(Fault::ClockUnavailable),
        _ => Ok(()),
    }
}

fn duration_parts(seconds: i128, nanos: i128) -> Result<Duration, Fault> {
    if !(0..1_000_000_000).contains(&nanos) {
        return Err(Fault::ClockUnavailable);
    }
    let seconds = u64::try_from(seconds).map_err(|_| Fault::ClockUnavailable)?;
    Ok(Duration::new(seconds, nanos as u32))
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn os_clock(id: libc::clockid_t) -> Result<Duration, Fault> {
    let mut value = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: writable correctly aligned timespec; libc initializes it on 0.
    // On failure it is never read. No casts between target-specific layouts.
    if unsafe { libc::clock_gettime(id, value.as_mut_ptr()) } != 0 {
        return Err(Fault::ClockUnavailable);
    }
    let value = unsafe { value.assume_init() };
    duration_parts(value.tv_sec as i128, value.tv_nsec as i128)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn read_observation() -> Result<Observation, Fault> {
    #[cfg(target_os = "linux")]
    let platform = Platform::Linux;
    #[cfg(target_os = "android")]
    let platform = Platform::Android;
    let boot_id = native_boot_id()?;
    // Missing identity is never a RAW fallback: characterized grants require the
    // witness. Legacy uncharacterized readers retain their existing semantics.
    let identity = characterized::platform_identity().ok();
    let raw_before = os_clock(libc::CLOCK_MONOTONIC_RAW)?;
    let before = os_clock(libc::CLOCK_BOOTTIME)?;
    let wall = os_clock(libc::CLOCK_REALTIME)?;
    let after = os_clock(libc::CLOCK_BOOTTIME)?;
    let raw_after = os_clock(libc::CLOCK_MONOTONIC_RAW)?;
    // Retain both identity checks, but do not include filesystem identity reads
    // in the sampling bracket that measures only these clock observations.
    let identity_after = characterized::platform_identity().ok();
    if native_boot_id()? != boot_id {
        return Err(Fault::ClockDomainChanged);
    }
    let observation = Observation {
        platform,
        wall,
        before,
        after,
        boot_id,
        raw: identity
            .filter(|value| Some(*value) == identity_after)
            .map(|identity| RawWitness {
                before: raw_before,
                after: raw_after,
                identity,
            }),
    };
    validate_bracket(&observation)?;
    Ok(observation)
}
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn read_observation() -> Result<Observation, Fault> {
    Err(Fault::ClockUnavailable)
}

#[cfg(target_os = "linux")]
fn native_boot_id() -> Result<Option<[u8; 16]>, Fault> {
    use std::io::Read;
    // Fixed cap including one excess byte: never unbounded read_to_string.
    // Not persistent storage, fence recovery, or a trusted-time certificate.
    let file = std::fs::File::open("/proc/sys/kernel/random/boot_id")
        .map_err(|_| Fault::ClockUnavailable)?;
    let mut bytes = Vec::with_capacity(38);
    file.take(38)
        .read_to_end(&mut bytes)
        .map_err(|_| Fault::ClockUnavailable)?;
    Ok(Some(parse_boot_id(&bytes)?))
}
#[cfg(target_os = "android")]
fn native_boot_id() -> Result<Option<[u8; 16]>, Fault> {
    Ok(None)
}

fn parse_boot_id(bytes: &[u8]) -> Result<[u8; 16], Fault> {
    if bytes.len() != 37 || bytes[36] != b'\n' {
        return Err(Fault::ClockUnavailable);
    }
    let mut out = [0u8; 16];
    let mut n = 0;
    for (index, &byte) in bytes[..36].iter().enumerate() {
        if [8, 13, 18, 23].contains(&index) {
            if byte != b'-' {
                return Err(Fault::ClockUnavailable);
            }
            continue;
        }
        let digit = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            _ => return Err(Fault::ClockUnavailable),
        };
        out[n / 2] = (out[n / 2] << 4) | digit;
        n += 1;
    }
    if out == [0; 16] {
        return Err(Fault::ClockUnavailable);
    }
    Ok(out)
}

#[cfg(test)]
#[path = "platform_clock_tests.rs"]
mod tests;
