//! Required FD10 transport for c01-managed-v4. No executable or socket pathname.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX: usize = 65536;
static CLIENT: OnceLock<Mutex<Client>> = OnceLock::new();

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Session {
    version: u32,
    session: String,
    owner_pid: i32,
    owner_start_ticks: u64,
    boot_id: String,
    owner_incarnation: String,
    owner_invocation_id: String,
    supervisor_pid: i32,
    supervisor_start_ticks: u64,
    application_pid: i32,
    application_start_ticks: u64,
    service_invocation_id: String,
    application_abi: u32,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Artifacts {
    backend: String,
    frontend: String,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    activation_state: String,
    target_binding_digest: String,
    composition_digest: String,
    transaction_id: String,
    artifacts: Artifacts,
    restore_artifacts: Artifacts,
    release_identity: Value,
    grants: BTreeMap<String, String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    version: u32,
    session: String,
    sequence: u64,
    result: Value,
    binding: Binding,
}
struct Client {
    channel: OwnedFd,
    owner: OwnedFd,
    session: Session,
    directory: File,
    sequence: u64,
    frozen: bool,
}

fn hex(value: &str, length: usize, nonzero: bool) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && (!nonzero || value.bytes().any(|b| b != b'0'))
}
fn peer(fd: i32) -> Result<libc::ucred> {
    let mut value: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of_val(&value) as libc::socklen_t;
    ensure!(
        unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut value as *mut libc::ucred).cast(),
                &mut len,
            )
        } == 0
            && len as usize == std::mem::size_of_val(&value),
        "D09 peer credentials missing"
    );
    Ok(value)
}
fn option(fd: i32, name: i32) -> Result<i32> {
    let mut value = 0i32;
    let mut len = std::mem::size_of_val(&value) as libc::socklen_t;
    ensure!(
        unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                name,
                (&mut value as *mut i32).cast(),
                &mut len,
            )
        } == 0,
        "D09 socket type missing"
    );
    Ok(value)
}

fn peer_pidfd(fd: i32) -> Result<OwnedFd> {
    // Linux SO_PEERPIDFD pins the socket creator, not a possibly recycled
    // numeric PID observed after an inherited/buffered handoff.
    let raw = option(fd, 77)?;
    ensure!(raw >= 0, "D09 socket-creator pidfd missing");
    let owned = unsafe { OwnedFd::from_raw_fd(raw) };
    ensure!(
        unsafe { libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC) } == 0,
        "D09 pidfd CLOEXEC"
    );
    Ok(owned)
}

