//! Durable immutable media registration and node-owned rental windows.
//! No RPC endpoint, publication, payment or legacy filename-share mutation.
use crate::{
    container::registration_pin,
    content_purchase::{Contract, Journal, SellerPhase},
    identity::NodeIdentity,
    media_registration::{self, AuthorizedSelection, Intent, Limits, Receipt},
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

const APP_ID: &str = "indeedhub-api";
const STORE: &str = "registered-media";
const MAX_RECORD: u64 = 64 * 1024;

/// Assertions from the authenticated dashboard approval path, NOT a body that
/// untrusted apps may submit. Bind the exact approved intent/selection in that
/// path before calling this function; request origin alone is not approval.
pub(crate) struct ApprovedSelection<'a> {
    pub authenticated_producer: &'a str,
    pub authenticated_project: &'a str,
    pub intent: &'a Intent,
    pub selection: &'a AuthorizedSelection,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stamp {
    device: u64,
    inode: u64,
    size: u64,
    changed_seconds: i64,
    changed_nanos: i64,
}
impl Stamp {
    fn from_file(file: &File) -> Result<Self> {
        let m = file.metadata()?;
        anyhow::ensure!(
            m.is_file() && m.mode() & 0o222 == 0,
            "Registered snapshot is not immutable"
        );
        Ok(Self {
            device: m.dev(),
            inode: m.ino(),
            size: m.len(),
            changed_seconds: m.ctime(),
            changed_nanos: m.ctime_nsec(),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registered {
    version: u8,
    receipt: Receipt,
    terms_sha256: String,
    mime_type: String,
    stamp: Stamp,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Lease {
    version: u8,
    purchase_id: String,
    buyer_did: String,
    content_id: String,
    contract_hash: String,
    capability_hash: String,
    started_at: u64,
    expires_at: u64,
}

/// The adapter must recheck this deadline while streaming chunks, close the
/// stream at expiry, and must not call open_paid for HTTP HEAD/preflight.
pub(crate) struct OpenedMedia {
    pub file: File,
    pub verification: Arc<crate::rental_readiness::Ready>,
    pub size_bytes: u64,
    pub mime_type: String,
    pub started_at: u64,
    pub expires_at: u64,
}
impl OpenedMedia {
    pub fn still_authorized(&self, now: u64) -> bool {
        now >= self.started_at && now < self.expires_at
    }
}
fn uuid(value: &str) -> Result<()> {
    let parsed = uuid::Uuid::parse_str(value)?;
    anyhow::ensure!(
        parsed.to_string() == value
            && parsed.get_version_num() == 4
            && parsed.get_variant() == uuid::Variant::RFC4122,
        "Invalid registration identifier"
    );
    Ok(())
}
fn registration_id(content_id: &str) -> Result<&str> {
    let id = content_id
        .strip_prefix("registered_")
        .context("Unknown registered content identifier")?;
    uuid(id)?;
    Ok(id)
}
fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
fn selected_mime(selection: &AuthorizedSelection) -> Result<&'static str> {
    match selection
        .relative_path
        .extension()
        .and_then(|v| v.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("mp4" | "m4v") => Ok("video/mp4"),
        Some("webm") => Ok("video/webm"),
        Some("mov") => Ok("video/quicktime"),
        _ => anyhow::bail!("Select an MP4, WebM or QuickTime video for this registration"),
    }
}
pub(crate) fn terms(receipt: &Receipt) -> Result<String> {
    Ok(hash(&serde_json::to_vec(&serde_json::json!([
        "archipelago.registered-media.terms.v1",
        receipt.node_did,
        receipt.app_audience,
        receipt.producer,
        receipt.project_id,
        receipt.content_id,
        receipt.sha256,
        receipt.size_bytes,
        receipt.price_sats,
        receipt.viewing_seconds,
        receipt.payment_methods
    ]))?))
}
fn constant_equal(a: &str, b: &str) -> bool {
    let a = Sha256::digest(a.as_bytes());
    let b = Sha256::digest(b.as_bytes());
    a.iter()
        .zip(b.iter())
        .fold(0u8, |diff, (a, b)| diff | (a ^ b))
        == 0
}
struct Held {
    path: PathBuf,
    dir: File,
    _key_lock: Option<File>,
}
fn store(data_dir: &Path, create: bool) -> Result<Held> {
    let path = data_dir.join(STORE);
    if create {
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        if let Err(error) = builder.create(&path) {
            if error.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(error.into());
            }
        }
        File::open(data_dir)?.sync_all()?;
    }
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)?;
    let m = dir.metadata()?;
    anyhow::ensure!(
        m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0,
        "Registered media store must remain private"
    );
    Ok(Held {
        path,
        dir,
        _key_lock: None,
    })
}
fn lock(file: &File) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            break;
        }
        let error = std::io::Error::last_os_error();
        if !matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
        ) {
            return Err(error.into());
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "Registered media is busy; retry the same operation"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}
fn held(data_dir: &Path, create: bool) -> Result<Held> {
    let held = store(data_dir, create)?;
    lock(&held.dir)?;
    Ok(held)
}
fn keyed(data_dir: &Path, purpose: &str, id: &str) -> Result<Held> {
    uuid(id)?;
    anyhow::ensure!(
        matches!(purpose, "verify" | "lease"),
        "Invalid registered media lock scope"
    );
    let mut held = store(data_dir, false)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(held.path.join(format!("{purpose}-{id}.lock")))?;
    let metadata = file.metadata()?;
    anyhow::ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o077 == 0,
        "Invalid registered media lock storage"
    );
    lock(&file)?;
    held._key_lock = Some(file);
    Ok(held)
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let m = file.metadata()?;
    anyhow::ensure!(
        m.is_file() && m.mode() & 0o077 == 0 && m.len() <= MAX_RECORD,
        "Invalid registered media record storage"
    );
    let mut bytes = Vec::new();
    file.take(MAX_RECORD + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() as u64 <= MAX_RECORD,
        "Registered media record too large"
    );
    Ok(Some(serde_json::from_slice(&bytes).context(
        "Registered media state is damaged; preserve it",
    )?))
}
fn persist<T: Serialize>(held: &Held, path: &Path, value: &T) -> Result<()> {
    let mut pending = tempfile::NamedTempFile::new_in(&held.path)?;
    pending.write_all(&serde_json::to_vec(value)?)?;
    pending.as_file().sync_all()?;
    pending
        .persist_noclobber(path)
        .map_err(|e| anyhow::anyhow!("Could not save registered media state: {}", e.error))?;
    held.dir.sync_all()?;
    Ok(())
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct VerifiedSnapshot {
    version: u8,
    registration_id: String,
    receipt_hash: String,
    sha256: String,
    stamp: Stamp,
}
fn verification(record: &Registered) -> Result<VerifiedSnapshot> {
    Ok(VerifiedSnapshot {
        version: 1,
        registration_id: record.receipt.request_id.clone(),
        receipt_hash: hash(&record.receipt.preimage()?),
        sha256: record.receipt.sha256.clone(),
        stamp: record.stamp.clone(),
    })
}
fn persist_verified(held: &Held, record: &Registered) -> Result<()> {
    let expected = verification(record)?;
    let path = held
        .path
        .join(format!("verified-{}.json", record.receipt.request_id));
    if let Some(saved) = read::<VerifiedSnapshot>(&path)? {
        anyhow::ensure!(
            saved == expected,
            "Immutable snapshot verification binding changed"
        );
    } else if let Err(error) = persist(held, &path, &expected) {
        // Registration retry and missing-cache recovery use different narrow
        // locks. Accept an identical no-replace winner only after independently
        // flushing its file and directory; a failed fsync is never success.
        if read::<VerifiedSnapshot>(&path)?.as_ref() != Some(&expected) {
            return Err(error);
        }
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)?
            .sync_all()?;
        held.dir.sync_all()?;
    }
    Ok(())
}
fn ensure_verified(data_dir: &Path, record: &Registered, file: &mut File) -> Result<()> {
    ensure_verified_for_use(data_dir, record, file, false)
}
fn ensure_verified_for_use(
    data_dir: &Path,
    record: &Registered,
    file: &mut File,
    first_use: bool,
) -> Result<()> {
    // This per-registration lock does not hold the mapping/global directory or
    // any buyer lease lock while hashing. Range opens can reuse the saved
    // verification, but a new lease always checks bytes before starting its clock:
    // same-size writes within a filesystem timestamp tick can share a stamp.
    let held = keyed(data_dir, "verify", &record.receipt.request_id)?;
    let path = held
        .path
        .join(format!("verified-{}.json", record.receipt.request_id));
    let expected = verification(record)?;
    if let Some(saved) = read::<VerifiedSnapshot>(&path)? {
        anyhow::ensure!(
            saved == expected && Stamp::from_file(file)? == record.stamp,
            "Immutable snapshot verification binding changed"
        );
        if !first_use {
            return Ok(());
        }
    }
    // A new lease or missing cache requires the original signed byte hash. Never
    // manufacture a positive cache entry from metadata alone after restart.
    file.seek(SeekFrom::Start(0))?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    anyhow::ensure!(
        hex::encode(digest.finalize()) == record.receipt.sha256
            && Stamp::from_file(file)? == record.stamp,
        "Registered snapshot content changed"
    );
    file.seek(SeekFrom::Start(0))?;
    persist_verified(&held, record)
}
fn verify(
    record: &Registered,
    pin: &registration_pin::RegistrationPin,
    identity: &NodeIdentity,
) -> Result<()> {
    let r = &record.receipt;
    uuid(&r.request_id)?;
    let size: u64 = r.size_bytes.parse()?;
    anyhow::ensure!(
        record.version == 1
            && r.version == 1
            && registration_id(&r.content_id)? == r.request_id
            && r.node_did == pin.node_did
            && r.app_audience == pin.app_audience
            && r.size_bytes == size.to_string()
            && record.stamp.size == size
            && matches!(
                record.mime_type.as_str(),
                "video/mp4" | "video/webm" | "video/quicktime"
            )
            && r.viewing_seconds > 0
            && r.viewing_seconds <= 31_536_000
            && record.terms_sha256 == terms(r)?,
        "Registered media binding changed"
    );
    anyhow::ensure!(
        NodeIdentity::verify(&identity.pubkey_hex(), &r.preimage()?, &r.signature)?,
        "Registered media receipt signature failed"
    );
    Ok(())
}
fn open_snapshot(data_dir: &Path, record: &Registered) -> Result<File> {
    open_snapshot_with_stamp(data_dir, record, true)
}
fn open_snapshot_with_stamp(
    data_dir: &Path,
    record: &Registered,
    require_original_stamp: bool,
) -> Result<File> {
    use std::ffi::CString;
    use std::os::fd::FromRawFd;
    // Resolve from the configured data directory in one kernel operation. No
    // component can be replaced with a symlink between separate path checks.
    let id = registration_id(&record.receipt.content_id)?;
    let configured_root = data_dir
        .canonicalize()
        .context("Configured node data directory unavailable")?;
    let root = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(configured_root)?;
    let relative = CString::new(format!("media-registration/{id}/media"))?;
    #[repr(C)]
    struct OpenHow {
        flags: u64,
        mode: u64,
        resolve: u64,
    }
    let how = OpenHow {
        flags: (libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC) as u64,
        mode: 0,
        resolve: 0x08 | 0x04, // RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS
    };
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            relative.as_ptr(),
            &how,
            std::mem::size_of::<OpenHow>(),
        )
    };
    anyhow::ensure!(
        fd >= 0,
        "Could not open immutable registered snapshot: {}",
        std::io::Error::last_os_error()
    );
    let file = unsafe { File::from_raw_fd(fd as i32) };
    anyhow::ensure!(
        Stamp::from_file(&file)?.size == record.stamp.size
            && (!require_original_stamp || Stamp::from_file(&file)? == record.stamp),
        "Registered immutable snapshot changed"
    );
    Ok(file)
}

