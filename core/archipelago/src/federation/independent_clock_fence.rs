//! Linux client for an independently owned, launcher-provisioned authority.
//!
//! The service engine is in `service`; neither module claims installed acceptance.
//! No socket pathname, environment discovery, local time approval or file fallback.
//! The trusted launcher supplies a connected AF_UNIX/SOCK_SEQPACKET descriptor and
//! the exact peer credentials plus protected identity/schema/incarnation binding.
//! The peer must be isolated from application writes and snapshot rollback. Its
//! authenticated recovery/time provenance, durable CAS, exclusion of old writers,
//! and resource reservations must be qualified independently. SO_PEERCRED alone
//! does not prove those properties. See INDEPENDENT-CLOCK-FENCE.md.
//!
//! Recovery and fence I/O use one suspend-inclusive bounded deadline. Final clock
//! samples perform only local validation against the authenticated immutable
//! recovery trajectory; no IPC wait is inserted at the final effect boundary.

use super::{Observation, RecoveryAuthority};
use crate::federation::clock_fence::{Fault, Watermark};
use crate::federation::protected_storage::{
    Anchor, Fence, FENCE_CONTROL_BYTES, FLOOR_BYTES, FLOOR_INODES,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cell::{Cell, RefCell};
use std::os::fd::{AsRawFd, OwnedFd};
use std::rc::Rc;
use std::time::Duration;

#[path = "independent_clock_fence_service.rs"]
pub(crate) mod service;

#[path = "independent_clock_fence_epoch.rs"]
pub(crate) mod epoch;

const PACKET_BYTES: usize = 8192;
pub(crate) const WIRE_VERSION: u32 = 4;
// Schema 2 adds digest-bound control-only floor transactions. Snapshot encoding
// stays format 1; schema-1 writers/readers are excluded by the pinned binding.
pub(crate) const PROTECTED_SCHEMA: u32 = 2;
// Transport availability bound, NOT authorization skew or a time-source policy.
const IO_BUDGET: Duration = Duration::from_secs(2);

/// Values supplied by the trusted launcher, not loaded from restorable app data.
/// This wire version is a private adapter protocol, not a new C01 event schema.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pub local_identity: [u8; 32],
    pub incarnation: [u8; 32],
    pub reader_schema: u32,
    pub writer_schema: u32,
}

#[derive(Clone, Copy)]
pub(crate) struct PeerIdentity {
    pub pid: libc::pid_t,
    pub uid: libc::uid_t,
    pub gid: libc::gid_t,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "operation", deny_unknown_fields)]
enum Operation {
    /// Authoritative owner sampling. Final-effect clients independently check
    /// immutable expiry locally and never wait for a sample RPC.
    EpochSample {
        domain: [u8; 16],
    },
    Recover {
        minimum: u64,
        observation: Observation,
    },
    Load,
    Preflight {
        next: Anchor,
    },
    CompareAndAdvance {
        expected: Option<Anchor>,
        next: Anchor,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u32,
    binding: Binding,
    session: [u8; 32],
    sequence: u64,
    operation: Operation,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    version: u32,
    binding: Binding,
    session: [u8; 32],
    sequence: u64,
    request_sha256: [u8; 32],
    reply: Reply,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "result", deny_unknown_fields)]
enum Reply {
    /// Versioned issuer receipt, including its immutable expiry. Epoch clients
    /// refuse legacy Clock replies instead of silently losing the lifetime.
    EpochClock {
        authorization: epoch::EpochAuthorization,
    },
    EpochSample {
        domain: [u8; 16],
        observation: Observation,
        uncertainty: Duration,
    },
    /// Authority attests to the EXACT observation, representative and minimum
    /// bound in request_sha256, including suspend/coherence/replay checks.
    Clock {
        recovery: ExplicitRecovery,
    },
    Loaded {
        anchor: Option<Anchor>,
    },
    /// Actual aggregate allocated control usage including all temporary slots,
    /// and reserved transition space, measured on the independent filesystem.
    Reserved {
        next: Anchor,
        control_bytes: u64,
        available_bytes: u64,
        available_inodes: u64,
        transition_reserved: bool,
    },
    /// Sent ONLY after atomic comparison and durable independent persistence.
    Advanced {
        anchor: Anchor,
    },
    Refused,
}

