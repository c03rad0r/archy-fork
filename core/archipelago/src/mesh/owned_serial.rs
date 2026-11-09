//! C01 v7 finite serial transport. No manager ever receives the physical TTY FD.
//! A session owns a channel; closing it revokes IO and starts helper retirement.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

static CONTROL: OnceLock<Mutex<Channel>> = OnceLock::new();
const LIMIT: usize = 65536;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Inventory {
    pub path: String,
    pub identity: [u64; 4],
    pub token: String,
    pub board: String,
}

fn now() -> Result<u64> {
    let mut t: libc::timespec = unsafe { std::mem::zeroed() };
    ensure!(
        unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut t) } == 0 && t.tv_sec >= 0,
        "radio BOOTTIME unavailable"
    );
    Ok(t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64)
}

pub(crate) fn install(fd: OwnedFd, pid: i32) -> Result<()> {
    let channel = Channel::new(fd, pid)?;
    CONTROL
        .set(Mutex::new(channel))
        .map_err(|_| anyhow::anyhow!("radio capability already installed"))
}

pub fn installed() -> bool {
    CONTROL.get().is_some()
}

pub fn inventory() -> Result<Inventory> {
    let mut control = CONTROL
        .get()
        .context("C01 serial appointment missing")?
        .lock()
        .map_err(|_| anyhow::anyhow!("radio control poisoned"))?;
    let (value, rights) = control.call("inventory", json!({}))?;
    ensure!(
        rights.is_empty(),
        "inventory contains unexpected capability"
    );
    let inventory: Inventory = serde_json::from_value(value)?;
    ensure!(
        inventory.token.len() == 64
            && inventory.token.bytes().all(|b| b.is_ascii_hexdigit())
            && matches!(
                inventory.board.as_str(),
                "heltecv3" | "heltecv4" | "rak4631"
            ),
        "invalid serial appointment"
    );
    Ok(inventory)
}

pub fn retained_rf() -> Result<Option<super::rnode_settings::RNodeRfSettings>> {
    let mut control = CONTROL
        .get()
        .context("C01 serial appointment missing")?
        .lock()
        .map_err(|_| anyhow::anyhow!("radio control poisoned"))?;
    let (value, rights) = control.call("rf", json!({}))?;
    ensure!(rights.is_empty(), "Unexpected retained RF capability");
    Ok(serde_json::from_value(value)?)
}

struct Channel {
    fd: OwnedFd,
    pid: i32,
    sequence: u64,
    frozen: bool,
}
impl Channel {
    fn new(fd: OwnedFd, pid: i32) -> Result<Self> {
        ensure!(pid > 1, "radio owner PID missing");
        let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
        let mut size = std::mem::size_of_val(&peer) as libc::socklen_t;
        ensure!(
            unsafe {
                libc::getsockopt(
                    fd.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    (&mut peer as *mut libc::ucred).cast(),
                    &mut size,
                )
            } == 0
                && peer.pid == pid
                && peer.uid == 0
                && peer.gid == 0,
            "radio owner peer differs"
        );
        let mut kind: i32 = 0;
        size = std::mem::size_of_val(&kind) as _;
        ensure!(
            unsafe {
                libc::getsockopt(
                    fd.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_TYPE,
                    (&mut kind as *mut i32).cast(),
                    &mut size,
                )
            } == 0
                && kind == libc::SOCK_SEQPACKET,
            "radio packet capability required"
        );
        Ok(Self {
            fd,
            pid,
            sequence: 0,
            frozen: false,
        })
    }