/// Blocking-worker API. Route must authenticate producer/project and obtain
/// explicit operator consent before construction of ApprovedSelection. Returned
/// receipt now has durable immutable serving terms; it is not yet advertised.
pub(crate) fn register_approved_selection(
    data_dir: &Path,
    cloud_root: &Path,
    identity: &NodeIdentity,
    approved: &ApprovedSelection<'_>,
    now: u64,
    limits: &Limits<'_>,
    progress: impl FnMut(u64) -> Result<()>,
) -> Result<Receipt> {
    anyhow::ensure!(
        approved.authenticated_producer == approved.intent.producer
            && approved.authenticated_project == approved.intent.project_id,
        "Approved media owner or project changed"
    );
    let mime_type = selected_mime(approved.selection)?.to_owned();
    let pin = registration_pin::load_existing(data_dir, APP_ID, identity)?;
    let prepared = media_registration::prepare(
        data_dir,
        cloud_root,
        identity,
        &media_registration::InstallationPin {
            node_did: pin.node_did.clone(),
            app_audience: pin.app_audience.clone(),
        },
        approved.intent,
        approved.selection,
        now,
        limits,
        progress,
    )?;
    commit_prepared(data_dir, identity, &pin, prepared, mime_type)
}

fn commit_prepared(
    data_dir: &Path,
    identity: &NodeIdentity,
    pin: &registration_pin::RegistrationPin,
    prepared: media_registration::PreparedRegistration,
    mime_type: String,
) -> Result<Receipt> {
    let record = Registered {
        version: 1,
        terms_sha256: terms(&prepared.receipt)?,
        mime_type,
        stamp: Stamp::from_file(&prepared.snapshot)?,
        receipt: prepared.receipt,
    };
    verify(&record, &pin, identity)?;
    let held = held(data_dir, true)?;
    // prepare verified the bytes against the signed receipt before returning its
    // descriptor. Preserve that attestation before publishing the serving map.
    persist_verified(&held, &record)?;
    let path = held
        .path
        .join(format!("{}.json", record.receipt.request_id));
    if let Some(saved) = read::<Registered>(&path)? {
        anyhow::ensure!(saved == record, "Registered media operation changed");
    } else {
        persist(&held, &path, &record)?;
    }
    Ok(record.receipt)
}

/// Intent-only resolution preserves original file selection; the request cannot
/// choose a new path. Serving metadata is durable before recovered receipt return.
pub(crate) fn resolve_registration(
    data_dir: &Path,
    identity: &NodeIdentity,
    intent: &Intent,
    authenticated_producer: &str,
    now: u64,
    limits: &Limits<'_>,
) -> Result<serde_json::Value> {
    anyhow::ensure!(
        authenticated_producer == intent.producer,
        "Resolution producer changed"
    );
    let pin = registration_pin::load_existing(data_dir, APP_ID, identity)?;
    match media_registration::resolve(
        data_dir,
        identity,
        &media_registration::InstallationPin {
            node_did: pin.node_did.clone(),
            app_audience: pin.app_audience.clone(),
        },
        intent,
        now,
        limits,
    )? {
        media_registration::Resolution::Prepared {
            prepared,
            selection,
        } => {
            let receipt = commit_prepared(
                data_dir,
                identity,
                &pin,
                prepared,
                selected_mime(&selection)?.into(),
            )?;
            Ok(serde_json::json!({"phase":"completed", "receipt":receipt}))
        }
        media_registration::Resolution::Retired(retirement) => {
            Ok(serde_json::json!({"phase":"retired", "retirement":retirement}))
        }
        media_registration::Resolution::Pending {
            request_id,
            expires_at,
        } => Ok(
            serde_json::json!({"phase":"pending", "requestId":request_id, "expiresAt":expires_at}),
        ),
    }
}

/// No request chooses app scope or storage path. This is an offer prerequisite,
/// not advertisement: the future offer creator must authenticate the peer and
/// bind all returned terms into the purchase contract before seller acceptance.
fn metadata_record(
    data_dir: &Path,
    identity: &NodeIdentity,
    content_id: &str,
) -> Result<Registered> {
    let id = registration_id(content_id)?;
    let pin = registration_pin::load_existing(data_dir, APP_ID, identity)?;
    let held = held(data_dir, false)?;
    let record: Registered = read(&held.path.join(format!("{id}.json")))?
        .context("Registered content is unavailable")?;
    drop(held);
    verify(&record, &pin, identity)?;
    Ok(record)
}
fn chunk_binding(record: &Registered) -> Result<crate::rental_chunk_index::Binding> {
    Ok(crate::rental_chunk_index::Binding {
        content_id: record.receipt.content_id.clone(),
        receipt_sha256: hash(&serde_json::to_vec(&record.receipt)?),
        full_sha256: record.receipt.sha256.clone(),
        size: record.stamp.size,
    })
}
fn readiness_key(data_dir: &Path, record: &Registered) -> Result<String> {
    Ok(format!(
        "{}:{}",
        data_dir.canonicalize()?.display(),
        hash(&serde_json::to_vec(&record.receipt)?)
    ))
}
/// Signed metadata only: no whole-file scan or lease is permitted here.
pub(crate) fn registered_metadata(
    data_dir: &Path,
    identity: &NodeIdentity,
    content_id: &str,
) -> Result<(Receipt, String)> {
    let record = metadata_record(data_dir, identity, content_id)?;
    Ok((record.receipt, record.terms_sha256))
}
/// Starts/reuses bounded background verification, before quoting or playing.
/// The signed index survives restart; range requests never invoke this scan.
pub(crate) fn prepare_registered(
    data_dir: PathBuf,
    identity: Arc<NodeIdentity>,
    content_id: &str,
    retry: bool,
) -> Result<crate::rental_readiness::Status> {
    let record = metadata_record(&data_dir, &identity, content_id)?;
    let binding = chunk_binding(&record)?;
    let key = readiness_key(&data_dir, &record)?;
    let manager = crate::rental_readiness::shared();
    if retry {
        manager.retry_failed(&key, &binding)?;
    }
    manager.prepare(key, binding.clone(), move |progress| {
        let held = keyed(&data_dir, "verify", &record.receipt.request_id)?;
        let path = held
            .path
            .join(format!("chunks-{}.bin", record.receipt.request_id));
        let mut file = open_snapshot_with_stamp(&data_dir, &record, false)?;
        if let Ok(Some(index)) = crate::rental_chunk_index::Index::load(&path, &binding, &identity)
        {
            return Ok(index);
        }
        // A damaged derived index is not evidence about the original bytes.
        // Rebuild only after a complete scan matches the signed producer SHA;
        // this avoids making an editable cache a permanent recovery dead end.
        let index = crate::rental_chunk_index::Index::scan(&mut file, binding, |n| {
            progress.store(n, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        })?;
        index.save(&path, &identity)?;
        Ok(index)
    })
}
#[derive(Clone, Serialize)]
pub(crate) struct RentalWindow {
    pub started_at: u64,
    pub expires_at: u64,
}
// Private projection built only after the durable rail-specific settlement and
// authenticated principal/capability checks below. Never deserialize this from
// a client request or synthesize a Cashu contract for another payment rail.
struct SettledRental {
    id: String,
    buyer_did: String,
    content_id: String,
    content_sha256: String,
    content_size: u64,
    terms_sha256: String,
    price_sats: u64,
    viewing_seconds: Option<u64>,
    payment_method: &'static str,
    context_hash: String,
}
impl SettledRental {
    fn from_cashu(contract: &Contract) -> Result<Self> {
        Ok(Self {
            id: contract.id.clone(),
            buyer_did: contract.buyer_did.clone(),
            content_id: contract.content_id.clone(),
            content_sha256: contract.content_sha256.clone(),
            content_size: contract.content_size,
            terms_sha256: contract.terms_sha256.clone(),
            price_sats: contract.minimum_net_sats,
            viewing_seconds: None, // The original Cashu terms hash binds duration.
            payment_method: "cashu",
            context_hash: contract.context_hash()?, // Preserve existing leases exactly.
        })
    }
    fn from_onchain(authority: &crate::content_onchain_rental::Authority) -> Result<Self> {
        let binding = &authority.binding;
        binding.validate()?;
        let terms = binding
            .rental
            .as_ref()
            .context("Original timed terms missing")?;
        Ok(Self {
            id: binding.id.clone(),
            buyer_did: binding.buyer_did.clone(),
            content_id: binding.content_id.clone(),
            content_sha256: terms.content_sha256.clone(),
            content_size: terms.content_size,
            terms_sha256: terms.terms_sha256.clone(),
            price_sats: binding.price_sats,
            viewing_seconds: Some(terms.viewing_seconds),
            payment_method: "onchain",
            context_hash: hash(&serde_json::to_vec(&(
                "archipelago-onchain-rental-v1",
                binding,
                authority.network,
                &authority.address_sha256,
            ))?),
        })
    }
    fn from_lightning(
        authority: &crate::content_lightning::SettledRentalAuthority,
    ) -> Result<Self> {
        let binding = &authority.binding;
        binding.validate()?;
        let terms = binding
            .rental
            .as_ref()
            .context("Original timed terms missing")?;
        Ok(Self {
            id: binding.id.clone(),
            buyer_did: binding.buyer_did.clone(),
            content_id: binding.content_id.clone(),
            content_sha256: terms.content_sha256.clone(),
            content_size: terms.content_size,
            terms_sha256: terms.terms_sha256.clone(),
            price_sats: binding.price_sats,
            viewing_seconds: Some(terms.viewing_seconds),
            payment_method: "lightning",
            context_hash: hash(&serde_json::to_vec(&(
                "archipelago-lightning-rental-v1",
                binding,
                &authority.payment_hash,
            ))?),
        })
    }
}
fn verify_lease(
    lease: &Lease,
    contract: &SettledRental,
    capability: &str,
    duration: u64,
) -> Result<RentalWindow> {
    anyhow::ensure!(
        lease.version == 1
            && lease.purchase_id == contract.id
            && lease.buyer_did == contract.buyer_did
            && lease.content_id == contract.content_id
            && lease.contract_hash == contract.context_hash
            && lease.capability_hash == hash(capability.as_bytes())
            && lease.started_at.checked_add(duration) == Some(lease.expires_at),
        "Persisted rental terms changed"
    );
    Ok(RentalWindow {
        started_at: lease.started_at,
        expires_at: lease.expires_at,
    })
}
fn verify_settled_terms(record: &Registered, contract: &SettledRental) -> Result<()> {
    anyhow::ensure!(
        contract.content_sha256 == record.receipt.sha256
            && contract.content_size == record.stamp.size
            && contract.terms_sha256 == record.terms_sha256
            && record.receipt.price_sats > 0
            && record
                .receipt
                .payment_methods
                .iter()
                .any(|method| method == contract.payment_method)
            && contract.price_sats == record.receipt.price_sats
            && contract
                .viewing_seconds
                .is_none_or(|duration| duration == record.receipt.viewing_seconds),
        "Settled purchase does not match registered immutable terms"
    );
    Ok(())
}
/// Only explicit authenticated Start invokes this commit. Losing its response
/// cannot reset the original clock; repeated Start returns the same window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StartCommitState {
    Pending,
    Committing,
    Complete,
    Cancelled,
    Aborted,
}

