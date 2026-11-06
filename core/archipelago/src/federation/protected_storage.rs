//! Protected correlation storage; deliberately separate from the R2 writer.
//!
//! Linux descriptor-relative, exclusive-owner adapter. This is NOT an activation
//! gate, a clock authority, or a launcher fence implementation. The caller must
//! retain those gates, hold its pending-store lock, and run this blocking I/O off
//! async workers. No plaintext migration, empty-on-error, or old-snapshot restore.
//! Derive the supplied key with storage_crypto::derive_key(data_dir, DOMAIN).
//!
//! Ordering: intent fsync -> snapshot fsync -> directory fsync -> independent
//! fence CAS -> final control fsync/rename/directory fsync. Recovery completes
//! only a fully authenticated intended snapshot; partial writes freeze. A fence
//! must persist independently of this directory and reject rollback itself.

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

pub const DOMAIN: &[u8] = b"archipelago-protected-correlation-store-v1";
pub const KNOWN_COUNT: usize = 4096;
pub const PAYLOAD_COUNT: usize = 1024;
pub const UNKNOWN_COUNT: usize = 512;
pub const COMPACT_BYTES: usize = 2048;
pub const PAYLOAD_BYTES: usize = 49152;
pub const ENVELOPE_BYTES: usize = 7340032;
pub const PLAINTEXT_BYTES: usize = 67108864;
pub const SNAPSHOT_BYTES: usize = 67108892;
pub const CONTROL_BYTES: usize = 1048576;
pub const FLOOR_BYTES: u64 = 268435456;
pub const FLOOR_INODES: u64 = 8;
const SLOTS: [&str; 3] = ["snapshot.0", "snapshot.1", "snapshot.2"];
const CONTROL: &str = "control";
const TEMP: &str = "control.tmp";
// Half the aggregate ceiling is reserved for the independent fence, including
// its pending/final temporaries; two local controls share the other half.
const CONTROL_ONE: usize = CONTROL_BYTES / 4;
pub const FENCE_CONTROL_BYTES: usize = CONTROL_BYTES / 2;
const FORMAT: u32 = 1;

/// Raw compact event objects belong inside payload records, never an escaped
/// string containing an entire event. Caller owns endpoint/count semantics and
/// release of terminal resource slots; every retained payload occupies a slot.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub known: Vec<Value>,
    pub payloads: Vec<Value>,
    pub unknown: Vec<Value>,
    pub metadata: Value,
}

#[derive(Debug)]
pub struct Accounting {
    pub known: usize,
    pub payloads: usize,
    pub unknown: usize,
    pub metadata: usize,
}

impl Snapshot {
    pub fn account(&self) -> Result<Accounting> {
        fn pool(rows: &[Value], count: usize, size: usize) -> Result<usize> {
            ensure!(rows.len() <= count, "protected record count exhausted");
            for row in rows {
                // Include a separator even for the final row; aggregate check
                // additionally accounts brackets and the actual final comma.
                ensure!(
                    encode(row, size)?.len() < size,
                    "protected record bytes exhausted"
                );
            }
            Ok(encode(rows, count * size)?.len())
        }
        Ok(Accounting {
            known: pool(&self.known, KNOWN_COUNT, COMPACT_BYTES)?,
            payloads: pool(&self.payloads, PAYLOAD_COUNT, PAYLOAD_BYTES)?,
            unknown: pool(&self.unknown, UNKNOWN_COUNT, COMPACT_BYTES)?,
            metadata: encode(&self.metadata, ENVELOPE_BYTES)?.len(),
        })
    }
}

