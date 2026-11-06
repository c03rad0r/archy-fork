//! C01 validated-time/fence primitive. Source candidate; NOT wired or activated.
//!
//! No OS clock or persistence implementation is supplied. QualifiedClock and
//! DurableFence are security-critical integration contracts, NOT trust inferred
//! by this module. Keep one instance per protected identity/incarnation, behind
//! the same exclusive transaction/removal guard as the caller's final effect.
use std::time::Duration;

pub const LIFETIME_SECONDS: u64 = 2_592_000;
pub const RETENTION_SECONDS: u64 = 300;
pub const DISCONTINUITY: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    ClockUnavailable,
    FenceUnavailable,
    Frozen,
    RecoveryBelowWatermark,
    ClockDomainChanged,
    MonotonicRegression,
    ClockDiscontinuity,
    /// Qualified interval crosses an integer decision boundary. No effect or
    /// floor mutation is authorized; a later sample may become unambiguous.
    ClockUncertain,
    ArithmeticOverflow,
    FutureOrigin,
    Expired,
    Retained,
    UnresolvedEffects,
    RefenceRequired,
    InvalidEncoding,
    EffectUncertain,
}

/// Value only, not a durability/authentication certificate. Never default to 0
/// for missing/corrupt storage. The adapter authenticates the containing record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Watermark(u64);
impl Watermark {
    pub fn from_seconds(seconds: u64) -> Self {
        Self(seconds)
    }
    pub fn seconds(self) -> u64 {
        self.0
    }

    /// Fixed 16-byte payload only: C01W + big-endian schema 1 + u64 W.
    /// NOT the full storage/fence envelope and NOT authenticated by this codec.
    /// Embed and account all 16 bytes inside the owner's authenticated, bounded
    /// control/snapshot representation. Never persist an unprotected sidecar.
    pub fn encode(self) -> [u8; 16] {
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(b"C01W\x00\x00\x00\x01");
        bytes[8..].copy_from_slice(&self.0.to_be_bytes());
        bytes
    }
    pub fn decode(bytes: &[u8]) -> Result<Self, Fault> {
        if bytes.len() != 16 || &bytes[..8] != b"C01W\x00\x00\x00\x01" {
            return Err(Fault::InvalidEncoding);
        }
        let mut seconds = [0; 8];
        seconds.copy_from_slice(&bytes[8..]);
        Ok(Self(u64::from_be_bytes(seconds)))
    }
}

/// Coherent observation from the SAME qualified clock domain as recovery.
/// wall: nonnegative Unix duration with fractional precision retained for drift.
/// monotonic: suspend-inclusive duration, not wall time or ordinary awake uptime.
/// domain: opaque boot/clock incarnation, never copied across a reboot.
#[derive(Debug, Clone, Copy)]
pub struct ClockSample {
    pub wall: Duration,
    pub monotonic: Duration,
    pub domain: [u8; 16],
}

pub trait QualifiedClock {
    /// Only a bounded time-window refusal may request a fresh clock epoch.
    /// This is not authorization and cannot clear storage/effect uncertainty.
    fn renewal_due(&self) -> Result<bool, Fault> {
        Ok(false)
    }
    /// MUST establish a qualified persistent time source OR authenticated
    /// explicit local recovery, at/above minimum. Mere OS wall plausibility,
    /// relay/peer timestamps and default-zero fallback do not qualify.
    /// Recovery must also qualify suspend behavior and sample coherence.
    fn recover(&mut self, minimum: Watermark) -> Result<ClockSample, Fault>;
    fn sample(&mut self) -> Result<ClockSample, Fault>;
    /// Authenticated error around the ORIGINAL recovery trajectory at this
    /// sample, including anchor, elapsed-time and sampling-representative error.
    /// Point-valued qualified sources may use zero; uncertain adapters must
    /// preserve their bound instead of discarding it during transport/wrapping.
    fn uncertainty(&self, _: &ClockSample) -> Result<Duration, Fault> {
        Ok(Duration::ZERO)
    }
}