struct StartCommitGate {
    state: Mutex<StartCommitState>,
    settled: Condvar,
}

impl StartCommitGate {
    fn new() -> Self {
        Self {
            state: Mutex::new(StartCommitState::Pending),
            settled: Condvar::new(),
        }
    }

    fn ensure_active(&self) -> Result<()> {
        let state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("Rental Start commit gate was poisoned"))?;
        anyhow::ensure!(
            !matches!(
                *state,
                StartCommitState::Cancelled | StartCommitState::Aborted
            ),
            "Rental Start was cancelled before lease commit"
        );
        Ok(())
    }

    /// Cancellation and the durable write are linearized by the same state
    /// transition. If the write has already won, cancellation waits for it to
    /// settle so a detached blocking task cannot create a lease after Drop.
    fn cancel(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match *state {
            StartCommitState::Pending => *state = StartCommitState::Cancelled,
            StartCommitState::Committing => {
                while *state == StartCommitState::Committing {
                    state = self.settled.wait(state).unwrap_or_else(|e| e.into_inner());
                }
            }
            StartCommitState::Complete
            | StartCommitState::Cancelled
            | StartCommitState::Aborted => {}
        }
    }

    fn commit<T>(&self, write: impl FnOnce() -> Result<T>) -> Result<T> {
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| anyhow::anyhow!("Rental Start commit gate was poisoned"))?;
            match *state {
                StartCommitState::Pending => *state = StartCommitState::Committing,
                StartCommitState::Cancelled => {
                    *state = StartCommitState::Aborted;
                    self.settled.notify_all();
                    anyhow::bail!("Rental Start was cancelled before lease commit");
                }
                _ => anyhow::bail!("Rental Start commit state is invalid"),
            }
        }
        let result = write();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        *state = if result.is_ok() {
            StartCommitState::Complete
        } else {
            StartCommitState::Cancelled
        };
        self.settled.notify_all();
        result
    }

    #[cfg(test)]
    fn is_cancelled(&self) -> bool {
        matches!(
            *self.state.lock().unwrap_or_else(|e| e.into_inner()),
            StartCommitState::Cancelled | StartCommitState::Aborted
        )
    }

    #[cfg(test)]
    fn wait_for_abort(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while *state != StartCommitState::Aborted {
            state = self.settled.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }
}

fn start_ready(
    data_dir: &Path,
    identity: &NodeIdentity,
    contract: &SettledRental,
    capability: &str,
    ready_id: &str,
    now: impl Fn() -> Result<u64>,
    commit: &StartCommitGate,
    before_commit: impl FnOnce(),
) -> Result<RentalWindow> {
    commit.ensure_active()?;
    let record = metadata_record(data_dir, identity, &contract.content_id)?;
    verify_settled_terms(&record, contract)?;
    {
        let held = keyed(data_dir, "lease", &contract.id)?;
        if let Some(lease) = read::<Lease>(&held.path.join(format!("lease-{}.json", contract.id)))?
        {
            return verify_lease(&lease, contract, capability, record.receipt.viewing_seconds);
        }
    }
    let ready = crate::rental_readiness::shared().ready(
        &readiness_key(data_dir, &record)?,
        &chunk_binding(&record)?,
        Some(ready_id),
    )?;
    let mut file = open_snapshot_with_stamp(data_dir, &record, false)?;
    // A bounded actual byte read before the first clock. Later chunks are
    // verified immediately before delivery, including seek/range requests.
    ready.index.read_slice(&mut file, 0, 1)?;
    commit.ensure_active()?;
    let held = keyed(data_dir, "lease", &contract.id)?;
    let path = held.path.join(format!("lease-{}.json", contract.id));
    if let Some(lease) = read::<Lease>(&path)? {
        return verify_lease(&lease, contract, capability, record.receipt.viewing_seconds);
    }
    let started_at = now()?;
    let expires_at = started_at
        .checked_add(record.receipt.viewing_seconds)
        .context("Rental expiry overflow")?;
    let lease = Lease {
        version: 1,
        purchase_id: contract.id.clone(),
        buyer_did: contract.buyer_did.clone(),
        content_id: contract.content_id.clone(),
        contract_hash: contract.context_hash.clone(),
        capability_hash: hash(capability.as_bytes()),
        started_at,
        expires_at,
    };
    before_commit();
    commit.commit(|| persist(&held, &path, &lease))?;
    Ok(RentalWindow {
        started_at,
        expires_at,
    })
}

pub(crate) fn registered_terms(
    data_dir: &Path,
    identity: &NodeIdentity,
    content_id: &str,
) -> Result<(Receipt, String)> {
    let record = metadata_record(data_dir, identity, content_id)?;
    let _ready = crate::rental_readiness::shared().ready(
        &readiness_key(data_dir, &record)?,
        &chunk_binding(&record)?,
        None,
    )?;
    let _file = open_snapshot_with_stamp(data_dir, &record, false)?;
    Ok((record.receipt, record.terms_sha256))
}

/// Registration consistency prerequisite, NOT invoice/offer/spend authority.
/// Call before preparing a seller journal or invoking any provider. Network,
/// provider availability and explicit financial consent require separate checks.
pub(crate) fn validate_lightning_invoice_registration(
    data_dir: &Path,
    identity: &NodeIdentity,
    authenticated_buyer: &str,
    binding: &crate::content_lightning::Binding,
) -> Result<()> {
    validate_invoice_registration(
        data_dir,
        identity,
        authenticated_buyer,
        binding,
        "lightning",
    )
}
pub(crate) fn validate_invoice_registration(
    data_dir: &Path,
    identity: &NodeIdentity,
    authenticated_buyer: &str,
    binding: &crate::content_lightning::Binding,
    rail: &str,
) -> Result<()> {
    anyhow::ensure!(
        matches!(rail, "lightning" | "onchain"),
        "Unsupported rental rail"
    );
    binding.validate()?;
    // Match the existing delivery identifier grammar before any instrument can
    // be prepared; the shared legacy Binding intentionally accepts other UUIDs.
    uuid(&binding.id)?;
    registration_id(&binding.content_id)?;
    anyhow::ensure!(
        binding.buyer_did == authenticated_buyer && binding.seller_did == identity.did_key()?,
        "Invoice principal changed"
    );
    let expected = binding
        .rental
        .as_ref()
        .context("Timed invoice terms missing")?;
    let (receipt, terms_hash) = registered_terms(data_dir, identity, &binding.content_id)?;
    anyhow::ensure!(
        receipt.content_id == binding.content_id
            && receipt.node_did == binding.seller_did
            && receipt.payment_methods.iter().any(|method| method == rail)
            && receipt.price_sats > 0
            && receipt.price_sats == binding.price_sats
            && receipt.sha256 == expected.content_sha256
            && receipt.size_bytes == expected.content_size.to_string()
            && terms_hash == expected.terms_sha256
            && receipt.viewing_seconds == expected.viewing_seconds,
        "Invoice does not match ready immutable Lightning registration"
    );
    Ok(())
}