/// Durable independent authority, not a JSON field in the snapshot directory.
/// Implementations must serialize compare-and-advance, durably persist before
/// returning, enforce ownership, and never default to None on a read failure.
/// Full-machine rollback without external authority remains unsupported.
pub trait Fence {
    /// Check actual independent-fence allocation, inode availability and reserved
    /// transition space BEFORE a local write. Must enforce FENCE_CONTROL_BYTES
    /// across all fence/control temporaries, not an unbounded append-only log.
    /// This is a qualification boundary: no permissive production default.
    fn preflight(&mut self, next: &Anchor) -> Result<()>;
    fn load(&mut self) -> Result<Option<Anchor>>;
    fn compare_and_advance(&mut self, expected: Option<&Anchor>, next: &Anchor) -> Result<()>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Anchor {
    pub incarnation: [u8; 32],
    pub revision: u64,
    // Effective durable floor. Schema-2 readers also permit a higher floor
    // bound to the SAME immutable snapshot revision/digest by a control-only CAS.
    pub watermark: u64,
    pub digest: [u8; 32],
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    format: u32,
    incarnation: [u8; 32],
    revision: u64,
    watermark: u64,
    snapshot: Snapshot,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Control {
    format: u32,
    current: Option<Anchor>,
    next: Option<Anchor>,
}

/// Fully serialized, bounded and encrypted reservation. It is consumed by
/// commit, so the bytes measured are exactly the bytes written. Build it BEFORE
/// prepare/sign/publish/effects. If signing changes bytes, a new reservation is
/// necessary before the effect; a placeholder is not an exact reservation.
pub struct Prepared {
    anchor: Anchor,
    encrypted: Vec<u8>,
}

impl Prepared {
    pub fn new(
        snapshot: Snapshot,
        incarnation: [u8; 32],
        revision: u64,
        watermark: u64,
        key: &[u8; 32],
    ) -> Result<Self> {
        ensure!(
            revision > 0 && incarnation != [0; 32],
            "invalid store identity/revision"
        );
        let accounting = snapshot.account()?;
        let envelope = Envelope {
            format: FORMAT,
            incarnation,
            revision,
            watermark,
            snapshot,
        };
        let plain = encode(&envelope, PLAINTEXT_BYTES)?;
        let parts = accounting.known + accounting.payloads + accounting.unknown;
        ensure!(
            plain
                .len()
                .checked_sub(parts)
                .context("invalid byte accounting")?
                <= ENVELOPE_BYTES,
            "protected envelope/index bytes exhausted"
        );
        let encrypted = crate::storage_crypto::seal(&plain, key)?;
        ensure!(
            encrypted.len() == plain.len() + 28 && encrypted.len() <= SNAPSHOT_BYTES,
            "unexpected storage crypto envelope"
        );
        let digest = Sha256::digest(&encrypted).into();
        Ok(Self {
            anchor: Anchor {
                incarnation,
                revision,
                watermark,
                digest,
            },
            encrypted,
        })
    }

    pub fn anchor(&self) -> &Anchor {
        &self.anchor
    }
    pub fn stored_bytes(&self) -> usize {
        self.encrypted.len()
    }
}

struct Bounded(Vec<u8>, usize);
impl Write for Bounded {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.1.saturating_sub(self.0.len()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "serialized limit",
            ));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn encode<T: Serialize + ?Sized>(value: &T, limit: usize) -> Result<Vec<u8>> {
    let mut out = Bounded(Vec::new(), limit);
    serde_json::to_writer(&mut out, value).context("bounded compact serialization")?;
    Ok(out.0)
}
fn slot(anchor: &Anchor) -> &'static str {
    SLOTS[(anchor.revision % 3) as usize]
}
fn check_capacity(bytes: u64, inodes: u64) -> Result<()> {
    ensure!(
        bytes >= FLOOR_BYTES && inodes >= FLOOR_INODES,
        "protected storage capacity/inode floor"
    );
    Ok(())
}

pub struct ProtectedStore {
    dir: LockedDirectory,
    key: [u8; 32],
    current: Anchor,
    poisoned: bool,
    // Bounded by the three fixed slots. Only fully decoded/accounted ciphertext
    // enters this cache; every reuse still reads and hashes the actual file.
    verified: Vec<Anchor>,
}

/// Lock ownership begins before validation/recovery can fail. Keeping the
/// unlock on this guard also covers errors before a ProtectedStore exists.
struct LockedDirectory(File);

impl std::ops::Deref for LockedDirectory {
    type Target = File;
    fn deref(&self) -> &File {
        &self.0
    }
}

impl Drop for LockedDirectory {
    fn drop(&mut self) {
        // A concurrent fork inherits even CLOEXEC descriptors until exec. Merely
        // closing our File can leave that child's reference holding the flock
        // across immediate provision -> recover, including failed constructors.
        // SAFETY: self.0 owns the live descriptor for this exact lock.
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

impl ProtectedStore {
    /// Explicit first provisioning only. An existing nonempty directory or any
    /// existing fence is refused, never converted or cleared.
    pub fn provision(
        path: &Path,
        key: [u8; 32],
        first: Prepared,
        fence: &mut impl Fence,
    ) -> Result<Self> {
        let dir = open_directory(path)?;
        ensure!(
            inventory(&dir)?.is_empty(),
            "foreign/existing protected state"
        );
        ensure!(fence.load()?.is_none(), "existing independent fence");
        ensure!(first.anchor.revision == 1, "initial revision must be one");
        validate_prepared(&first, &key)?;
        capacity(&dir)?;
        fence.preflight(&first.anchor)?;
        let intent = Control {
            format: FORMAT,
            current: None,
            next: Some(first.anchor.clone()),
        };
        write_control(&dir, &key, &intent)?;
        write_slot(&dir, slot(&first.anchor), &first.encrypted, false)?;
        read_snapshot(&dir, &key, &first.anchor)?;
        fence.compare_and_advance(None, &first.anchor)?;
        ensure!(
            fence.load()?.as_ref() == Some(&first.anchor),
            "fence advance not durable"
        );
        write_control(
            &dir,
            &key,
            &Control {
                format: FORMAT,
                current: Some(first.anchor.clone()),
                next: None,
            },
        )?;
        Ok(Self {
            dir,
            key,
            verified: vec![first.anchor.clone()],
            current: first.anchor,
            poisoned: false,
        })
    }

    /// Recovery requires an independently authoritative fence. An intent can be
    /// completed only if its entire new snapshot is present/authentic and the
    /// fence is exactly old or next. A partial or ambiguous write stays frozen;
    /// no previous snapshot is ever restored automatically.
    pub fn recover(path: &Path, key: [u8; 32], fence: &mut impl Fence) -> Result<(Self, Snapshot)> {
        let dir = open_directory(path)?;
        let names = inventory(&dir)?;
        ensure!(
            names.iter().any(|n| n == CONTROL),
            "missing control; provisioning/recovery required"
        );
        // An interrupted temporary control cannot be guessed away. Retain all
        // evidence for authenticated local recovery rather than create more.
        ensure!(
            !names.iter().any(|n| n == TEMP),
            "ambiguous control temporary; frozen"
        );
        let raw = read_file(&dir, CONTROL, CONTROL_ONE)?;
        let plain = crate::storage_crypto::open(&raw, &key)?;
        let control: Control = serde_json::from_slice(&plain)?;
        ensure!(control.format == FORMAT, "foreign control format");
        let authority = fence.load()?;
        let current = match (&control.current, &control.next) {
            (Some(old), None) => {
                ensure!(authority.as_ref() == Some(old), "fence rollback/mismatch");
                old.clone()
            }
            (old, Some(next)) => {
                validate_transition(old.as_ref(), next)?;
                ensure!(
                    authority.as_ref() == old.as_ref() || authority.as_ref() == Some(next),
                    "foreign transition fence"
                );
                // Validate every file BEFORE advancing independent authority.
                validate_inventory(&dir, &key, next, old.as_ref())?;
                capacity(&dir)?;
                fence.preflight(next)?;
                // Authentication alone does not make cached complete writes
                // durable. Also required when authority already equals next:
                // never finalize an intent without syncing its exact target.
                let _durable_target = sync_recovery_target(&dir, &key, next)?;
                // Preflight owns a real durable reservation, even when the
                // independent anchor already equals next. Consume it with an
                // exact next->next CAS in that case; never finalize while
                // leaving a reservation that blocks writes/authority restart.
                fence.compare_and_advance(authority.as_ref(), next)?;
                ensure!(
                    fence.load()?.as_ref() == Some(next),
                    "fence advance not durable"
                );
                #[cfg(test)]
                r1_tests::event("recovery-finalize")?;
                write_control(
                    &dir,
                    &key,
                    &Control {
                        format: FORMAT,
                        current: Some(next.clone()),
                        next: None,
                    },
                )?;
                #[cfg(test)]
                r1_tests::event("recovery-finalized")?;
                next.clone()
            }
            _ => bail!("invalid empty control"),
        };
        validate_inventory(&dir, &key, &current, None)?;
        let snapshot = read_snapshot(&dir, &key, &current)?;
        retire_old_slot(&dir, &current)?;
        Ok((
            Self {
                dir,
                key,
                verified: vec![current.clone()],
                current,
                poisoned: false,
            },
            snapshot,
        ))
    }

    pub fn current(&self) -> &Anchor {
        &self.current
    }

    pub fn prepare(&self, snapshot: Snapshot, validated_watermark: u64) -> Result<Prepared> {
        ensure!(!self.poisoned, "storage frozen");
        ensure!(
            validated_watermark >= self.current.watermark,
            "watermark rollback"
        );
        Prepared::new(
            snapshot,
            self.current.incarnation,
            self.current
                .revision
                .checked_add(1)
                .context("revision exhausted")?,
            validated_watermark,
            &self.key,
        )
    }

    /// Re-fence an already durable immutable snapshot, without reserializing or
    /// rewriting its payload. The exact digest/revision stays bound through
    /// intent fsync, independent reservation/CAS, final control fsync/readback.
    /// This returns durability, NOT a live-effect permit: the clock owner must
    /// sample again afterward and check the original horizon immediately at use.
    pub fn refence(&mut self, watermark: u64, fence: &mut impl Fence) -> Result<Anchor> {
        ensure!(!self.poisoned, "storage frozen");
        let mut next = self.current.clone();
        next.watermark = watermark;
        validate_transition(Some(&self.current), &next)?;
        ensure!(
            fence.load()?.as_ref() == Some(&self.current),
            "fence mismatch before refence"
        );
        validate_inventory_cached(
            &self.dir,
            &self.key,
            &self.current,
            None,
            &mut self.verified,
        )?;
        capacity(&self.dir)?;
        self.poisoned = true;
        fence.preflight(&next)?;
        write_control(
            &self.dir,
            &self.key,
            &Control {
                format: FORMAT,
                current: Some(self.current.clone()),
                next: Some(next.clone()),
            },
        )?;
        verify_snapshot_bytes(&self.dir, &next, &self.verified)?;
        fence.compare_and_advance(Some(&self.current), &next)?;
        ensure!(
            fence.load()?.as_ref() == Some(&next),
            "refence advance not durable"
        );
        write_control(
            &self.dir,
            &self.key,
            &Control {
                format: FORMAT,
                current: Some(next.clone()),
                next: None,
            },
        )?;
        let control: Control = serde_json::from_slice(&crate::storage_crypto::open(
            &read_file(&self.dir, CONTROL, CONTROL_ONE)?,
            &self.key,
        )?)?;
        ensure!(
            control.format == FORMAT
                && control.current.as_ref() == Some(&next)
                && control.next.is_none(),
            "refence control readback"
        );
        verify_snapshot_bytes(&self.dir, &next, &self.verified)?;
        ensure!(
            fence.load()?.as_ref() == Some(&next),
            "refence final anchor changed"
        );
        self.current = next;
        self.poisoned = false;
        Ok(self.current.clone())
    }

    pub fn commit(&mut self, prepared: Prepared, fence: &mut impl Fence) -> Result<Anchor> {
        ensure!(!self.poisoned, "storage frozen");
        validate_transition(Some(&self.current), &prepared.anchor)?;
        validate_prepared(&prepared, &self.key)?;
        ensure!(
            fence.load()?.as_ref() == Some(&self.current),
            "fence mismatch before commit"
        );
        validate_inventory_cached(
            &self.dir,
            &self.key,
            &self.current,
            None,
            &mut self.verified,
        )?;
        remember_verified(&mut self.verified, prepared.anchor.clone());
        capacity(&self.dir)?;
        fence.preflight(&prepared.anchor)?;
        // Any ambiguity after this point poisons the live object. Reopening is
        // subject to the same independent fence and exact intent validation.
        self.poisoned = true;
        write_control(
            &self.dir,
            &self.key,
            &Control {
                format: FORMAT,
                current: Some(self.current.clone()),
                next: Some(prepared.anchor.clone()),
            },
        )?;
        let exists = inventory(&self.dir)?
            .iter()
            .any(|n| n == slot(&prepared.anchor));
        write_slot(
            &self.dir,
            slot(&prepared.anchor),
            &prepared.encrypted,
            exists,
        )?;
        verify_snapshot_bytes(&self.dir, &prepared.anchor, &self.verified)?;
        fence.compare_and_advance(Some(&self.current), &prepared.anchor)?;
        ensure!(
            fence.load()?.as_ref() == Some(&prepared.anchor),
            "fence advance not durable"
        );
        write_control(
            &self.dir,
            &self.key,
            &Control {
                format: FORMAT,
                current: Some(prepared.anchor.clone()),
                next: None,
            },
        )?;
        // Read back exact persisted bytes, not just the successful write call.
        verify_snapshot_bytes(&self.dir, &prepared.anchor, &self.verified)?;
        validate_inventory_cached(
            &self.dir,
            &self.key,
            &prepared.anchor,
            None,
            &mut self.verified,
        )?;
        retire_old_slot(&self.dir, &prepared.anchor)?;
        self.current = prepared.anchor;
        self.poisoned = false;
        Ok(self.current.clone())
    }
}

pub(crate) fn validate_transition(old: Option<&Anchor>, next: &Anchor) -> Result<()> {
    ensure!(
        next.incarnation != [0; 32] && next.revision > 0,
        "invalid next anchor"
    );
    match old {
        Some(old) => ensure!(
            old.incarnation == next.incarnation
                && (old.revision.checked_add(1) == Some(next.revision)
                    || (old.revision == next.revision && old.digest == next.digest))
                && next.watermark >= old.watermark,
            "invalid transition"
        ),
        None => ensure!(next.revision == 1, "invalid initial transition"),
    }
    Ok(())
}
fn validate_prepared(prepared: &Prepared, key: &[u8; 32]) -> Result<()> {
    decode_snapshot(&prepared.encrypted, key, &prepared.anchor)?;
    Ok(())
}
fn decode_snapshot(raw: &[u8], key: &[u8; 32], anchor: &Anchor) -> Result<Snapshot> {
    ensure!(
        raw.len() <= SNAPSHOT_BYTES && raw.len() >= 28,
        "snapshot byte limit"
    );
    let hash: [u8; 32] = Sha256::digest(raw).into();
    ensure!(hash == anchor.digest, "snapshot digest mismatch");
    let plain = crate::storage_crypto::open(raw, key)?;
    ensure!(plain.len() <= PLAINTEXT_BYTES, "snapshot plaintext limit");
    let envelope: Envelope = serde_json::from_slice(&plain)?;
    ensure!(
        envelope.format == FORMAT
            && envelope.incarnation == anchor.incarnation
            && envelope.revision == anchor.revision
            // Digest still binds the EXACT encrypted snapshot and its original
            // floor. A separately authenticated control/fence may raise that
            // floor without replacing those bytes; it can never lower it.
            && envelope.watermark <= anchor.watermark,
        "foreign snapshot identity"
    );
    let sizes = envelope.snapshot.account()?;
    ensure!(
        plain
            .len()
            .checked_sub(sizes.known + sizes.payloads + sizes.unknown)
            .context("invalid recovered accounting")?
            <= ENVELOPE_BYTES,
        "recovered envelope limit"
    );
    Ok(envelope.snapshot)
}
fn read_snapshot(dir: &File, key: &[u8; 32], anchor: &Anchor) -> Result<Snapshot> {
    decode_snapshot(&read_file(dir, slot(anchor), SNAPSHOT_BYTES)?, key, anchor)
}

// Bind both the retained descriptor and the current fixed directory entry to
// the authenticated inode. Content equality alone would accept a replacement
// inode which has never been synced. This detects changes at the barriers; it
// does not replace launcher exclusion of noncooperating same-UID writers.
fn recovery_identity_matches(expected: &std::fs::Metadata, actual: &std::fs::Metadata) -> bool {
    expected.dev() == actual.dev()
        && expected.ino() == actual.ino()
        && expected.len() == actual.len()
        && expected.ctime() == actual.ctime()
        && expected.ctime_nsec() == actual.ctime_nsec()
        && expected.mtime() == actual.mtime()
        && expected.mtime_nsec() == actual.mtime_nsec()
        && expected.uid() == actual.uid()
        && expected.mode() == actual.mode()
        && expected.nlink() == actual.nlink()
}
fn bind_recovery_target(
    dir: &File,
    name: &str,
    file: &File,
    identity: &std::fs::Metadata,
) -> Result<()> {
    let named = at(dir, name, libc::O_RDONLY)?;
    ensure!(
        recovery_identity_matches(identity, &file.metadata()?)
            && recovery_identity_matches(identity, &named.metadata()?),
        "recovery target identity changed"
    );
    Ok(())
}
fn sync_recovery_target(dir: &File, key: &[u8; 32], anchor: &Anchor) -> Result<File> {
    let name = slot(anchor);
    // Retain ONE writable descriptor for authentication, fsync and readback;
    // never reopen by name and accidentally sync a different inode.
    let mut file = at(dir, name, libc::O_RDWR)?;
    let identity = file.metadata()?;
    let raw = read_open_file(&file, SNAPSHOT_BYTES)?;
    decode_snapshot(&raw, key, anchor)?;
    bind_recovery_target(dir, name, &file, &identity)?;
    #[cfg(test)]
    r1_tests::event("recovery-authenticated")?;
    #[cfg(test)]
    r1_tests::event("recovery-target-sync")?;
    file.sync_all()
        .context("sync authenticated recovery target")?;
    #[cfg(test)]
    r1_tests::event("recovery-target-synced")?;
    bind_recovery_target(dir, name, &file, &identity)?;
    #[cfg(test)]
    r1_tests::event("recovery-directory-sync")?;
    dir.sync_all().context("sync recovery target directory")?;
    #[cfg(test)]
    r1_tests::event("recovery-directory-synced")?;
    file.rewind()?;
    ensure!(
        read_open_file(&file, SNAPSHOT_BYTES)? == raw,
        "recovery target readback mismatch"
    );
    bind_recovery_target(dir, name, &file, &identity)?;
    #[cfg(test)]
    r1_tests::event("recovery-bound")?;
    Ok(file)
}

fn open_directory(path: &Path) -> Result<LockedDirectory> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let meta = file.metadata()?;
    // SAFETY: geteuid takes no pointers and has no failure mode.
    ensure!(
        meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o777 == 0o700,
        "protected directory must be owned mode 0700"
    );
    // SAFETY: valid owned descriptor retained until ProtectedStore is dropped.
    ensure!(
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
        "protected directory already in use"
    );
    Ok(LockedDirectory(file))
}

#[cfg(test)]
#[test]
fn failed_construction_releases_only_its_directory_lock_with_retained_descriptor() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut inherited = None;
    let fail_before_store = (|| -> Result<()> {
        let dir = open_directory(root.path())?;
        inherited = Some(dir.try_clone()?);
        assert!(open_directory(root.path()).is_err());
        anyhow::bail!("injected recovery failure before store construction")
    })();
    assert!(fail_before_store.is_err());
    let recovered = open_directory(root.path()).unwrap();
    drop(inherited);
    assert!(
        open_directory(root.path()).is_err(),
        "old descriptor drop must not release the recovered owner"
    );
    drop(recovered);
    assert!(open_directory(root.path()).is_ok());
}
fn at(dir: &File, name: &str, flags: i32) -> Result<File> {
    ensure!(
        SLOTS.contains(&name) || name == CONTROL || name == TEMP,
        "invalid fixed slot"
    );
    let name = CString::new(name)?;
    // SAFETY: directory FD and C string remain valid throughout openat. No
    // caller-controlled paths; O_NOFOLLOW and O_NONBLOCK reject links/FIFOs.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            0o600,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: successful openat returned a new descriptor owned exactly once.
    let file = unsafe { File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.nlink() == 1
            && meta.mode() & 0o777 == 0o600
            && meta.uid() == unsafe { libc::geteuid() },
        "foreign slot type/owner/mode/links"
    );
    Ok(file)
}
fn read_file(dir: &File, name: &str, limit: usize) -> Result<Vec<u8>> {
    let file = at(dir, name, libc::O_RDONLY)?;
    read_open_file(&file, limit)
}
fn read_open_file(file: &File, limit: usize) -> Result<Vec<u8>> {
    let before = file.metadata()?;
    ensure!(before.len() <= limit as u64, "oversized stored file");
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    ensure!(
        bytes.len() <= limit
            && bytes.len() as u64 == before.len()
            && before.len() == after.len()
            && before.ctime() == after.ctime()
            && before.ctime_nsec() == after.ctime_nsec(),
        "concurrent/oversized stored write"
    );
    Ok(bytes)
}
fn inventory(dir: &File) -> Result<Vec<String>> {
    let mut names = Vec::new();
    let mut controls = 0u64;
    // /proc resolves the pinned directory descriptor, not a mutable path root.
    for entry in std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))? {
        ensure!(names.len() < 5, "extra protected files");
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("foreign filename"))?;
        let limit = if SLOTS.contains(&name.as_str()) {
            SNAPSHOT_BYTES
        } else if name == CONTROL || name == TEMP {
            CONTROL_ONE
        } else {
            bail!("foreign protected directory member");
        };
        let file = at(dir, &name, libc::O_RDONLY)?;
        let size = file.metadata()?.len();
        ensure!(size <= limit as u64, "stored slot ceiling");
        if name == CONTROL || name == TEMP {
            controls += size;
        }
        names.push(name);
    }
    ensure!(
        controls <= CONTROL_BYTES as u64,
        "aggregate control ceiling"
    );
    Ok(names)
}
fn validate_inventory(
    dir: &File,
    key: &[u8; 32],
    current: &Anchor,
    previous: Option<&Anchor>,
) -> Result<()> {
    validate_inventory_cached(dir, key, current, previous, &mut Vec::new())
}