/// MUST be the first descriptor operation in the v4 application entry. In
/// particular no inherited(3/8/9) may allocate a formerly absent descriptor 10.
pub(crate) fn take_fd10() -> Result<OwnedFd> {
    ensure!(
        unsafe { libc::fcntl(10, libc::F_GETFD) } >= 0,
        "required D09 FD10 missing"
    );
    ensure!(
        option(10, libc::SO_TYPE)? == libc::SOCK_SEQPACKET
            && option(10, libc::SO_DOMAIN)? == libc::AF_UNIX
            && option(10, libc::SO_PASSCRED)? == 1
            && option(10, libc::SO_ACCEPTCONN)? == 0,
        "D09 FD10 type/passcred"
    );
    let creator = peer(10)?;
    ensure!(
        creator.uid == 0
            && creator.gid == 0
            && creator.pid > 1
            && creator.pid != unsafe { libc::getppid() },
        "FD10 must name independent D09 creator, not supervisor control"
    );
    let fd = unsafe { libc::fcntl(10, libc::F_DUPFD_CLOEXEC, 32) };
    ensure!(fd >= 32, "D09 descriptor extraction failed");
    unsafe {
        libc::close(10);
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn ticks(pid: i32) -> Result<u64> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
    raw[raw.rfind(')').context("process stat")? + 2..]
        .split_whitespace()
        .nth(19)
        .context("process ticks")?
        .parse()
        .map_err(Into::into)
}
fn canonical(value: &Value) -> Result<Vec<u8>> {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(fields) => Value::Object(
                fields
                    .iter()
                    .collect::<BTreeMap<_, _>>()
                    .into_iter()
                    .map(|(k, v)| (k.clone(), sorted(v)))
                    .collect(),
            ),
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            _ => value.clone(),
        }
    }
    let raw = serde_json::to_vec(&sorted(value))?;
    ensure!(
        raw.is_ascii() && !raw.is_empty() && raw.len() <= MAX,
        "D09 canonical packet bound"
    );
    Ok(raw)
}
fn hash(value: &Value) -> Result<String> {
    Ok(hex::encode(Sha256::digest(canonical(value)?)))
}
fn parse(raw: &[u8]) -> Result<Value> {
    let value: Value = serde_json::from_slice(raw)?;
    ensure!(
        canonical(&value)? == raw,
        "D09 noncanonical/duplicate packet"
    );
    fn depth(v: &Value, n: usize) -> Result<()> {
        ensure!(n <= 8, "D09 packet depth");
        match v {
            Value::Object(m) => {
                for x in m.values() {
                    depth(x, n + 1)?;
                }
            }
            Value::Array(a) => {
                for x in a {
                    depth(x, n + 1)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    depth(&value, 1)?;
    Ok(value)
}
fn validate(record: &str, value: &Value) -> Result<()> {
    static SCHEMA: OnceLock<Value> = OnceLock::new();
    let schema = SCHEMA.get_or_init(|| {
        serde_json::from_str(include_str!("../../../scripts/d09-wire-schema.json"))
            .expect("embedded D09 schema")
    });
    fn check(schema: &Value, rule: &Value, item: &Value) -> Result<()> {
        let rule = if let Some(name) = rule.as_str() {
            &schema["definitions"][name]
        } else {
            rule
        };
        match rule["kind"].as_str().context("D09 grammar")? {
            "record" => check(
                schema,
                &schema["records"][rule["of"].as_str().context("record")?],
                item,
            )?,
            "object" => {
                let fields = rule["exact_fields"].as_object().context("D09 fields")?;
                let actual = item.as_object().context("D09 object")?;
                let optional = rule["optional_fields"].as_object();
                ensure!(
                    actual.keys().all(|key| fields.contains_key(key)
                        || optional.is_some_and(|fields| fields.contains_key(key))),
                    "D09 exact fields"
                );
                for (key, sub) in fields {
                    check(schema, sub, actual.get(key).context("D09 missing field")?)?;
                }
                if let Some(optional) = optional {
                    for (key, sub) in optional {
                        if let Some(item) = actual.get(key) {
                            check(schema, sub, item)?;
                        }
                    }
                }
            }
            "boolean" => ensure!(item.is_boolean(), "D09 boolean"),
            "string" => {
                let text = item.as_str().context("D09 text")?;
                ensure!(
                    !text.is_empty()
                        && text.len() <= rule["maximum"].as_u64().context("text bound")? as usize
                        && text.bytes().all(|b| (32..=126).contains(&b)),
                    "D09 bounded text"
                );
            }
            "nullable" => {
                if !item.is_null() {
                    check(schema, &rule["of"], item)?;
                }
            }
            "constant" => ensure!(item == &rule["value"], "D09 constant"),
            "enum" => ensure!(
                rule["values"].as_array().context("enum")?.contains(item),
                "D09 enum"
            ),
            "hex" => ensure!(
                hex(
                    item.as_str().context("hex")?,
                    rule["length"].as_u64().context("hex size")? as usize,
                    rule["nonzero"].as_bool().unwrap_or(false)
                ),
                "D09 hex"
            ),
            "integer" => {
                let n = item.as_u64().context("D09 integer")?;
                ensure!(
                    n >= rule["minimum"].as_u64().context("min")?
                        && n <= rule["maximum"].as_u64().context("max")?,
                    "D09 integer bound"
                );
            }
            _ => anyhow::bail!("unknown D09 grammar"),
        }
        Ok(())
    }
    check(schema, &schema["records"][record], value)?;
    if record == "inspect_response" {
        if let Some(os) = value.get("os_update") {
            serde_json::from_value::<crate::d09_lifecycle::OsUpdateStatus>(os.clone())?
                .validate()?;
        }
    }
    if record == "submit_request" {
        let (operation, reason) = match value["route"].as_str() {
            Some("UPDATER") => ("APPLY", "APPLY_REQUEST"),
            Some("MANUAL") => ("RECOVER", "MANUAL_REQUEST"),
            Some("AUTOMATIC") => ("RECOVER", "AUTOMATIC_FAILURE"),
            Some("GUARD") => ("RECOVER", "CRASH_NOTICE"),
            Some("BOOT") => ("RECOVER", "BOOT_RECONCILE"),
            Some("OBSERVER") => ("ACK_OBSERVATION", "OBSERVATION_READY"),
            _ => anyhow::bail!("D09 route"),
        };
        ensure!(
            value["operation"] == operation && value["reason"] == reason,
            "D09 route/operation binding"
        );
        ensure!(
            value["requester_invocation_id"].is_null()
                == matches!(value["route"].as_str(), Some("BOOT" | "OBSERVER")),
            "D09 invocation nullability"
        );
        ensure!(
            !value["observer_receipt_digest"].is_null() == (operation == "ACK_OBSERVATION"),
            "D09 observer nullability"
        );
        for key in ["selected_release_digest", "staging_generation"] {
            ensure!(
                !value[key].is_null() == (operation == "APPLY"),
                "D09 selection nullability"
            );
        }
    }
    Ok(())
}

pub(crate) fn install(channel: OwnedFd, session: Session, data: &Path) -> Result<()> {
    ensure!(
        unsafe { libc::getuid() } > 0 && unsafe { libc::getuid() } == unsafe { libc::geteuid() },
        "D09 requires protected nonroot application"
    );
    ensure!(
        session.version == 1
            && session.application_abi == 4
            && session.application_pid == unsafe { libc::getpid() }
            && session.supervisor_pid == unsafe { libc::getppid() }
            && session.owner_pid != session.supervisor_pid,
        "D09 launch session identity"
    );
    for (v, n) in [
        (&session.session, 64),
        (&session.boot_id, 32),
        (&session.owner_incarnation, 32),
        (&session.owner_invocation_id, 32),
        (&session.service_invocation_id, 32),
    ] {
        ensure!(hex(v, n, true), "D09 session identifier");
    }
    ensure!(
        std::env::var("INVOCATION_ID").ok().as_deref()
            == Some(session.service_invocation_id.as_str()),
        "D09 invocation mismatch"
    );
    ensure!(
        ticks(session.application_pid)? == session.application_start_ticks
            && ticks(session.supervisor_pid)? == session.supervisor_start_ticks,
        "D09 app/parent process changed"
    );
    let creator = peer(channel.as_raw_fd())?;
    ensure!(
        creator.pid == session.owner_pid && creator.uid == 0 && creator.gid == 0,
        "D09 creator mismatch"
    );
    let owner = peer_pidfd(channel.as_raw_fd()).context("D09 requires kernel SO_PEERPIDFD")?;
    use std::os::unix::fs::OpenOptionsExt;
    let parent = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(data)?;
    let name = std::ffi::CString::new("d09-requests")?;
    let made = unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) };
    ensure!(
        made == 0 || std::io::Error::last_os_error().kind() == std::io::ErrorKind::AlreadyExists,
        "D09 retry directory"
    );
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    ensure!(fd >= 0, "D09 retry directory capability");
    let directory = unsafe { File::from_raw_fd(fd) };
    ensure!(
        directory.metadata()?.uid() == unsafe { libc::geteuid() }
            && directory.metadata()?.mode() & 0o077 == 0,
        "D09 retry directory owner/mode"
    );
    let mut client = Client {
        channel,
        owner,
        session,
        directory,
        sequence: 0,
        frozen: false,
    };
    let (hello, _) = client.exchange("hello", json!({"application_abi":4}))?;
    ensure!(hello == json!({"hello":true}), "D09 native HELLO refused");
    CLIENT
        .set(Mutex::new(client))
        .map_err(|_| anyhow::anyhow!("D09 already installed"))
}
pub(crate) fn installed() -> bool {
    CLIENT.get().is_some()
}

impl Client {
    fn alive(&self) -> Result<()> {
        let mut poll = libc::pollfd {
            fd: self.owner.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        ensure!(
            unsafe { libc::poll(&mut poll, 1, 0) } == 0
                && ticks(self.session.owner_pid)? == self.session.owner_start_ticks
                && std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?
                    .trim()
                    .replace('-', "")
                    == self.session.boot_id,
            "D09 owner lifetime lost"
        );
        Ok(())
    }
    fn wait(&self, event: i16, end: Instant) -> Result<()> {
        self.wait_scoped(
            event,
            end,
            &crate::d09_lifecycle::Invocation::new("inspect"),
        )
    }
    fn wait_scoped(
        &self,
        event: i16,
        end: Instant,
        invocation: &crate::d09_lifecycle::Invocation,
    ) -> Result<()> {
        loop {
            invocation.check()?;
            self.alive()?;
            ensure!(Instant::now() < end, "D09 exchange deadline");
            let mut polls = [
                libc::pollfd {
                    fd: self.channel.as_raw_fd(),
                    events: event,
                    revents: 0,
                },
                libc::pollfd {
                    fd: self.owner.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let result = unsafe { libc::poll(polls.as_mut_ptr(), 2, 20) };
            invocation.check()?;
            ensure!(Instant::now() < end, "D09 exchange deadline");
            ensure!(result >= 0, "D09 poll failed");
            ensure!(polls[1].revents == 0, "D09 owner exited");
            if polls[0].revents != 0 {
                ensure!(
                    polls[0].revents & event != 0
                        && polls[0].revents & (libc::POLLERR | libc::POLLNVAL | libc::POLLHUP) == 0,
                    "D09 session retired"
                );
                return Ok(());
            }
        }
    }
    fn exchange(&mut self, method: &str, body: Value) -> Result<(Value, Binding)> {
        self.exchange_scoped(
            method,
            body,
            &crate::d09_lifecycle::Invocation::new("inspect"),
        )
    }
    fn exchange_scoped(
        &mut self,
        method: &str,
        body: Value,
        invocation: &crate::d09_lifecycle::Invocation,
    ) -> Result<(Value, Binding)> {
        invocation.check()?;
        ensure!(!self.frozen, "D09 uncertain exchange is frozen");
        self.frozen = true;
        self.alive()?;
        self.sequence = self
            .sequence
            .checked_add(1)
            .context("D09 sequence exhausted")?;
        // Only APPLY may use the enclosing invocation's remaining budget.
        // HELLO/inspect/lookup/RECOVER retain the existing short cap as well.
        let end = if method == "submit"
            && body.get("operation").and_then(Value::as_str) == Some("APPLY")
        {
            invocation.deadline
        } else {
            invocation
                .deadline
                .min(Instant::now() + Duration::from_secs(3))
        };
        let raw = canonical(
            &json!({"version":1,"session":self.session.session,"sequence":self.sequence,"method":method,"body":body}),
        )?;
        self.wait_scoped(libc::POLLOUT, end, invocation)?;
        invocation.dispatch(|| {
            self.alive()?;
            ensure!(Instant::now() < end, "D09 exchange deadline");
            ensure!(
                unsafe {
                    libc::send(
                        self.channel.as_raw_fd(),
                        raw.as_ptr().cast(),
                        raw.len(),
                        libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                    )
                } == raw.len() as isize,
                "D09 send uncertain"
            );
            Ok(())
        })?;
        self.wait_scoped(libc::POLLIN, end, invocation)?;
        let mut bytes = vec![0u8; MAX + 1];
        let mut ancillary = [0u64; 32];
        let mut io = libc::iovec {
            iov_base: bytes.as_mut_ptr().cast(),
            iov_len: bytes.len(),
        };
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        message.msg_iov = &mut io;
        message.msg_iovlen = 1;
        message.msg_control = ancillary.as_mut_ptr().cast();
        message.msg_controllen = std::mem::size_of_val(&ancillary);
        let count = unsafe {
            libc::recvmsg(
                self.channel.as_raw_fd(),
                &mut message,
                libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC,
            )
        };
        let mut credentials = 0;
        let mut invalid = false;
        unsafe {
            let mut header = libc::CMSG_FIRSTHDR(&message);
            while !header.is_null() {
                let h = &*header;
                let size = h.cmsg_len.saturating_sub(libc::CMSG_LEN(0) as usize);
                if h.cmsg_level == libc::SOL_SOCKET && h.cmsg_type == libc::SCM_RIGHTS {
                    for i in 0..size / std::mem::size_of::<i32>() {
                        libc::close(std::ptr::read_unaligned(
                            libc::CMSG_DATA(header).cast::<i32>().add(i),
                        ));
                    }
                    invalid = true;
                } else if h.cmsg_level == libc::SOL_SOCKET
                    && h.cmsg_type == libc::SCM_CREDENTIALS
                    && size == std::mem::size_of::<libc::ucred>()
                {
                    let sender =
                        std::ptr::read_unaligned(libc::CMSG_DATA(header).cast::<libc::ucred>());
                    credentials += 1;
                    invalid |=
                        sender.pid != self.session.owner_pid || sender.uid != 0 || sender.gid != 0;
                } else {
                    invalid = true;
                }
                header = libc::CMSG_NXTHDR(&message, header);
            }
        }
        self.alive()?; // buffered former-owner replies are never authority
        invocation.check()?;
        ensure!(Instant::now() < end, "D09 exchange deadline");
        ensure!(
            count > 0
                && count as usize <= MAX
                && !invalid
                && credentials == 1
                && message.msg_flags & !libc::MSG_CMSG_CLOEXEC == 0,
            "D09 reply credentials/rights/frame"
        );
        let value = parse(&bytes[..count as usize])?;
        let response: Response = serde_json::from_value(value)?;
        ensure!(
            response.version == 1
                && response.session == self.session.session
                && response.sequence == self.sequence,
            "D09 reply session binding"
        );
        let b = &response.binding;
        ensure!(
            matches!(
                b.activation_state.as_str(),
                "UNSTARTED" | "START_INTENT" | "STARTED" | "START_UNCERTAIN" | "TRANSACTION"
            ),
            "D09 activation metadata"
        );
        ensure!(
            hex(&b.transaction_id, 32, true)
                && [
                    &b.target_binding_digest,
                    &b.composition_digest,
                    &b.artifacts.backend,
                    &b.artifacts.frontend,
                    &b.restore_artifacts.backend,
                    &b.restore_artifacts.frontend
                ]
                .iter()
                .all(|x| hex(x, 64, false))
                && b.grants.keys().map(String::as_str).collect::<Vec<_>>()
                    == vec!["AUTOMATIC", "MANUAL", "UPDATER"]
                && b.grants.values().all(|x| hex(x, 64, false)),
            "D09 public binding"
        );
        self.alive()?;
        self.frozen = false;
        Ok((response.result, response.binding))
    }
    fn cached(&self, name: &str) -> Result<Option<Value>> {
        let name = std::ffi::CString::new(name)?;
        let fd = unsafe {
            libc::openat(
                self.directory.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::NotFound {
            return Ok(None);
        }
        ensure!(fd >= 0, "D09 cache open");
        let file = unsafe { File::from_raw_fd(fd) };
        let meta = file.metadata()?;
        ensure!(
            meta.is_file()
                && meta.uid() == unsafe { libc::geteuid() }
                && meta.nlink() == 1
                && meta.mode() & 0o077 == 0,
            "D09 cache metadata"
        );
        let mut raw = vec![];
        file.take(MAX as u64 + 1).read_to_end(&mut raw)?;
        Ok(Some(parse(&raw)?))
    }
    fn persist(&self, name: &str, value: &Value) -> Result<()> {
        if let Some(existing) = self.cached(name)? {
            ensure!(existing == *value, "D09 immutable retry evidence differs");
            return Ok(());
        }
        let temporary = std::ffi::CString::new(format!(".d09-{}", uuid::Uuid::new_v4().simple()))?;
        let name = std::ffi::CString::new(name)?;
        let fd = unsafe {
            libc::openat(
                self.directory.as_raw_fd(),
                temporary.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600,
            )
        };
        ensure!(fd >= 0, "D09 cache creation");
        let mut file = unsafe { File::from_raw_fd(fd) };
        file.write_all(&canonical(value)?)?;
        file.sync_all()?;
        ensure!(
            unsafe {
                libc::renameat2(
                    self.directory.as_raw_fd(),
                    temporary.as_ptr(),
                    self.directory.as_raw_fd(),
                    name.as_ptr(),
                    libc::RENAME_NOREPLACE,
                )
            } == 0,
            "D09 immutable cache publication"
        );
        self.directory.sync_all()?;
        Ok(())
    }
}

fn receipt_bound(r: &Value) -> Result<()> {
    validate("receipt", r)?;
    ensure!(
        r["previous_receipt_digest"].is_null() == (r["sequence"] == 1),
        "D09 receipt predecessor"
    );
    if r["outcome"] == "COMPLETE" {
        ensure!(
            matches!(
                r["phase"].as_str(),
                Some("COMPLETE" | "CLEANUP_INTENT" | "RETAINED")
            ),
            "D09 completion phase"
        );
        for key in [
            "executor",
            "observed_invocation_id",
            "namespace_observation_digest",
            "preservation_observation_digest",
            "effective_config_observation_digest",
            "config_pre_digest",
            "config_post_digest",
            "config_current_digest",
        ] {
            ensure!(!r[key].is_null(), "D09 incomplete observation");
        }
    }
    Ok(())
}

fn inspect_bound(request: &Value, response: &Value) -> Result<()> {
    validate("inspect_response", response)?;
    ensure!(
        request["challenge"] == response["challenge"]
            && request["target_binding_digest"] == response["target_binding_digest"],
        "D09 inspect challenge/target"
    );
    let r = &response["receipt"];
    if response["status"] == "TRANSACTION" {
        receipt_bound(r)?;
        ensure!(
            !r.is_null()
                && response["receipt_digest"] == hash(r)?
                && response["head_digest"] == response["receipt_digest"]
                && response["head_sequence"] == r["sequence"],
            "D09 inspect head"
        );
        for key in [
            "transaction_id",
            "target_binding_digest",
            "admission_epoch_id",
        ] {
            ensure!(response[key] == r[key], "D09 head identity");
        }
    } else {
        ensure!(
            r.is_null() && response["receipt_digest"].is_null(),
            "D09 absent receipt"
        );
        if response["status"] == "UNKNOWN" {
            for key in ["head_sequence", "head_digest", "admission_epoch_id"] {
                ensure!(response[key].is_null(), "D09 unknown continuity");
            }
        }
    }
    Ok(())
}
fn acceptance_bound(request: &Value, a: &Value) -> Result<()> {
    validate("acceptance", a)?;
    ensure!(
        a["request_digest"] == hash(request)?,
        "D09 acceptance request"
    );
    for key in [
        "operation",
        "request_id",
        "transaction_id",
        "target_binding_digest",
        "composition_digest",
        "grant_digest",
    ] {
        ensure!(a[key] == request[key], "D09 immutable acceptance binding");
    }
    Ok(())
}
fn project(binding: &Binding, current: &Value) -> Result<crate::d09_lifecycle::Status> {
    let r = &current["receipt"];
    let artifacts = if r["config_action"] == "RESTORE" {
        &binding.restore_artifacts
    } else {
        &binding.artifacts
    };
    let state = if current["status"] == "UNKNOWN" {
        "UNKNOWN"
    } else if r.is_null() {
        "NO_D09_TRANSACTION"
    } else if r["outcome"] == "COMPLETE" {
        "NARROW_ACTIVATION_OBSERVED"
    } else if r["phase"] == "CONFLICT" {
        "CONFLICT"
    } else if r["phase"] == "READMISSION_REQUIRED" {
        "READMISSION_REQUIRED"
    } else {
        "PENDING"
    };
    if !r.is_null() {
        ensure!(
            r["transaction_id"] == binding.transaction_id
                && r["composition_digest"] == binding.composition_digest
                && r["target_binding_digest"] == binding.target_binding_digest,
            "D09 disposition/binding changed"
        );
    }
    let status = serde_json::from_value(
        json!({"schema_version":1,"state":state,"reason":current["reason"],
        "transaction_id":r.get("transaction_id"),"target_binding_digest":binding.target_binding_digest,"composition_digest":binding.composition_digest,
        "receipt_digest":current["receipt_digest"],"sequence":r["sequence"].as_u64().unwrap_or(0),"service_invocation_id":r.get("observed_invocation_id"),
        "observed_at":if state=="NARROW_ACTIVATION_OBSERVED" {Some(chrono::Utc::now().to_rfc3339())} else {None},
        "receiving_backend_sha256":artifacts.backend,"paired_frontend_sha256":artifacts.frontend,
        "selected_release_digest":hash(&binding.release_identity)?,"config_action":r["config_action"].as_str().unwrap_or("NONE"),"staging_generation":r.get("staging_generation"),
        "os_update":current.get("os_update")}),
    )?;
    Ok(status)
}

pub(crate) fn invoke(operation: &str, extra: &[&str]) -> Result<crate::d09_lifecycle::Status> {
    invoke_scoped(
        operation,
        extra,
        &crate::d09_lifecycle::Invocation::new(operation),
    )
}

pub(crate) fn invoke_scoped(
    operation: &str,
    extra: &[&str],
    invocation: &crate::d09_lifecycle::Invocation,
) -> Result<crate::d09_lifecycle::Status> {
    invocation.check()?;
    let mut client = CLIENT
        .get()
        .context("protected D09 descriptor missing")?
        .try_lock()
        .map_err(|_| anyhow::anyhow!("D09 exchange busy/poisoned"))?;
    invoke_client(&mut client, operation, extra, invocation)
}

fn invoke_client(
    client: &mut Client,
    operation: &str,
    extra: &[&str],
    invocation: &crate::d09_lifecycle::Invocation,
) -> Result<crate::d09_lifecycle::Status> {
    invocation.check()?;
    // HELLO supplied the authenticated target; a challenge is fresh per call.
    let (_, binding) = client.exchange_scoped("hello", json!({"application_abi":4}), invocation)?;
    let request = json!({"schema_version":1,"transaction_id":null,"target_binding_digest":binding.target_binding_digest,"challenge":format!("{}{}",uuid::Uuid::new_v4().simple(),uuid::Uuid::new_v4().simple())});
    let (current, binding) = client.exchange_scoped("inspect", request.clone(), invocation)?;
    inspect_bound(&request, &current)?;
    if operation == "inspect" {
        return project(&binding, &current);
    }
    if matches!(operation, "prepare" | "activate-admitted") {
        if let Some(plan) = binding.release_identity[1]
            .as_array()
            .and_then(|components| components.iter().find(|c| c[0] == "os-update-plan.json"))
        {
            let os = current.get("os_update").context(
                "OS updater upgrade required; provision the protected OS updater before applying",
            )?;
            serde_json::from_value::<crate::d09_lifecycle::OsUpdateStatus>(os.clone())?
                .require_plan(plan[2].as_str().context("OS release plan digest")?)?;
        }
    }
    ensure!(current["status"] != "UNKNOWN", "D09 continuity unknown");
    let (route, reason, selected, generation) = match operation {
        "activate-admitted" => {
            // No caller path, manifest, grant or release choice. The independent
            // owner already appointed this exact private/public candidate pair.
            // The transaction-bound cache key also survives a lost HTTP reply.
            ensure!(extra.is_empty(), "admitted activation accepts no arguments");
            (
                "UPDATER",
                "APPLY_REQUEST",
                Some(hash(&binding.release_identity)?),
                Some(binding.transaction_id.as_str()),
            )
        }
        "prepare" => {
            ensure!(
                extra.len() == 4
                    && extra[0] == "--selected-release"
                    && extra[2] == "--staging-generation"
                    && hex(extra[3], 32, true),
                "D09 selected arguments"
            );
            let selected = parse(extra[1].as_bytes())?;
            (
                "UPDATER",
                "APPLY_REQUEST",
                Some(hash(&selected)?),
                Some(extra[3]),
            )
        }
        "recover" => {
            ensure!(
                extra.len() == 2
                    && extra[0] == "--reason"
                    && matches!(extra[1], "manual" | "automatic"),
                "D09 recovery scope"
            );
            if extra[1] == "manual" {
                ("MANUAL", "MANUAL_REQUEST", None, None)
            } else {
                ("AUTOMATIC", "AUTOMATIC_FAILURE", None, None)
            }
        }
        _ => anyhow::bail!("D09 operation not allowed"),
    };
    let key = format!(
        "{}-{}.json",
        route,
        generation.unwrap_or(&binding.transaction_id)
    );
    if let Some(original) = client.cached(&key)? {
        validate("submit_request", &original)?;
        ensure!(
            original["route"] == route
                && original["selected_release_digest"] == json!(selected)
                && original["staging_generation"] == json!(generation),
            "D09 cached selection differs"
        );
        let lookup = json!({"schema_version":1,"challenge":request["challenge"],"request_digest":hash(&original)?,"request":original});
        let (found, binding) = client.exchange_scoped("lookup", lookup.clone(), invocation)?;
        validate("lookup_response", &found)?;
        ensure!(
            found["challenge"] == lookup["challenge"]
                && found["request_digest"] == lookup["request_digest"]
                && found["status"] == "FOUND",
            "D09 prior request unresolved; identity retained"
        );
        acceptance_bound(&lookup["request"], &found["acceptance"])?;
        inspect_bound(&request, &found["current"])?;
        invocation.check()?;
        client.persist(&format!("{}.acceptance", key), &found["acceptance"])?;
        return project(&binding, &found["current"]);
    }
    if let Some(selected) = &selected {
        ensure!(
            selected == &hash(&binding.release_identity)?,
            "D09 selected release mismatch"
        );
    }
    let submit = json!({"schema_version":1,"operation":if matches!(operation,"prepare"|"activate-admitted") {"APPLY"} else {"RECOVER"},"route":route,"reason":reason,
        "transaction_id":binding.transaction_id,"request_id":uuid::Uuid::new_v4().simple().to_string(),"target_binding_digest":binding.target_binding_digest,
        "composition_digest":binding.composition_digest,"grant_digest":binding.grants[route],"expected_sequence":current["head_sequence"],
        "requester_invocation_id":client.session.service_invocation_id,"observer_receipt_digest":null,"selected_release_digest":selected,"staging_generation":generation});
    validate("submit_request", &submit)?;
    invocation.check()?;
    client.persist(&key, &submit)?;
    invocation.check()?;
    let (accepted, binding) = client.exchange_scoped("submit", submit.clone(), invocation)?;
    validate("submit_response", &accepted)?;
    ensure!(
        accepted["status"] == "ACCEPTED",
        "D09 mutation refused; request identity retained"
    );
    acceptance_bound(&submit, &accepted["acceptance"])?;
    let r = &accepted["receipt"];
    receipt_bound(r)?;
    for k in [
        "transaction_id",
        "composition_digest",
        "target_binding_digest",
    ] {
        ensure!(r[k] == submit[k], "D09 accepted head binding");
    }
    ensure!(
        accepted["request_digest"] == hash(&submit)?
            && accepted["receipt_digest"] == hash(r)?
            && accepted["outcome"] == r["outcome"]
            && accepted["reservation"] == "RETAINED"
            && accepted["acceptance"]["accepted_sequence"].as_u64() <= r["sequence"].as_u64(),
        "D09 acceptance/head"
    );
    invocation.check()?;
    client.persist(&format!("{}.acceptance", key), &accepted["acceptance"])?;
    project(&binding, &accepted)
}

#[cfg(test)]
#[path = "d09_transport_tests.rs"]
mod tests;