/// Only authenticated peer GET/range routes may call this. The capability is
/// checked against this node's durable seller journal; client receipts do not
/// establish payment. A lease is persisted before any bytes can be returned.
async fn paid_contract(
    data_dir: &Path,
    identity: &NodeIdentity,
    content_id: &str,
    purchase_id: &str,
    authenticated_buyer: &str,
    capability: &str,
) -> Result<SettledRental> {
    uuid(&purchase_id)?;
    registration_id(&content_id)?;
    anyhow::ensure!(
        capability.len() == 64 && capability.bytes().all(|c| c.is_ascii_hexdigit()),
        "Invalid delivery capability"
    );
    let cashu = {
        match Journal::inspect(data_dir).await? {
            Some(journal) => journal.seller(&purchase_id).await?,
            None => None,
        }
    };
    // A present Cashu record is authoritative for its UUID. Never fall through
    // to another rail on failed settlement/ownership/capability validation.
    if let Some(record) = cashu {
        anyhow::ensure!(
            record.contract.buyer_did == authenticated_buyer
                && record.contract.seller_did == identity.did_key()?
                && record.contract.content_id == content_id,
            "Paid content does not belong to this authenticated purchase"
        );
        let receipt = match record.phase {
            SellerPhase::ReceiptSaved(receipt) => receipt,
            _ => anyhow::bail!("Seller receipt is not durable"),
        };
        anyhow::ensure!(
            constant_equal(capability, &receipt.capability),
            "Delivery capability does not match this purchase"
        );
        return SettledRental::from_cashu(&record.contract);
    }
    let lightning = match crate::content_lightning::Journal::inspect(data_dir).await? {
        Some(journal) => journal.retained_rental_authority(
            purchase_id,
            authenticated_buyer,
            &identity.did_key()?,
            content_id,
        )?,
        None => None,
    };
    if let Some(authority) = lightning {
        anyhow::ensure!(
            constant_equal(capability, &authority.capability),
            "Delivery capability does not match this purchase"
        );
        return SettledRental::from_lightning(&authority);
    }
    let journal = crate::content_onchain_seller::Journal::inspect(data_dir)
        .await?
        .context("Original rental missing")?;
    let authority = journal
        .retained_rental_authority(purchase_id)?
        .context("Original on-chain rental missing")?;
    anyhow::ensure!(
        authority.binding.buyer_did == authenticated_buyer
            && authority.binding.seller_did == identity.did_key()?
            && authority.binding.content_id == content_id
            && constant_equal(capability, &authority.capability),
        "Paid content does not belong to this authenticated purchase"
    );
    SettledRental::from_onchain(&authority)
}
pub(crate) async fn prepare_paid(
    data_dir: PathBuf,
    identity: Arc<NodeIdentity>,
    content_id: String,
    purchase_id: String,
    buyer: String,
    capability: String,
    retry: bool,
) -> Result<crate::rental_readiness::Status> {
    let contract = paid_contract(
        &data_dir,
        &identity,
        &content_id,
        &purchase_id,
        &buyer,
        &capability,
    )
    .await?;
    tokio::task::spawn_blocking(move || {
        let record = metadata_record(&data_dir, &identity, &content_id)?;
        verify_settled_terms(&record, &contract)?;
        prepare_registered(data_dir, identity, &content_id, retry)
    })
    .await?
}
/// Inspection reads the atomic retained lease without creating journal files,
/// preparing media, or changing either payment journal.
pub(crate) async fn inspect_paid_window(
    data_dir: &Path,
    identity: &NodeIdentity,
    content_id: &str,
    purchase_id: &str,
    buyer: &str,
    capability: &str,
) -> Result<Option<RentalWindow>> {
    uuid(purchase_id)?;
    registration_id(content_id)?;
    let contract = paid_contract(
        data_dir,
        identity,
        content_id,
        purchase_id,
        buyer,
        capability,
    )
    .await?;
    let record = metadata_record(data_dir, identity, content_id)?;
    verify_settled_terms(&record, &contract)?;
    let held = store(data_dir, false)?;
    read::<Lease>(&held.path.join(format!("lease-{purchase_id}.json")))?
        .map(|lease| {
            verify_lease(
                &lease,
                &contract,
                capability,
                record.receipt.viewing_seconds,
            )
        })
        .transpose()
}

pub(crate) async fn paid_window(
    data_dir: &Path,
    identity: &NodeIdentity,
    content_id: &str,
    purchase_id: &str,
    buyer: &str,
    capability: &str,
) -> Result<Option<RentalWindow>> {
    let contract = paid_contract(
        data_dir,
        identity,
        content_id,
        purchase_id,
        buyer,
        capability,
    )
    .await?;
    let record = metadata_record(data_dir, identity, content_id)?;
    verify_settled_terms(&record, &contract)?;
    let held = keyed(data_dir, "lease", purchase_id)?;
    read::<Lease>(&held.path.join(format!("lease-{purchase_id}.json")))?
        .map(|lease| {
            verify_lease(
                &lease,
                &contract,
                capability,
                record.receipt.viewing_seconds,
            )
        })
        .transpose()
}
pub(crate) async fn start_paid(
    data_dir: PathBuf,
    identity: Arc<NodeIdentity>,
    content_id: String,
    purchase_id: String,
    buyer: String,
    capability: String,
    ready_id: String,
) -> Result<RentalWindow> {
    start_paid_with_commit_gate(
        data_dir,
        identity,
        content_id,
        purchase_id,
        buyer,
        capability,
        ready_id,
        Arc::new(StartCommitGate::new()),
        || {},
    )
    .await
}