fn remember_verified(cache: &mut Vec<Anchor>, anchor: Anchor) {
    cache.retain(|old| slot(old) != slot(&anchor));
    cache.push(anchor);
}

fn verify_snapshot_bytes(dir: &File, anchor: &Anchor, cache: &[Anchor]) -> Result<()> {
    ensure!(
        cache
            .iter()
            .any(|verified| verified.incarnation == anchor.incarnation
                && verified.revision == anchor.revision
                && verified.digest == anchor.digest
                && verified.watermark <= anchor.watermark),
        "snapshot has not been authenticated and accounted"
    );
    let raw = read_file(dir, slot(anchor), SNAPSHOT_BYTES)?;
    let digest: [u8; 32] = Sha256::digest(&raw).into();
    ensure!(digest == anchor.digest, "snapshot digest mismatch");
    Ok(())
}

fn validate_inventory_cached(
    dir: &File,
    key: &[u8; 32],
    current: &Anchor,
    previous: Option<&Anchor>,
    cache: &mut Vec<Anchor>,
) -> Result<()> {
    let names = inventory(dir)?;
    ensure!(
        !names.iter().any(|n| n == TEMP),
        "ambiguous control temporary"
    );
    ensure!(
        names.iter().any(|n| n == slot(current)),
        "missing current snapshot"
    );
    if let Some(previous) = previous {
        read_snapshot(dir, key, previous)?;
    }
    for name in names.iter().filter(|n| SLOTS.contains(&n.as_str())) {
        let raw = read_file(dir, name, SNAPSHOT_BYTES)?;
        let digest: [u8; 32] = Sha256::digest(&raw).into();
        let anchor = if let Some(verified) = cache.iter().find(|a| a.digest == digest) {
            verified.clone()
        } else {
            let plain = crate::storage_crypto::open(&raw, key)?;
            let envelope: Envelope = serde_json::from_slice(&plain)?;
            ensure!(envelope.format == FORMAT, "foreign snapshot format");
            let sizes = envelope.snapshot.account()?;
            ensure!(
                plain.len() <= PLAINTEXT_BYTES
                    && plain
                        .len()
                        .checked_sub(sizes.known + sizes.payloads + sizes.unknown)
                        .context("invalid recovered accounting")?
                        <= ENVELOPE_BYTES,
                "recovered envelope limit"
            );
            Anchor {
                incarnation: envelope.incarnation,
                revision: envelope.revision,
                watermark: envelope.watermark,
                digest,
            }
        };
        ensure!(
            anchor.incarnation == current.incarnation
                && anchor.revision > 0
                && anchor.revision <= current.revision
                && current.revision - anchor.revision <= 2
                && anchor.watermark <= current.watermark
                && slot(&anchor) == name,
            "foreign/stale snapshot slot"
        );
        remember_verified(cache, anchor);
    }
    // Always authenticate the committed/target exact hash, not merely revision.
    verify_snapshot_bytes(dir, current, cache)?;
    Ok(())
}
// Called only after full inventory authentication and exact fence agreement.
// Keep current + prior; the third fixed name is exclusively the transition slot.
fn retire_old_slot(dir: &File, current: &Anchor) -> Result<()> {
    if current.revision < 3 {
        return Ok(());
    }
    let name = SLOTS[((current.revision - 2) % 3) as usize];
    if !inventory(dir)?.iter().any(|entry| entry == name) {
        return Ok(());
    }
    let name = CString::new(name)?;
    // SAFETY: fixed authenticated retired slot under the owned directory FD.
    if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    dir.sync_all()?;
    Ok(())
}
fn capacity(dir: &File) -> Result<()> {
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: valid FD; fstatvfs initializes the output on success.
    ensure!(
        unsafe { libc::fstatvfs(dir.as_raw_fd(), stat.as_mut_ptr()) } == 0,
        "capacity query failed"
    );
    let stat = unsafe { stat.assume_init() };
    let bytes = (stat.f_bavail as u64)
        .checked_mul(stat.f_frsize as u64)
        .context("capacity overflow")?;
    check_capacity(bytes, stat.f_favail as u64)
}
fn reserve_file(file: &File, bytes: usize) -> Result<()> {
    ensure!(
        bytes > 0 && bytes <= SNAPSHOT_BYTES,
        "invalid transition allocation"
    );
    // SAFETY: live owned writable regular-file FD, bounded positive off_t range.
    // Unsupported filesystem reservation is a refusal, never a sparse fallback.
    let error = unsafe { libc::posix_fallocate(file.as_raw_fd(), 0, bytes as libc::off_t) };
    if error != 0 {
        return Err(std::io::Error::from_raw_os_error(error).into());
    }
    file.sync_all()?;
    let allocated = file
        .metadata()?
        .blocks()
        .checked_mul(512)
        .context("allocated block accounting overflow")?;
    ensure!(
        allocated >= bytes as u64,
        "filesystem did not reserve transition blocks"
    );
    Ok(())
}
fn write_slot(dir: &File, name: &str, bytes: &[u8], exists: bool) -> Result<()> {
    ensure!(bytes.len() <= SNAPSHOT_BYTES, "snapshot write ceiling");
    let mut file = at(
        dir,
        name,
        if exists {
            libc::O_WRONLY
        } else {
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL
        },
    )?;
    // Validate before truncate: never follow a link or truncate foreign types.
    file.set_len(0)?;
    reserve_file(&file, bytes.len())?;
    file.write_all(bytes)?;
    #[cfg(test)]
    r1_tests::event("write-complete")?;
    #[cfg(test)]
    r1_tests::exit_after_complete_write();
    #[cfg(test)]
    r1_tests::event("write-target-sync")?;
    file.sync_all()?;
    #[cfg(test)]
    r1_tests::event("write-target-synced")?;
    #[cfg(test)]
    r1_tests::event("write-directory-sync")?;
    dir.sync_all()?;
    Ok(())
}
fn write_control(dir: &File, key: &[u8; 32], value: &Control) -> Result<()> {
    let bytes = crate::storage_crypto::seal(&encode(value, CONTROL_ONE - 28)?, key)?;
    ensure!(bytes.len() <= CONTROL_ONE, "control write ceiling");
    let mut file = at(dir, TEMP, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?;
    reserve_file(&file, bytes.len())?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    let from = CString::new(TEMP)?;
    let to = CString::new(CONTROL)?;
    // SAFETY: both constant names and owned directory descriptor remain live.
    let result =
        unsafe { libc::renameat(dir.as_raw_fd(), from.as_ptr(), dir.as_raw_fd(), to.as_ptr()) };
    if result != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    dir.sync_all()?;
    ensure!(
        read_file(dir, CONTROL, CONTROL_ONE)? == bytes,
        "control readback mismatch"
    );
    Ok(())
}

#[cfg(test)]
#[path = "protected_storage_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "protected_storage_recovery_tests.rs"]
mod r1_tests;