struct Channel {
    fd: OwnedFd,
    peer: PeerIdentity,
    binding: Binding,
    session: [u8; 32],
    sequence: u64,
    poisoned: bool,
}

/// Split handles share a single serialized channel and sticky failure state.
/// Rc deliberately prevents sending them to independent concurrent workers.
pub(crate) struct IndependentRecovery {
    channel: Rc<RefCell<Channel>>,
    attempted: bool,
    domain: Option<[u8; 16]>,
    recovery: Option<ExplicitRecovery>,
    last_monotonic: Option<Duration>,
    require_live_epoch: bool,
    epoch_authorization: Option<epoch::EpochAuthorization>,
    last_live_check: Cell<Option<Duration>>,
    boottime_reader: fn() -> Result<Duration>,
    model_reader: fn() -> std::result::Result<Observation, Fault>,
    last_raw_check: Cell<Option<super::RawWitness>>,
    last_sample_raw: Option<super::RawWitness>,
}
pub(crate) struct IndependentFence {
    channel: Rc<RefCell<Channel>>,
    reserved: Option<Anchor>,
}

/// Only an explicit trusted-launcher integration may call this constructor.
/// Takes descriptor ownership; no duplicate socket or transferable permit escapes.
pub(crate) fn from_launcher(
    fd: OwnedFd,
    peer: PeerIdentity,
    binding: Binding,
) -> Result<(IndependentRecovery, IndependentFence)> {
    ensure!(
        binding.local_identity != [0; 32]
            && binding.incarnation != [0; 32]
            && binding.reader_schema == PROTECTED_SCHEMA
            && binding.writer_schema == PROTECTED_SCHEMA,
        "C01 authority binding missing"
    );
    // A same-UID process is not independent of the application's write authority.
    // This intentionally refuses a root application talking to a root daemon.
    ensure!(
        peer.pid > 0
            && peer.pid != unsafe { libc::getpid() }
            && peer.uid != unsafe { libc::geteuid() },
        "C01 authority is not independent"
    );
    let mut session = [0; 32];
    crate::entropy::draw_key_bytes(&mut rand::rngs::OsRng, &mut session)
        .map_err(|_| anyhow::anyhow!("C01 authority session entropy unavailable"))?;
    ensure!(session != [0; 32], "C01 authority session invalid");
    let channel = Channel {
        fd,
        peer,
        binding,
        session,
        sequence: 0,
        poisoned: false,
    };
    channel.check_peer()?;
    // Do not leak this capability into exec'd children. Per-call DONTWAIT avoids
    // changing O_NONBLOCK on any launcher alias of the open file description.
    let flags = unsafe { libc::fcntl(channel.fd.as_raw_fd(), libc::F_GETFD) };
    ensure!(
        flags >= 0
            && unsafe {
                libc::fcntl(
                    channel.fd.as_raw_fd(),
                    libc::F_SETFD,
                    flags | libc::FD_CLOEXEC,
                )
            } == 0,
        "C01 authority descriptor flags unavailable"
    );
    let channel = Rc::new(RefCell::new(channel));
    Ok((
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
            model_reader: super::read_observation,
            last_raw_check: Cell::new(None),
            last_sample_raw: None,
        },
        IndependentFence {
            channel,
            reserved: None,
        },
    ))
}

/// Epoch-aware local sampler. A zero-time kernel liveness check observes the
/// owner's socket shutdown; it never inserts a blocking sample RPC. Full native
/// retirement/power mediation and crash pidfd ownership remain launcher duties.
pub(crate) fn from_epoch_launcher(
    fd: OwnedFd,
    peer: PeerIdentity,
    binding: Binding,
) -> Result<(IndependentRecovery, IndependentFence)> {
    let (mut recovery, fence) = from_launcher(fd, peer, binding)?;
    recovery.require_live_epoch = true;
    Ok((recovery, fence))
}