pub trait DurableFence {
    /// Verify independent launcher-protected fence AND authoritative snapshot:
    /// identity, schema, incarnation, sequence, digest, W and any pending intent.
    /// Missing/corrupt/rollback/ambiguous state MUST return Err, never a default.
    fn recover(&mut self) -> Result<Watermark, Fault>;

    /// Exclusive compare-and-commit under the protected transaction guard.
    /// Commit W=max(W,T) durably before returning; equal-second writes are legal.
    /// Return the EXACT durably committed W only after fence/snapshot recovery
    /// is authoritative. Visibility, rename alone, or a queued write is not Ok.
    /// Bind resulting snapshot digest/sequence in the independent fence; reject
    /// stale writers. On uncertain fsync or commit return Err. No pruning here.
    /// The caller's subsequent transaction must preserve this floor atomically
    /// with its own snapshot and fence. A raw restorable JSON W is insufficient.
    fn compare_and_commit(
        &mut self,
        expected: Watermark,
        next: Watermark,
    ) -> Result<Watermark, Fault>;
}

/// Construct ONLY from authenticated original PeerRequest created_at. This
/// arithmetic type does not authenticate proofs/commands/endpoints itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OriginalHorizon {
    origin: u64,
    horizon: u64,
    retain_through: u64,
}
impl OriginalHorizon {
    pub fn from_signed_origin(origin: u64) -> Result<Self, Fault> {
        let horizon = origin
            .checked_add(LIFETIME_SECONDS)
            .ok_or(Fault::ArithmeticOverflow)?;
        let retain_through = horizon
            .checked_add(RETENTION_SECONDS)
            .ok_or(Fault::ArithmeticOverflow)?;
        Ok(Self {
            origin,
            horizon,
            retain_through,
        })
    }
    pub fn horizon(self) -> u64 {
        self.horizon
    }
    pub fn retain_through(self) -> u64 {
        self.retain_through
    }
    fn require_live(self, now: u64) -> Result<(), Fault> {
        let horizon = self;
        if now < horizon.origin {
            return Err(Fault::FutureOrigin);
        }
        // Explicit inclusive contract retained pending owner wording resolution.
        if now > horizon.horizon {
            return Err(Fault::Expired);
        }
        Ok(())
    }
}

/// Own adapters to prevent swapping clocks/fences between validation and use.
/// Not Clone/Serialize: the ORIGINAL monotonic anchor is never reset by sample,
/// write, retry or wall drift, and is never restored across clock incarnations.
pub struct ClockFence<C, F> {
    clock: C,
    fence: F,
    anchor: ClockSample,
    last_monotonic: Duration,
    watermark: Watermark,
    frozen: bool,
    retirement_safe: bool,
    #[cfg(test)]
    deferred_sample: Option<u8>,
}
impl<C: QualifiedClock, F: DurableFence> ClockFence<C, F> {
    pub fn recover(mut clock: C, mut fence: F) -> Result<Self, Fault> {
        let watermark = fence.recover()?;
        let anchor = clock.recover(watermark)?;
        let lower = anchor
            .wall
            .checked_sub(clock.uncertainty(&anchor)?)
            .ok_or(Fault::RecoveryBelowWatermark)?;
        if lower.as_secs() < watermark.seconds() {
            return Err(Fault::RecoveryBelowWatermark);
        }
        Ok(Self {
            clock,
            fence,
            anchor,
            last_monotonic: anchor.monotonic,
            watermark,
            frozen: false,
            retirement_safe: true,
            #[cfg(test)]
            deferred_sample: None,
        })
    }

    /// Refusal-only fault injection for composed effect-owner regressions. It
    /// cannot substitute a clock value, authorize an effect or clear a failure.
    #[cfg(test)]
    pub(crate) fn fixture_defer_sample_after(&mut self, samples: u8) {
        self.deferred_sample = Some(samples);
    }

    pub fn is_frozen(&self) -> bool {
        self.frozen
    }
    pub fn durable_watermark(&self) -> Watermark {
        self.watermark
    }
    #[cfg(test)]
    pub(crate) fn fixture_domain(&self) -> [u8; 16] {
        self.anchor.domain
    }

