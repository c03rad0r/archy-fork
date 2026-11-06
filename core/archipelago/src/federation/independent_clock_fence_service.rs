//! Source service engine for the independently owned C01 authority process.
//! The launcher owns process/UID separation and supplies connected descriptors;
//! this engine neither installs itself nor opens a public socket. One mutable
//! service owner serializes sessions. No OS reading manufactures recovery trust.
use super::*;
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

pub(super) const SLOT_BYTES: usize = 8192;
pub(super) const CURRENT: &str = "anchor";
pub(super) const RESERVED: &str = "reserved";
// Disk schema is unchanged by the v4 time-authorization transport. Preserve
// authenticated schema-2 anchors written by the previous wire-v3 implementation.
const RECORD_VERSION: u32 = 3;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    binding: Binding,
    anchor: Option<Anchor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    epoch_store_id: Option<[u8; 32]>,
}

/// Key and directory must belong to the independent service UID, outside the
/// application's restorable data. The key is not the application's storage key.
pub(crate) struct AuthorityStore {
    dir: File,
    key: [u8; 32],
    binding: Binding,
    current: Option<Anchor>,
    reserved: Option<([u8; 32], Anchor)>,
    poisoned: bool,
    epoch_store_id: Option<[u8; 32]>,
}

impl Drop for AuthorityStore {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.key.zeroize();
    }
}