/// Read-only transport authentication, also used before application startup.
pub(crate) fn check_peer(fd: &OwnedFd, peer: PeerIdentity) -> Result<()> {
    let fd = fd.as_raw_fd();
    let mut kind: libc::c_int = 0;
    let mut size = std::mem::size_of_val(&kind) as libc::socklen_t;
    // SAFETY: owned descriptor, correctly sized live output buffers. Values
    // are examined only after successful getsockopt with the exact length.
    ensure!(
        unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_TYPE,
                (&mut kind as *mut libc::c_int).cast(),
                &mut size,
            )
        } == 0
            && size as usize == std::mem::size_of_val(&kind)
            && kind == libc::SOCK_SEQPACKET,
        "C01 authority socket type mismatch"
    );
    let mut domain: libc::c_int = 0;
    size = std::mem::size_of_val(&domain) as libc::socklen_t;
    ensure!(
        unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_DOMAIN,
                (&mut domain as *mut libc::c_int).cast(),
                &mut size,
            )
        } == 0
            && size as usize == std::mem::size_of_val(&domain)
            && domain == libc::AF_UNIX,
        "C01 authority socket domain mismatch"
    );
    let mut credentials = std::mem::MaybeUninit::<libc::ucred>::uninit();
    size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    ensure!(
        unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                credentials.as_mut_ptr().cast(),
                &mut size,
            )
        } == 0
            && size as usize == std::mem::size_of::<libc::ucred>(),
        "C01 authority peer credentials unavailable"
    );
    let credentials = unsafe { credentials.assume_init() };
    ensure!(
        credentials.pid == peer.pid && credentials.uid == peer.uid && credentials.gid == peer.gid,
        "C01 authority peer identity mismatch"
    );
    Ok(())
}

impl Channel {
    fn check_connected(&self) -> Result<()> {
        let mut item = libc::pollfd {
            fd: self.fd.as_raw_fd(),
            events: libc::POLLIN | libc::POLLRDHUP,
            revents: 0,
        };
        ensure!(
            unsafe { libc::poll(&mut item, 1, 0) } >= 0
                && item.revents
                    & (libc::POLLHUP | libc::POLLRDHUP | libc::POLLERR | libc::POLLNVAL)
                    == 0,
            "C01 epoch authority channel retired"
        );
        Ok(())
    }
    fn check_peer(&self) -> Result<()> {
        check_peer(&self.fd, self.peer)
    }

    fn transact<T>(
        &mut self,
        operation: Operation,
        accept: impl FnOnce(Reply) -> Result<T>,
    ) -> Result<T> {
        ensure!(!self.poisoned, "C01 authority frozen");
        // Includes serialization, syscall, parsing, receipt validation and unwind.
        self.poisoned = true;
        self.check_peer()?;
        let sequence = self
            .sequence
            .checked_add(1)
            .context("C01 authority sequence exhausted")?;
        let request = Request {
            version: WIRE_VERSION,
            binding: self.binding.clone(),
            session: self.session,
            sequence,
            operation,
        };
        // All request shapes are fixed-size: at most two anchors/one observation.
        // There are no caller-controlled strings, vectors or recursive values.
        let bytes = serde_json::to_vec(&request)?;
        ensure!(
            bytes.len() <= PACKET_BYTES,
            "C01 authority request oversized"
        );
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        let deadline = deadline()?;
        send_packet(&self.fd, &bytes, deadline)?;
        let bytes = receive_packet(&self.fd, deadline)?;
        let response: Response = serde_json::from_slice(&bytes)?;
        ensure!(
            response.version == WIRE_VERSION
                && response.binding == self.binding
                && response.session == self.session
                && response.sequence == sequence
                && response.request_sha256 == digest,
            "C01 authority stale/foreign receipt"
        );
        let value = accept(response.reply)?;
        self.sequence = sequence;
        self.poisoned = false;
        Ok(value)
    }
}