    pub(crate) fn renewal_due(&self) -> Result<bool, Fault> {
        if !self.retirement_safe {
            return Err(Fault::EffectUncertain);
        }
        self.clock.renewal_due()
    }

    pub(crate) fn retire_clock(&mut self) -> Result<([u8; 16], Watermark), Fault> {
        if !self.retirement_safe {
            return Err(Fault::EffectUncertain);
        }
        self.frozen = true;
        Ok((self.anchor.domain, self.watermark))
    }

    /// Read-only inspection of history. Not admission or effect authority; it
    /// cannot advance persisted time, prune, sign or authorize a later mutation.
    pub fn inspect_time(&mut self) -> Result<u64, Fault> {
        self.observe()
    }

    /// Admission/housekeeping observation, never an external-effect permit.
    /// Persist the floor before returning and refuse a crossed second. Keep the
    /// original recovery trajectory for the lifetime of this owner.
    pub fn validated_time(&mut self) -> Result<u64, Fault> {
        let now = self.observe()?;
        self.commit_floor(now)?;
        let final_now = self.observe()?;
        if final_now > self.watermark.seconds() {
            return Err(Fault::RefenceRequired);
        }
        Ok(final_now)
    }

    /// One bounded re-fence after a crossed second, ONLY if the effect has not
    /// been invoked. No retry of an uncertain effect, no anchor reset or expiry
    /// relaxation. The original entry point remains useful to callers that own
    /// their own re-fencing scheduling.
    pub fn at_final_live_effect_refenced(
        &mut self,
        horizon: OriginalHorizon,
        effect: impl FnOnce() -> Result<(), Fault>,
    ) -> Result<(), Fault> {
        let mut effect = Some(effect);
        for _ in 0..2 {
            let result = self
                .at_final_live_effect(horizon, || (effect.take().ok_or(Fault::EffectUncertain)?)());
            if result == Err(Fault::RefenceRequired) && effect.is_some() {
                continue;
            }
            return result;
        }
        Err(Fault::RefenceRequired)
    }

    fn freeze<T>(&mut self, fault: Fault) -> Result<T, Fault> {
        self.frozen = true;
        Err(fault)
    }

    fn observe(&mut self) -> Result<u64, Fault> {
        if self.frozen {
            return Err(Fault::Frozen);
        }
        let sample = match self.clock.sample() {
            Ok(sample) => sample,
            Err(_) => return self.freeze(Fault::ClockUnavailable),
        };
        if sample.domain != self.anchor.domain {
            return self.freeze(Fault::ClockDomainChanged);
        }
        if sample.monotonic < self.last_monotonic {
            return self.freeze(Fault::MonotonicRegression);
        }
        let elapsed = match sample.monotonic.checked_sub(self.anchor.monotonic) {
            Some(elapsed) => elapsed,
            None => return self.freeze(Fault::MonotonicRegression),
        };
        let trajectory = match self.anchor.wall.checked_add(elapsed) {
            Some(trajectory) => trajectory,
            None => return self.freeze(Fault::ArithmeticOverflow),
        };
        let uncertainty = match self.clock.uncertainty(&sample) {
            Ok(error) => error,
            Err(_) => return self.freeze(Fault::ClockUnavailable),
        };
        let (lower, upper) = match (
            trajectory.checked_sub(uncertainty),
            trajectory.checked_add(uncertainty),
        ) {
            (Some(lower), Some(upper)) => (lower, upper),
            _ => return self.freeze(Fault::ArithmeticOverflow),
        };
        for endpoint in [lower, upper] {
            let drift = if sample.wall >= endpoint {
                sample.wall - endpoint
            } else {
                endpoint - sample.wall
            };
            if drift > DISCONTINUITY {
                return self.freeze(Fault::ClockDiscontinuity);
            }
        }
        self.last_monotonic = sample.monotonic;
        #[cfg(test)]
        if let Some(remaining) = self.deferred_sample {
            if remaining == 0 {
                self.deferred_sample = None;
                return Err(Fault::ClockUncertain);
            }
            self.deferred_sample = Some(remaining - 1);
        }
        // Every admission/effect/prune consumer uses integer logical seconds.
        // Proceed only when ALL qualified times agree on that integer. Refusal
        // is transient, not permission to reanchor, clamp or extend a horizon.
        if lower.as_secs() != upper.as_secs() {
            return Err(Fault::ClockUncertain);
        }
        // Wall samples CHECK the original trajectory; they do not reset it or
        // advance authority. Floor integer logical seconds only AFTER drift.
        let candidate = trajectory.as_secs();
        Ok(candidate.max(self.watermark.seconds()))
    }