async fn start_paid_with_commit_gate(
    data_dir: PathBuf,
    identity: Arc<NodeIdentity>,
    content_id: String,
    purchase_id: String,
    buyer: String,
    capability: String,
    ready_id: String,
    commit: Arc<StartCommitGate>,
    before_commit: impl FnOnce() + Send + 'static,
) -> Result<RentalWindow> {
    struct CancelOnDrop {
        commit: Arc<StartCommitGate>,
        complete: bool,
    }
    impl Drop for CancelOnDrop {
        fn drop(&mut self) {
            if !self.complete {
                self.commit.cancel();
            }
        }
    }
    let contract = paid_contract(
        &data_dir,
        &identity,
        &content_id,
        &purchase_id,
        &buyer,
        &capability,
    )
    .await?;
    let blocking_commit = commit.clone();
    let mut cancel_on_drop = CancelOnDrop {
        commit,
        complete: false,
    };
    let result = tokio::task::spawn_blocking(move || {
        start_ready(
            &data_dir,
            &identity,
            &contract,
            &capability,
            &ready_id,
            || u64::try_from(chrono::Utc::now().timestamp()).context("Invalid node clock"),
            &blocking_commit,
            before_commit,
        )
    })
    .await?;
    cancel_on_drop.complete = true;
    result
}
pub(crate) async fn open_paid(
    data_dir: PathBuf,
    identity: Arc<NodeIdentity>,
    content_id: String,
    purchase_id: String,
    authenticated_buyer: String,
    capability: String,
) -> Result<OpenedMedia> {
    let contract = paid_contract(
        &data_dir,
        &identity,
        &content_id,
        &purchase_id,
        &authenticated_buyer,
        &capability,
    )
    .await?;
    tokio::task::spawn_blocking(move || {
        open_started(&data_dir, &identity, &contract, &capability, || {
            u64::try_from(chrono::Utc::now().timestamp()).context("Invalid node clock")
        })
    })
    .await?
}
/// Free signed media uses the same immutable registration and verified chunk
/// index as a paid rental, without constructing a purchase or lease.
pub(crate) async fn open_free(
    data_dir: PathBuf,
    identity: Arc<NodeIdentity>,
    content_id: String,
    publication: crate::native_rental_checkout::Publication,
) -> Result<OpenedMedia> {
    let record = metadata_record(&data_dir, &identity, &content_id)?;
    publication.verify_free_registration(&record.receipt)?;
    let now = u64::try_from(chrono::Utc::now().timestamp())?;
    publication.verify_free_fresh(now)?;
    let started = std::time::Instant::now();
    loop {
        match prepare_registered(data_dir.clone(), identity.clone(), &content_id, false)? {
            crate::rental_readiness::Status::Ready { .. } => break,
            crate::rental_readiness::Status::Unavailable => {
                anyhow::bail!("Free media verification failed")
            }
            crate::rental_readiness::Status::Preparing { .. } => {
                anyhow::ensure!(
                    started.elapsed() < std::time::Duration::from_secs(120),
                    "Free media is still preparing"
                );
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
        }
    }
    let record = metadata_record(&data_dir, &identity, &content_id)?;
    publication.verify_free_registration(&record.receipt)?;
    let verification = crate::rental_readiness::shared().ready(
        &readiness_key(&data_dir, &record)?,
        &chunk_binding(&record)?,
        None,
    )?;
    let file = open_snapshot_with_stamp(&data_dir, &record, false)?;
    let now = u64::try_from(chrono::Utc::now().timestamp())?;
    Ok(OpenedMedia {
        file,
        verification,
        size_bytes: record.stamp.size,
        mime_type: record.mime_type,
        started_at: now,
        expires_at: now
            .checked_add(24 * 60 * 60)
            .context("Free playback clock overflow")?,
    })
}
fn open_started(
    data_dir: &Path,
    identity: &NodeIdentity,
    contract: &SettledRental,
    capability: &str,
    now: impl Fn() -> Result<u64>,
) -> Result<OpenedMedia> {
    let record = metadata_record(data_dir, identity, &contract.content_id)?;
    verify_settled_terms(&record, contract)?;
    let lease = {
        let held = keyed(data_dir, "lease", &contract.id)?;
        read::<Lease>(&held.path.join(format!("lease-{}.json", contract.id)))?
            .context("Explicit Start is required; no rental was started")?
    };
    let window = verify_lease(&lease, contract, capability, record.receipt.viewing_seconds)?;
    let instant = now()?;
    anyhow::ensure!(
        instant >= window.started_at && instant < window.expires_at,
        "Rental expired or node clock moved backwards"
    );
    let verification = crate::rental_readiness::shared().ready(
        &readiness_key(data_dir, &record)?,
        &chunk_binding(&record)?,
        None,
    )?;
    let file = open_snapshot_with_stamp(data_dir, &record, false)?;
    Ok(OpenedMedia {
        file,
        verification,
        size_bytes: record.stamp.size,
        mime_type: record.mime_type,
        started_at: window.started_at,
        expires_at: window.expires_at,
    })
}
// Existing clock/receipt invariant fixtures exercise an explicit local start;
// public prepare/start/open separation is tested independently below.
#[cfg(test)]
fn open_settled(
    data_dir: &Path,
    identity: &NodeIdentity,
    contract: &Contract,
    capability: &str,
    now: impl Fn() -> Result<u64>,
) -> Result<OpenedMedia> {
    let id = registration_id(&contract.content_id)?;
    let pin = registration_pin::load_existing(data_dir, APP_ID, identity)?;
    let held = held(data_dir, false)?;
    let record: Registered = read(&held.path.join(format!("{id}.json")))?
        .context("Registered content is unavailable")?;
    drop(held);
    verify(&record, &pin, identity)?;
    anyhow::ensure!(
        contract.content_sha256 == record.receipt.sha256
            && contract.content_size == record.stamp.size
            && contract.terms_sha256 == record.terms_sha256
            && record.receipt.price_sats > 0
            && record
                .receipt
                .payment_methods
                .iter()
                .any(|method| method == "cashu")
            && contract.minimum_net_sats == record.receipt.price_sats,
        "Settled purchase does not match registered immutable terms"
    );
    // Open before recording a first use: unreadable or altered media does not
    // start a rental. No bytes leave this descriptor until the lease is durable.
    let mut file = open_snapshot(data_dir, &record)?;
    let lease_path = data_dir
        .join(STORE)
        .join(format!("lease-{}.json", contract.id));
    let first_use = read::<Lease>(&lease_path)?.is_none();
    ensure_verified_for_use(data_dir, &record, &mut file, first_use)?;
    let held = keyed(data_dir, "lease", &contract.id)?;
    let path = held.path.join(format!("lease-{}.json", contract.id));
    let contract_hash = contract.context_hash()?;
    let capability_hash = hash(capability.as_bytes());
    let lease = if let Some(lease) = read::<Lease>(&path)? {
        anyhow::ensure!(
            lease.version == 1
                && lease.purchase_id == contract.id
                && lease.buyer_did == contract.buyer_did
                && lease.content_id == contract.content_id
                && lease.contract_hash == contract_hash
                && lease.capability_hash == capability_hash
                && lease.started_at.checked_add(record.receipt.viewing_seconds)
                    == Some(lease.expires_at),
            "Persisted rental terms changed"
        );
        lease
    } else {
        let now = now()?;
        let expires_at = now
            .checked_add(record.receipt.viewing_seconds)
            .context("Rental expiry overflow")?;
        let lease = Lease {
            version: 1,
            purchase_id: contract.id.clone(),
            buyer_did: contract.buyer_did.clone(),
            content_id: contract.content_id.clone(),
            contract_hash,
            capability_hash,
            started_at: now,
            expires_at,
        };
        persist(&held, &path, &lease)?;
        lease
    };
    let now = now()?;
    anyhow::ensure!(
        now >= lease.started_at && now < lease.expires_at,
        "Rental expired or node clock moved backwards"
    );
    let index =
        crate::rental_chunk_index::Index::scan(&mut file, chunk_binding(&record)?, |_| Ok(()))?;
    let verification = crate::rental_readiness::Ready::fixture(index);
    Ok(OpenedMedia {
        file,
        verification,
        size_bytes: record.stamp.size,
        mime_type: record.mime_type,
        started_at: lease.started_at,
        expires_at: lease.expires_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wallet::{
        cashu::{CashuToken, Proof},
        ecash::EcashNetwork,
    };
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::AtomicBool;
    struct Fixture {
        root: tempfile::TempDir,
        identity: Arc<NodeIdentity>,
        intent: Intent,
        selection: AuthorizedSelection,
        cancel: AtomicBool,
    }
    impl Fixture {
        async fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let identity_dir = root.path().join("identity");
            std::fs::create_dir(&identity_dir).unwrap();
            // Public fixed test key; never invoke node identity generation.
            std::fs::write(identity_dir.join("node_key"), [7u8; 32]).unwrap();
            std::fs::set_permissions(
                identity_dir.join("node_key"),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
            let identity = Arc::new(NodeIdentity::load_existing(&identity_dir).await.unwrap());
            let pin =
                registration_pin::ensure_for_installation(root.path(), APP_ID, &identity).unwrap();
            let cloud = root.path().join("cloud");
            std::fs::create_dir(&cloud).unwrap();
            std::fs::write(cloud.join("film.mp4"), b"original immutable movie").unwrap();
            Self {
                root,
                identity,
                intent: Intent {
                    version: 1,
                    request_id: uuid::Uuid::new_v4().to_string(),
                    nonce: "ab".repeat(32),
                    app_audience: pin.app_audience,
                    node_did: pin.node_did,
                    producer: "cd".repeat(32),
                    project_id: "film-project".into(),
                    price_sats: 8,
                    viewing_seconds: 60,
                    created_at: 1000,
                    expires_at: 1600,
                },
                selection: AuthorizedSelection {
                    relative_path: "film.mp4".into(),
                    payment_methods: vec!["cashu".into()],
                },
                cancel: AtomicBool::new(false),
            }
        }
        fn register(&self, now: u64) -> Result<Receipt> {
            register_approved_selection(
                self.root.path(),
                &self.root.path().join("cloud"),
                &self.identity,
                &ApprovedSelection {
                    authenticated_producer: &self.intent.producer,
                    authenticated_project: &self.intent.project_id,
                    intent: &self.intent,
                    selection: &self.selection,
                },
                now,
                &Limits {
                    max_bytes: 1_000_000,
                    cancelled: &self.cancel,
                },
                |_| Ok(()),
            )
        }
        async fn ready(&self, receipt: &Receipt) -> String {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    match prepare_registered(
                        self.root.path().into(),
                        self.identity.clone(),
                        &receipt.content_id,
                        false,
                    )
                    .unwrap()
                    {
                        crate::rental_readiness::Status::Ready { ready_id, .. } => return ready_id,
                        crate::rental_readiness::Status::Preparing { .. } => {
                            tokio::time::sleep(std::time::Duration::from_millis(5)).await
                        }
                        crate::rental_readiness::Status::Unavailable => {
                            panic!("fixture verification failed")
                        }
                    }
                }
            })
            .await
            .expect("bounded fixture preparation")
        }
        fn contract(&self, receipt: &Receipt) -> Contract {
            Contract {
                version: 1,
                id: uuid::Uuid::new_v4().to_string(),
                buyer_did: crate::identity::did_key_from_pubkey_hex(&hex::encode([1; 32])).unwrap(),
                seller_did: self.identity.did_key().unwrap(),
                content_id: receipt.content_id.clone(),
                content_sha256: receipt.sha256.clone(),
                content_size: receipt.size_bytes.parse().unwrap(),
                terms_sha256: terms(receipt).unwrap(),
                network: EcashNetwork::Mainnet,
                mint_url: "https://fixture.invalid".into(),
                gross_token_sats: 8,
                minimum_net_sats: 8,
                offered_at: 1000,
                expires_at: 1600,
            }
        }
        fn lightning_binding(&self, receipt: &Receipt) -> crate::content_lightning::Binding {
            crate::content_lightning::Binding {
                id: uuid::Uuid::new_v4().to_string(),
                buyer_did: crate::identity::did_key_from_pubkey_hex(&hex::encode([1; 32])).unwrap(),
                seller_did: self.identity.did_key().unwrap(),
                content_id: receipt.content_id.clone(),
                price_sats: receipt.price_sats,
                rental: Some(crate::registered_rental_terms::RegisteredRentalTerms {
                    version: 1,
                    content_sha256: receipt.sha256.clone(),
                    content_size: receipt.size_bytes.parse().unwrap(),
                    terms_sha256: terms(receipt).unwrap(),
                    viewing_seconds: receipt.viewing_seconds,
                }),
            }
        }
        async fn settle_lightning_fixture(
            &self,
            binding: &crate::content_lightning::Binding,
        ) -> String {
            // Synthetic durable state only; does not establish real invoice
            // settlement. The owning invoice suite separately tests its driver.
            let journal = crate::content_lightning::Journal::open(self.root.path())
                .await
                .unwrap();
            let mut record = journal.prepare_seller(binding.clone()).unwrap();
            record.phase = crate::content_lightning::Phase::Settled;
            journal.save_seller(&record).unwrap();
            journal.rental_authority(binding).unwrap().capability
        }
        async fn settle_fixture(&self, contract: &Contract) -> crate::content_purchase::Receipt {
            // Local journal state fixture only, no wallet/mint call or claimed
            // live settlement. Public open_paid must require this durable state.
            let key = bitcoin::secp256k1::SecretKey::from_slice(&[7; 32]).unwrap();
            let point = bitcoin::secp256k1::PublicKey::from_secret_key(
                &bitcoin::secp256k1::Secp256k1::new(),
                &key,
            )
            .to_string();
            let token = CashuToken::new(
                &contract.mint_url,
                vec![Proof {
                    id: "0011223344556677".into(),
                    amount: 8,
                    secret: "fixture-incoming".into(),
                    c: point,
                }],
            )
            .serialize()
            .unwrap();
            let journal = Journal::open(self.root.path()).await.unwrap();
            journal.prepare_seller(contract, 1200).await.unwrap();
            journal
                .record_incoming_token(contract, &token)
                .await
                .unwrap();
            journal.record_settlement(contract, 8).await.unwrap();
            journal.issue_receipt(contract).await.unwrap()
        }
    }
    fn assert_preflight_has_no_financial_or_lease_state(f: &Fixture) {
        assert!(!f.root.path().join("content-lightning").exists());
        assert!(!f.root.path().join("content-entitlements").exists());
        for entry in std::fs::read_dir(f.root.path().join(STORE)).unwrap() {
            assert!(!entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("lease-"));
        }
    }
    #[tokio::test]
    async fn inspect_existing_expired_cashu_lease_preserves_journal_and_first_play() {
        let f = Fixture::new().await;
        let receipt = f.register(1100).unwrap();
        let ready_id = f.ready(&receipt).await;
        let contract = f.contract(&receipt);
        let paid = f.settle_fixture(&contract).await;
        assert!(inspect_paid_window(
            f.root.path(),
            &f.identity,
            &contract.content_id,
            &contract.id,
            &contract.buyer_did,
            &paid.capability
        )
        .await
        .unwrap()
        .is_none());
        assert!(!f
            .root
            .path()
            .join(STORE)
            .join(format!("lease-{}.lock", contract.id))
            .exists());
        assert!(!f
            .root
            .path()
            .join(STORE)
            .join(format!("lease-{}.json", contract.id))
            .exists());
        let settled = SettledRental::from_cashu(&contract).unwrap();
        let window = start_ready(
            f.root.path(),
            &f.identity,
            &settled,
            &paid.capability,
            &ready_id,
            || Ok(2000),
            &StartCommitGate::new(),
            || {},
        )
        .unwrap();
        let lease_path = f
            .root
            .path()
            .join(STORE)
            .join(format!("lease-{}.json", contract.id));
        let seller_path = f
            .root
            .path()
            .join("content-purchases")
            .join(format!("seller-{}.json", contract.id));
        let before_lease = std::fs::read(&lease_path).unwrap();
        let before_seller = std::fs::read(&seller_path).unwrap();
        for _ in 0..2 {
            let inspected = inspect_paid_window(
                f.root.path(),
                &f.identity,
                &contract.content_id,
                &contract.id,
                &contract.buyer_did,
                &paid.capability,
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(
                (inspected.started_at, inspected.expires_at),
                (window.started_at, window.expires_at)
            );
            assert!(inspected.expires_at < chrono::Utc::now().timestamp() as u64);
            assert_eq!(std::fs::read(&lease_path).unwrap(), before_lease);
            assert_eq!(std::fs::read(&seller_path).unwrap(), before_seller);
        }
        assert!(inspect_paid_window(
            f.root.path(),
            &f.identity,
            &contract.content_id,
            &contract.id,
            &contract.seller_did,
            &paid.capability
        )
        .await
        .is_err());
        assert!(!f.root.path().join("wallet").exists());
    }

    #[tokio::test]
    async fn ready_registration_pins_original_network_before_any_invoice_dispatch() {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let mut f = Fixture::new().await;
            f.selection.payment_methods = vec!["lightning".into()];
            let receipt = f.register(1100).unwrap();
            f.ready(&receipt).await;
            let binding = f.lightning_binding(&receipt);
            let info = serde_json::json!({"chains":[{"chain":"bitcoin","network":"mainnet"}]});
            let buyer_root = tempfile::tempdir().unwrap();
            let buyer = crate::content_lightning::Journal::open(buyer_root.path())
                .await
                .unwrap();
            buyer
                .prepare_buyer_rental_native_network(
                    &crate::content_lightning::BuyerRecord {
                        binding: binding.clone(),
                        seller_onion: "original.onion".into(),
                        external_exposure: false,
                        native_retired: false,
                        native_replacement: None,
                        native_dispatched: false,
                        native_result: None,
                        last: None,
                    },
                    &info,
                )
                .unwrap();
            let request =
                crate::lightning_rental_protocol::preparation_request(&buyer, &binding).unwrap();
            drop(buyer);
            let original = serde_json::to_value(&request).unwrap();
            assert_eq!(original["network"], "mainnet");
            let mut wrong_price = original.clone();
            wrong_price["binding"]["price_sats"] = (binding.price_sats + 1).into();
            let mut wrong_network = original.clone();
            wrong_network["network"] = "testnet".into();
            for changed in [wrong_price, wrong_network] {
                let changed = serde_json::from_value(changed).unwrap();
                assert!(crate::lightning_rental_protocol::prepare_registered_seller(
                    f.root.path(),
                    &f.identity,
                    &binding.buyer_did,
                    &changed,
                    &info
                )
                .await
                .is_err());
                assert_preflight_has_no_financial_or_lease_state(&f);
            }
            assert!(crate::lightning_rental_protocol::prepare_registered_seller(
                f.root.path(),
                &f.identity,
                &binding.seller_did,
                &request,
                &info
            )
            .await
            .is_err());
            assert_preflight_has_no_financial_or_lease_state(&f);
            let status = crate::lightning_rental_protocol::prepare_registered_seller(
                f.root.path(),
                &f.identity,
                &binding.buyer_did,
                &request,
                &info,
            )
            .await
            .unwrap();
            assert_eq!(status.state, crate::content_lightning::Phase::Prepared);
            assert!(status.bolt11.is_none() && status.source.is_none());
            let repeated = crate::lightning_rental_protocol::prepare_registered_seller(
                f.root.path(),
                &f.identity,
                &binding.buyer_did,
                &request,
                &info,
            )
            .await
            .unwrap();
            assert_eq!(repeated.payment_hash, status.payment_hash);
            let seller = crate::content_lightning::Journal::open(f.root.path())
                .await
                .unwrap();
            assert_eq!(
                seller.seller_rental_currency(&binding).unwrap(),
                Some(lightning_invoice::Currency::Bitcoin)
            );
            assert!(seller.rental_authority(&binding).is_err());
            assert!(!f.root.path().join("content-entitlements").exists());
            for entry in std::fs::read_dir(f.root.path().join(STORE)).unwrap() {
                assert!(!entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("lease-"));
            }
        })
        .await
        .expect("bounded original registration preparation");
    }

    #[tokio::test]
    async fn lightning_preflight_requires_ready_registration_without_starting_anything() {
        let mut f = Fixture::new().await;
        f.selection.payment_methods = vec!["lightning".into()];
        let receipt = f.register(1100).unwrap();
        let binding = f.lightning_binding(&receipt);
        assert!(validate_lightning_invoice_registration(
            f.root.path(),
            &f.identity,
            &binding.buyer_did,
            &binding
        )
        .is_err());
        assert_preflight_has_no_financial_or_lease_state(&f);
        f.ready(&receipt).await;
        validate_lightning_invoice_registration(
            f.root.path(),
            &f.identity,
            &binding.buyer_did,
            &binding,
        )
        .unwrap();
        assert_preflight_has_no_financial_or_lease_state(&f);
    }

    #[tokio::test]
    async fn lightning_preflight_rejects_changed_principals_and_every_immutable_term() {
        let mut f = Fixture::new().await;
        f.selection.payment_methods = vec!["lightning".into()];
        let receipt = f.register(1100).unwrap();
        f.ready(&receipt).await;
        let binding = f.lightning_binding(&receipt);
        let other = crate::identity::did_key_from_pubkey_hex(&hex::encode([3; 32])).unwrap();
        assert!(validate_lightning_invoice_registration(
            f.root.path(),
            &f.identity,
            &other,
            &binding
        )
        .is_err());
        let mut changes = Vec::new();
        let mut changed = binding.clone();
        changed.id = "00000000-0000-7000-8000-000000000001".into();
        changes.push(changed);
        let mut changed = binding.clone();
        changed.id = "00000000-0000-4000-0000-000000000001".into();
        changes.push(changed);
        let mut changed = binding.clone();
        changed.price_sats = 0;
        changes.push(changed);
        let mut changed = binding.clone();
        changed.seller_did = other.clone();
        changes.push(changed);
        let mut changed = binding.clone();
        changed.buyer_did = other;
        changes.push(changed);
        let mut changed = binding.clone();
        changed.price_sats += 1;
        changes.push(changed);
        let mut changed = binding.clone();
        changed.content_id = format!("registered_{}", uuid::Uuid::new_v4());
        changes.push(changed);
        let mut changed = binding.clone();
        changed.rental = None;
        changes.push(changed);
        let mut changed = binding.clone();
        changed.rental.as_mut().unwrap().content_sha256 = "ab".repeat(32);
        changes.push(changed);
        let mut changed = binding.clone();
        changed.rental.as_mut().unwrap().content_size += 1;
        changes.push(changed);
        let mut changed = binding.clone();
        changed.rental.as_mut().unwrap().terms_sha256 = "cd".repeat(32);
        changes.push(changed);
        let mut changed = binding.clone();
        changed.rental.as_mut().unwrap().viewing_seconds += 1;
        changes.push(changed);
        for changed in changes {
            assert!(validate_lightning_invoice_registration(
                f.root.path(),
                &f.identity,
                &binding.buyer_did,
                &changed
            )
            .is_err());
        }
        assert_preflight_has_no_financial_or_lease_state(&f);
    }

    #[tokio::test]
    async fn lightning_preflight_does_not_substitute_another_registered_rail() {
        for methods in [vec!["cashu".into()], vec!["lightning-cashu".into()]] {
            let mut f = Fixture::new().await;
            f.selection.payment_methods = methods;
            let receipt = f.register(1100).unwrap();
            f.ready(&receipt).await;
            let binding = f.lightning_binding(&receipt);
            assert!(validate_lightning_invoice_registration(
                f.root.path(),
                &f.identity,
                &binding.buyer_did,
                &binding
            )
            .is_err());
            assert_preflight_has_no_financial_or_lease_state(&f);
        }
    }

    #[tokio::test]
    async fn lightning_rental_requires_explicit_start_and_keeps_original_window() {
        let mut f = Fixture::new().await;
        f.selection.payment_methods = vec!["lightning".into()];
        let receipt = f.register(1100).unwrap();
        let ready_id = f.ready(&receipt).await;
        let binding = f.lightning_binding(&receipt);
        let capability = f.settle_lightning_fixture(&binding).await;
        assert!(inspect_paid_window(
            f.root.path(),
            &f.identity,
            &receipt.content_id,
            &binding.id,
            &binding.buyer_did,
            &capability
        )
        .await
        .unwrap()
        .is_none());
        assert!(open_paid(
            f.root.path().into(),
            f.identity.clone(),
            receipt.content_id.clone(),
            binding.id.clone(),
            binding.buyer_did.clone(),
            capability.clone()
        )
        .await
        .is_err());
        prepare_paid(
            f.root.path().into(),
            f.identity.clone(),
            receipt.content_id.clone(),
            binding.id.clone(),
            binding.buyer_did.clone(),
            capability.clone(),
            false,
        )
        .await
        .unwrap();
        assert!(inspect_paid_window(
            f.root.path(),
            &f.identity,
            &receipt.content_id,
            &binding.id,
            &binding.buyer_did,
            &capability
        )
        .await
        .unwrap()
        .is_none());
        let mut wrong_capability = capability.clone();
        wrong_capability.replace_range(
            ..1,
            if capability.starts_with('0') {
                "1"
            } else {
                "0"
            },
        );
        assert!(start_paid(
            f.root.path().into(),
            f.identity.clone(),
            receipt.content_id.clone(),
            binding.id.clone(),
            binding.buyer_did.clone(),
            wrong_capability,
            ready_id.clone()
        )
        .await
        .is_err());
        assert!(start_paid(
            f.root.path().into(),
            f.identity.clone(),
            receipt.content_id.clone(),
            binding.id.clone(),
            "foreign-buyer".into(),
            capability.clone(),
            ready_id.clone()
        )
        .await
        .is_err());
        let first = start_paid(
            f.root.path().into(),
            f.identity.clone(),
            receipt.content_id.clone(),
            binding.id.clone(),
            binding.buyer_did.clone(),
            capability.clone(),
            ready_id.clone(),
        )
        .await
        .unwrap();
        let recovered = start_paid(
            f.root.path().into(),
            f.identity.clone(),
            receipt.content_id.clone(),
            binding.id.clone(),
            binding.buyer_did.clone(),
            capability.clone(),
            ready_id,
        )
        .await
        .unwrap();
        assert_eq!(
            (first.started_at, first.expires_at),
            (recovered.started_at, recovered.expires_at)
        );
        assert_eq!(first.expires_at - first.started_at, receipt.viewing_seconds);
        let mut opened = open_paid(
            f.root.path().into(),
            f.identity.clone(),
            receipt.content_id.clone(),
            binding.id.clone(),
            binding.buyer_did.clone(),
            capability.clone(),
        )
        .await
        .unwrap();
        let mut bytes = Vec::new();
        opened.file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"original immutable movie");
        let authority = paid_contract(
            f.root.path(),
            &f.identity,
            &receipt.content_id,
            &binding.id,
            &binding.buyer_did,
            &capability,
        )
        .await
        .unwrap();
        assert!(
            open_started(f.root.path(), &f.identity, &authority, &capability, || Ok(
                first.expires_at
            ))
            .is_err()
        );
        assert!(
            open_started(f.root.path(), &f.identity, &authority, &capability, || Ok(
                first.started_at - 1
            ))
            .is_err()
        );
        let retained = inspect_paid_window(
            f.root.path(),
            &f.identity,
            &receipt.content_id,
            &binding.id,
            &binding.buyer_did,
            &capability,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(retained.expires_at, first.expires_at);
    }
    #[tokio::test]
    async fn cancelled_start_cannot_persist_a_late_lease() {
        let mut f = Fixture::new().await;
        f.selection.payment_methods = vec!["lightning".into()];
        let receipt = f.register(1100).unwrap();
        let ready_id = f.ready(&receipt).await;
        let binding = f.lightning_binding(&receipt);
        let capability = f.settle_lightning_fixture(&binding).await;

        let lease_path = f
            .root
            .path()
            .join(STORE)
            .join(format!("lease-{}.json", binding.id));
        let commit = Arc::new(StartCommitGate::new());
        let worker_commit = commit.clone();
        let (at_boundary_tx, at_boundary_rx) = std::sync::mpsc::sync_channel(0);
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel(0);
        let start = tokio::spawn(start_paid_with_commit_gate(
            f.root.path().to_path_buf(),
            f.identity.clone(),
            receipt.content_id.clone(),
            binding.id.clone(),
            binding.buyer_did.clone(),
            capability,
            ready_id,
            worker_commit,
            move || {
                at_boundary_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            },
        ));
        tokio::task::spawn_blocking(move || at_boundary_rx.recv().unwrap())
            .await
            .unwrap();

        // Abort while the blocking worker is paused after its final
        // preparation step but before the commit gate. Drop must win the gate.
        start.abort();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !commit.is_cancelled() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        release_tx.send(()).unwrap();
        let observed = commit.clone();
        tokio::task::spawn_blocking(move || observed.wait_for_abort())
            .await
            .unwrap();

        let cancellation = match start.await {
            Err(error) => error,
            Ok(_) => panic!("Aborted Start future unexpectedly completed"),
        };
        assert!(cancellation.is_cancelled());
        assert!(!lease_path.exists());
    }

    #[tokio::test]
    async fn lightning_rental_refuses_unoffered_method_and_mismatched_duration_before_prepare() {
        for offered in [false, true] {
            let mut f = Fixture::new().await;
            if offered {
                f.selection.payment_methods = vec!["lightning".into()];
            }
            let receipt = f.register(1100).unwrap();
            let ready_id = f.ready(&receipt).await;
            let mut binding = f.lightning_binding(&receipt);
            if offered {
                binding.rental.as_mut().unwrap().viewing_seconds += 1;
            }
            let capability = f.settle_lightning_fixture(&binding).await;
            assert!(prepare_paid(
                f.root.path().into(),
                f.identity.clone(),
                receipt.content_id.clone(),
                binding.id.clone(),
                binding.buyer_did.clone(),
                capability.clone(),
                false
            )
            .await
            .is_err());
            assert!(start_paid(
                f.root.path().into(),
                f.identity.clone(),
                receipt.content_id.clone(),
                binding.id.clone(),
                binding.buyer_did.clone(),
                capability,
                ready_id
            )
            .await
            .is_err());
            let held = keyed(f.root.path(), "lease", &binding.id).unwrap();
            assert!(!held
                .path
                .join(format!("lease-{}.json", binding.id))
                .exists());
        }
    }
    #[tokio::test]
    async fn present_cashu_operation_cannot_fall_through_to_an_invoice_capability() {
        let mut f = Fixture::new().await;
        f.selection.payment_methods = vec!["cashu".into(), "lightning".into()];
        let receipt = f.register(1100).unwrap();
        let binding = f.lightning_binding(&receipt);
        let capability = f.settle_lightning_fixture(&binding).await;
        let mut contract = f.contract(&receipt);
        contract.id = binding.id.clone();
        let journal = Journal::open(f.root.path()).await.unwrap();
        journal.prepare_seller(&contract, 1200).await.unwrap();
        drop(journal);
        assert!(paid_contract(
            f.root.path(),
            &f.identity,
            &receipt.content_id,
            &binding.id,
            &binding.buyer_did,
            &capability
        )
        .await
        .is_err());
    }
    #[test]
    fn independent_nodejs_terms_preimage_and_digest_match() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("registered_media/fixtures/terms-v1.json")).unwrap();
        let receipt: Receipt = serde_json::from_value(fixture["receipt"].clone()).unwrap();
        assert_eq!(
            terms(&receipt).unwrap(),
            fixture["sha256"].as_str().unwrap()
        );
        assert_eq!(
            hash(fixture["preimageUtf8"].as_str().unwrap().as_bytes()),
            fixture["sha256"].as_str().unwrap()
        );
        let mut changed = receipt;
        changed.viewing_seconds += 1;
        assert_ne!(
            terms(&changed).unwrap(),
            fixture["sha256"].as_str().unwrap()
        );
    }
    #[tokio::test]
    async fn approved_mapping_is_durable_and_retries_after_source_removal_preserve_terms() {
        let mut fixture = Fixture::new().await;
        let receipt = fixture.register(1100).unwrap();
        let mapping = fixture
            .root
            .path()
            .join(STORE)
            .join(format!("{}.json", receipt.request_id));
        let original = std::fs::read(&mapping).unwrap();
        // Model interruption between durable registration receipt and serving
        // mapping: retry reconstructs only the exact original immutable mapping.
        std::fs::rename(&mapping, fixture.root.path().join("fixture-mapping-backup")).unwrap();
        assert_eq!(fixture.register(2000).unwrap(), receipt);
        assert_eq!(std::fs::read(&mapping).unwrap(), original);
        std::fs::remove_file(fixture.root.path().join("cloud/film.mp4")).unwrap();
        assert_eq!(fixture.register(2000).unwrap(), receipt);
        assert_eq!(std::fs::read(&mapping).unwrap(), original);
        fixture.ready(&receipt).await;
        let found =
            registered_terms(fixture.root.path(), &fixture.identity, &receipt.content_id).unwrap();
        assert_eq!(found, (receipt.clone(), terms(&receipt).unwrap()));
        fixture.intent.price_sats = 9;
        assert!(fixture.register(1200).is_err());
        assert_eq!(std::fs::read(&mapping).unwrap(), original);
    }
    #[tokio::test]
    async fn wrong_owner_and_unprovisioned_or_changed_app_pin_reject_before_snapshot() {
        let fixture = Fixture::new().await;
        let rejected = register_approved_selection(
            fixture.root.path(),
            &fixture.root.path().join("cloud"),
            &fixture.identity,
            &ApprovedSelection {
                authenticated_producer: "foreign",
                authenticated_project: &fixture.intent.project_id,
                intent: &fixture.intent,
                selection: &fixture.selection,
            },
            1100,
            &Limits {
                max_bytes: 1000,
                cancelled: &fixture.cancel,
            },
            |_| Ok(()),
        );
        assert!(rejected.is_err());
        assert!(!fixture.root.path().join("media-registration").exists());
        let mut wrong = fixture.intent.clone();
        wrong.app_audience = uuid::Uuid::new_v4().to_string();
        assert!(register_approved_selection(
            fixture.root.path(),
            &fixture.root.path().join("cloud"),
            &fixture.identity,
            &ApprovedSelection {
                authenticated_producer: &wrong.producer,
                authenticated_project: &wrong.project_id,
                intent: &wrong,
                selection: &fixture.selection
            },
            1100,
            &Limits {
                max_bytes: 1000,
                cancelled: &fixture.cancel
            },
            |_| Ok(())
        )
        .is_err());
        assert!(!fixture.root.path().join("media-registration").exists());
        std::fs::remove_file(
            fixture
                .root
                .path()
                .join("app-registration-pins/indeedhub-api.json"),
        )
        .unwrap();
        assert!(fixture.register(1100).is_err());
        assert!(!fixture.root.path().join("media-registration").exists());
    }
    #[tokio::test]
    async fn rental_reopens_keep_first_window_and_reject_expiry_clock_rollback_and_changed_receipt()
    {
        let fixture = Fixture::new().await;
        let receipt = fixture.register(1100).unwrap();
        let contract = fixture.contract(&receipt);
        let first = open_settled(
            fixture.root.path(),
            &fixture.identity,
            &contract,
            &"ab".repeat(32),
            || Ok(2000),
        )
        .unwrap();
        assert_eq!((first.started_at, first.expires_at), (2000, 2060));
        let mut again = open_settled(
            fixture.root.path(),
            &fixture.identity,
            &contract,
            &"ab".repeat(32),
            || Ok(2030),
        )
        .unwrap();
        assert_eq!((again.started_at, again.expires_at), (2000, 2060));
        let mut bytes = Vec::new();
        again.file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"original immutable movie");
        assert!(again.still_authorized(2059));
        assert!(!again.still_authorized(2060));
        assert!(!again.still_authorized(1999));
        assert!(open_settled(
            fixture.root.path(),
            &fixture.identity,
            &contract,
            &"ab".repeat(32),
            || Ok(2060)
        )
        .is_err());
        assert!(open_settled(
            fixture.root.path(),
            &fixture.identity,
            &contract,
            &"ab".repeat(32),
            || Ok(1999)
        )
        .is_err());
        assert!(open_settled(
            fixture.root.path(),
            &fixture.identity,
            &contract,
            &"cd".repeat(32),
            || Ok(2030)
        )
        .is_err());
    }
    #[tokio::test]
    async fn public_open_requires_matching_durable_settlement_and_peer_capability() {
        let fixture = Fixture::new().await;
        let receipt = fixture.register(1100).unwrap();
        let contract = fixture.contract(&receipt);
        assert!(open_paid(
            fixture.root.path().into(),
            fixture.identity.clone(),
            receipt.content_id.clone(),
            contract.id.clone(),
            contract.buyer_did.clone(),
            "ab".repeat(32)
        )
        .await
        .is_err());
        let settled = fixture.settle_fixture(&contract).await;
        assert!(open_paid(
            fixture.root.path().into(),
            fixture.identity.clone(),
            receipt.content_id.clone(),
            contract.id.clone(),
            contract.seller_did.clone(),
            settled.capability.clone()
        )
        .await
        .is_err());
        assert!(open_paid(
            fixture.root.path().into(),
            fixture.identity.clone(),
            receipt.content_id.clone(),
            contract.id.clone(),
            contract.buyer_did.clone(),
            "ab".repeat(32)
        )
        .await
        .is_err());
        assert!(!fixture
            .root
            .path()
            .join(STORE)
            .join(format!("lease-{}.json", contract.id))
            .exists());
        let ready_id = fixture.ready(&receipt).await;
        // Preparation, settlement and a GET are not permission to start the clock.
        assert!(open_paid(
            fixture.root.path().into(),
            fixture.identity.clone(),
            receipt.content_id.clone(),
            contract.id.clone(),
            contract.buyer_did.clone(),
            settled.capability.clone()
        )
        .await
        .is_err());
        assert!(paid_window(
            fixture.root.path(),
            &fixture.identity,
            &receipt.content_id,
            &contract.id,
            &contract.buyer_did,
            &settled.capability
        )
        .await
        .unwrap()
        .is_none());
        let window = start_paid(
            fixture.root.path().into(),
            fixture.identity.clone(),
            receipt.content_id.clone(),
            contract.id.clone(),
            contract.buyer_did.clone(),
            settled.capability.clone(),
            ready_id,
        )
        .await
        .unwrap();
        // Lost Start response: a retry replays the durable original window even
        // if its ephemeral readiness identifier no longer exists after restart.
        let replay = start_paid(
            fixture.root.path().into(),
            fixture.identity.clone(),
            receipt.content_id.clone(),
            contract.id.clone(),
            contract.buyer_did.clone(),
            settled.capability.clone(),
            uuid::Uuid::new_v4().to_string(),
        )
        .await
        .unwrap();
        assert_eq!(
            (window.started_at, window.expires_at),
            (replay.started_at, replay.expires_at)
        );
        let opened = open_paid(
            fixture.root.path().into(),
            fixture.identity.clone(),
            receipt.content_id.clone(),
            contract.id.clone(),
            contract.buyer_did.clone(),
            settled.capability.clone(),
        )
        .await
        .unwrap();
        assert_eq!(opened.expires_at - opened.started_at, 60);
        assert_eq!(opened.size_bytes, 24);
        for offset in [0, 8, 23] {
            let mut range = open_paid(
                fixture.root.path().into(),
                fixture.identity.clone(),
                receipt.content_id.clone(),
                contract.id.clone(),
                contract.buyer_did.clone(),
                settled.capability.clone(),
            )
            .await
            .unwrap();
            assert_eq!(
                range
                    .verification
                    .index
                    .read_slice(&mut range.file, offset, 1)
                    .unwrap()
                    .len(),
                1
            );
            assert_eq!(range.started_at, window.started_at);
        }
        assert_eq!(
            crate::rental_chunk_index::scans(&receipt.content_id),
            1,
            "quote preparation and repeated GET/ranges share one original SHA scan"
        );
    }
    #[tokio::test]
    async fn altered_snapshot_or_overflow_never_creates_first_rental() {
        let fixture = Fixture::new().await;
        let receipt = fixture.register(1100).unwrap();
        let contract = fixture.contract(&receipt);
        assert!(open_settled(
            fixture.root.path(),
            &fixture.identity,
            &contract,
            &"ab".repeat(32),
            || Ok(u64::MAX)
        )
        .is_err());
        let lease = fixture
            .root
            .path()
            .join(STORE)
            .join(format!("lease-{}.json", contract.id));
        assert!(!lease.exists());
        let media = fixture
            .root
            .path()
            .join("media-registration")
            .join(&receipt.request_id)
            .join("media");
        std::fs::set_permissions(&media, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(&media, b"changed immutable movie!").unwrap();
        std::fs::set_permissions(&media, std::fs::Permissions::from_mode(0o400)).unwrap();
        assert!(open_settled(
            fixture.root.path(),
            &fixture.identity,
            &contract,
            &"ab".repeat(32),
            || Ok(2000)
        )
        .is_err());
        assert!(!lease.exists());
        // Independently exercise SHA256 failure, not only the inode/ctime gate.
        // This local fixture updates only the unsigned filesystem stamp; the
        // original signed content hash remains unchanged and must still win.
        let mapping = fixture
            .root
            .path()
            .join(STORE)
            .join(format!("{}.json", receipt.request_id));
        let mut record: Registered = read(&mapping).unwrap().unwrap();
        record.stamp = Stamp::from_file(&File::open(&media).unwrap()).unwrap();
        // Model an indistinguishable metadata stamp deterministically: both
        // unsigned cache/mapping stamps match, while signed bytes do not. A
        // positive metadata cache must not authorize an offer or first lease.
        std::fs::write(&mapping, serde_json::to_vec(&record).unwrap()).unwrap();
        let verified = fixture
            .root
            .path()
            .join(STORE)
            .join(format!("verified-{}.json", receipt.request_id));
        std::fs::write(
            &verified,
            serde_json::to_vec(&verification(&record).unwrap()).unwrap(),
        )
        .unwrap();
        assert!(
            registered_terms(fixture.root.path(), &fixture.identity, &receipt.content_id).is_err()
        );
        assert!(open_settled(
            fixture.root.path(),
            &fixture.identity,
            &contract,
            &"ab".repeat(32),
            || Ok(2000)
        )
        .is_err());
        assert!(!lease.exists());
        std::fs::remove_file(
            fixture
                .root
                .path()
                .join(STORE)
                .join(format!("verified-{}.json", receipt.request_id)),
        )
        .unwrap();
        std::fs::write(&mapping, serde_json::to_vec(&record).unwrap()).unwrap();
        let error = open_settled(
            fixture.root.path(),
            &fixture.identity,
            &contract,
            &"ab".repeat(32),
            || Ok(2000),
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("snapshot content changed"));
        assert!(!lease.exists());
    }
    #[tokio::test]
    async fn concurrent_first_opens_share_one_persisted_window() {
        let fixture = Fixture::new().await;
        let receipt = fixture.register(1100).unwrap();
        let contract = fixture.contract(&receipt);
        let threads: Vec<_> = [2000u64, 2000]
            .into_iter()
            .map(|now| {
                let root = fixture.root.path().to_owned();
                let identity = fixture.identity.clone();
                let contract = contract.clone();
                std::thread::spawn(move || {
                    let opened =
                        open_settled(&root, &identity, &contract, &"ab".repeat(32), || Ok(now))
                            .unwrap();
                    (opened.started_at, opened.expires_at)
                })
            })
            .collect();
        let windows: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(windows[0], windows[1]);
        assert_eq!(windows[0].1 - windows[0].0, 60);
    }
    #[tokio::test]
    async fn verification_and_purchase_locks_do_not_hold_other_content_or_mapping_locks() {
        let fixture = Fixture::new().await;
        let receipt = fixture.register(1100).unwrap();
        let verify_lock = keyed(fixture.root.path(), "verify", &receipt.request_id).unwrap();
        let other_content = keyed(
            fixture.root.path(),
            "verify",
            &uuid::Uuid::new_v4().to_string(),
        )
        .unwrap();
        let purchase = keyed(
            fixture.root.path(),
            "lease",
            &uuid::Uuid::new_v4().to_string(),
        )
        .unwrap();
        let directory = held(fixture.root.path(), false).unwrap();
        // All locks remain held at once: a blocked/hash-heavy registration does
        // not lock another video, another purchase, or the metadata directory.
        drop((verify_lock, other_content, purchase, directory));
    }
    #[tokio::test]
    async fn registration_cache_survives_reconstruction_and_missing_cache_rehashes_before_rental() {
        let fixture = Fixture::new().await;
        let receipt = fixture.register(1100).unwrap();
        let contract = fixture.contract(&receipt);
        let cache = fixture
            .root
            .path()
            .join(STORE)
            .join(format!("verified-{}.json", receipt.request_id));
        let original = std::fs::read(&cache).unwrap();
        let record: Registered = read(
            &fixture
                .root
                .path()
                .join(STORE)
                .join(format!("{}.json", receipt.request_id)),
        )
        .unwrap()
        .unwrap();
        let mut file = open_snapshot(fixture.root.path(), &record).unwrap();
        // A cached check does not scan or reposition the verified descriptor.
        file.seek(SeekFrom::Start(3)).unwrap();
        ensure_verified(fixture.root.path(), &record, &mut file).unwrap();
        assert_eq!(file.stream_position().unwrap(), 3);
        std::fs::remove_file(&cache).unwrap();
        let opened = open_settled(
            fixture.root.path(),
            &fixture.identity,
            &contract,
            &"ab".repeat(32),
            || Ok(2000),
        )
        .unwrap();
        assert_eq!(opened.started_at, 2000);
        assert_eq!(std::fs::read(cache).unwrap(), original);
    }
    #[tokio::test]
    async fn mismatched_verification_cache_is_preserved_and_cannot_start_rental() {
        let fixture = Fixture::new().await;
        let receipt = fixture.register(1100).unwrap();
        let contract = fixture.contract(&receipt);
        let path = fixture
            .root
            .path()
            .join(STORE)
            .join(format!("verified-{}.json", receipt.request_id));
        let mut cache: VerifiedSnapshot = read(&path).unwrap().unwrap();
        cache.sha256 = "ff".repeat(32);
        let changed = serde_json::to_vec(&cache).unwrap();
        std::fs::write(&path, &changed).unwrap();
        assert!(open_settled(
            fixture.root.path(),
            &fixture.identity,
            &contract,
            &"ab".repeat(32),
            || Ok(2000)
        )
        .is_err());
        assert_eq!(std::fs::read(path).unwrap(), changed);
        assert!(!fixture
            .root
            .path()
            .join(STORE)
            .join(format!("lease-{}.json", contract.id))
            .exists());
    }
    #[tokio::test]
    async fn signed_index_preparation_is_lease_free_and_unsigned_cache_cannot_change_it() {
        let fixture = Fixture::new().await;
        let receipt = fixture.register(1100).unwrap();
        assert!(
            registered_terms(fixture.root.path(), &fixture.identity, &receipt.content_id).is_err()
        );
        let ready_id = fixture.ready(&receipt).await;
        let record =
            metadata_record(fixture.root.path(), &fixture.identity, &receipt.content_id).unwrap();
        let index_path = fixture
            .root
            .path()
            .join(STORE)
            .join(format!("chunks-{}.bin", receipt.request_id));
        let index = crate::rental_chunk_index::Index::load(
            &index_path,
            &chunk_binding(&record).unwrap(),
            &fixture.identity,
        )
        .unwrap()
        .unwrap();
        assert_eq!(index.binding.full_sha256, receipt.sha256);
        let cache = fixture
            .root
            .path()
            .join(STORE)
            .join(format!("verified-{}.json", receipt.request_id));
        std::fs::write(cache, b"untrusted corrupt old metadata").unwrap();
        assert_eq!(
            registered_terms(fixture.root.path(), &fixture.identity, &receipt.content_id)
                .unwrap()
                .0,
            receipt
        );
        assert_eq!(fixture.ready(&receipt).await, ready_id);
        assert!(std::fs::read_dir(fixture.root.path().join(STORE))
            .unwrap()
            .all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("lease-")));
        let mut bytes = std::fs::read(&index_path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(&index_path, bytes).unwrap();
        assert!(crate::rental_chunk_index::Index::load(
            &index_path,
            &chunk_binding(&record).unwrap(),
            &fixture.identity
        )
        .is_err());
        crate::rental_readiness::shared()
            .forget_for_restart(&readiness_key(fixture.root.path(), &record).unwrap());
        let replacement = fixture.ready(&receipt).await;
        assert_ne!(replacement, ready_id);
        assert_eq!(crate::rental_chunk_index::scans(&receipt.content_id), 2);
        assert!(crate::rental_chunk_index::Index::load(
            &index_path,
            &chunk_binding(&record).unwrap(),
            &fixture.identity
        )
        .unwrap()
        .is_some());
        assert!(std::fs::read_dir(fixture.root.path().join(STORE))
            .unwrap()
            .all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("lease-")));
    }
}