impl IndependentRecovery {
    fn check_epoch_lifetime(&self, observation: Option<&Observation>) -> Result<(), Fault> {
        if !self.require_live_epoch {
            return Ok(());
        }
        let mut channel = self.channel.try_borrow_mut().map_err(|_| Fault::Frozen)?;
        if channel.poisoned {
            return Err(Fault::Frozen);
        }
        // Sticky even on an unavailable clock or an unwind. No owner scheduling
        // or timely socket shutdown is required to enforce the deadline.
        channel.poisoned = true;
        channel.check_connected().map_err(|_| Fault::Frozen)?;
        let grant = self.epoch_authorization.as_ref().ok_or(Fault::Frozen)?;
        if grant.challenge.characterized.is_some() {
            let current = (self.model_reader)()?;
            grant
                .qualify(&current)
                .map_err(|error| {
                    tracing::warn!(reason = %error, "C01 live clock qualification refused");
                    Fault::ClockUnavailable
                })?;
            let raw = current.raw.ok_or(Fault::ClockUnavailable)?;
            if self.last_raw_check.get().is_some_and(|old| {
                raw.before < old.before || raw.after < old.after || raw.identity != old.identity
            }) {
                return Err(Fault::MonotonicRegression);
            }
            self.last_raw_check.set(Some(raw));
        }
        let now = (self.boottime_reader)().map_err(|_| Fault::ClockUnavailable)?;
        grant
            .check_live_time(now)
            .map_err(|_| Fault::ClockUnavailable)?;
        if self
            .last_live_check
            .get()
            .is_some_and(|previous| now < previous)
        {
            return Err(Fault::MonotonicRegression);
        }
        if let Some(o) = observation {
            if grant.challenge.characterized.is_some() {
                let raw = o.raw.ok_or(Fault::ClockUnavailable)?;
                if self.last_sample_raw.is_some_and(|old| {
                    raw.before < old.before || raw.after < old.after || raw.identity != old.identity
                }) {
                    return Err(Fault::MonotonicRegression);
                }
            }
            grant
                .check_live_time(o.before)
                .map_err(|_| Fault::ClockUnavailable)?;
            grant
                .check_live_time(o.after)
                .map_err(|_| Fault::ClockUnavailable)?;
            if o.after > now
                || self
                    .last_monotonic
                    .is_some_and(|previous| o.after < previous)
            {
                return Err(Fault::MonotonicRegression);
            }
            grant.qualify(o).map_err(|_| Fault::ClockUnavailable)?;
        }
        self.last_live_check.set(Some(now));
        channel.poisoned = false;
        Ok(())
    }
}