    fn commit_floor(&mut self, now: u64) -> Result<(), Fault> {
        let next = Watermark::from_seconds(now.max(self.watermark.seconds()));
        // Poison BEFORE entering adapter code: it may commit and then unwind.
        // Only the exact successful receipt permits reuse; do not catch panics.
        self.frozen = true;
        self.retirement_safe = false;
        match self.fence.compare_and_commit(self.watermark, next) {
            Ok(committed) if committed == next => {
                self.watermark = committed;
                self.frozen = false;
                self.retirement_safe = true;
                Ok(())
            }
            _ => self.freeze(Fault::FenceUnavailable),
        }
    }

    /// Prune only strictly beyond H+300, with no unresolved external effects.
    /// unresolved_effects MUST come from the correlated effect journal under
    /// the same guard; UI terminal state or elapsed TTL is not reconciliation.
    /// Like live effects, the deletion must be synchronous and immediately
    /// committed by the protected storage owner, preserving the durable floor.
    pub fn at_final_prune(
        &mut self,
        horizon: OriginalHorizon,
        unresolved_effects: bool,
        prune: impl FnOnce() -> Result<(), Fault>,
    ) -> Result<(), Fault> {
        if self.frozen {
            return Err(Fault::Frozen);
        }
        if unresolved_effects {
            return Err(Fault::UnresolvedEffects);
        }
        let now = self.observe()?;
        if now <= horizon.retain_through {
            return Err(Fault::Retained);
        }
        self.commit_floor(now)?;
        let final_now = self.observe()?;
        if final_now <= horizon.retain_through {
            return Err(Fault::Retained);
        }
        if final_now > self.watermark.seconds() {
            return Err(Fault::RefenceRequired);
        }
        // A deletion can commit before unwinding; uncertainty must stay sticky.
        self.frozen = true;
        self.retirement_safe = false;
        match prune() {
            Ok(()) => {
                self.frozen = false;
                self.retirement_safe = true;
                Ok(())
            }
            Err(_) => self.freeze(Fault::EffectUncertain),
        }
    }

    /// Insert AT the real final synchronous effect boundary, after ALL awaits,
    /// proof/role/removal checks and under the lifecycle/transaction guard.
    /// No reusable authorization token escapes. The closure returns unit, not
    /// a future: do not enqueue work or spawn an async effect inside it.
    /// If storage delay crosses a second, re-fence before trying again; if it
    /// crosses H, refuse. An earlier admission/claim never grants late authority.
    /// Effect errors freeze (possibly committed external effects need journal
    /// reconciliation). Reconciliation is NOT implemented as a live-effect bypass.
    pub fn at_final_live_effect(
        &mut self,
        horizon: OriginalHorizon,
        effect: impl FnOnce() -> Result<(), Fault>,
    ) -> Result<(), Fault> {
        let now = self.observe()?;
        horizon.require_live(now)?;
        self.commit_floor(now)?;
        let final_now = self.observe()?;
        horizon.require_live(final_now)?;
        if final_now > self.watermark.seconds() {
            return Err(Fault::RefenceRequired);
        }
        // A live effect can commit before unwinding; only success clears poison.
        self.frozen = true;
        self.retirement_safe = false;
        match effect() {
            Ok(()) => {
                self.frozen = false;
                self.retirement_safe = true;
                Ok(())
            }
            Err(_) => self.freeze(Fault::EffectUncertain),
        }
    }
}

#[cfg(test)]
#[path = "clock_fence_tests.rs"]
mod tests;
