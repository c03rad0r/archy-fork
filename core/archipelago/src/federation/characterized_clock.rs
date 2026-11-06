//! Conditional characterized RAW holdover model. No default parameters, profile
//! discovery, fitting, or qualification. Every term is pinned in the epoch grant.
use super::{Observation, RawWitness};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::Read;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformIdentity {
    pub kernel: [u8; 32],
    pub clocksource: [u8; 32],
    pub hardware: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CharacterizedModel {
    pub identity: PlatformIdentity,
    pub evidence_sha256: [u8; 32],
    pub additive: Duration,
    /// Exact dimensionless RAW-error/RAW-elapsed ratio; no ppb-at-zero fiction.
    pub rate_numerator: u64,
    pub rate_denominator: u64,
    /// Total reference-to-use RAW holdover, not only time after collection.
    pub max_raw_holdover: Duration,
    pub max_reference_age: Duration,
    /// Refusal cap, not a guarantee that future software adjustment stays below it.
    pub max_adjustment: Duration,
    /// Explicit conditional read-association conversion allowance.
    pub association_multiplier: u32,
}

pub(super) fn nanos(value: u128) -> Result<Duration> {
    Ok(Duration::new(
        u64::try_from(value / 1_000_000_000).context("RAW duration overflow")?,
        (value % 1_000_000_000) as u32,
    ))
}
fn ceil_ratio(value: u128, numerator: u64, denominator: u64) -> Result<u128> {
    ensure!(denominator > 0, "RAW rate denominator missing");
    value
        .checked_mul(u128::from(numerator))
        .and_then(|n| n.checked_add(u128::from(denominator) - 1))
        .map(|n| n / u128::from(denominator))
        .context("RAW rate arithmetic overflow")
}
impl CharacterizedModel {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.identity.kernel != [0; 32]
                && self.identity.clocksource != [0; 32]
                && self.identity.hardware != [0; 32]
                && self.evidence_sha256 != [0; 32],
            "RAW model identity/evidence missing"
        );
        ensure!(
            self.rate_denominator > 0
                && self.rate_numerator < self.rate_denominator
                && !self.max_raw_holdover.is_zero()
                && !self.max_reference_age.is_zero()
                && self.association_multiplier > 0,
            "RAW model invalid/unsupported"
        );
        Ok(())
    }
    pub(crate) fn raw_error(&self, elapsed: Duration) -> Result<Duration> {
        self.validate()?;
        self.additive
            .checked_add(nanos(ceil_ratio(
                elapsed.as_nanos(),
                self.rate_numerator,
                self.rate_denominator,
            )?)?)
            .context("RAW additive uncertainty overflow")
    }
    pub(crate) fn reference_raw_age(
        &self,
        utc: Duration,
        reference: Duration,
        uncertainty: Duration,
    ) -> Result<Duration> {
        self.validate()?;
        let age = utc
            .checked_sub(reference)
            .context("RAW future reference")?
            .checked_add(uncertainty)
            .context("RAW reference age overflow")?;
        ensure!(age <= self.max_reference_age, "RAW reference too old");
        // h - UTC_elapsed <= A + rho*h => h <= (UTC_elapsed+A)/(1-rho).
        let upper = age
            .checked_add(self.additive)
            .context("RAW reference age overflow")?;
        nanos(ceil_ratio(
            upper.as_nanos(),
            self.rate_denominator,
            self.rate_denominator - self.rate_numerator,
        )?)
    }
    pub(crate) fn witness(&self, raw: &RawWitness) -> Result<()> {
        ensure!(
            raw.identity == self.identity && raw.after >= raw.before,
            "RAW identity changed or bracket regressed"
        );
        Ok(())
    }
    /// Error around the ORIGINAL BOOTTIME trajectory at the current representative.
    /// Both RAW intervals enclose their BOOTTIME/REALTIME reads; endpoint extrema
    /// include association error. Retain an additional explicit bracket allowance.
    pub(crate) fn error(
        &self,
        anchor: &RawWitness,
        anchor_boot: Duration,
        current: &Observation,
        anchor_error: Duration,
        reference_age: Duration,
    ) -> Result<Duration> {
        self.error_impl(
            anchor,
            anchor_boot,
            current,
            anchor_error,
            reference_age,
            true,
        )
    }
    /// Ordering proof for an UNADMITTED setup barrier may span warmup. Compose
    /// the same conditional short-interval assumption; never use this to extend
    /// an admitted grant's holdover or waive an adjustment refusal.
    pub(crate) fn barrier_error(
        &self,
        anchor: &RawWitness,
        anchor_boot: Duration,
        current: &Observation,
        anchor_error: Duration,
        reference_age: Duration,
    ) -> Result<Duration> {
        self.error_impl(
            anchor,
            anchor_boot,
            current,
            anchor_error,
            reference_age,
            false,
        )
    }
    fn error_impl(
        &self,
        anchor: &RawWitness,
        anchor_boot: Duration,
        current: &Observation,
        anchor_error: Duration,
        reference_age: Duration,
        admitted: bool,
    ) -> Result<Duration> {
        self.validate()?;
        self.witness(anchor)?;
        let raw = current.raw.as_ref().context("RAW sample witness missing")?;
        self.witness(raw)?;
        ensure!(
            raw.before >= anchor.before && raw.after >= anchor.after,
            "RAW elapsed regression"
        );
        let db = current
            .before
            .checked_sub(anchor_boot)
            .context("BOOTTIME elapsed regression")?;
        let lo = raw.before.saturating_sub(anchor.after);
        let hi = raw
            .after
            .checked_sub(anchor.before)
            .context("RAW elapsed regression")?;
        let total = hi
            .checked_add(reference_age)
            .context("RAW holdover overflow")?;
        if admitted {
            ensure!(total < self.max_raw_holdover, "RAW holdover expired");
        }
        let difference = nanos(
            db.as_nanos()
                .abs_diff(lo.as_nanos())
                .max(db.as_nanos().abs_diff(hi.as_nanos())),
        )?;
        if admitted {
            ensure!(
                difference <= self.max_adjustment,
                "cumulative BOOTTIME/RAW adjustment exceeds appointment"
            );
        }
        let bracket = current
            .after
            .checked_sub(current.before)
            .context("BOOTTIME bracket regression")?;
        let association = bracket
            .checked_mul(self.association_multiplier)
            .context("RAW association overflow")?;
        let raw_error = if admitted {
            self.raw_error(total)?
        } else {
            let span = self.max_raw_holdover.as_nanos();
            let chunks = total
                .as_nanos()
                .checked_add(span - 1)
                .context("barrier chunk overflow")?
                / span;
            let chunks = chunks.max(1);
            nanos(
                self.additive
                    .as_nanos()
                    .checked_mul(chunks)
                    .and_then(|n| {
                        n.checked_add(
                            ceil_ratio(
                                total.as_nanos(),
                                self.rate_numerator,
                                self.rate_denominator,
                            )
                            .ok()?,
                        )
                    })
                    .and_then(|n| n.checked_add(chunks - 1))
                    .context("composed barrier error overflow")?,
            )?
        };
        anchor_error
            .checked_add(raw_error)
            .and_then(|e| e.checked_add(difference))
            .and_then(|e| e.checked_add(association))
            .context("RAW combined uncertainty overflow")
    }
}