impl RecoveryAuthority for IndependentRecovery {
    fn renewal_due(&self) -> Result<bool, Fault> {
        if !self.require_live_epoch {
            return Ok(false);
        }
        let channel = self.channel.try_borrow().map_err(|_| Fault::Frozen)?;
        // A lost/cancelled owner is not a clock-only renewal appointment.
        channel.check_connected().map_err(|_| Fault::Frozen)?;
        let grant = self.epoch_authorization.as_ref().ok_or(Fault::Frozen)?;
        let now = (self.boottime_reader)().map_err(|_| Fault::ClockUnavailable)?;
        if now < grant.recovery.monotonic || self.last_live_check.get().is_some_and(|old| now < old)
        {
            return Err(Fault::MonotonicRegression);
        }
        if let Some(model) = &grant.challenge.characterized {
            let current = (self.model_reader)()?;
            if current.boot_id != Some(grant.recovery.boot_id) {
                return Err(Fault::ClockDomainChanged);
            }
            let raw = current.raw.ok_or(Fault::ClockUnavailable)?;
            model.witness(&raw).map_err(|_| Fault::ClockDomainChanged)?;
            let anchor = grant.raw_anchor.ok_or(Fault::Frozen)?;
            if raw.before < anchor.before || raw.after < anchor.after {
                return Err(Fault::MonotonicRegression);
            }
            let age = model
                .reference_raw_age(
                    grant.recovery.wall,
                    grant.reference_wall,
                    grant.recovery.uncertainty,
                )
                .map_err(|_| Fault::ClockUnavailable)?;
            let total = (raw.after - anchor.before)
                .checked_add(age)
                .ok_or(Fault::ArithmeticOverflow)?;
            if total >= model.max_raw_holdover {
                return Ok(true);
            }
            let db = current
                .before
                .checked_sub(grant.recovery.monotonic)
                .ok_or(Fault::MonotonicRegression)?;
            let lo = raw.before.saturating_sub(anchor.after);
            let hi = raw.after - anchor.before;
            let difference = db
                .as_nanos()
                .abs_diff(lo.as_nanos())
                .max(db.as_nanos().abs_diff(hi.as_nanos()));
            if difference > model.max_adjustment.as_nanos() {
                return Ok(true);
            }
        }
        Ok(now >= grant.expires_at)
    }
    fn before_observation(&self) -> Result<(), Fault> {
        self.check_epoch_lifetime(None)
    }
    fn recover(
        &mut self,
        minimum: Watermark,
        observation: &Observation,
    ) -> Result<[u8; 16], Fault> {
        let mut channel = self.channel.try_borrow_mut().map_err(|_| Fault::Frozen)?;
        if self.attempted {
            channel.poisoned = true;
            return Err(Fault::Frozen);
        }
        self.attempted = true;
        let epoch_required = self.require_live_epoch;
        let binding = channel.binding.clone();
        let (recovery, authorization) = channel
            .transact(
                Operation::Recover {
                    minimum: minimum.seconds(),
                    observation: *observation,
                },
                |reply| match reply {
                    Reply::EpochClock { authorization } if epoch_required => {
                        authorization.validate_expiry_binding(&binding)?;
                        authorization.check_live_time(observation.before)?;
                        authorization.check_live_time(observation.after)?;
                        ensure!(
                            authorization.lower_bound(observation)?.as_secs() >= minimum.seconds(),
                            "C01 recovery below floor"
                        );
                        Ok((authorization.recovery.clone(), Some(authorization)))
                    }
                    Reply::Clock { recovery } if !epoch_required => {
                        let logical = recovery.lower_bound(observation)?;
                        ensure!(
                            logical.as_secs() >= minimum.seconds(),
                            "C01 recovery below floor"
                        );
                        Ok((recovery, None))
                    }
                    _ => anyhow::bail!("C01 recovery not qualified"),
                },
            )
            .map_err(|error| {
                tracing::warn!(reason = %error, "C01 clock recovery exchange refused");
                Fault::ClockUnavailable
            })?;
        self.domain = Some(recovery.domain);
        self.last_monotonic = Some(observation.after);
        self.last_sample_raw = observation.raw;
        let domain = recovery.domain;
        self.recovery = Some(recovery);
        self.epoch_authorization = authorization;
        drop(channel);
        self.check_epoch_lifetime(Some(observation))?;
        Ok(domain)
    }

    fn qualify_sample(
        &mut self,
        observation: &Observation,
        expected_domain: [u8; 16],
    ) -> Result<[u8; 16], Fault> {
        self.check_epoch_lifetime(Some(observation))?;
        let mut channel = self.channel.try_borrow_mut().map_err(|_| Fault::Frozen)?;
        if self.domain != Some(expected_domain) {
            channel.poisoned = true;
            return Err(Fault::ClockDomainChanged);
        }
        if channel.poisoned {
            return Err(Fault::Frozen);
        }
        channel.poisoned = true;
        let recovery = self.recovery.as_ref().ok_or(Fault::Frozen)?;
        if self
            .last_monotonic
            .is_some_and(|previous| observation.before < previous)
        {
            return Err(Fault::MonotonicRegression);
        }
        if let Some(grant) = &self.epoch_authorization {
            grant
                .qualify(observation)
                .map_err(|_| Fault::ClockUnavailable)?;
        } else {
            recovery
                .qualify(observation)
                .map_err(|_| Fault::ClockUnavailable)?;
        }
        self.last_monotonic = Some(observation.after);
        self.last_sample_raw = observation.raw;
        channel.poisoned = false;
        drop(channel);
        self.check_epoch_lifetime(Some(observation))?;
        Ok(expected_domain)
    }