    fn wait(&self, events: i16, end: u64) -> Result<()> {
        loop {
            ensure!(now()? < end, "radio deadline expired");
            let mut poll = libc::pollfd {
                fd: self.fd.as_raw_fd(),
                events,
                revents: 0,
            };
            let n = unsafe { libc::poll(&mut poll, 1, 20) };
            ensure!(now()? < end, "late radio response");
            if n < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue; // Keep the original BOOTTIME deadline and lease.
                }
                return Err(error.into());
            }
            if n > 0 {
                ensure!(poll.revents & events != 0, "radio channel retired");
                return Ok(());
            }
        }
    }

    fn call(&mut self, op: &str, args: Value) -> Result<(Value, Vec<OwnedFd>)> {
        self.call_until(op, args, now()? + 1_900_000_000)
    }

    fn call_until(&mut self, op: &str, args: Value, end: u64) -> Result<(Value, Vec<OwnedFd>)> {
        ensure!(
            now()? < end,
            "queued radio request expired before admission"
        );
        ensure!(!self.frozen, "radio channel frozen");
        self.frozen = true;
        self.sequence = self
            .sequence
            .checked_add(1)
            .context("radio sequence exhausted")?;
        let bytes =
            serde_json::to_vec(&json!({"v":1,"seq":self.sequence,"end":end,"op":op,"args":args}))?;
        ensure!(bytes.len() <= LIMIT, "radio packet bound");
        self.wait(libc::POLLOUT, end)?;
        ensure!(
            unsafe {
                libc::send(
                    self.fd.as_raw_fd(),
                    bytes.as_ptr().cast(),
                    bytes.len(),
                    libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                )
            } == bytes.len() as isize,
            "radio send uncertain"
        );
        self.wait(libc::POLLIN, end)?;
        let mut data = vec![0u8; LIMIT];
        let mut control = [0usize; 32];
        let mut io = libc::iovec {
            iov_base: data.as_mut_ptr().cast(),
            iov_len: data.len(),
        };
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut io;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = std::mem::size_of_val(&control);
        let n = unsafe {
            libc::recvmsg(
                self.fd.as_raw_fd(),
                &mut msg,
                libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC,
            )
        };
        let mut rights = Vec::new();
        let mut unexpected = false;
        unsafe {
            let mut header = libc::CMSG_FIRSTHDR(&msg);
            while !header.is_null() {
                if (*header).cmsg_level == libc::SOL_SOCKET
                    && (*header).cmsg_type == libc::SCM_RIGHTS
                {
                    let count = ((*header).cmsg_len - libc::CMSG_LEN(0) as usize)
                        / std::mem::size_of::<i32>();
                    for index in 0..count {
                        rights.push(OwnedFd::from_raw_fd(std::ptr::read_unaligned(
                            libc::CMSG_DATA(header).cast::<i32>().add(index),
                        )));
                    }
                } else {
                    unexpected = true;
                }
                header = libc::CMSG_NXTHDR(&msg, header);
            }
        }
        ensure!(
            n > 0
                && n as usize <= LIMIT
                && msg.msg_flags & !libc::MSG_CMSG_CLOEXEC == 0
                && !unexpected
                && now()? < end,
            "radio reply truncated, late or carries unexpected capabilities"
        );
        let reply: Value = serde_json::from_slice(&data[..n as usize])?;
        ensure!(
            reply["v"] == 1 && reply["seq"] == self.sequence,
            "radio response replay"
        );
        self.frozen = false;
        ensure!(
            reply.get("error").is_none(),
            "radio operation refused: {}",
            reply["error"]
        );
        Ok((reply["value"].clone(), rights))
    }
}

#[derive(Clone)]
pub struct Session {
    channel: Arc<Mutex<Channel>>,
    pub inventory: Inventory,
}

struct CancelQueued(Arc<AtomicBool>);
impl Drop for CancelQueued {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}
impl Session {
    pub async fn acquire_wait(expected: &Inventory) -> Result<Self> {
        let end = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            match Self::acquire(expected) {
                Ok(session) => return Ok(session),
                Err(error)
                    if error.to_string().contains("\"busy\"")
                        && tokio::time::Instant::now() < end =>
                {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                Err(error) => return Err(error),
            }
        }
    }

    pub async fn daemon(&self, args: Value) -> Result<tokio::net::UnixStream> {
        let channel = self.channel.clone();
        let end = now()? + 1_900_000_000;
        let cancelled = Arc::new(AtomicBool::new(false));
        let _cancel = CancelQueued(cancelled.clone());
        let fd = tokio::task::spawn_blocking(move || -> Result<OwnedFd> {
            let mut channel = channel
                .lock()
                .map_err(|_| anyhow::anyhow!("serial session poisoned"))?;
            ensure!(
                !cancelled.load(Ordering::Acquire),
                "queued radio daemon cancelled"
            );
            let (value, mut rights) = channel.call_until("daemon", args, end)?;
            ensure!(
                value == true && rights.len() == 1,
                "radio daemon stream grant mismatch"
            );
            Ok(rights.remove(0))
        })
        .await??;
        let stream = std::os::unix::net::UnixStream::from(fd);
        stream.set_nonblocking(true)?;
        Ok(tokio::net::UnixStream::from_std(stream)?)
    }
    pub fn acquire(expected: &Inventory) -> Result<Self> {
        let mut control = CONTROL
            .get()
            .context("C01 serial capability missing")?
            .lock()
            .map_err(|_| anyhow::anyhow!("radio control poisoned"))?;
        let (value, mut rights) = control.call("acquire", json!({"token":expected.token}))?;
        ensure!(
            rights.len() == 1 && serde_json::from_value::<Inventory>(value)? == *expected,
            "serial grant mismatch"
        );
        let channel = Channel::new(rights.remove(0), control.pid)?;
        Ok(Self {
            channel: Arc::new(Mutex::new(channel)),
            inventory: expected.clone(),
        })
    }

