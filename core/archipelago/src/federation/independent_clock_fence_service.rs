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

const SLOT_BYTES: usize = 8192;
const CURRENT: &str = "anchor";
const RESERVED: &str = "reserved";
// Disk schema is unchanged by the v4 time-authorization transport. Preserve
// authenticated schema-2 anchors written by the previous wire-v3 implementation.
const RECORD_VERSION: u32 = 3;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    binding: Binding,
    anchor: Option<Anchor>,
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
        ensure!(inventory(&dir)?.is_empty(), "C01 authority already provisioned/foreign state");
        capacity(&dir)?;
        let mut store = Self { dir, key, binding, current: None, reserved: None, poisoned: true };
        let bytes = store.encode(None)?;
        let mut file = at(&store.dir, CURRENT, libc::O_RDWR | libc::O_CREAT | libc::O_EXCL)?;
        allocate(&file)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        store.dir.sync_all()?;
        ensure!(store.read(CURRENT)?.is_none(), "C01 authority provisioning readback");
        store.poisoned = false;
        Ok(store)
    }

    pub(crate) fn recover(path: &Path, key: [u8; 32], binding: Binding) -> Result<Self> {
        validate_binding(&binding)?;
        ensure!(key != [0; 32], "C01 authority storage key missing");
        let dir = directory(path)?;
        ensure!(inventory(&dir)? == vec![CURRENT.to_string()],
            "C01 authority missing/ambiguous state; authenticated reconciliation required");
        let mut store = Self { dir, key, binding, current: None, reserved: None, poisoned: true };
        let anchor = store.read(CURRENT)?;
        // Establish durability of the exact authenticated inode before using it.
        // Descriptor-relative access and exclusive directory ownership prohibit
        // application replacement. Noncooperating service-UID writers are outside
        // the trusted launcher contract, not made safe by advisory flock.
        at(&store.dir, CURRENT, libc::O_RDWR)?.sync_all()?;
        store.dir.sync_all()?;
        ensure!(store.read(CURRENT)? == anchor, "C01 authority recovery readback");
        store.current = anchor;
        store.poisoned = false;
        Ok(store)
    }

    fn encode(&self, anchor: Option<&Anchor>) -> Result<Vec<u8>> {
        let plain = serde_json::to_vec(&Record { version: RECORD_VERSION,
            binding: self.binding.clone(), anchor: anchor.cloned() })?;
        let sealed = crate::storage_crypto::seal(&plain, &self.key)?;
        ensure!(sealed.len() <= SLOT_BYTES - 4, "C01 authority record too large");
        let mut bytes = vec![0; SLOT_BYTES];
        bytes[..4].copy_from_slice(&(sealed.len() as u32).to_be_bytes());
        bytes[4..4 + sealed.len()].copy_from_slice(&sealed);
        Ok(bytes)
    }

    fn read(&self, name: &str) -> Result<Option<Anchor>> {
        let file = at(&self.dir, name, libc::O_RDONLY)?;
        ensure!(file.metadata()?.len() == SLOT_BYTES as u64, "C01 authority record length");
        let mut bytes = Vec::with_capacity(SLOT_BYTES);
        file.take(SLOT_BYTES as u64 + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() == SLOT_BYTES, "C01 authority concurrent record change");
        let length = u32::from_be_bytes(bytes[..4].try_into()?) as usize;
        ensure!(length >= 28 && length <= SLOT_BYTES - 4
            && bytes[4 + length..].iter().all(|byte| *byte == 0), "C01 authority envelope invalid");
        let plain = crate::storage_crypto::open(&bytes[4..4 + length], &self.key)?;
        let record: Record = serde_json::from_slice(&plain)?;
        ensure!(record.version == RECORD_VERSION && record.binding == self.binding,
            "C01 authority record binding mismatch");
        if let Some(anchor) = &record.anchor { validate_anchor(anchor, self.binding.incarnation)?; }
        Ok(record.anchor)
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
        let mut file = at(&self.dir, RESERVED, libc::O_RDWR | libc::O_CREAT | libc::O_EXCL)?;
        allocate(&file)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        self.dir.sync_all()?;
        ensure!(self.read(RESERVED)?.as_ref() == Some(next), "C01 authority reservation readback");
        let allocated = file.metadata()?.blocks().checked_mul(512).context("C01 allocation overflow")?;
        let existing = at(&self.dir, CURRENT, libc::O_RDONLY)?.metadata()?.blocks()
            .checked_mul(512).context("C01 allocation overflow")?;
        ensure!(allocated >= SLOT_BYTES as u64 && allocated + existing <= FENCE_CONTROL_BYTES as u64,
            "C01 authority control allocation limit");
        let (available_bytes, available_inodes) = capacity(&self.dir)?;
        self.reserved = Some((owner, next.clone()));
        self.poisoned = false;
        Ok(Reply::Reserved { next: next.clone(), control_bytes: allocated + existing,
            available_bytes, available_inodes, transition_reserved: true })
    }

    fn advance(&mut self, owner: [u8; 32], expected: Option<&Anchor>, next: &Anchor) -> Result<Reply> {
        ensure!(self.load()?.as_ref() == expected, "C01 authority stale compare");
        ensure!(self.reserved.as_ref() == Some(&(owner, next.clone())), "C01 authority reservation owner mismatch");
        transition(expected, next, self.binding.incarnation)?;
        self.poisoned = true;
        ensure!(self.read(RESERVED)?.as_ref() == Some(next), "C01 authority reserved target changed");
        let from = CString::new(RESERVED)?;
        let to = CString::new(CURRENT)?;
        // SAFETY: fixed names under a retained exclusively owned directory.
        ensure!(unsafe { libc::renameat(self.dir.as_raw_fd(), from.as_ptr(),
            self.dir.as_raw_fd(), to.as_ptr()) } == 0, "C01 authority rename uncertain");
        self.dir.sync_all()?;
        ensure!(self.read(CURRENT)?.as_ref() == Some(next), "C01 authority commit readback");
        self.current = Some(next.clone());
        self.reserved = None;
        self.poisoned = false;
        Ok(Reply::Advanced { anchor: next.clone() })
    }
}

