//! Retained-container updates. This is runtime recovery, never database rollback.
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    future::Future,
    io::Write,
    os::fd::AsRawFd,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Observed {
    pub id: String,
    pub name: String,
    pub image: String,
    pub running: bool,
    pub config_sha256: String,
    #[serde(default)]
    pub launch_config_sha256_v2: Option<String>,
    /// False for auto-remove, external supervision, pods, paused/unknown states.
    pub retainable: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Target {
    pub name: String,
    pub reference: String,
    pub image: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Member {
    original: Observed,
    target: Target,
    backup: String,
    replacement_name: String,
    replacement_id: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
enum Phase {
    Prepared,
    Replacing,
    Verified,
    Committed,
    Restored,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    schema: u8,
    operation: String,
    package: String,
    phase: Phase,
    members: Vec<Member>,
}

/// An adapter must address destructive commands by immutable ID. `create` must
/// not start the new member, including when the original was stopped.
pub(crate) trait Runtime: Sync {
    fn inspect(&self, id_or_name: &str) -> impl Future<Output = Result<Option<Observed>>> + Send;
    fn stop(&self, id: &str) -> impl Future<Output = Result<()>> + Send;
    fn start(&self, id: &str) -> impl Future<Output = Result<()>> + Send;
    fn rename(&self, id: &str, name: &str) -> impl Future<Output = Result<()>> + Send;
    fn create(
        &self,
        original: &str,
        name: &str,
        target: &str,
    ) -> impl Future<Output = Result<String>> + Send;
    fn remove(&self, id: &str) -> impl Future<Output = Result<()>> + Send;
    fn healthy(&self, id: &str) -> impl Future<Output = Result<bool>> + Send;
}

fn open_lifecycle_file(data: &Path) -> Result<(std::fs::File, PathBuf)> {
    let root = data.join("update-transactions");
    match std::fs::DirBuilder::new().mode(0o700).create(&root) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    anyhow::ensure!(
        !std::fs::symlink_metadata(&root)?.file_type().is_symlink(),
        "Update journal directory is a symlink"
    );
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(root.join("lock"))?;
    Ok((file, root))
}

/// Cooperative read lease: allows simultaneous source readers but excludes
/// lifecycle writers, including supervised updates in another process. It does
/// not grant journal mutation methods and cannot constrain host administrators.
pub(crate) fn read_lease(data: &Path) -> Result<std::fs::File> {
    try_read_lease(data)?.ok_or_else(|| anyhow::anyhow!(BUSY))
}

/// Probe without waiting. Callers that need a bounded wait must release any
/// per-app lock before retrying, so a lifecycle writer cannot deadlock behind
/// a reader that is itself waiting for the writer's global lock.
pub(crate) fn try_read_lease(data: &Path) -> Result<Option<std::fs::File>> {
    let (file, _) = open_lifecycle_file(data)?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } == 0 {
        return Ok(Some(file));
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == std::io::ErrorKind::WouldBlock {
        Ok(None)
    } else {
        Err(error.into())
    }
}

const BUSY: &str = "An app lifecycle operation is active; retry when it completes";
/// How long start/stop/restart wait for the lock while holding the RPC open
/// before handing the wait to their background task.
/// Must stay well under the UI's 15s RPC timeout.
pub(crate) const USER_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
/// Install, update and uninstall take the lock inside their background task,
/// after the RPC has already answered, so they can outwait a long holder: the
/// first reconcile pass after a restart, or a health-monitor restart (≤120s).
pub(crate) const BACKGROUND_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(300);

/// User commands currently waiting for each data dir's lifecycle lock. The
/// reconcile pass holds the lock for its whole walk (tens of seconds on a
/// small node), so it checks this between apps and yields early.
static WAITING: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

pub(crate) struct Waiting(PathBuf);
impl Waiting {
    pub(crate) fn register(data: &Path) -> Self {
        WAITING.lock().unwrap().push(data.to_path_buf());
        Self(data.to_path_buf())
    }
}
impl Drop for Waiting {
    fn drop(&mut self) {
        let mut waiting = WAITING.lock().unwrap();
        if let Some(i) = waiting.iter().position(|d| *d == self.0) {
            waiting.swap_remove(i);
        }
    }
}

#[cfg(test)]
pub(crate) fn register_waiting_for_test(data: &Path) -> impl Drop {
    Waiting::register(data)
}

/// Whether a user command is waiting for `data`'s lifecycle lock.
pub(crate) fn command_waiting(data: &Path) -> bool {
    WAITING.lock().unwrap().iter().any(|d| d == data)
}

pub(crate) struct Guard {
    _file: std::fs::File,
    root: PathBuf,
}
impl Guard {
    pub(crate) fn clone_lifecycle_lock(&self) -> Result<std::fs::File> {
        Ok(self._file.try_clone()?)
    }
    pub(crate) fn directory(&self) -> &Path {
        &self.root
    }
    pub(crate) fn acquire(data: &Path) -> Result<Self> {
        Self::try_acquire(data)?.ok_or_else(|| anyhow::anyhow!(BUSY))
    }
    /// For user-initiated commands: background passes (reconcile, health
    /// recovery) hold the lock briefly and often, so wait out a short hold
    /// instead of refusing the click outright.
    pub(crate) async fn acquire_waiting(data: &Path, wait: std::time::Duration) -> Result<Self> {
        Self::acquire_within(data, wait)
            .await?
            .ok_or_else(|| anyhow::anyhow!(BUSY))
    }
    /// Like `acquire_waiting`, but `Ok(None)` when the wait runs out.
    pub(crate) async fn acquire_within(
        data: &Path,
        wait: std::time::Duration,
    ) -> Result<Option<Self>> {
        if let Some(guard) = Self::try_acquire(data)? {
            return Ok(Some(guard));
        }
        // Registered while we wait, so a reconcile pass can yield to us.
        let _waiting = Waiting::register(data);
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            if let Some(guard) = Self::try_acquire(data)? {
                return Ok(Some(guard));
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(None);
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }
    fn try_acquire(data: &Path) -> Result<Option<Self>> {
        let (file, root) = open_lifecycle_file(data)?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::WouldBlock {
                return Ok(None);
            }
            return Err(err.into());
        }
        Ok(Some(Self { _file: file, root }))
    }
    fn path(&self, operation: &str) -> Result<PathBuf> {
        anyhow::ensure!(
            uuid::Uuid::parse_str(operation)?.to_string() == operation,
            "Invalid update operation"
        );
        Ok(self.root.join(format!("{operation}.json")))
    }
    fn save(&self, record: &Record) -> Result<()> {
        record.validate()?;
        let target = self.path(&record.operation)?;
        let temp = self.root.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
        let bytes = serde_json::to_vec(record)?;
        anyhow::ensure!(bytes.len() <= 1024 * 1024, "Update journal too large");
        // No await/detached writer after the ownership lock can be released.
        let result = (|| -> Result<()> {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            std::fs::rename(&temp, &target)?;
            std::fs::File::open(&self.root)?.sync_all()?;
            std::fs::File::open(self.root.parent().unwrap())?.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(temp);
        }
        result
    }
    fn records(&self) -> Result<Vec<Record>> {
        let mut records = Vec::new();
        for entry in std::fs::read_dir(&self.root)? {
            let entry = entry?;
            if entry.path().extension().and_then(|v| v.to_str()) != Some("json") {
                continue;
            }
            anyhow::ensure!(records.len() < 256, "Too many retained update journals");
            let meta = entry.metadata()?;
            anyhow::ensure!(
                entry.file_type()?.is_file() && meta.len() <= 1024 * 1024,
                "Invalid update journal file"
            );
            let record: Record = serde_json::from_slice(&std::fs::read(entry.path())?)?;
            record.validate()?;
            anyhow::ensure!(
                self.path(&record.operation)? == entry.path(),
                "Update journal name changed"
            );
            records.push(record);
        }
        Ok(records)
    }
    pub(crate) fn hold(&self, name: &str, operation: &str) -> Result<()> {
        anyhow::ensure!(name_ok(name), "Invalid held container name");
        uuid::Uuid::parse_str(operation)?;
        let directory = self.root.join("holds");
        match std::fs::DirBuilder::new().mode(0o700).create(&directory) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let temporary = directory.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(operation.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(temporary, directory.join(name))?;
        std::fs::File::open(&directory)?.sync_all()?;
        std::fs::File::open(&self.root)?.sync_all()?;
        Ok(())
    }
    pub(crate) fn release_hold(&self, name: &str, operation: &str) -> Result<()> {
        anyhow::ensure!(name_ok(name), "Invalid held container name");
        let path = self.root.join("holds").join(name);
        match std::fs::read_to_string(&path) {
            Ok(owner) if owner == operation => {
                std::fs::remove_file(&path)?;
                std::fs::File::open(path.parent().unwrap())?.sync_all()?;
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }
    pub(crate) fn held_names(&self) -> Result<HashSet<String>> {
        let directory = self.root.join("holds");
        let mut held = HashSet::new();
        let entries = match std::fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(held),
            Err(e) => return Err(e.into()),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("Invalid recovery hold name"))?;
            if name.starts_with('.') {
                continue;
            }
            anyhow::ensure!(
                name_ok(&name) && entry.file_type()?.is_file() && entry.metadata()?.len() == 36,
                "Damaged recovery hold"
            );
            uuid::Uuid::parse_str(&std::fs::read_to_string(entry.path())?)?;
            held.insert(name);
        }
        Ok(held)
    }
    pub(crate) fn require_unheld(&self, names: &[String]) -> Result<()> {
        let held = self.held_names()?;
        anyhow::ensure!(!names.iter().any(|name|held.contains(name)),
            "Original app runtime is retained after rollback; retry its update before changing lifecycle");
        Ok(())
    }
    pub(crate) fn require_clear(&self) -> Result<()> {
        super::supervised_update::require_clear(self)?;
        anyhow::ensure!(
            self.records()?
                .iter()
                .all(|r| matches!(r.phase, Phase::Committed | Phase::Restored)),
            "An interrupted app update needs recovery before another lifecycle action"
        );
        Ok(())
    }
}
fn name_ok(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}
fn id_ok(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}
impl Record {
    fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            self.schema == 1
                && name_ok(&self.package)
                && !self.members.is_empty()
                && self.members.len() <= 32,
            "Invalid update journal"
        );
        let operation = uuid::Uuid::parse_str(&self.operation)?;
        anyhow::ensure!(
            operation.to_string() == self.operation,
            "Invalid update UUID"
        );
        let mut names = HashSet::new();
        let mut ids = HashSet::new();
        for (i, m) in self.members.iter().enumerate() {
            anyhow::ensure!(
                name_ok(&m.original.name)
                    && m.target.name == m.original.name
                    && id_ok(&m.original.id)
                    && id_ok(&m.original.config_sha256)
                    && ids.insert(&m.original.id)
                    && names.insert(&m.original.name)
                    && m.original.retainable
                    && m.backup == format!("archy-update-{}-{i}-old", operation.simple())
                    && m.replacement_name == format!("archy-update-{}-{i}-new", operation.simple())
                    && m.replacement_id.as_deref().is_none_or(id_ok),
                "Invalid retained update member"
            );
        }
        Ok(())
    }
}
async fn exact(runtime: &impl Runtime, id: &str) -> Result<Observed> {
    let found = runtime
        .inspect(id)
        .await?
        .context("Retained container is missing; runtime recovery unresolved")?;
    anyhow::ensure!(
        found.id == id,
        "Container identity changed; recovery unresolved"
    );
    Ok(found)
}

/// All original inventory is proven before the first stop/rename. Unsupported
/// runtimes stay untouched. The caller has already prepared every target image.
pub(crate) async fn execute(
    guard: &Guard,
    package: &str,
    targets: &[Target],
    runtime: &impl Runtime,
) -> Result<()> {
    guard.require_clear()?;
    anyhow::ensure!(
        !targets.is_empty() && targets.len() <= 32,
        "Invalid update members"
    );
    let operation = uuid::Uuid::new_v4();
    let mut members = Vec::new();
    for (i, target) in targets.iter().enumerate() {
        let original = runtime
            .inspect(&target.name)
            .await?
            .context("Original update member is missing")?;
        anyhow::ensure!(
            original.retainable,
            "{} cannot retain its original runtime safely; no containers changed",
            target.name
        );
        members.push(Member {
            original,
            target: target.clone(),
            backup: format!("archy-update-{}-{i}-old", operation.simple()),
            replacement_name: format!("archy-update-{}-{i}-new", operation.simple()),
            replacement_id: None,
        });
    }
    let mut record = Record {
        schema: 1,
        operation: operation.to_string(),
        package: package.into(),
        phase: Phase::Prepared,
        members,
    };
    guard.save(&record)?;
    for member in &record.members {
        guard.hold(&member.original.name, &record.operation)?;
    }
    match replace(&guard,&mut record,runtime).await {
        Ok(())=>Ok(()),
        Err(error)=>match restore(&guard,&mut record,runtime).await {
            Ok(())=>Err(error.context("Update failed; original runtime states restored (persistent data was not rolled back)")),
            Err(recovery)=>Err(error.context(format!("Update failed; runtime recovery remains unresolved: {recovery:#}"))),
        }
    }
}
async fn replace(guard: &Guard, record: &mut Record, runtime: &impl Runtime) -> Result<()> {
    for member in record.members.iter().rev() {
        let current = exact(runtime, &member.original.id).await?;
        anyhow::ensure!(
            current.name == member.original.name
                && current.image == member.original.image
                && current.config_sha256 == member.original.config_sha256
                && current.retainable,
            "Original changed before update"
        );
        if current.running {
            runtime.stop(&current.id).await?;
        }
        anyhow::ensure!(
            !exact(runtime, &current.id).await?.running,
            "Original did not stop"
        );
    }
    record.phase = Phase::Replacing;
    guard.save(record)?;
    for index in 0..record.members.len() {
        let member = &record.members[index];
        anyhow::ensure!(
            runtime.inspect(&member.backup).await?.is_none()
                && runtime.inspect(&member.replacement_name).await?.is_none(),
            "Update backup name collision"
        );
        runtime.rename(&member.original.id, &member.backup).await?;
        let id = runtime
            .create(
                &member.original.id,
                &member.replacement_name,
                &member.target.reference,
            )
            .await?;
        anyhow::ensure!(id_ok(&id), "Invalid replacement identity");
        record.members[index].replacement_id = Some(id.clone());
        guard.save(record)?;
        let member = &record.members[index];
        let created = exact(runtime, &id).await?;
        anyhow::ensure!(
            created.name == member.replacement_name
                && !created.running
                && created.image == member.target.image
                && created.config_sha256 == member.original.config_sha256,
            "Replacement configuration/state mismatch"
        );
        runtime.rename(&id, &member.original.name).await?;
    }
    for member in &record.members {
        let id = member
            .replacement_id
            .as_deref()
            .context("Missing replacement")?;
        if member.original.running {
            runtime.start(id).await?;
        }
        let observed = exact(runtime, id).await?;
        anyhow::ensure!(
            observed.running == member.original.running && observed.image == member.target.image,
            "Replacement state mismatch"
        );
        if member.original.running {
            anyhow::ensure!(
                runtime.healthy(id).await?,
                "Updated member failed health verification"
            );
        }
    }
    record.phase = Phase::Verified;
    guard.save(record)?;
    // Original backups are retained. Committing does not remove volumes or
    // silently discard the only recoverable original after a schema migration.
    record.phase = Phase::Committed;
    guard.save(record)?;
    for member in &record.members {
        guard.release_hold(&member.original.name, &record.operation)?;
    }
    Ok(())
}
async fn restore(guard: &Guard, record: &mut Record, runtime: &impl Runtime) -> Result<()> {
    // Preflight every original before mutating any replacement. Never infer
    // ownership of a new container from a reused public name.
    for member in &record.members {
        let original = exact(runtime, &member.original.id).await?;
        anyhow::ensure!(
            original.image == member.original.image
                && original.config_sha256 == member.original.config_sha256
                && (original.name == member.original.name || original.name == member.backup),
            "Original rollback identity/config changed"
        );
        if member.replacement_id.is_none() {
            anyhow::ensure!(
                runtime.inspect(&member.replacement_name).await?.is_none(),
                "Unacknowledged replacement exists; preserve it for explicit recovery"
            );
        }
        if let Some(current) = runtime.inspect(&member.original.name).await? {
            anyhow::ensure!(
                current.id == member.original.id
                    || Some(&current.id) == member.replacement_id.as_ref(),
                "Foreign container occupies original name"
            );
        }
    }
    for member in record.members.iter().rev() {
        if let Some(id) = &member.replacement_id {
            if let Some(current) = runtime.inspect(id).await? {
                anyhow::ensure!(
                    current.id == *id && current.image == member.target.image,
                    "Replacement identity changed"
                );
                if current.running {
                    runtime.stop(id).await?;
                }
                runtime.remove(id).await?;
            }
        }
    }
    for member in &record.members {
        let current = exact(runtime, &member.original.id).await?;
        if current.name != member.original.name {
            runtime.rename(&current.id, &member.original.name).await?;
        }
        if member.original.running && !current.running {
            runtime.start(&current.id).await?;
        } else if !member.original.running && current.running {
            runtime.stop(&current.id).await?;
        }
        let observed = exact(runtime, &current.id).await?;
        anyhow::ensure!(
            observed.name == member.original.name
                && observed.image == member.original.image
                && observed.running == member.original.running,
            "Original state was not restored"
        );
    }
    for member in &record.members {
        guard.hold(&member.original.name, &record.operation)?;
    }
    record.phase = Phase::Restored;
    guard.save(record)?;
    Ok(())
}
/// Called before ordinary reconciliation. An unresolved recovery must prevent
/// reconciliation from guessing a replacement or starting stopped originals.
pub(crate) async fn recover(data: &Path, runtime: &impl Runtime) -> Result<Guard> {
    let guard = Guard::acquire(data)?;
    for mut record in guard.records()? {
        if !matches!(record.phase, Phase::Committed | Phase::Restored) {
            restore(&guard, &mut record, runtime).await?;
        } else if record.phase == Phase::Committed {
            for member in &record.members {
                guard.release_hold(&member.original.name, &record.operation)?;
            }
        }
    }
    super::supervised_runtime::recover_before_reconcile(data, &guard).await?;
    Ok(guard)
}

pub(crate) fn is_held(data: &Path, name: &str) -> Result<bool> {
    anyhow::ensure!(name_ok(name), "Invalid recovery name");
    let path = data.join("update-transactions/holds").join(name);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) => {
            anyhow::ensure!(
                meta.is_file() && meta.len() == 36,
                "Damaged update recovery hold"
            );
            uuid::Uuid::parse_str(&std::fs::read_to_string(path)?)?;
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(crate) struct Podman;
impl Podman {
    async fn output(args: &[&str]) -> Result<std::process::Output> {
        tokio::time::timeout(
            std::time::Duration::from_secs(120),
            tokio::process::Command::new("podman")
                .args(args)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .context("Container operation timed out; inspect original operation before retry")?
        .context("Container runtime unavailable")
    }
    async fn command(args: &[&str]) -> Result<String> {
        let output = Self::output(args).await?;
        anyhow::ensure!(
            output.status.success(),
            "Container runtime rejected {} (exit {:?})",
            args.first().unwrap_or(&"operation"),
            output.status.code()
        );
        Ok(std::str::from_utf8(&output.stdout)?.trim().to_string())
    }
    pub(crate) async fn targets(
        images: &[(String, String)],
        require_clone: bool,
    ) -> Result<Vec<Target>> {
        // Confirm clone support before any stop. Never silently switch to a
        // latest-catalog install if this runtime cannot create without running.
        if require_clone {
            Self::command(&["container", "clone", "--help"]).await?;
        }
        let mut targets = Vec::new();
        for (name, reference) in images {
            let raw = Self::command(&["image", "inspect", reference]).await?;
            let rows: Vec<serde_json::Value> = serde_json::from_str(&raw)?;
            let image = rows
                .first()
                .and_then(|v| v.get("Id").or_else(|| v.get("ID")))
                .and_then(|v| v.as_str())
                .context("Prepared image identity unavailable")?;
            targets.push(Target {
                name: name.clone(),
                reference: reference.clone(),
                image: image.strip_prefix("sha256:").unwrap_or(image).into(),
            });
        }
        Ok(targets)
    }
}
impl Runtime for Podman {
    async fn inspect(&self, value: &str) -> Result<Option<Observed>> {
        let exists = Self::output(&["container", "exists", value]).await?;
        match exists.status.code() {
            Some(0) => {}
            Some(1) => return Ok(None),
            _ => anyhow::bail!("Container inventory unavailable"),
        }
        let raw = Self::command(&["inspect", value]).await?;
        let rows: Vec<serde_json::Value> = serde_json::from_str(&raw)?;
        let row = rows.first().context("Empty container inspection")?;
        let string = |key: &str| {
            row.get(key)
                .and_then(|v| v.as_str())
                .context("Incomplete container identity")
        };
        let state = row
            .pointer("/State/Status")
            .and_then(|v| v.as_str())
            .context("Missing runtime state")?;
        let labels = row.pointer("/Config/Labels");
        let supervised = labels.and_then(|v| v.get("PODMAN_SYSTEMD_UNIT")).is_some()
            || labels
                .and_then(|v| v.get("io.containers.systemd.unit"))
                .is_some();
        let supervised = supervised
            || row
                .pointer("/Config/Env")
                .and_then(|v| v.as_array())
                .is_some_and(|env| {
                    env.iter().any(|v| {
                        v.as_str()
                            .is_some_and(|v| v.starts_with("PODMAN_SYSTEMD_UNIT="))
                    })
                });
        let restart = row
            .pointer("/HostConfig/RestartPolicy/Name")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let retainable = row
            .pointer("/HostConfig/AutoRemove")
            .and_then(|v| v.as_bool())
            == Some(false)
            && !supervised
            && matches!(restart, "" | "no")
            && row
                .get("Pod")
                .and_then(|v| v.as_str())
                .is_none_or(str::is_empty)
            && row
                .get("Dependencies")
                .and_then(|v| v.as_array())
                .is_none_or(Vec::is_empty)
            && matches!(state, "running" | "stopped" | "exited" | "created");
        let config = serde_json::json!({
            "mounts":row.get("Mounts"),"env":row.pointer("/Config/Env"),
            "command":row.pointer("/Config/Cmd"),"entrypoint":row.pointer("/Config/Entrypoint"),
            "user":row.pointer("/Config/User"),"directory":row.pointer("/Config/WorkingDir"),
            "ports":row.pointer("/HostConfig/PortBindings"),"network":row.pointer("/HostConfig/NetworkMode"),
            "privileged":row.pointer("/HostConfig/Privileged"),"devices":row.pointer("/HostConfig/Devices"),
            "security":row.pointer("/HostConfig/SecurityOpt"),"cap_add":row.pointer("/HostConfig/CapAdd"),"cap_drop":row.pointer("/HostConfig/CapDrop")
        });
        use sha2::Digest;
        Ok(Some(Observed {
            id: string("Id")?.into(),
            name: string("Name")?.trim_start_matches('/').into(),
            image: string("Image")?
                .strip_prefix("sha256:")
                .unwrap_or(string("Image")?)
                .into(),
            running: state == "running",
            retainable,
            config_sha256: hex::encode(sha2::Sha256::digest(serde_json::to_vec(&config)?)),
            launch_config_sha256_v2: launch_fingerprint_v2(row, &config).ok(),
        }))
    }
    async fn stop(&self, id: &str) -> Result<()> {
        let original = exact(self, id).await?;
        let grace = archipelago_container::runtime::stop_grace_secs_for(&original.name);
        let timeout = grace.to_string();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(grace + 30),
            tokio::process::Command::new("podman")
                .args(["stop", "--time", &timeout, id])
                .kill_on_drop(true)
                .output(),
        )
        .await
        .context("Graceful stop is unresolved; original runtime retained")??;
        anyhow::ensure!(result.status.success(), "Graceful container stop failed");
        Ok(())
    }
    async fn start(&self, id: &str) -> Result<()> {
        Self::command(&["start", id]).await?;
        Ok(())
    }
    async fn rename(&self, id: &str, name: &str) -> Result<()> {
        Self::command(&["rename", id, name]).await?;
        Ok(())
    }
    async fn create(&self, id: &str, name: &str, target: &str) -> Result<String> {
        Self::command(&["container", "clone", id, name, target]).await
    }
    async fn remove(&self, id: &str) -> Result<()> {
        Self::command(&["rm", id]).await?;
        Ok(())
    }
    async fn healthy(&self, id: &str) -> Result<bool> {
        wait_for_container_health(|| async {
            let raw = Self::command(&["inspect", id]).await?;
            let rows: Vec<serde_json::Value> = serde_json::from_str(&raw)?;
            rows.into_iter().next().context("Missing updated container")
        })
        .await
    }
}

// A healthcheck may not run until its interval elapses. The former 30 samples
// could reject a service immediately before its first successful scheduled check.
const HEALTH_MAX_WAIT: std::time::Duration = std::time::Duration::from_secs(300);
const HEALTH_POLL: std::time::Duration = std::time::Duration::from_secs(1);

fn health_wait_budget(row: &serde_json::Value) -> std::time::Duration {
    let config = row.pointer("/Config/Healthcheck");
    let positive = |field: &str, default: u64| {
        config
            .and_then(|v| v.get(field))
            .and_then(|v| v.as_u64())
            .filter(|v| *v > 0)
            .unwrap_or(default) as u128
    };
    // Zero/missing interval and timeout use conservative 30-second defaults;
    // zero/missing retries uses three. Never let malformed/huge metadata extend
    // the global ceiling, and never extend the deadline on subsequent polls.
    let interval = positive("Interval", 30_000_000_000);
    let timeout = positive("Timeout", 30_000_000_000);
    let retries = positive("Retries", 3);
    let start = config
        .and_then(|v| v.get("StartPeriod"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u128;
    let nanos = start
        .saturating_add(retries.saturating_mul(interval.saturating_add(timeout)))
        .saturating_add(HEALTH_POLL.as_nanos())
        .clamp(30_000_000_000, HEALTH_MAX_WAIT.as_nanos());
    std::time::Duration::from_nanos(nanos as u64)
}

fn container_health(row: &serde_json::Value) -> Option<bool> {
    if row.pointer("/State/Status").and_then(|v| v.as_str()) != Some("running") {
        return Some(false);
    }
    match row.pointer("/State/Health/Status").and_then(|v| v.as_str()) {
        Some("healthy") => Some(true),
        Some("unhealthy") => Some(false),
        None | Some("") => {
            let configured = match row.pointer("/Config/Healthcheck") {
                None | Some(serde_json::Value::Null) => false,
                Some(config) => match config.get("Test").and_then(|v| v.as_array()) {
                    Some(test) => {
                        !test.is_empty() && test.first().and_then(|v| v.as_str()) != Some("NONE")
                    }
                    None => true, // malformed/incomplete check config is not proof of no check
                },
            };
            if configured {
                None
            } else {
                Some(true)
            }
        }
        _ => None,
    }
}

async fn wait_for_container_health<F, Fut>(mut inspect: F) -> Result<bool>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<serde_json::Value>>,
{
    let started = tokio::time::Instant::now();
    let mut row = match tokio::time::timeout_at(started + HEALTH_MAX_WAIT, inspect()).await {
        Ok(result) => result?,
        Err(_) => return Ok(false),
    };
    let deadline = started + health_wait_budget(&row);
    loop {
        if tokio::time::Instant::now() > deadline {
            return Ok(false);
        }
        if let Some(healthy) = container_health(&row) {
            return Ok(healthy);
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Ok(false);
        }
        tokio::time::sleep_until((now + HEALTH_POLL).min(deadline)).await;
        row = match tokio::time::timeout_at(deadline, inspect()).await {
            Ok(result) => result?,
            Err(_) => return Ok(false),
        };
    }
}

/// Domain-separated launch identity for fresh supervised recovery records.
/// Keep the raw legacy digest unchanged: old records cannot be promoted using
/// information that was never persisted with their original capture.
fn launch_fingerprint_v2(row: &serde_json::Value, config: &serde_json::Value) -> Result<String> {
    use sha2::Digest;
    let id = row
        .get("Id")
        .and_then(|v| v.as_str())
        .context("Missing container ID")?;
    anyhow::ensure!(
        id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid container ID"
    );
    let hostname = row
        .pointer("/Config/Hostname")
        .and_then(|v| v.as_str())
        .context("Missing launch hostname")?;
    let generated = hostname == &id[..12];
    let entries = row
        .pointer("/Config/Env")
        .and_then(|v| v.as_array())
        .context("Missing launch environment")?;
    let mut env = std::collections::BTreeMap::<String, serde_json::Value>::new();
    for entry in entries {
        let entry = entry.as_str().context("Invalid launch environment entry")?;
        let (key, value) = entry
            .split_once('=')
            .context("Missing launch environment value")?;
        anyhow::ensure!(
            !key.is_empty() && !key.contains('\0') && !value.contains('\0'),
            "Invalid launch environment key/value"
        );
        let value = if key == "HOSTNAME" && generated && value == hostname {
            serde_json::json!({"generated_container_hostname":true})
        } else {
            serde_json::Value::String(value.into())
        };
        anyhow::ensure!(
            env.insert(key.into(), value).is_none(),
            "Duplicate launch environment key"
        );
    }
    let mut normalized = config.as_object().context("Invalid launch config")?.clone();
    normalized.insert("env".into(), serde_json::to_value(env)?);
    normalized.insert(
        "hostname".into(),
        if generated {
            serde_json::json!({"generated_container_hostname":true})
        } else {
            serde_json::Value::String(hostname.into())
        },
    );
    normalized.insert("fingerprint_version".into(), serde_json::json!(2));
    Ok(hex::encode(sha2::Sha256::digest(serde_json::to_vec(
        &normalized,
    )?)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Mutex,
    };
    #[test]
    fn source_read_leases_share_admission_but_exclude_lifecycle_writers() {
        let root = tempfile::tempdir().unwrap();
        let first = read_lease(root.path()).unwrap();
        let second = read_lease(root.path()).unwrap();
        assert!(Guard::acquire(root.path()).is_err());
        drop(first);
        assert!(Guard::acquire(root.path()).is_err());
        drop(second);
        let writer = Guard::acquire(root.path()).unwrap();
        assert!(read_lease(root.path()).is_err());
        drop(writer);
        assert!(read_lease(root.path()).is_ok());
    }

    fn launch_fixture(id: &str) -> (serde_json::Value, serde_json::Value) {
        let row = serde_json::json!({"Id":id,"Config":{"Hostname":&id[..12],"Env":[format!("HOSTNAME={}",&id[..12]),"A=one","B=two=three"]}});
        let config = serde_json::json!({"env":row["Config"]["Env"],"mounts":[{"Source":"/original","Destination":"/data","RW":true}],"command":["node","dist/main"],"entrypoint":["entry.sh"],"user":"1000","network":"indeehub"});
        (row, config)
    }
    #[test]
    fn launch_v2_normalizes_only_generated_hostname_and_unique_environment_order() {
        let (a, config) = launch_fixture(&"a".repeat(64));
        let (mut b, _) = launch_fixture(&"b".repeat(64));
        b["Config"]["Env"].as_array_mut().unwrap().reverse();
        assert_eq!(
            launch_fingerprint_v2(&a, &config).unwrap(),
            launch_fingerprint_v2(&b, &config).unwrap()
        );
        let expected = launch_fingerprint_v2(&a, &config).unwrap();
        for changed in [
            serde_json::json!(["HOSTNAME=operator-host", "A=one", "B=two=three"]),
            serde_json::json!([
                format!("HOSTNAME={}", "a".repeat(12)),
                "A=changed",
                "B=two=three"
            ]),
            serde_json::json!(["A=one", "B=two=three"]),
        ] {
            let mut row = a.clone();
            row["Config"]["Env"] = changed;
            assert_ne!(expected, launch_fingerprint_v2(&row, &config).unwrap());
        }
        let mut custom = a.clone();
        custom["Config"]["Hostname"] = serde_json::json!("operator-host");
        assert_ne!(expected, launch_fingerprint_v2(&custom, &config).unwrap());
    }
    #[test]
    fn launch_v2_rejects_ambiguous_environment_and_preserves_command_and_mount_semantics() {
        let (row, config) = launch_fixture(&"a".repeat(64));
        for env in [
            serde_json::Value::Null,
            serde_json::json!(["A=one", "A=one"]),
            serde_json::json!(["NO_VALUE"]),
            serde_json::json!(["=empty-key"]),
            serde_json::json!([42]),
        ] {
            let mut bad = row.clone();
            bad["Config"]["Env"] = env;
            assert!(launch_fingerprint_v2(&bad, &config).is_err());
        }
        let expected = launch_fingerprint_v2(&row, &config).unwrap();
        for (key, value) in [
            ("command", serde_json::json!(["dist/main", "node"])),
            ("entrypoint", serde_json::json!(["other.sh"])),
            (
                "mounts",
                serde_json::json!([{"Source":"/other","Destination":"/data","RW":true}]),
            ),
            ("user", serde_json::json!("0")),
            ("network", serde_json::json!("other")),
        ] {
            let mut changed = config.clone();
            changed[key] = value;
            assert_ne!(expected, launch_fingerprint_v2(&row, &changed).unwrap());
        }
    }
    struct Mock {
        rows: Mutex<Vec<Observed>>,
        calls: Mutex<Vec<String>>,
        fail_at: AtomicUsize,
        sequence: AtomicUsize,
        lost_create: AtomicBool,
        fail_health: AtomicBool,
    }
    impl Mock {
        fn new() -> Self {
            Self {
                rows: Mutex::new(vec![
                    Observed {
                        id: format!("{:064x}", 1),
                        name: "db".into(),
                        image: "old-db".into(),
                        running: true,
                        retainable: true,
                        config_sha256: "a".repeat(64),
                        launch_config_sha256_v2: None,
                    },
                    Observed {
                        id: format!("{:064x}", 2),
                        name: "web".into(),
                        image: "old-web".into(),
                        running: false,
                        retainable: true,
                        config_sha256: "b".repeat(64),
                        launch_config_sha256_v2: None,
                    },
                ]),
                calls: Default::default(),
                fail_at: AtomicUsize::new(0),
                sequence: AtomicUsize::new(0),
                lost_create: AtomicBool::new(false),
                fail_health: AtomicBool::new(false),
            }
        }
        fn event(&self, action: String) -> Result<()> {
            self.calls.lock().unwrap().push(action);
            let step = self.sequence.fetch_add(1, Ordering::SeqCst) + 1;
            anyhow::ensure!(
                step != self.fail_at.load(Ordering::SeqCst),
                "Injected lifecycle failure"
            );
            Ok(())
        }
        fn targets() -> Vec<Target> {
            vec![
                Target {
                    name: "db".into(),
                    reference: "new-db".into(),
                    image: "new-db".into(),
                },
                Target {
                    name: "web".into(),
                    reference: "new-web".into(),
                    image: "new-web".into(),
                },
            ]
        }
        fn originals_restored(&self) {
            let rows = self.rows.lock().unwrap();
            assert_eq!(rows.len(), 2);
            for (i, name, running) in [(1, "db", true), (2, "web", false)] {
                let row = rows.iter().find(|r| r.id == format!("{i:064x}")).unwrap();
                assert_eq!(row.name, name);
                assert_eq!(row.running, running);
                assert_eq!(row.image, format!("old-{name}"));
            }
        }
    }
    impl Runtime for Mock {
        async fn inspect(&self, value: &str) -> Result<Option<Observed>> {
            Ok(self
                .rows
                .lock()
                .unwrap()
                .iter()
                .find(|r| r.id == value || r.name == value)
                .cloned())
        }
        async fn stop(&self, id: &str) -> Result<()> {
            self.event(format!("stop:{id}"))?;
            self.rows
                .lock()
                .unwrap()
                .iter_mut()
                .find(|r| r.id == id)
                .unwrap()
                .running = false;
            Ok(())
        }
        async fn start(&self, id: &str) -> Result<()> {
            self.event(format!("start:{id}"))?;
            self.rows
                .lock()
                .unwrap()
                .iter_mut()
                .find(|r| r.id == id)
                .unwrap()
                .running = true;
            Ok(())
        }
        async fn rename(&self, id: &str, name: &str) -> Result<()> {
            self.event(format!("rename:{id}:{name}"))?;
            let mut rows = self.rows.lock().unwrap();
            anyhow::ensure!(!rows.iter().any(|r| r.name == name), "Name occupied");
            rows.iter_mut().find(|r| r.id == id).unwrap().name = name.into();
            Ok(())
        }
        async fn create(&self, original: &str, name: &str, target: &str) -> Result<String> {
            self.event(format!("create-stopped:{name}"))?;
            let mut rows = self.rows.lock().unwrap();
            let mut row = rows.iter().find(|r| r.id == original).unwrap().clone();
            row.id = format!("{:064x}", 100 + rows.len());
            row.name = name.into();
            row.image = target.into();
            row.running = false;
            let id = row.id.clone();
            rows.push(row);
            anyhow::ensure!(
                !self.lost_create.swap(false, Ordering::SeqCst),
                "Lost create acknowledgement"
            );
            Ok(id)
        }
        async fn remove(&self, id: &str) -> Result<()> {
            self.event(format!("remove:{id}"))?;
            self.rows.lock().unwrap().retain(|r| r.id != id);
            Ok(())
        }
        async fn healthy(&self, _id: &str) -> Result<bool> {
            Ok(!self.fail_health.load(Ordering::SeqCst))
        }
    }
    #[tokio::test]
    async fn mixed_stack_update_never_starts_stopped_member_and_retains_original_ids() {
        let root = tempfile::tempdir().unwrap();
        let runtime = Mock::new();
        let guard = Guard::acquire(root.path()).unwrap();
        execute(&guard, "stack", &Mock::targets(), &runtime)
            .await
            .unwrap();
        let record = guard.records().unwrap().pop().unwrap();
        assert_eq!(record.phase, Phase::Committed);
        let rows = runtime.rows.lock().unwrap();
        assert_eq!(rows.len(), 4);
        for member in &record.members {
            let original = rows.iter().find(|r| r.id == member.original.id).unwrap();
            assert_eq!(original.name, member.backup);
            assert!(!original.running);
            let new = rows
                .iter()
                .find(|r| Some(&r.id) == member.replacement_id.as_ref())
                .unwrap();
            assert_eq!(new.running, member.original.running);
        }
        assert!(!runtime.calls.lock().unwrap().iter().any(|call| call
            == &format!(
                "start:{}",
                record.members[1].replacement_id.as_ref().unwrap()
            )));
        assert!(!runtime
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call.starts_with("remove:")));
    }
    #[tokio::test]
    async fn every_mutation_failure_restores_exact_originals_without_catalog_recreate() {
        // Eight mutating calls in this two-member update, including starting db.
        for fail in 1..=8 {
            let root = tempfile::tempdir().unwrap();
            let runtime = Mock::new();
            runtime.fail_at.store(fail, Ordering::SeqCst);
            let guard = Guard::acquire(root.path()).unwrap();
            let error = execute(&guard, "stack", &Mock::targets(), &runtime)
                .await
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("original runtime states restored"),
                "failure {fail}: {error:#}"
            );
            runtime.originals_restored();
            assert_eq!(guard.records().unwrap()[0].phase, Phase::Restored);
        }
    }
    #[tokio::test]
    async fn unsupported_member_refuses_before_any_runtime_mutation() {
        let root = tempfile::tempdir().unwrap();
        let runtime = Mock::new();
        runtime.rows.lock().unwrap()[1].retainable = false;
        let guard = Guard::acquire(root.path()).unwrap();
        assert!(execute(&guard, "stack", &Mock::targets(), &runtime)
            .await
            .is_err());
        assert!(runtime.calls.lock().unwrap().is_empty());
        assert!(guard.records().unwrap().is_empty());
        runtime.originals_restored();
    }
    #[tokio::test]
    async fn failed_health_restores_running_and_stopped_states() {
        let root = tempfile::tempdir().unwrap();
        let runtime = Mock::new();
        runtime.fail_health.store(true, Ordering::SeqCst);
        let guard = Guard::acquire(root.path()).unwrap();
        assert!(execute(&guard, "stack", &Mock::targets(), &runtime)
            .await
            .is_err());
        runtime.originals_restored();
    }
    #[tokio::test]
    async fn lost_create_reply_is_unresolved_and_never_deletes_unowned_container() {
        let root = tempfile::tempdir().unwrap();
        let runtime = Mock::new();
        runtime.lost_create.store(true, Ordering::SeqCst);
        let guard = Guard::acquire(root.path()).unwrap();
        let error = execute(&guard, "stack", &Mock::targets(), &runtime)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("unresolved"));
        assert!(guard.require_clear().is_err());
        assert!(!runtime
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call.starts_with("remove:")));
        drop(guard);
        assert!(recover(root.path(), &runtime).await.is_err());
        assert_eq!(runtime.rows.lock().unwrap().len(), 3);
    }
    #[tokio::test]
    async fn daemon_restart_restores_interrupted_rename_before_normal_reconciliation() {
        let root = tempfile::tempdir().unwrap();
        let runtime = Mock::new();
        let guard = Guard::acquire(root.path()).unwrap();
        execute(&guard, "stack", &Mock::targets(), &runtime)
            .await
            .unwrap();
        let mut record = guard.records().unwrap().pop().unwrap();
        // Simulate interruption after replacements existed but before durable commit.
        record.phase = Phase::Replacing;
        guard.save(&record).unwrap();
        drop(guard);
        let recovered = recover(root.path(), &runtime).await.unwrap();
        runtime.originals_restored();
        assert_eq!(recovered.records().unwrap()[0].phase, Phase::Restored);
    }
    #[tokio::test]
    async fn missing_original_does_not_fabricate_rollback_or_start_other_members() {
        let root = tempfile::tempdir().unwrap();
        let runtime = Mock::new();
        let guard = Guard::acquire(root.path()).unwrap();
        execute(&guard, "stack", &Mock::targets(), &runtime)
            .await
            .unwrap();
        let mut record = guard.records().unwrap().pop().unwrap();
        record.phase = Phase::Replacing;
        guard.save(&record).unwrap();
        runtime
            .rows
            .lock()
            .unwrap()
            .retain(|r| r.id != format!("{:064x}", 1));
        runtime.calls.lock().unwrap().clear();
        drop(guard);
        assert!(recover(root.path(), &runtime).await.is_err());
        assert!(runtime.calls.lock().unwrap().is_empty());
    }
    #[tokio::test]
    async fn restored_original_remains_held_until_explicit_successful_update() {
        let root = tempfile::tempdir().unwrap();
        let runtime = Mock::new();
        runtime.fail_health.store(true, Ordering::SeqCst);
        let guard = Guard::acquire(root.path()).unwrap();
        assert!(execute(&guard, "stack", &Mock::targets(), &runtime)
            .await
            .is_err());
        assert!(is_held(root.path(), "db").unwrap());
        assert!(guard.require_unheld(&["db".into()]).is_err());
        drop(guard);
        let guard = recover(root.path(), &runtime).await.unwrap();
        assert!(is_held(root.path(), "db").unwrap());
        runtime.fail_health.store(false, Ordering::SeqCst);
        execute(&guard, "stack", &Mock::targets(), &runtime)
            .await
            .unwrap();
        assert!(!is_held(root.path(), "db").unwrap());
        guard.require_unheld(&["db".into(), "web".into()]).unwrap();
    }
    #[test]
    fn lifecycle_lock_excludes_competing_commands() {
        let root = tempfile::tempdir().unwrap();
        let guard = Guard::acquire(root.path()).unwrap();
        assert!(Guard::acquire(root.path()).is_err());
        drop(guard);
        assert!(Guard::acquire(root.path()).is_ok());
    }

    #[tokio::test]
    async fn user_commands_wait_out_a_short_background_hold() {
        let root = tempfile::tempdir().unwrap();
        let held = Guard::acquire(root.path()).unwrap();
        let release = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            drop(held);
        });
        Guard::acquire_waiting(root.path(), std::time::Duration::from_secs(5))
            .await
            .unwrap();
        release.await.unwrap();
    }

    #[tokio::test]
    async fn waiting_command_is_visible_only_while_it_waits() {
        let root = tempfile::tempdir().unwrap();
        let held = Guard::acquire(root.path()).unwrap();
        assert!(!command_waiting(root.path()));
        let data = root.path().to_path_buf();
        let waiter = tokio::spawn(async move {
            Guard::acquire_waiting(&data, std::time::Duration::from_secs(5))
                .await
                .map(drop)
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !command_waiting(root.path()) {
            assert!(
                std::time::Instant::now() < deadline,
                "waiter never registered"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        drop(held);
        waiter.await.unwrap().unwrap();
        assert!(!command_waiting(root.path()));
    }

    #[tokio::test]
    async fn user_commands_give_up_when_the_hold_outlasts_the_wait() {
        let root = tempfile::tempdir().unwrap();
        let _held = Guard::acquire(root.path()).unwrap();
        let err = Guard::acquire_waiting(root.path(), std::time::Duration::from_millis(300))
            .await
            .err()
            .unwrap();
        assert!(err.to_string().contains("lifecycle operation is active"));
    }
}

#[cfg(test)]
mod health_readiness_tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    fn checked(status: &str) -> serde_json::Value {
        json!({"State":{"Status":"running","Health":{"Status":status}},
            "Config":{"Healthcheck":{"Test":["CMD","probe"],"Interval":30_000_000_000u64,
                "Timeout":5_000_000_000u64,"Retries":5}}})
    }

    #[tokio::test(start_paused = true)]
    async fn scheduled_health_at_31_seconds_is_not_rejected_at_30() {
        let started = tokio::time::Instant::now();
        let result = wait_for_container_health(|| async {
            Ok(checked(if started.elapsed() >= Duration::from_secs(31) {
                "healthy"
            } else {
                "starting"
            }))
        })
        .await
        .unwrap();
        assert!(result);
        assert_eq!(started.elapsed(), Duration::from_secs(31));
    }

    #[tokio::test(start_paused = true)]
    async fn unhealthy_and_exited_fail_immediately() {
        for row in [checked("unhealthy"), json!({"State":{"Status":"exited"}})] {
            let started = tokio::time::Instant::now();
            assert!(
                !wait_for_container_health(|| std::future::ready(Ok(row.clone())))
                    .await
                    .unwrap()
            );
            assert_eq!(started.elapsed(), Duration::ZERO);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn starting_is_bounded_by_initial_config_even_if_later_config_grows() {
        let started = tokio::time::Instant::now();
        let mut first = true;
        assert!(!wait_for_container_health(|| {
            let mut row = checked("starting");
            if first {
                first = false;
            } else {
                row["Config"]["Healthcheck"]["StartPeriod"] = json!(u64::MAX);
            }
            std::future::ready(Ok(row))
        })
        .await
        .unwrap());
        assert_eq!(started.elapsed(), Duration::from_secs(176));
    }

    #[tokio::test(start_paused = true)]
    async fn blocked_initial_inspect_cannot_exceed_global_ceiling() {
        let started = tokio::time::Instant::now();
        assert!(!wait_for_container_health(|| std::future::pending())
            .await
            .unwrap());
        assert_eq!(started.elapsed(), HEALTH_MAX_WAIT);
    }

    #[tokio::test(start_paused = true)]
    async fn blocked_later_inspect_cannot_exceed_initial_deadline() {
        let started = tokio::time::Instant::now();
        let mut calls = 0;
        assert!(!wait_for_container_health(|| {
            calls += 1;
            let call = calls;
            async move {
                if call == 1 {
                    Ok(checked("starting"))
                } else {
                    std::future::pending().await
                }
            }
        })
        .await
        .unwrap());
        assert_eq!(started.elapsed(), Duration::from_secs(176));
    }

    #[tokio::test(start_paused = true)]
    async fn missing_status_is_not_success_for_configured_healthcheck() {
        let mut row = checked("starting");
        row["State"].as_object_mut().unwrap().remove("Health");
        let started = tokio::time::Instant::now();
        assert!(
            !wait_for_container_health(|| std::future::ready(Ok(row.clone())))
                .await
                .unwrap()
        );
        assert_eq!(started.elapsed(), Duration::from_secs(176));
        assert!(wait_for_container_health(|| std::future::ready(Ok(
            json!({"State":{"Status":"running"}})
        )))
        .await
        .unwrap());
    }

    #[test]
    fn health_budget_defaults_start_period_and_extreme_values_are_bounded() {
        assert_eq!(
            health_wait_budget(&checked("starting")),
            Duration::from_secs(176)
        );
        let mut row = checked("starting");
        row["Config"]["Healthcheck"]["StartPeriod"] = json!(20_000_000_000u64);
        assert_eq!(health_wait_budget(&row), Duration::from_secs(196));
        for value in [json!(0), json!("bad"), json!(-1)] {
            row["Config"]["Healthcheck"] =
                json!({"Interval":value,"Timeout":value,"Retries":value});
            assert_eq!(health_wait_budget(&row), Duration::from_secs(181));
        }
        row["Config"]["Healthcheck"] = json!({"StartPeriod":u64::MAX,"Interval":u64::MAX,"Timeout":u64::MAX,"Retries":u64::MAX});
        assert_eq!(health_wait_budget(&row), HEALTH_MAX_WAIT);
    }
}