impl AuthorityStore {
    /// Explicit first provisioning, under Main's separate authority only.
    /// Never converts missing/corrupt existing state into an empty anchor.
    pub(crate) fn provision(path: &Path, key: [u8; 32], binding: Binding) -> Result<Self> {
        validate_binding(&binding)?;
        ensure!(key != [0; 32], "C01 authority storage key missing");
        let dir = directory(path)?;
        ensure!(
            inventory(&dir)?.is_empty(),
            "C01 authority already provisioned/foreign state"
        );
        capacity(&dir)?;
        let mut store = Self {
            dir,
            key,
            binding,
            current: None,
            reserved: None,
            poisoned: true,
            epoch_store_id: None,
        };
        let bytes = store.encode(None)?;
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
            store.read(CURRENT)?.is_none(),
            "C01 authority provisioning readback"
        );
        store.poisoned = false;
        Ok(store)
    }

    pub(crate) fn recover(path: &Path, key: [u8; 32], binding: Binding) -> Result<Self> {
        validate_binding(&binding)?;
        ensure!(key != [0; 32], "C01 authority storage key missing");
        let dir = directory(path)?;
        ensure!(
            inventory(&dir)? == vec![CURRENT.to_string()],
            "C01 authority missing/ambiguous state; authenticated reconciliation required"
        );
        let mut store = Self {
            dir,
            key,
            binding,
            current: None,
            reserved: None,
            poisoned: true,
            epoch_store_id: None,
        };
        let record = store.read_record(CURRENT)?;
        store.epoch_store_id = record.epoch_store_id;
        let anchor = record.anchor;
        // Establish durability of the exact authenticated inode before using it.
        // Descriptor-relative access and exclusive directory ownership prohibit
        // application replacement. Noncooperating service-UID writers are outside
        // the trusted launcher contract, not made safe by advisory flock.
        at(&store.dir, CURRENT, libc::O_RDWR)?.sync_all()?;
        store.dir.sync_all()?;
        ensure!(
            store.read(CURRENT)? == anchor,
            "C01 authority recovery readback"
        );
        store.current = anchor;
        store.poisoned = false;
        Ok(store)
    }

    fn encode(&self, anchor: Option<&Anchor>) -> Result<Vec<u8>> {
        let plain = serde_json::to_vec(&Record {
            version: if self.epoch_store_id.is_some() {
                4
            } else {
                RECORD_VERSION
            },
            binding: self.binding.clone(),
            anchor: anchor.cloned(),
            epoch_store_id: self.epoch_store_id,
        })?;
        let sealed = crate::storage_crypto::seal(&plain, &self.key)?;
        ensure!(
            sealed.len() <= SLOT_BYTES - 4,
            "C01 authority record too large"
        );
        let mut bytes = vec![0; SLOT_BYTES];
        bytes[..4].copy_from_slice(&(sealed.len() as u32).to_be_bytes());
        bytes[4..4 + sealed.len()].copy_from_slice(&sealed);
        Ok(bytes)
    }

    fn read(&self, name: &str) -> Result<Option<Anchor>> {
        let record = self.read_record(name)?;
        ensure!(
            record.epoch_store_id == self.epoch_store_id,
            "C01 anchor epoch binding changed"
        );
        Ok(record.anchor)
    }

    fn read_record(&self, name: &str) -> Result<Record> {
        let file = at(&self.dir, name, libc::O_RDONLY)?;
        ensure!(
            file.metadata()?.len() == SLOT_BYTES as u64,
            "C01 authority record length"
        );
        let mut bytes = Vec::with_capacity(SLOT_BYTES);
        file.take(SLOT_BYTES as u64 + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() == SLOT_BYTES,
            "C01 authority concurrent record change"
        );
        let length = u32::from_be_bytes(bytes[..4].try_into()?) as usize;
        ensure!(
            length >= 28
                && length <= SLOT_BYTES - 4
                && bytes[4 + length..].iter().all(|byte| *byte == 0),
            "C01 authority envelope invalid"
        );
        let plain = crate::storage_crypto::open(&bytes[4..4 + length], &self.key)?;
        let record: Record = serde_json::from_slice(&plain)?;
        ensure!(
            ((record.version == RECORD_VERSION && record.epoch_store_id.is_none())
                || (record.version == 4 && record.epoch_store_id.is_some_and(|id| id != [0; 32])))
                && record.binding == self.binding,
            "C01 authority record binding mismatch"
        );
        if let Some(anchor) = &record.anchor {
            validate_anchor(anchor, self.binding.incarnation)?;
        }
        Ok(record)
    }

    /// Explicit opt-in metadata transition; never change the anchor/watermark or
    /// reset an existing pin. Ambiguous reservation state remains a refusal.
    fn bind_epoch_store(&mut self, identity: [u8; 32]) -> Result<()> {
        self.load()?;
        ensure!(
            identity != [0; 32] && self.reserved.is_none(),
            "C01 invalid epoch binding transition"
        );
        if let Some(existing) = self.epoch_store_id {
            ensure!(
                existing == identity,
                "C01 replacement/reset epoch store refused"
            );
            return Ok(());
        }
        self.poisoned = true;
        capacity(&self.dir)?;
        self.epoch_store_id = Some(identity);
        let bytes = self.encode(self.current.as_ref())?;
        let mut file = at(
            &self.dir,
            RESERVED,
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
        )?;
        allocate(&file)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        self.dir.sync_all()?;
        let from = CString::new(RESERVED)?;
        let to = CString::new(CURRENT)?;
        ensure!(
            unsafe {
                libc::renameat(
                    self.dir.as_raw_fd(),
                    from.as_ptr(),
                    self.dir.as_raw_fd(),
                    to.as_ptr(),
                )
            } == 0,
            "C01 epoch binding rename uncertain"
        );
        self.dir.sync_all()?;
        ensure!(
            self.read(CURRENT)? == self.current,
            "C01 epoch binding readback"
        );
        self.poisoned = false;
        Ok(())
    }

    fn load(&mut self) -> Result<Option<Anchor>> {
        ensure!(!self.poisoned, "C01 authority store frozen");
        self.poisoned = true;
        let actual = self.read(CURRENT)?;
        ensure!(actual == self.current, "C01 authority anchor changed");
        self.poisoned = false;
        Ok(actual)
    }

    fn preflight(&mut self, owner: [u8; 32], next: &Anchor) -> Result<Reply> {
        self.load()?;
        ensure!(self.reserved.is_none(), "C01 authority reservation busy");
        transition(self.current.as_ref(), next, self.binding.incarnation)?;
        capacity(&self.dir)?;
        let bytes = self.encode(Some(next))?;
        self.poisoned = true;
        let mut file = at(
            &self.dir,
            RESERVED,
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
        )?;
        allocate(&file)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        self.dir.sync_all()?;
        ensure!(
            self.read(RESERVED)?.as_ref() == Some(next),
            "C01 authority reservation readback"
        );
        let allocated = file
            .metadata()?
            .blocks()
            .checked_mul(512)
            .context("C01 allocation overflow")?;
        let existing = at(&self.dir, CURRENT, libc::O_RDONLY)?
            .metadata()?
            .blocks()
            .checked_mul(512)
            .context("C01 allocation overflow")?;
        ensure!(
            allocated >= SLOT_BYTES as u64 && allocated + existing <= FENCE_CONTROL_BYTES as u64,
            "C01 authority control allocation limit"
        );
        let (available_bytes, available_inodes) = capacity(&self.dir)?;
        self.reserved = Some((owner, next.clone()));
        self.poisoned = false;
        Ok(Reply::Reserved {
            next: next.clone(),
            control_bytes: allocated + existing,
            available_bytes,
            available_inodes,
            transition_reserved: true,
        })
    }

    fn advance(
        &mut self,
        owner: [u8; 32],
        expected: Option<&Anchor>,
        next: &Anchor,
    ) -> Result<Reply> {
        ensure!(
            self.load()?.as_ref() == expected,
            "C01 authority stale compare"
        );
        ensure!(
            self.reserved.as_ref() == Some(&(owner, next.clone())),
            "C01 authority reservation owner mismatch"
        );
        transition(expected, next, self.binding.incarnation)?;
        self.poisoned = true;
        ensure!(
            self.read(RESERVED)?.as_ref() == Some(next),
            "C01 authority reserved target changed"
        );
        let from = CString::new(RESERVED)?;
        let to = CString::new(CURRENT)?;
        // SAFETY: fixed names under a retained exclusively owned directory.
        ensure!(
            unsafe {
                libc::renameat(
                    self.dir.as_raw_fd(),
                    from.as_ptr(),
                    self.dir.as_raw_fd(),
                    to.as_ptr(),
                )
            } == 0,
            "C01 authority rename uncertain"
        );
        self.dir.sync_all()?;
        ensure!(
            self.read(CURRENT)?.as_ref() == Some(next),
            "C01 authority commit readback"
        );
        self.current = Some(next.clone());
        self.reserved = None;
        self.poisoned = false;
        Ok(Reply::Advanced {
            anchor: next.clone(),
        })
    }
}