    fn recovered_wall(&self, observation: &Observation) -> Result<Duration, Fault> {
        self.check_epoch_lifetime(Some(observation))?;
        let wall = if let Some(grant) = &self.epoch_authorization {
            grant
                .qualify(observation)
                .map_err(|_| Fault::ClockUnavailable)?
        } else {
            self.recovery
                .as_ref()
                .ok_or(Fault::Frozen)?
                .qualify(observation)
                .map_err(|_| Fault::ClockUnavailable)?
        };
        self.check_epoch_lifetime(Some(observation))?;
        Ok(wall)
    }
    fn uncertainty(&self, observation: &Observation) -> Result<Duration, Fault> {
        self.check_epoch_lifetime(Some(observation))?;
        let error = if let Some(grant) = &self.epoch_authorization {
            grant
                .error_bound(observation)
                .map_err(|_| Fault::ClockUnavailable)?
        } else {
            self.recovery
                .as_ref()
                .ok_or(Fault::Frozen)?
                .error_bound(observation)
                .map_err(|_| Fault::ClockUnavailable)?
        };
        self.check_epoch_lifetime(Some(observation))?;
        Ok(error)
    }
}

fn validate_anchor(anchor: &Anchor, incarnation: [u8; 32]) -> Result<()> {
    ensure!(
        anchor.incarnation == incarnation && anchor.revision > 0 && anchor.digest != [0; 32],
        "C01 independent anchor invalid"
    );
    Ok(())
}

impl Fence for IndependentFence {
    fn load(&mut self) -> Result<Option<Anchor>> {
        let mut channel = self
            .channel
            .try_borrow_mut()
            .context("C01 authority busy")?;
        let incarnation = channel.binding.incarnation;
        channel.transact(Operation::Load, |reply| match reply {
            Reply::Loaded { anchor } => {
                if let Some(anchor) = &anchor {
                    validate_anchor(anchor, incarnation)?;
                }
                // None is an explicit authenticated reply, never an I/O default.
                Ok(anchor)
            }
            _ => anyhow::bail!("C01 independent load refused"),
        })
    }

    fn preflight(&mut self, next: &Anchor) -> Result<()> {
        self.reserved = None;
        let mut channel = self
            .channel
            .try_borrow_mut()
            .context("C01 authority busy")?;
        ensure!(!channel.poisoned, "C01 authority frozen");
        channel.poisoned = true;
        validate_anchor(next, channel.binding.incarnation)?;
        channel.poisoned = false;
        channel.transact(
            Operation::Preflight { next: next.clone() },
            |reply| match reply {
                Reply::Reserved {
                    next: receipt,
                    control_bytes,
                    available_bytes,
                    available_inodes,
                    transition_reserved,
                } => {
                    ensure!(
                        &receipt == next
                            && control_bytes > 0
                            && control_bytes <= FENCE_CONTROL_BYTES as u64
                            && available_bytes >= FLOOR_BYTES
                            && available_inodes >= FLOOR_INODES
                            && transition_reserved,
                        "C01 independent reservation refused"
                    );
                    Ok(())
                }
                _ => anyhow::bail!("C01 independent preflight refused"),
            },
        )?;
        self.reserved = Some(next.clone());
        Ok(())
    }

    fn compare_and_advance(&mut self, expected: Option<&Anchor>, next: &Anchor) -> Result<()> {
        let reserved = self.reserved.take();
        let mut channel = self
            .channel
            .try_borrow_mut()
            .context("C01 authority busy")?;
        // Local precondition failure is sticky too; no stale reservation reuse.
        ensure!(!channel.poisoned, "C01 authority frozen");
        channel.poisoned = true;
        ensure!(
            reserved.as_ref() == Some(next),
            "C01 independent reservation missing"
        );
        validate_anchor(next, channel.binding.incarnation)?;
        match expected {
            Some(old) => {
                validate_anchor(old, channel.binding.incarnation)?;
                crate::federation::protected_storage::validate_transition(Some(old), next)?;
            }
            None => ensure!(
                next.revision == 1,
                "C01 independent initial revision invalid"
            ),
        }
        channel.poisoned = false;
        channel.transact(
            Operation::CompareAndAdvance {
                expected: expected.cloned(),
                next: next.clone(),
            },
            |reply| match reply {
                Reply::Advanced { anchor } if &anchor == next => Ok(()),
                _ => anyhow::bail!("C01 independent commit uncertain/refused"),
            },
        )
    }
}