fn validate_binding(binding: &Binding) -> Result<()> {
    ensure!(binding.local_identity != [0; 32] && binding.incarnation != [0; 32]
        && binding.reader_schema == PROTECTED_SCHEMA && binding.writer_schema == PROTECTED_SCHEMA,
        "C01 authority binding missing/unsupported");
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
fn directory(path: &Path) -> Result<File> {
    let dir = OpenOptions::new().read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC).open(path)?;
    let meta = dir.metadata()?;
    ensure!(meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o7777 == 0o700,
        "C01 authority directory owner/mode");
    ensure!(unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
        "C01 authority directory already owned");
    Ok(dir)
}
fn at(dir: &File, name: &str, flags: i32) -> Result<File> {
    ensure!(name == CURRENT || name == RESERVED, "C01 authority slot name");
    let name = CString::new(name)?;
    let raw = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags | libc::O_NOFOLLOW
        | libc::O_CLOEXEC | libc::O_NONBLOCK, 0o600) };
    ensure!(raw >= 0, "C01 authority slot open failed");
    let file = unsafe { File::from_raw_fd(raw) };
    let meta = file.metadata()?;
    ensure!(meta.is_file() && meta.nlink() == 1 && meta.uid() == unsafe { libc::geteuid() }
        && meta.mode() & 0o7777 == 0o600, "C01 authority slot owner/type/mode/links");
    Ok(file)
}
fn inventory(dir: &File) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))? {
        ensure!(names.len() < 2, "C01 authority extra control files");
        let name = entry?.file_name().into_string().map_err(|_| anyhow::anyhow!("C01 authority filename"))?;
        ensure!(name == CURRENT || name == RESERVED, "C01 authority foreign control file");
        names.push(name);
    }
    names.sort();
    Ok(names)
}
fn capacity(dir: &File) -> Result<(u64, u64)> {
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    ensure!(unsafe { libc::fstatvfs(dir.as_raw_fd(), stat.as_mut_ptr()) } == 0,
        "C01 authority capacity unavailable");
    let stat = unsafe { stat.assume_init() };
    let bytes = (stat.f_bavail as u64).checked_mul(stat.f_frsize as u64).context("C01 capacity overflow")?;
    let inodes = stat.f_favail as u64;
    ensure!(bytes >= FLOOR_BYTES && inodes >= FLOOR_INODES, "C01 authority capacity floor");
    Ok((bytes, inodes))
}
fn allocate(file: &File) -> Result<()> {
    ensure!(unsafe { libc::posix_fallocate(file.as_raw_fd(), 0, SLOT_BYTES as libc::off_t) } == 0,
        "C01 authority transition allocation failed");
    ensure!(file.metadata()?.blocks().checked_mul(512).context("C01 allocation overflow")?
        >= SLOT_BYTES as u64, "C01 authority allocation not reserved");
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
    pub(crate) fn from_launcher(fd: OwnedFd, peer: PeerIdentity, binding: Binding) -> Result<Self> {
        ensure!(peer.pid > 0 && peer.uid != unsafe { libc::geteuid() }, "C01 application not isolated");
        Self::pinned(fd, peer, binding)
    }
    fn pinned(fd: OwnedFd, peer: PeerIdentity, binding: Binding) -> Result<Self> {
        validate_binding(&binding)?;
        let channel = Channel { fd, peer, binding, session: [0; 32], sequence: 0, poisoned: false };
        channel.check_peer()?;
        let mut owner = [0; 32];
        crate::entropy::draw_key_bytes(&mut rand::rngs::OsRng, &mut owner)
            .map_err(|_| anyhow::anyhow!("C01 session owner entropy unavailable"))?;
        // Capabilities are never inherited by subsequently exec'd processes.
        let flags = unsafe { libc::fcntl(channel.fd.as_raw_fd(), libc::F_GETFD) };
        ensure!(flags >= 0 && unsafe { libc::fcntl(channel.fd.as_raw_fd(), libc::F_SETFD,
            flags | libc::FD_CLOEXEC) } == 0, "C01 service descriptor flags unavailable");
        Ok(Self { channel, owner, session: None, sequence: 0, poisoned: false })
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
    pub(super) fn fixture_owner(&self) -> [u8; 32] { self.owner }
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
}
impl AuthorityService {
    pub(crate) fn new(store: AuthorityStore) -> Self { Self { store, recovery: None } }

    /// Separate administrator channel, never the application's request socket.
    /// Same service UID is the trusted local administrative role; the launcher
    /// must pin the administrator executable/PID and exclude app impersonation.
    /// The challenge prevents replay of a previously recorded authorization.
    pub(crate) fn authorize_recovery(&mut self, fd: OwnedFd, peer: PeerIdentity) -> Result<()> {
        ensure!(peer.uid == unsafe { libc::geteuid() } && peer.pid > 0,
            "C01 recovery administrator identity refused");
        let admin = Session::pinned(fd, peer, self.store.binding.clone())?;
        let mut challenge = [0; 32];
        crate::entropy::draw_key_bytes(&mut rand::rngs::OsRng, &mut challenge)
            .map_err(|_| anyhow::anyhow!("C01 recovery challenge entropy unavailable"))?;
        let end = deadline()?;
        send_packet(&admin.channel.fd, &challenge, end)?;
        let bytes = receive_packet(&admin.channel.fd, end)?;
        let authorization: RecoveryAuthorization = serde_json::from_slice(&bytes)?;
        ensure!(authorization.version == WIRE_VERSION && authorization.binding == self.store.binding
            && authorization.challenge == challenge, "C01 recovery authorization stale/foreign");
        let observation = super::super::read_observation()
            .map_err(|_| anyhow::anyhow!("C01 recovery OS observation unavailable"))?;
        let logical = authorization.recovery.lower_bound(&observation)?;
        let floor = self.store.load()?.map(|anchor| anchor.watermark).unwrap_or(0);
        ensure!(logical.as_secs() >= floor, "C01 authenticated recovery below watermark");
        // Refuse replacement of an unused authorization: no renewal-by-retry.
        ensure!(self.recovery.is_none(), "C01 recovery authorization already pending");
        self.recovery = Some(authorization.recovery);
        Ok(())
    }

    /// Exactly one request and response. Caller runs on the independent blocking
    /// service owner, never on an application final-effect callback/async worker.
    pub(crate) fn serve_one(&mut self, session: &mut Session) -> Result<()> {
        ensure!(!session.poisoned, "C01 authority session frozen");
        session.poisoned = true;
        session.channel.check_peer()?;
        ensure!(session.channel.binding == self.store.binding, "C01 authority session binding");
        let end = deadline()?;
        let bytes = receive_packet(&session.channel.fd, end)?;
        let request: Request = serde_json::from_slice(&bytes)?;
        ensure!(request.version == WIRE_VERSION && request.binding == self.store.binding
            && request.session != [0; 32]
            && session.session.map_or(true, |id| id == request.session)
            && session.sequence.checked_add(1) == Some(request.sequence), "C01 authority request replay/foreign");
        session.session = Some(request.session);
        let reply = self.execute(session.owner, request.operation);
        let accepted = reply.is_ok();
        let response = Response { version: WIRE_VERSION, binding: self.store.binding.clone(),
            session: request.session, sequence: request.sequence,
            request_sha256: Sha256::digest(&bytes).into(), reply: reply.unwrap_or(Reply::Refused) };
        send_packet(&session.channel.fd, &serde_json::to_vec(&response)?, end)?;
        ensure!(accepted, "C01 authority operation refused");
        session.sequence = request.sequence;
        session.poisoned = false;
        Ok(())
    }

    fn execute(&mut self, owner: [u8; 32], operation: Operation) -> Result<Reply> {
        match operation {
            Operation::Load => Ok(Reply::Loaded { anchor: self.store.load()? }),
            Operation::Preflight { next } => self.store.preflight(owner, &next),
            Operation::CompareAndAdvance { expected, next } => self.store.advance(owner, expected.as_ref(), &next),
            Operation::Recover { minimum, observation } => {
                // Consume BEFORE validation: rejected, timed-out or interrupted
                // recovery cannot replay an old explicit administrative grant.
                let recovery = self.recovery.take().context("C01 explicit authenticated recovery required")?;
                let floor = self.store.load()?.map(|anchor| anchor.watermark).unwrap_or(0);
                let logical = recovery.lower_bound(&observation)?;
                ensure!(logical.as_secs() >= minimum.max(floor), "C01 recovery floor violation");
                Ok(Reply::Clock { recovery })
            }
        }
    }

    #[cfg(test)]
    pub(super) fn execute_fixture(&mut self, owner: [u8; 32], operation: Operation) -> Result<Reply> {
        self.execute(owner, operation)
    }
}