pub(super) fn validate_binding(binding: &Binding) -> Result<()> {
    ensure!(
        binding.local_identity != [0; 32]
            && binding.incarnation != [0; 32]
            && binding.reader_schema == PROTECTED_SCHEMA
            && binding.writer_schema == PROTECTED_SCHEMA,
        "C01 authority binding missing/unsupported"
    );
    Ok(())
}
fn transition(old: Option<&Anchor>, next: &Anchor, incarnation: [u8; 32]) -> Result<()> {
    validate_anchor(next, incarnation)?;
    match old {
        Some(old) => crate::federation::protected_storage::validate_transition(Some(old), next)?,
        None => ensure!(next.revision == 1, "C01 authority initial revision invalid"),
    }
    Ok(())
}
pub(super) fn directory(path: &Path) -> Result<File> {
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let meta = dir.metadata()?;
    ensure!(
        meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o7777 == 0o700,
        "C01 authority directory owner/mode"
    );
    ensure!(
        unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
        "C01 authority directory already owned"
    );
    Ok(dir)
}
pub(super) fn at(dir: &File, name: &str, flags: i32) -> Result<File> {
    ensure!(
        name == CURRENT || name == RESERVED,
        "C01 authority slot name"
    );
    let name = CString::new(name)?;
    let raw = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            0o600,
        )
    };
    ensure!(raw >= 0, "C01 authority slot open failed");
    let file = unsafe { File::from_raw_fd(raw) };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.nlink() == 1
            && meta.uid() == unsafe { libc::geteuid() }
            && meta.mode() & 0o7777 == 0o600,
        "C01 authority slot owner/type/mode/links"
    );
    Ok(file)
}
pub(super) fn inventory(dir: &File) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))? {
        ensure!(names.len() < 2, "C01 authority extra control files");
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("C01 authority filename"))?;
        ensure!(
            name == CURRENT || name == RESERVED,
            "C01 authority foreign control file"
        );
        names.push(name);
    }
    names.sort();
    Ok(names)
}
pub(super) fn capacity(dir: &File) -> Result<(u64, u64)> {
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    ensure!(
        unsafe { libc::fstatvfs(dir.as_raw_fd(), stat.as_mut_ptr()) } == 0,
        "C01 authority capacity unavailable"
    );
    let stat = unsafe { stat.assume_init() };
    let bytes = (stat.f_bavail as u64)
        .checked_mul(stat.f_frsize as u64)
        .context("C01 capacity overflow")?;
    let inodes = stat.f_favail as u64;
    ensure!(
        bytes >= FLOOR_BYTES && inodes >= FLOOR_INODES,
        "C01 authority capacity floor"
    );
    Ok((bytes, inodes))
}
pub(super) fn allocate(file: &File) -> Result<()> {
    ensure!(
        unsafe { libc::posix_fallocate(file.as_raw_fd(), 0, SLOT_BYTES as libc::off_t) } == 0,
        "C01 authority transition allocation failed"
    );
    ensure!(
        file.metadata()?
            .blocks()
            .checked_mul(512)
            .context("C01 allocation overflow")?
            >= SLOT_BYTES as u64,
        "C01 authority allocation not reserved"
    );
    Ok(())
}