fn text(path: &str, limit: u64) -> Result<String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        !bytes.is_empty() && bytes.len() as u64 <= limit,
        "clock identity input missing/oversized"
    );
    Ok(String::from_utf8(bytes)?.trim().to_owned())
}
/// Public immutable hardware/build fingerprint plus per-sample clocksource. The
/// protected Binding separately pins the exact node; this is not a class-wide
/// oscillator certificate. Artifact hash provenance remains a provisioning duty.
pub(crate) fn platform_identity() -> Result<PlatformIdentity> {
    let release = text("/proc/sys/kernel/osrelease", 256)?;
    let version = text("/proc/sys/kernel/version", 1024)?;
    let source = text(
        "/sys/devices/system/clocksource/clocksource0/current_clocksource",
        128,
    )?;
    let mut hardware = Sha256::new();
    hardware.update(b"C01 hardware v1\0");
    for name in [
        "sys_vendor",
        "product_name",
        "board_name",
        "bios_version",
        "bios_date",
    ] {
        let value = text(&format!("/sys/class/dmi/id/{name}"), 1024)?;
        hardware.update(name.as_bytes());
        hardware.update([0]);
        hardware.update(value.as_bytes());
        hardware.update([0]);
    }
    let cpu = text("/proc/cpuinfo", 262144)?;
    let keys = [
        "vendor_id",
        "cpu family",
        "model",
        "model name",
        "stepping",
        "microcode",
    ];
    let rows: BTreeSet<String> = cpu
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once(':')?;
            keys.contains(&key.trim())
                .then(|| format!("{}={}", key.trim(), value.trim()))
        })
        .collect();
    ensure!(
        keys.iter()
            .all(|key| rows.iter().any(|row| row.starts_with(&format!("{key}=")))),
        "clock CPU identity incomplete"
    );
    for row in rows {
        hardware.update(row.as_bytes());
        hardware.update([0]);
    }
    Ok(PlatformIdentity {
        kernel: Sha256::digest(format!("{release}\0{version}").as_bytes()).into(),
        clocksource: Sha256::digest(source.as_bytes()).into(),
        hardware: hardware.finalize().into(),
    })
}