/// Authenticated EXPLICIT local recovery, not a certificate generated from OS
/// plausibility. Only the service's separately authenticated admin channel may
/// install this value. The admin attests the UTC/BOOTTIME mapping, boot identity
/// and platform's suspend/representative/error qualification. max_bracket is a
/// measured qualification bound, NOT an added expiry/drift tolerance.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExplicitRecovery {
    pub domain: [u8; 16],
    pub boot_id: [u8; 16],
    pub wall: Duration,
    pub monotonic: Duration,
    pub max_bracket: Duration,
    /// Authenticated anchor error, including the original collection bracket.
    pub uncertainty: Duration,
    /// Measured platform bound on additional error per elapsed BOOTTIME second.
    /// Required in wire v4; never inferred as zero from an older packet.
    pub max_elapsed_error_ppb: u64,
}

impl ExplicitRecovery {
    fn elapsed_error_bound(&self, elapsed: Duration) -> Result<Duration> {
        let growth = elapsed
            .as_nanos()
            .checked_mul(u128::from(self.max_elapsed_error_ppb))
            .and_then(|n| n.checked_add(999_999_999))
            .context("C01 uncertainty overflow")?
            / 1_000_000_000;
        let seconds = u64::try_from(growth / 1_000_000_000).context("C01 uncertainty overflow")?;
        Ok(Duration::new(seconds, (growth % 1_000_000_000) as u32))
    }

    fn error_bound(&self, observation: &Observation) -> Result<Duration> {
        let elapsed = observation
            .after
            .checked_sub(self.monotonic)
            .context("C01 uncertainty monotonic regression")?;
        let growth = self.elapsed_error_bound(elapsed)?;
        let bracket = observation
            .after
            .checked_sub(observation.before)
            .context("C01 uncertainty bracket regression")?;
        self.uncertainty
            .checked_add(growth)
            .and_then(|error| error.checked_add(bracket))
            .context("C01 uncertainty overflow")
    }

    fn lower_bound(&self, observation: &Observation) -> Result<Duration> {
        self.qualify(observation)?
            .checked_sub(self.error_bound(observation)?)
            .context("C01 recovery interval below epoch")
    }

    fn qualify(&self, observation: &Observation) -> Result<Duration> {
        self.qualify_with_error(observation, self.error_bound(observation)?)
    }

    fn qualify_with_error(&self, observation: &Observation, error: Duration) -> Result<Duration> {
        ensure!(
            self.domain != [0; 16]
                && self.boot_id != [0; 16]
                && observation.platform == super::Platform::Linux
                && observation.boot_id == Some(self.boot_id),
            "C01 recovery domain changed"
        );
        let bracket = observation
            .after
            .checked_sub(observation.before)
            .context("C01 clock bracket regression")?;
        ensure!(
            bracket <= self.max_bracket,
            "C01 unqualified observation bracket"
        );
        let elapsed = observation
            .before
            .checked_sub(self.monotonic)
            .context("C01 recovery monotonic regression")?;
        let logical = self
            .wall
            .checked_add(elapsed)
            .context("C01 recovery overflow")?;
        let lower = logical
            .checked_sub(error)
            .context("C01 recovery interval below epoch")?;
        let upper = logical
            .checked_add(error)
            .context("C01 recovery overflow")?;
        // Conservative interval check: uncertain observations cannot straddle
        // either strict 300-second boundary and be accepted by rounding.
        for endpoint in [lower, upper] {
            let drift = if observation.wall >= endpoint {
                observation.wall - endpoint
            } else {
                endpoint - observation.wall
            };
            ensure!(
                drift <= crate::federation::clock_fence::DISCONTINUITY,
                "C01 recovery clock discontinuity"
            );
        }
        Ok(logical)
    }
}