    pub async fn request(&self, op: &'static str, args: Value) -> Result<Value> {
        let channel = self.channel.clone();
        let end = now()? + 1_900_000_000;
        let cancelled = Arc::new(AtomicBool::new(false));
        let _cancel = CancelQueued(cancelled.clone());
        tokio::task::spawn_blocking(move || {
            let mut channel = channel
                .lock()
                .map_err(|_| anyhow::anyhow!("serial session poisoned"))?;
            ensure!(
                !cancelled.load(Ordering::Acquire),
                "queued serial operation cancelled"
            );
            let (value, rights) = channel.call_until(op, args, end)?;
            ensure!(rights.is_empty(), "unexpected serial IO capability");
            Ok(value)
        })
        .await?
    }

    fn flag(&self, op: &str, enabled: bool) -> io::Result<()> {
        let (_, rights) = self
            .channel
            .lock()
            .map_err(|_| io::Error::other("serial session poisoned"))?
            .call(op, json!({"enabled":enabled}))
            .map_err(io::Error::other)?;
        if !rights.is_empty() {
            return Err(io::Error::other("unexpected serial capability"));
        }
        Ok(())
    }
}

pub struct DaemonLease {
    _session: Session,
    heartbeat: tokio::task::JoinHandle<()>,
}
impl DaemonLease {
    pub fn new(session: Session) -> Self {
        let keepalive = session.clone();
        let heartbeat = tokio::spawn(async move {
            loop {
                match keepalive.request("poll", json!({})).await {
                    Ok(value) if value["done"] == false => {}
                    _ => return,
                }
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        });
        Self {
            _session: session,
            heartbeat,
        }
    }
}
impl Drop for DaemonLease {
    fn drop(&mut self) {
        self.heartbeat.abort();
    }
}

pub enum RadioPort {
    Local(serial2_tokio::SerialPort),
    Owned(Session),
}
impl RadioPort {
    pub fn open(path: &str, baud: u32) -> io::Result<Self> {
        if !crate::host_access::installed() && !installed() {
            return serial2_tokio::SerialPort::open(path, baud).map(Self::Local);
        }
        let info = inventory().map_err(io::Error::other)?;
        if info.path != path {
            return Err(io::Error::other(
                "serial path differs from external appointment",
            ));
        }
        let session = Session::acquire(&info).map_err(io::Error::other)?;
        let (_, rights) = session
            .channel
            .lock()
            .unwrap()
            .call("configure", json!({"baud":baud}))
            .map_err(io::Error::other)?;
        if !rights.is_empty() {
            return Err(io::Error::other("unexpected configure capability"));
        }
        Ok(Self::Owned(session))
    }
    pub fn set_dtr(&self, enabled: bool) -> io::Result<()> {
        match self {
            Self::Local(p) => p.set_dtr(enabled),
            Self::Owned(s) => s.flag("dtr", enabled),
        }
    }
    pub fn set_rts(&self, enabled: bool) -> io::Result<()> {
        match self {
            Self::Local(p) => p.set_rts(enabled),
            Self::Owned(s) => s.flag("rts", enabled),
        }
    }
    pub async fn read(&self, data: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Local(p) => p.read(data).await,
            Self::Owned(s) => loop {
                if data.is_empty() {
                    return Ok(0);
                }
                let value = s
                    .request("read", json!({"count":data.len().min(4096)}))
                    .await
                    .map_err(io::Error::other)?;
                let bytes = hex::decode(
                    value
                        .as_str()
                        .ok_or_else(|| io::Error::other("serial read response"))?,
                )
                .map_err(io::Error::other)?;
                if bytes.len() > data.len() {
                    return Err(io::Error::other("serial read overflow"));
                }
                if !bytes.is_empty() {
                    data[..bytes.len()].copy_from_slice(&bytes);
                    return Ok(bytes.len());
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            },
        }
    }
    pub async fn write_all(&self, mut data: &[u8]) -> io::Result<()> {
        match self {
            Self::Local(p) => p.write_all(data).await,
            Self::Owned(s) => {
                while !data.is_empty() {
                    let chunk = &data[..data.len().min(4096)];
                    let value = s
                        .request("write", json!({"data":hex::encode(chunk)}))
                        .await
                        .map_err(io::Error::other)?;
                    let n = value
                        .as_u64()
                        .filter(|n| *n <= chunk.len() as u64)
                        .ok_or_else(|| io::Error::other("serial write count"))?
                        as usize;
                    data = &data[n..];
                    if n == 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    }
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_wait_retains_original_deadline_and_channel() {
        extern "C" fn signal_handler(_: i32) {}
        let mut pair = [-1; 2];
        assert_eq!(
            unsafe {
                libc::socketpair(
                    libc::AF_UNIX,
                    libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                    0,
                    pair.as_mut_ptr(),
                )
            },
            0
        );
        let channel = Channel {
            fd: unsafe { OwnedFd::from_raw_fd(pair[0]) },
            pid: 2,
            sequence: 0,
            frozen: false,
        };
        let sender = unsafe { OwnedFd::from_raw_fd(pair[1]) };
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = signal_handler as *const () as usize;
        let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::sigaction(libc::SIGUSR1, &action, &mut old) },
            0
        );
        let target = unsafe { libc::pthread_self() };
        let worker = std::thread::spawn(move || {
            for _ in 0..8 {
                std::thread::sleep(std::time::Duration::from_millis(3));
                unsafe {
                    libc::pthread_kill(target, libc::SIGUSR1);
                }
            }
            unsafe {
                libc::send(
                    sender.as_raw_fd(),
                    b"x".as_ptr().cast(),
                    1,
                    libc::MSG_NOSIGNAL,
                );
            }
        });
        let result = channel.wait(libc::POLLIN, now().unwrap() + 500_000_000);
        worker.join().unwrap();
        assert_eq!(
            unsafe { libc::sigaction(libc::SIGUSR1, &old, std::ptr::null_mut()) },
            0
        );
        result.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires root-owned PTY fixture and separate application/runtime credentials"]
    async fn appointed_roundtrip() {
        assert_eq!(std::env::var("ARCHY_RADIO_NATIVE_CLIENT").unwrap(), "1");
        assert_eq!(unsafe { libc::geteuid() }, 53001);
        let fd = unsafe { OwnedFd::from_raw_fd(14) };
        let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
        let mut size = std::mem::size_of_val(&peer) as _;
        assert_eq!(
            unsafe {
                libc::getsockopt(
                    fd.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    (&mut peer as *mut libc::ucred).cast(),
                    &mut size,
                )
            },
            0
        );
        install(fd, peer.pid).unwrap();
        crate::c01_launcher::serial_fixture_deny_exec().unwrap();
        assert!(
            std::process::Command::new("/bin/true").status().is_err(),
            "manager execution exclusion must remain enforced"
        );
        let info = inventory().unwrap();
        let port = RadioPort::open(&info.path, 115200).unwrap();
        port.write_all(b"RPC").await.unwrap();
        let RadioPort::Owned(session) = port else {
            panic!("protected serial path bypassed");
        };
        let queued = session.channel.clone();
        let (ready, held) = std::sync::mpsc::channel();
        let blocker = std::thread::spawn(move || {
            let _guard = queued.lock().unwrap();
            ready.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(200));
        });
        held.recv().unwrap();
        assert!(tokio::time::timeout(
            std::time::Duration::from_millis(10),
            session.request("write", json!({"data":hex::encode(b"LATE")}))
        )
        .await
        .is_err());
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        blocker.join().unwrap();
        let queued = session.channel.clone();
        let (ready, held) = std::sync::mpsc::channel();
        let blocker = std::thread::spawn(move || {
            let _guard = queued.lock().unwrap();
            ready.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2100));
        });
        held.recv().unwrap();
        assert!(session
            .request("write", json!({"data":hex::encode(b"EXPIRED")}))
            .await
            .is_err());
        blocker.join().unwrap();
        assert!(
            Session::acquire(&info).is_err(),
            "listener lease must exclude helpers"
        );
        session.request("run", json!({"action":"capabilities","board":"heltecv3","band":"1","nonce":"a".repeat(32)})).await.unwrap();
        let end = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let value = session.request("poll", json!({})).await.unwrap();
            if value["done"] == true {
                assert_eq!(value["result"]["code"], 0, "{value}");
                let proof: Value =
                    serde_json::from_str(value["result"]["output"].as_str().unwrap()).unwrap();
                assert_eq!(proof["uid"], 53002);
                assert_eq!(proof["inode"], info.identity[1]);
                break;
            }
            assert!(tokio::time::Instant::now() < end);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        drop(session);
        drop(Session::acquire_wait(&info).await.unwrap());
    }
}
