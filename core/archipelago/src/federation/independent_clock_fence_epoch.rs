//! Durable, opt-in epoch gate owned by AuthorityService, not a production admission.
//! Separate protected directory/key: no implicit migration of existing anchors.
//! An issuer is a launcher-appointed service role, not necessarily a human.
use super::super::{characterized::CharacterizedModel, RawWitness};
use super::*;
use crate::federation::platform_clock::independent_driver::service::{
    allocate, at, capacity, directory, inventory, CURRENT, RESERVED, SLOT_BYTES,
};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

// Wire/record v2 require issuer-bound immutable expiry. Authenticated record v1
// can only be reopened for a consumed-generation upgrade, never grant restoration.
pub(crate) const EPOCH_VERSION: u32 = 3;
const EPOCH_RECORD_VERSION: u32 = 3;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IssuerDelegation {
    /// Protected provisioning identity of the independently delegated issuer.
    pub id: [u8; 32],
    /// Must be explicitly in the protected delegation, never inferred from NTS.
    pub allow_wake: bool,
    /// Qualified awake lifetime, not a fabricated substitute for a rate bound.
    pub max_awake: Duration,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub characterized: Option<CharacterizedModel>,
    #[serde(default)]
    pub allow_refresh: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum RecoveryCause {
    Restart,
    Wake,
    Refresh,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Phase {
    RecoveryRequired,
    SleepRevoked,
    Challenged,
    Authorized,
    Consumed,
    Active,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EpochRecord {
    version: u32,
    store_identity: [u8; 32],
    binding: Binding,
    delegation: IssuerDelegation,
    epoch: u64,
    phase: Phase,
    cause: RecoveryCause,
    boot_id: [u8; 16],
    not_before: Duration,
    #[serde(default)]
    raw_barrier: Option<RawWitness>,
    receipt_sha256: Option<[u8; 32]>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EpochChallenge {
    pub version: u32,
    pub binding: Binding,
    pub delegation_id: [u8; 32],
    pub application_owner: [u8; 32],
    pub epoch: u64,
    pub cause: RecoveryCause,
    pub boot_id: [u8; 16],
    pub not_before: Duration,
    pub max_awake: Duration,
    pub characterized: Option<CharacterizedModel>,
    pub barrier_raw: Option<RawWitness>,
    pub domain: [u8; 16],
    pub nonce: [u8; 32],
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EpochAuthorization {
    pub version: u32,
    pub challenge: EpochChallenge,
    pub recovery: ExplicitRecovery,
    /// Fresh authenticated network reference, not a post-wake extrapolation of
    /// an old daemon estimate. The independently delegated issuer attests it.
    pub reference_wall: Duration,
    /// Exclusive BOOTTIME expiry, anchored to the ORIGINAL NTS representative.
    /// Never computed from receipt arrival, a later sample, or a renewed lease.
    pub expires_at: Duration,
    pub raw_anchor: Option<RawWitness>,
}

impl EpochAuthorization {
    pub(super) fn validate_expiry_binding(&self, binding: &Binding) -> Result<()> {
        let c = &self.challenge;
        let r = &self.recovery;
        ensure!(
            self.version == EPOCH_VERSION
                && c.version == EPOCH_VERSION
                && &c.binding == binding
                && c.epoch > 0
                && c.delegation_id != [0; 32]
                && c.application_owner != [0; 32]
                && c.nonce != [0; 32]
                && c.boot_id == r.boot_id
                && c.boot_id != [0; 16]
                && c.domain == r.domain
                && c.domain == epoch_domain(binding, c.delegation_id, c.epoch, c.boot_id)
                && r.monotonic >= c.not_before
                && !c.max_awake.is_zero(),
            "C01 missing/foreign epoch expiry binding"
        );
        let expiry = r
            .monotonic
            .checked_add(c.max_awake)
            .context("C01 epoch expiry overflow")?;
        ensure!(
            self.expires_at == expiry && expiry > r.monotonic,
            "C01 epoch expiry changed/reanchored"
        );
        if let Some(model) = &c.characterized {
            model.validate()?;
            model.witness(
                self.raw_anchor
                    .as_ref()
                    .context("authenticated RAW anchor missing")?,
            )?;
            model.witness(
                c.barrier_raw
                    .as_ref()
                    .context("authenticated RAW barrier missing")?,
            )?;
        } else {
            ensure!(
                self.raw_anchor.is_none(),
                "unbound RAW anchor on legacy rate grant"
            );
        }
        Ok(())
    }

    pub(super) fn error_bound(&self, observation: &Observation) -> Result<Duration> {
        if let Some(model) = &self.challenge.characterized {
            let age = model.reference_raw_age(
                self.recovery.wall,
                self.reference_wall,
                self.recovery.uncertainty,
            )?;
            model.error(
                self.raw_anchor.as_ref().context("RAW anchor missing")?,
                self.recovery.monotonic,
                observation,
                self.recovery.uncertainty,
                age,
            )
        } else {
            self.recovery.error_bound(observation)
        }
    }
    pub(super) fn qualify(&self, observation: &Observation) -> Result<Duration> {
        self.check_live_time(observation.before)?;
        self.check_live_time(observation.after)?;
        self.recovery
            .qualify_with_error(observation, self.error_bound(observation)?)
    }
    pub(super) fn lower_bound(&self, observation: &Observation) -> Result<Duration> {
        self.qualify(observation)?
            .checked_sub(self.error_bound(observation)?)
            .context("epoch interval below zero")
    }

    pub(super) fn check_live_time(&self, now: Duration) -> Result<()> {
        ensure!(
            now >= self.recovery.monotonic && now < self.expires_at,
            "C01 immutable awake epoch expired/regressed"
        );
        Ok(())
    }
}

/// Hash an independently appointed incarnation + durable generation, not OS time
/// plausibility or a process/random domain. The nonce independently prevents replay.
pub(crate) fn epoch_domain(
    binding: &Binding,
    issuer: [u8; 32],
    epoch: u64,
    boot: [u8; 16],
) -> [u8; 16] {
    let mut hash = Sha256::new();
    hash.update(b"C01 qualified epoch v1\0");
    hash.update(binding.local_identity);
    hash.update(binding.incarnation);
    hash.update(binding.reader_schema.to_be_bytes());
    hash.update(binding.writer_schema.to_be_bytes());
    hash.update(issuer);
    hash.update(epoch.to_be_bytes());
    hash.update(boot);
    let digest = hash.finalize();
    digest[..16].try_into().expect("fixed digest prefix")
}

/// Storage failure is sticky. A surviving temporary is uncertainty, not permission
/// to delete it or choose whichever record permits more operations.
pub(crate) struct EpochStore {
    dir: File,
    key: [u8; 32],
    record: EpochRecord,
    poisoned: bool,
    challenge: Option<EpochChallenge>,
    authorized_owner: Option<[u8; 32]>,
    active: Option<([u8; 32], EpochAuthorization, Duration)>,
    active_owner: Option<[u8; 32]>,
    #[cfg(test)]
    crash_at: Option<u8>,
    #[cfg(test)]
    hard_crash: bool,
}
impl Drop for EpochStore {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.key.zeroize();
    }
}
impl EpochStore {
    pub(super) fn invalidate_memory(&mut self) {
        self.active = None;
        self.active_owner = None;
        self.challenge = None;
        self.authorized_owner = None;
    }
    pub(crate) fn provision(
        path: &Path,
        key: [u8; 32],
        binding: Binding,
        delegation: IssuerDelegation,
    ) -> Result<Self> {
        service::validate_binding(&binding)?;
        if let Some(model) = &delegation.characterized {
            model.validate()?;
        }
        ensure!(
            key != [0; 32] && delegation.id != [0; 32] && !delegation.max_awake.is_zero(),
            "C01 missing epoch delegation"
        );
        let dir = directory(path)?;
        ensure!(
            inventory(&dir)?.is_empty(),
            "C01 epoch already provisioned/foreign state"
        );
        let mut store_identity = [0; 32];
        crate::entropy::draw_key_bytes(&mut rand::rngs::OsRng, &mut store_identity)
            .map_err(|_| anyhow::anyhow!("C01 epoch store identity entropy unavailable"))?;
        ensure!(
            store_identity != [0; 32],
            "C01 epoch store identity unavailable"
        );
        let mut store = Self {
            dir,
            key,
            record: EpochRecord {
                version: EPOCH_RECORD_VERSION,
                store_identity,
                binding,
                delegation,
                epoch: 0,
                phase: Phase::RecoveryRequired,
                cause: RecoveryCause::Restart,
                boot_id: [0; 16],
                not_before: Duration::ZERO,
                raw_barrier: None,
                receipt_sha256: None,
            },
            poisoned: true,
            challenge: None,
            authorized_owner: None,
            active: None,
            active_owner: None,
            #[cfg(test)]
            crash_at: None,
            #[cfg(test)]
            hard_crash: false,
        };
        capacity(&store.dir)?;
        let bytes = store.encode(&store.record)?;
        let mut file = at(
            &store.dir,
            CURRENT,
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
        )?;
        allocate(&file)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        store.dir.sync_all()?;
        ensure!(
            store.read()? == store.record,
            "C01 epoch provision readback"
        );
        store.poisoned = false;
        Ok(store)
    }

    pub(crate) fn recover(
        path: &Path,
        key: [u8; 32],
        binding: Binding,
        delegation: IssuerDelegation,
    ) -> Result<Self> {
        service::validate_binding(&binding)?;
        if let Some(model) = &delegation.characterized {
            model.validate()?;
        }
        ensure!(
            key != [0; 32] && delegation.id != [0; 32] && !delegation.max_awake.is_zero(),
            "C01 missing epoch delegation"
        );
        let dir = directory(path)?;
        ensure!(
            inventory(&dir)? == vec![CURRENT.to_string()],
            "C01 epoch missing/ambiguous; reconciliation required"
        );
        let mut store = Self {
            dir,
            key,
            record: EpochRecord {
                version: EPOCH_RECORD_VERSION,
                store_identity: [0; 32],
                binding,
                delegation,
                epoch: 0,
                phase: Phase::RecoveryRequired,
                cause: RecoveryCause::Restart,
                boot_id: [0; 16],
                not_before: Duration::ZERO,
                raw_barrier: None,
                receipt_sha256: None,
            },
            poisoned: true,
            challenge: None,
            authorized_owner: None,
            active: None,
            active_owner: None,
            #[cfg(test)]
            crash_at: None,
            #[cfg(test)]
            hard_crash: false,
        };
        let record = store.read()?;
        ensure!(
            record.binding == store.record.binding && record.delegation == store.record.delegation,
            "C01 epoch binding/delegation changed"
        );
        at(&store.dir, CURRENT, libc::O_RDONLY)?.sync_all()?;
        store.dir.sync_all()?;
        store.record = record;
        store.poisoned = false;
        // No active/challenge/grant is restored. AuthorityService must durably
        // advance the generation before exposing this store on any connection.
        Ok(store)
    }

    fn encode(&self, record: &EpochRecord) -> Result<Vec<u8>> {
        let sealed = crate::storage_crypto::seal(&serde_json::to_vec(record)?, &self.key)?;
        ensure!(sealed.len() <= SLOT_BYTES - 4, "C01 epoch record size");
        let mut out = vec![0; SLOT_BYTES];
        out[..4].copy_from_slice(&(sealed.len() as u32).to_be_bytes());
        out[4..4 + sealed.len()].copy_from_slice(&sealed);
        Ok(out)
    }
    fn read(&self) -> Result<EpochRecord> {
        let file = at(&self.dir, CURRENT, libc::O_RDONLY)?;
        ensure!(
            file.metadata()?.len() == SLOT_BYTES as u64,
            "C01 epoch record length"
        );
        let mut bytes = Vec::new();
        file.take(SLOT_BYTES as u64 + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() == SLOT_BYTES,
            "C01 epoch concurrent record change"
        );
        let n = u32::from_be_bytes(bytes[..4].try_into()?) as usize;
        ensure!(
            (28..=SLOT_BYTES - 4).contains(&n) && bytes[4 + n..].iter().all(|b| *b == 0),
            "C01 epoch envelope"
        );
        let record: EpochRecord =
            serde_json::from_slice(&crate::storage_crypto::open(&bytes[4..4 + n], &self.key)?)?;
        ensure!(
            matches!(record.version, 1 | 2 | EPOCH_RECORD_VERSION)
                && record.store_identity != [0; 32],
            "C01 epoch record version/identity"
        );
        Ok(record)
    }
    fn coherent(&mut self) -> Result<()> {
        ensure!(!self.poisoned, "C01 epoch frozen");
        self.poisoned = true;
        ensure!(
            inventory(&self.dir)? == vec![CURRENT.to_string()] && self.read()? == self.record,
            "C01 epoch changed/uncertain"
        );
        self.poisoned = false;
        Ok(())
    }
    fn crash(&self, point: u8) -> Result<()> {
        #[cfg(test)]
        if self.crash_at == Some(point) && self.hard_crash {
            // Disposable subprocess fault injection: no destructors/cleanup.
            unsafe { libc::_exit(73) }
        }
        #[cfg(test)]
        ensure!(
            self.crash_at != Some(point),
            "C01 injected epoch crash {point}"
        );
        let _ = point;
        Ok(())
    }
    fn persist(&mut self, next: EpochRecord) -> Result<()> {
        self.coherent()?;
        self.poisoned = true;
        self.active = None;
        self.crash(0)?;
        capacity(&self.dir)?;
        let bytes = self.encode(&next)?;
        let mut file = at(
            &self.dir,
            RESERVED,
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
        )?;
        self.crash(1)?;
        allocate(&file)?;
        file.write_all(&bytes)?;
        self.crash(2)?;
        file.sync_all()?;
        self.dir.sync_all()?;
        self.crash(3)?;
        let from = std::ffi::CString::new(RESERVED)?;
        let to = std::ffi::CString::new(CURRENT)?;
        ensure!(
            unsafe {
                libc::renameat(
                    self.dir.as_raw_fd(),
                    from.as_ptr(),
                    self.dir.as_raw_fd(),
                    to.as_ptr(),
                )
            } == 0,
            "C01 epoch rename uncertain"
        );
        self.crash(4)?;
        self.dir.sync_all()?;
        self.crash(5)?;
        ensure!(self.read()? == next, "C01 epoch durable readback");
        self.record = next;
        self.poisoned = false;
        self.crash(6)?;
        Ok(())
    }
    fn boundary(
        &mut self,
        phase: Phase,
        cause: RecoveryCause,
        observation: &Observation,
    ) -> Result<()> {
        self.invalidate_memory();
        ensure!(
            observation.platform == super::super::Platform::Linux
                && observation.after >= observation.before,
            "C01 epoch observation invalid"
        );
        let boot = observation.boot_id.context("C01 epoch boot missing")?;
        ensure!(boot != [0; 16], "C01 epoch boot invalid");
        let mut next = self.record.clone();
        next.epoch = next.epoch.checked_add(1).context("C01 epoch exhausted")?;
        next.version = EPOCH_RECORD_VERSION;
        next.phase = phase;
        next.cause = cause;
        next.boot_id = boot;
        next.not_before = observation.after;
        next.raw_barrier = observation.raw;
        if let Some(model) = &next.delegation.characterized {
            model.witness(
                observation
                    .raw
                    .as_ref()
                    .context("RAW platform/barrier unavailable")?,
            )?;
        }
        next.receipt_sha256 = None;
        self.persist(next)
    }
    pub(super) fn restart(&mut self, observation: &Observation) -> Result<()> {
        // A same-boot restart cannot launder a recorded wake into boot-only scope.
        let cause = if Some(self.record.boot_id) == observation.boot_id
            && self.record.cause != RecoveryCause::Restart
        {
            self.record.cause
        } else {
            RecoveryCause::Restart
        };
        self.boundary(Phase::RecoveryRequired, cause, observation)
    }
    pub(super) fn revoke(&mut self, observation: &Observation) -> Result<()> {
        self.boundary(Phase::SleepRevoked, RecoveryCause::Wake, observation)
    }
    pub(super) fn resume(&mut self, observation: &Observation) -> Result<()> {
        self.coherent()?;
        ensure!(
            self.record.phase == Phase::SleepRevoked,
            "C01 wake without revocation"
        );
        self.boundary(Phase::RecoveryRequired, RecoveryCause::Wake, observation)
    }
    /// Clock-only retirement for an already quiescent serialized app owner. This
    /// never grants power/lifecycle authority or reopens an uncertain reservation.
    pub(super) fn refresh(
        &mut self,
        owner: [u8; 32],
        observation: Result<Observation>,
    ) -> Result<()> {
        self.coherent()?;
        ensure!(
            self.record.delegation.allow_refresh
                && self.record.phase == Phase::Active
                && self.active_owner == Some(owner),
            "clock-only refresh not appointed/active"
        );
        self.invalidate_memory();
        self.boundary(
            Phase::RecoveryRequired,
            RecoveryCause::Refresh,
            &observation?,
        )
    }
    pub(super) fn begin(&mut self, application_owner: [u8; 32]) -> Result<EpochChallenge> {
        self.coherent()?;
        ensure!(
            self.record.version == EPOCH_RECORD_VERSION
                && self.record.epoch > 0
                && self.record.phase == Phase::RecoveryRequired,
            "C01 epoch challenge already consumed/not ready"
        );
        ensure!(
            application_owner != [0; 32],
            "C01 missing appointed application session"
        );
        ensure!(
            self.record.cause != RecoveryCause::Wake || self.record.delegation.allow_wake,
            "C01 issuer delegation does not cover wake"
        );
        ensure!(
            self.record.cause != RecoveryCause::Refresh || self.record.delegation.allow_refresh,
            "C01 issuer delegation does not cover clock-only refresh"
        );
        let mut nonce = [0; 32];
        crate::entropy::draw_key_bytes(&mut rand::rngs::OsRng, &mut nonce)
            .map_err(|_| anyhow::anyhow!("C01 epoch challenge entropy unavailable"))?;
        let challenge = EpochChallenge {
            version: EPOCH_VERSION,
            binding: self.record.binding.clone(),
            delegation_id: self.record.delegation.id,
            application_owner,
            epoch: self.record.epoch,
            cause: self.record.cause,
            boot_id: self.record.boot_id,
            not_before: self.record.not_before,
            max_awake: self.record.delegation.max_awake,
            characterized: self.record.delegation.characterized.clone(),
            barrier_raw: self.record.raw_barrier,
            domain: epoch_domain(
                &self.record.binding,
                self.record.delegation.id,
                self.record.epoch,
                self.record.boot_id,
            ),
            nonce,
        };
        let mut next = self.record.clone();
        next.phase = Phase::Challenged;
        self.persist(next)?;
        self.challenge = Some(challenge.clone());
        Ok(challenge)
    }
    pub(super) fn accept(
        &mut self,
        authorization: &EpochAuthorization,
        observation: &Observation,
        floor: u64,
    ) -> Result<()> {
        // A malformed or stale receipt consumes the challenge too. No retry loop.
        let challenge = self
            .challenge
            .take()
            .context("C01 no fresh epoch challenge")?;
        self.coherent()?;
        ensure!(
            self.record.phase == Phase::Challenged
                && authorization.version == EPOCH_VERSION
                && authorization.challenge == challenge,
            "C01 epoch authorization stale/foreign"
        );
        let r = &authorization.recovery;
        authorization.validate_expiry_binding(&self.record.binding)?;
        authorization.check_live_time(observation.after)?;
        ensure!(
            r.domain == challenge.domain
                && r.boot_id == challenge.boot_id
                && r.monotonic >= challenge.not_before,
            "C01 old domain/boot/pre-boundary observation"
        );
        let age = observation
            .after
            .checked_sub(r.monotonic)
            .context("C01 future recovery observation")?;
        let since_barrier = r
            .monotonic
            .checked_sub(challenge.not_before)
            .context("C01 pre-boundary reference")?;
        let barrier_error = if let Some(model) = &challenge.characterized {
            let raw = authorization.raw_anchor.context("RAW anchor missing")?;
            let point = Observation {
                platform: super::super::Platform::Linux,
                wall: r.wall,
                before: r.monotonic,
                after: r.monotonic,
                boot_id: Some(r.boot_id),
                raw: Some(raw),
            };
            model.barrier_error(
                challenge
                    .barrier_raw
                    .as_ref()
                    .context("RAW barrier missing")?,
                challenge.not_before,
                &point,
                r.uncertainty,
                model.reference_raw_age(r.wall, authorization.reference_wall, r.uncertainty)?,
            )?
        } else {
            r.uncertainty
                .checked_add(r.elapsed_error_bound(since_barrier)?)
                .context("barrier error overflow")?
        };
        let boundary_upper = r
            .wall
            .checked_sub(since_barrier)
            .and_then(|value| value.checked_add(barrier_error))
            .context("C01 reference freshness interval overflow")?;
        ensure!(
            authorization.reference_wall > boundary_upper && authorization.reference_wall <= r.wall,
            "C01 stale/pre-boundary authenticated reference"
        );
        ensure!(
            age < IO_BUDGET && authorization.lower_bound(observation)?.as_secs() >= floor,
            "C01 stale/below-watermark epoch approval"
        );
        let mut next = self.record.clone();
        next.phase = Phase::Authorized;
        next.receipt_sha256 = Some(Sha256::digest(serde_json::to_vec(authorization)?).into());
        self.persist(next)?;
        self.authorized_owner = Some(challenge.application_owner);
        Ok(())
    }
    pub(super) fn consume(&mut self, owner: [u8; 32]) -> Result<()> {
        let expected = self
            .authorized_owner
            .take()
            .context("C01 epoch approval already consumed")?;
        self.coherent()?;
        ensure!(
            self.record.phase == Phase::Authorized,
            "C01 epoch approval unavailable"
        );
        let mut next = self.record.clone();
        next.phase = Phase::Consumed;
        self.persist(next)?;
        ensure!(
            owner == expected,
            "C01 recovery assigned to another application session"
        );
        Ok(())
    }
    pub(super) fn activate(
        &mut self,
        owner: [u8; 32],
        authorization: EpochAuthorization,
        observation: &Observation,
    ) -> Result<()> {
        ensure!(
            self.record.phase == Phase::Consumed && owner != [0; 32],
            "C01 epoch not consumed/owner missing"
        );
        ensure!(
            self.record.receipt_sha256
                == Some(Sha256::digest(serde_json::to_vec(&authorization)?).into()),
            "epoch receipt changed after consumption"
        );
        authorization.qualify(observation)?;
        let mut next = self.record.clone();
        next.phase = Phase::Active;
        self.persist(next)?;
        self.active = Some((owner, authorization, observation.after));
        self.active_owner = Some(owner);
        Ok(())
    }
    pub(super) fn sample(
        &mut self,
        owner: [u8; 32],
        domain: [u8; 16],
        observation: &Observation,
    ) -> Result<Duration> {
        self.coherent()?;
        let (expected, authorization, previous) =
            self.active.take().context("C01 epoch not active")?;
        ensure!(
            self.record.phase == Phase::Active
                && owner == expected
                && domain == authorization.recovery.domain,
            "C01 old epoch/session/domain"
        );
        ensure!(
            observation.before >= previous,
            "C01 epoch sample regression"
        );
        authorization.qualify(observation)?;
        let uncertainty = authorization.error_bound(observation)?;
        self.active = Some((expected, authorization, observation.after));
        Ok(uncertainty)
    }
    pub(super) fn owner_domain(&self) -> Result<[u8; 16]> {
        Ok(self
            .active
            .as_ref()
            .context("C01 epoch inactive")?
            .1
            .recovery
            .domain)
    }
    pub(super) fn binding(&self) -> &Binding {
        &self.record.binding
    }
    pub(super) fn identity(&self) -> [u8; 32] {
        self.record.store_identity
    }
    pub(super) fn device(&self) -> Result<u64> {
        use std::os::unix::fs::MetadataExt;
        Ok(self.dir.metadata()?.dev())
    }
    pub(super) fn allocated_bytes(&self) -> Result<u64> {
        use std::os::unix::fs::MetadataExt;
        let mut bytes = 0u64;
        for name in inventory(&self.dir)? {
            bytes = bytes
                .checked_add(
                    at(&self.dir, &name, libc::O_RDONLY)?
                        .metadata()?
                        .blocks()
                        .checked_mul(512)
                        .context("C01 epoch allocation overflow")?,
                )
                .context("C01 epoch allocation overflow")?;
        }
        Ok(bytes)
    }
}

#[cfg(test)]
#[path = "independent_clock_fence_epoch_tests.rs"]
mod tests;