fn monotonic_now() -> Result<Duration> {
    super::os_clock(libc::CLOCK_BOOTTIME)
        .map_err(|_| anyhow::anyhow!("C01 deadline clock unavailable"))
}
fn deadline() -> Result<Duration> {
    monotonic_now()?
        .checked_add(IO_BUDGET)
        .context("C01 deadline overflow")
}
fn before_deadline(end: Duration) -> Result<Duration> {
    let remaining = end
        .checked_sub(monotonic_now()?)
        .context("C01 authority deadline expired")?;
    ensure!(!remaining.is_zero(), "C01 authority deadline expired");
    Ok(remaining)
}
fn wait_ready(fd: &OwnedFd, events: libc::c_short, end: Duration) -> Result<()> {
    // Bound signal interruptions as well as elapsed BOOTTIME (includes suspend).
    for _ in 0..64 {
        let remaining = before_deadline(end)?;
        let millis = remaining
            .as_millis()
            .saturating_add(1)
            .min(i32::MAX as u128) as i32;
        let mut item = libc::pollfd {
            fd: fd.as_raw_fd(),
            events,
            revents: 0,
        };
        // SAFETY: one live pollfd and owned descriptor, finite timeout.
        let result = unsafe { libc::poll(&mut item, 1, millis) };
        let error = if result < 0 {
            Some(std::io::Error::last_os_error())
        } else {
            None
        };
        before_deadline(end)?;
        if error.is_some_and(|error| error.kind() == std::io::ErrorKind::Interrupted) {
            continue;
        }
        ensure!(
            result > 0 && item.revents & (libc::POLLERR | libc::POLLNVAL) == 0,
            "C01 authority poll failed/timed out"
        );
        // POLLIN together with HUP may contain the last complete durable receipt.
        ensure!(item.revents & events != 0, "C01 authority disconnected");
        return Ok(());
    }
    anyhow::bail!("C01 authority interruption budget exhausted")
}
fn send_packet(fd: &OwnedFd, bytes: &[u8], end: Duration) -> Result<()> {
    ensure!(
        !bytes.is_empty() && bytes.len() <= PACKET_BYTES,
        "C01 packet size invalid"
    );
    for _ in 0..64 {
        wait_ready(fd, libc::POLLOUT, end)?;
        let sent = unsafe {
            libc::send(
                fd.as_raw_fd(),
                bytes.as_ptr().cast(),
                bytes.len(),
                libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
            )
        };
        let error = if sent < 0 {
            Some(std::io::Error::last_os_error())
        } else {
            None
        };
        before_deadline(end)?;
        if let Some(error) = error {
            if matches!(
                error.kind(),
                std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
            ) {
                continue;
            }
        }
        ensure!(sent == bytes.len() as isize, "C01 authority send uncertain");
        return Ok(());
    }
    anyhow::bail!("C01 authority send budget exhausted")
}
fn receive_packet(fd: &OwnedFd, end: Duration) -> Result<Vec<u8>> {
    for _ in 0..64 {
        wait_ready(fd, libc::POLLIN, end)?;
        let mut bytes = [0u8; PACKET_BYTES];
        let received = unsafe {
            libc::recv(
                fd.as_raw_fd(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
                libc::MSG_DONTWAIT | libc::MSG_TRUNC,
            )
        };
        let error = if received < 0 {
            Some(std::io::Error::last_os_error())
        } else {
            None
        };
        before_deadline(end)?;
        if let Some(error) = error {
            if matches!(
                error.kind(),
                std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
            ) {
                continue;
            }
        }
        ensure!(
            received > 0 && received <= PACKET_BYTES as isize,
            "C01 authority reply absent/truncated"
        );
        return Ok(bytes[..received as usize].to_vec());
    }
    anyhow::bail!("C01 authority receive budget exhausted")
}

#[cfg(test)]
#[path = "independent_clock_fence_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "independent_clock_fence_expiry_tests.rs"]
mod expiry_tests;

#[cfg(test)]
#[path = "independent_clock_fence_characterized_tests.rs"]
mod characterized_tests;