/// An accepted connection is pinned by the launcher, including exact application
/// PID. Session ID is latched once and sequence never resets on this connection.
pub(crate) struct Session {
    channel: Channel,
    // Generated by the service, not caller-selected/replayable on another socket.
    owner: [u8; 32],
    session: Option<[u8; 32]>,
    sequence: u64,
    poisoned: bool,
}
impl Session {
    pub(crate) fn readiness(&self) -> Result<OwnedFd> {
        Ok(self.channel.fd.try_clone()?)
    }
    pub(crate) fn from_launcher(fd: OwnedFd, peer: PeerIdentity, binding: Binding) -> Result<Self> {
        ensure!(
            peer.pid > 0 && peer.uid != unsafe { libc::geteuid() },
            "C01 application not isolated"
        );
        Self::pinned(fd, peer, binding)
    }
    fn pinned(fd: OwnedFd, peer: PeerIdentity, binding: Binding) -> Result<Self> {
        validate_binding(&binding)?;
        let channel = Channel {
            fd,
            peer,
            binding,
            session: [0; 32],
            sequence: 0,
            poisoned: false,
        };
        channel.check_peer()?;
        let mut owner = [0; 32];
        crate::entropy::draw_key_bytes(&mut rand::rngs::OsRng, &mut owner)
            .map_err(|_| anyhow::anyhow!("C01 session owner entropy unavailable"))?;
        // Capabilities are never inherited by subsequently exec'd processes.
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
            "C01 service descriptor flags unavailable"
        );
        Ok(Self {
            channel,
            owner,
            session: None,
            sequence: 0,
            poisoned: false,
        })
    }
    #[cfg(test)]
    pub(super) fn fixture(fd: OwnedFd, peer: PeerIdentity, binding: Binding) -> Result<Self> {
        Self::pinned(fd, peer, binding)
    }
    #[cfg(test)]
    pub(super) fn duplicate_fixture_fd(&self) -> OwnedFd {
        self.channel.fd.try_clone().unwrap()
    }
    #[cfg(test)]
    pub(super) fn fixture_owner(&self) -> [u8; 32] {
        self.owner
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecoveryAuthorization {
    pub version: u32,
    pub binding: Binding,
    pub challenge: [u8; 32],
    pub recovery: ExplicitRecovery,
}

pub(crate) struct AuthorityService {
    store: AuthorityStore,
    // Never loaded from app data or synthesized from the OS wall. Consumed once
    // per explicit administrator authorization, even if response delivery fails.
    recovery: Option<ExplicitRecovery>,
    epoch_authorization: Option<epoch::EpochAuthorization>,
    epochs: Option<epoch::EpochStore>,
    epoch_application: Option<OwnedFd>,
    epoch_challenge: Option<epoch::EpochChallenge>,
}
impl Drop for AuthorityService {
    fn drop(&mut self) {
        let _ = self.cutoff_epoch_application();
    }
}
impl AuthorityService {
    pub(crate) fn new(store: AuthorityStore) -> Self {
        Self {
            store,
            recovery: None,
            epoch_authorization: None,
            epochs: None,
            epoch_application: None,
            epoch_challenge: None,
        }
    }

    /// Protected launcher integration. Separate epoch provisioning is required;
    /// legacy anchors are never silently reset. This does not supply qualified
    /// numerical timing bounds or independently make application admission ready.
    pub(crate) fn with_epoch_store(
        mut store: AuthorityStore,
        mut epochs: epoch::EpochStore,
    ) -> Result<Self> {
        ensure!(
            epochs.binding() == &store.binding && epochs.device()? == store.dir.metadata()?.dev(),
            "C01 epoch custody/binding/filesystem mismatch"
        );
        store.load()?;
        ensure!(
            store.reserved.is_none(),
            "C01 unresolved reservation at epoch startup"
        );
        store.bind_epoch_store(epochs.identity())?;
        epochs.restart(
            &super::super::read_observation()
                .map_err(|_| anyhow::anyhow!("C01 epoch observation unavailable"))?,
        )?;
        Ok(Self {
            store,
            recovery: None,
            epoch_authorization: None,
            epochs: Some(epochs),
            epoch_application: None,
            epoch_challenge: None,
        })
    }

    fn cutoff_epoch_application(&mut self) -> Result<()> {
        if let Some(fd) = self.epoch_application.take() {
            // Shutdown revokes all aliases, unlike closing only our duplicate.
            ensure!(
                unsafe { libc::shutdown(fd.as_raw_fd(), libc::SHUT_RDWR) } == 0,
                "C01 epoch channel shutdown uncertain"
            );
        }
        Ok(())
    }

    /// Trusted lifetime owner only, never an application operation. This only
    /// records revocation; it does not perform or authorize a physical sleep.
    pub(crate) fn revoke_for_sleep(&mut self) -> Result<()> {
        let observation = super::super::read_observation()
            .map_err(|_| anyhow::anyhow!("C01 epoch observation unavailable"));
        self.revoke_with_observation(observation)
    }

    fn revoke_with_observation(&mut self, observation: Result<Observation>) -> Result<()> {
        self.recovery = None;
        self.epoch_authorization = None;
        self.epoch_challenge = None;
        self.epochs
            .as_mut()
            .context("C01 epoch owner not configured")?
            .invalidate_memory();
        let cutoff = self.cutoff_epoch_application();
        self.epochs
            .as_mut()
            .context("C01 epoch owner not configured")?
            .revoke(&observation?)?;
        cutoff?;
        ensure!(
            self.store.reserved.is_none(),
            "C01 revoked with unresolved reservation; reconciliation required"
        );
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn revoke_unavailable_clock_fixture(&mut self) -> Result<()> {
        self.revoke_with_observation(Err(anyhow::anyhow!("fixture unavailable clock")))
    }

    /// A trusted power/lifetime owner establishes the post-wake freshness barrier.
    /// No approval is generated here. Automatic NTS may supply a new approval only
    /// if its independently pinned delegation explicitly covers this cause.
    pub(crate) fn require_fresh_wake_recovery(&mut self) -> Result<()> {
        self.recovery = None;
        self.epoch_authorization = None;
        self.epoch_challenge = None;
        ensure!(
            self.store.reserved.is_none(),
            "C01 wake reservation unresolved"
        );
        self.epochs
            .as_mut()
            .context("C01 epoch owner not configured")?
            .resume(
                &super::super::read_observation()
                    .map_err(|_| anyhow::anyhow!("C01 epoch observation unavailable"))?,
            )
    }

    /// Time-only handover after the serialized application owner has quiesced.
    /// Does not stop applications/containers or issue a grant. A new session and
    /// fresh delegated NTS approval are still mandatory; uncertain work blocks.
    pub(crate) fn retire_for_refresh(&mut self, application: &Session) -> Result<()> {
        ensure!(
            self.store.reserved.is_none() && !self.store.poisoned,
            "refresh requires resolved storage/effects"
        );
        application.channel.check_peer()?;
        let cutoff = self.cutoff_epoch_application();
        self.recovery = None;
        self.epoch_authorization = None;
        self.epoch_challenge = None;
        self.epochs
            .as_mut()
            .context("epoch owner missing")?
            .refresh(
                application.owner,
                super::super::read_observation()
                    .map_err(|_| anyhow::anyhow!("refresh observation unavailable")),
            )?;
        cutoff
    }

    pub(crate) fn authorize_epoch_recovery(
        &mut self,
        fd: OwnedFd,
        peer: PeerIdentity,
        application: &Session,
    ) -> Result<()> {
        ensure!(
            peer.uid == unsafe { libc::geteuid() } && peer.pid > 0,
            "C01 recovery issuer identity refused"
        );
        ensure!(
            self.recovery.is_none() && self.store.reserved.is_none(),
            "C01 recovery/reservation pending"
        );
        ensure!(
            !application.poisoned && application.channel.binding == self.store.binding,
            "C01 appointed recovery session invalid"
        );
        application.channel.check_peer()?;
        application.channel.check_connected()?;
        let admin = Session::pinned(fd, peer, self.store.binding.clone())?;
        if self.epoch_challenge.is_none() {
            self.prepare_epoch_recovery(application)?;
        }
        let challenge = self
            .epoch_challenge
            .take()
            .context("C01 epoch challenge absent")?;
        ensure!(
            challenge.application_owner == application.owner,
            "C01 epoch session changed"
        );
        let end = deadline()?;
        send_packet(&admin.channel.fd, &serde_json::to_vec(&challenge)?, end)?;
        let bytes = receive_packet(&admin.channel.fd, end)?;
        let authorization: epoch::EpochAuthorization = serde_json::from_slice(&bytes)?;
        let observation = super::super::read_observation()
            .map_err(|_| anyhow::anyhow!("C01 epoch observation unavailable"))?;
        let floor = self
            .store
            .load()?
            .map(|anchor| anchor.watermark)
            .unwrap_or(0);
        self.epochs
            .as_mut()
            .context("C01 epoch owner missing")?
            .accept(&authorization, &observation, floor)?;
        self.recovery = Some(authorization.recovery.clone());
        self.epoch_authorization = Some(authorization);
        Ok(())
    }

    /// Commit the exact application-session barrier BEFORE the automatic issuer
    /// waits for a new authenticated network reference. This creates no approval.
    pub(crate) fn prepare_epoch_recovery(
        &mut self,
        application: &Session,
    ) -> Result<epoch::EpochChallenge> {
        ensure!(
            self.recovery.is_none()
                && self.store.reserved.is_none()
                && self.epoch_challenge.is_none()
                && self.epoch_application.is_none(),
            "C01 epoch recovery already pending or application not retired"
        );
        ensure!(
            !application.poisoned && application.channel.binding == self.store.binding,
            "C01 appointed recovery session invalid"
        );
        application.channel.check_peer()?;
        application.channel.check_connected()?;
        let challenge = self
            .epochs
            .as_mut()
            .context("C01 epoch owner not configured")?
            .begin(application.owner)?;
        self.epoch_application = Some(application.channel.fd.try_clone()?);
        self.epoch_challenge = Some(challenge.clone());
        Ok(challenge)
    }

    /// Separate administrator channel, never the application's request socket.
    /// Same service UID is the trusted local administrative role; the launcher
    /// must pin the administrator executable/PID and exclude app impersonation.
    /// The challenge prevents replay of a previously recorded authorization.
    pub(crate) fn authorize_recovery(&mut self, fd: OwnedFd, peer: PeerIdentity) -> Result<()> {
        ensure!(
            self.epochs.is_none() && self.store.epoch_store_id.is_none(),
            "C01 legacy receipt cannot authorize an epoch owner"
        );
        ensure!(
            peer.uid == unsafe { libc::geteuid() } && peer.pid > 0,
            "C01 recovery administrator identity refused"
        );
        let admin = Session::pinned(fd, peer, self.store.binding.clone())?;
        let mut challenge = [0; 32];
        crate::entropy::draw_key_bytes(&mut rand::rngs::OsRng, &mut challenge)
            .map_err(|_| anyhow::anyhow!("C01 recovery challenge entropy unavailable"))?;
        let end = deadline()?;
        send_packet(&admin.channel.fd, &challenge, end)?;
        let bytes = receive_packet(&admin.channel.fd, end)?;
        let authorization: RecoveryAuthorization = serde_json::from_slice(&bytes)?;
        ensure!(
            authorization.version == WIRE_VERSION
                && authorization.binding == self.store.binding
                && authorization.challenge == challenge,
            "C01 recovery authorization stale/foreign"
        );
        let observation = super::super::read_observation()
            .map_err(|_| anyhow::anyhow!("C01 recovery OS observation unavailable"))?;
        let logical = authorization.recovery.lower_bound(&observation)?;
        let floor = self
            .store
            .load()?
            .map(|anchor| anchor.watermark)
            .unwrap_or(0);
        ensure!(
            logical.as_secs() >= floor,
            "C01 authenticated recovery below watermark"
        );
        // Refuse replacement of an unused authorization: no renewal-by-retry.
        ensure!(
            self.recovery.is_none(),
            "C01 recovery authorization already pending"
        );
        self.recovery = Some(authorization.recovery);
        Ok(())
    }

    /// Exactly one request and response. Caller runs on the independent blocking
    /// service owner, never on an application final-effect callback/async worker.
    pub(crate) fn serve_one(&mut self, session: &mut Session) -> Result<()> {
        ensure!(!session.poisoned, "C01 authority session frozen");
        session.poisoned = true;
        session.channel.check_peer()?;
        ensure!(
            session.channel.binding == self.store.binding,
            "C01 authority session binding"
        );
        let end = deadline()?;
        let bytes = receive_packet(&session.channel.fd, end)?;
        let request: Request = serde_json::from_slice(&bytes)?;
        ensure!(
            request.version == WIRE_VERSION
                && request.binding == self.store.binding
                && request.session != [0; 32]
                && session.session.map_or(true, |id| id == request.session)
                && session.sequence.checked_add(1) == Some(request.sequence),
            "C01 authority request replay/foreign"
        );
        session.session = Some(request.session);
        let reply = self.execute(session.owner, request.operation);
        let accepted = reply.is_ok();
        if !accepted && self.epochs.is_some() {
            self.recovery = None;
            self.epoch_authorization = None;
            let _ = self.cutoff_epoch_application();
        }
        let response = Response {
            version: WIRE_VERSION,
            binding: self.store.binding.clone(),
            session: request.session,
            sequence: request.sequence,
            request_sha256: Sha256::digest(&bytes).into(),
            reply: reply.unwrap_or(Reply::Refused),
        };
        send_packet(&session.channel.fd, &serde_json::to_vec(&response)?, end)?;
        ensure!(accepted, "C01 authority operation refused");
        session.sequence = request.sequence;
        session.poisoned = false;
        Ok(())
    }

    fn execute(&mut self, owner: [u8; 32], operation: Operation) -> Result<Reply> {
        ensure!(
            self.store.epoch_store_id.is_none() || self.epochs.is_some(),
            "C01 durable epoch store required; legacy downgrade refused"
        );
        // Same mutable service owner serializes this with revocation and receipt
        // consumption. Old sessions cannot preflight/commit under a new epoch.
        if matches!(
            &operation,
            Operation::Preflight { .. } | Operation::CompareAndAdvance { .. }
        ) {
            if let Some(epochs) = self.epochs.as_mut() {
                let domain = epochs.owner_domain()?;
                epochs.sample(
                    owner,
                    domain,
                    &super::super::read_observation()
                        .map_err(|_| anyhow::anyhow!("C01 epoch sample unavailable"))?,
                )?;
            }
        }
        match operation {
            Operation::EpochSample { domain } => {
                let observation = super::super::read_observation()
                    .map_err(|_| anyhow::anyhow!("C01 epoch sample unavailable"))?;
                let uncertainty = self
                    .epochs
                    .as_mut()
                    .context("C01 epoch owner not configured")?
                    .sample(owner, domain, &observation)?;
                Ok(Reply::EpochSample {
                    domain,
                    observation,
                    uncertainty,
                })
            }
            Operation::Load => Ok(Reply::Loaded {
                anchor: self.store.load()?,
            }),
            Operation::Preflight { next } => {
                let mut reply = self.store.preflight(owner, &next)?;
                if let (Some(epochs), Reply::Reserved { control_bytes, .. }) =
                    (&self.epochs, &mut reply)
                {
                    *control_bytes = control_bytes
                        .checked_add(epochs.allocated_bytes()?)
                        .context("C01 aggregate control overflow")?;
                    ensure!(
                        *control_bytes + SLOT_BYTES as u64 <= FENCE_CONTROL_BYTES as u64,
                        "C01 epoch transition control ceiling"
                    );
                }
                Ok(reply)
            }
            Operation::CompareAndAdvance { expected, next } => {
                self.store.advance(owner, expected.as_ref(), &next)
            }
            Operation::Recover {
                minimum,
                observation,
            } => {
                // Consume BEFORE validation: rejected, timed-out or interrupted
                // recovery cannot replay an old explicit administrative grant.
                let recovery = self
                    .recovery
                    .take()
                    .context("C01 explicit authenticated recovery required")?;
                let epoch_authorization = self.epoch_authorization.take();
                if let Some(epochs) = self.epochs.as_mut() {
                    epochs.consume(owner)?;
                }
                let floor = self
                    .store
                    .load()?
                    .map(|anchor| anchor.watermark)
                    .unwrap_or(0);
                let logical = if let Some(authorization) = &epoch_authorization {
                    authorization.lower_bound(&observation)?
                } else {
                    recovery.lower_bound(&observation)?
                };
                ensure!(
                    logical.as_secs() >= minimum.max(floor),
                    "C01 recovery floor violation"
                );
                if let Some(epochs) = self.epochs.as_mut() {
                    let authorization =
                        epoch_authorization.context("C01 epoch expiry receipt missing")?;
                    authorization.validate_expiry_binding(&self.store.binding)?;
                    authorization.check_live_time(observation.after)?;
                    epochs.activate(owner, authorization.clone(), &observation)?;
                    return Ok(Reply::EpochClock { authorization });
                }
                Ok(Reply::Clock { recovery })
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn execute_fixture(
        &mut self,
        owner: [u8; 32],
        operation: Operation,
    ) -> Result<Reply> {
        self.execute(owner, operation)
    }
    #[cfg(test)]
    pub(crate) fn fixture_load(&mut self) -> Result<Option<Anchor>> {
        match self.execute([41; 32], Operation::Load)? {
            Reply::Loaded { anchor } => Ok(anchor),
            _ => anyhow::bail!("fixture load"),
        }
    }
    #[cfg(test)]
    pub(crate) fn fixture_preflight(&mut self, next: &Anchor) -> Result<()> {
        self.execute([41; 32], Operation::Preflight { next: next.clone() })?;
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn fixture_advance(
        &mut self,
        expected: Option<&Anchor>,
        next: &Anchor,
    ) -> Result<()> {
        self.execute(
            [41; 32],
            Operation::CompareAndAdvance {
                expected: expected.cloned(),
                next: next.clone(),
            },
        )?;
        Ok(())
    }
}
