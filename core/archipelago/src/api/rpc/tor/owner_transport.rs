//! Separate Tor lifecycle channel. Never send these operations through FD6.
//! Inherited seqpacket endpoint, exact per-packet credentials, no pathname socket
//! discovery. The supervisor owns the service/cgroup through completion and reaping.
use super::{Executor, Instant, Operation, Outcome, SystemDaemon, BUDGET};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::OnceLock;
use std::time::Duration;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Request {
    Status,
    Apply { sequence: u64, operation: Operation },
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    sequence: u64,
    uncertain: bool,
    outcome: Option<Outcome>,
}

fn prepare(fd: &OwnedFd) -> Result<()> {
    let fd = fd.as_raw_fd();
    let mut kind = 0i32;
    let mut len = std::mem::size_of_val(&kind) as libc::socklen_t;
    ensure!(
        unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_TYPE,
                (&mut kind as *mut i32).cast(),
                &mut len,
            )
        } == 0
            && kind == libc::SOCK_SEQPACKET,
        "Tor lifecycle requires seqpacket"
    );
    let enabled = 1i32;
    ensure!(
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PASSCRED,
                (&enabled as *const i32).cast(),
                std::mem::size_of_val(&enabled) as _,
            )
        } == 0,
        "Tor lifecycle credentials unavailable"
    );
    ensure!(
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == 0,
        "Tor lifecycle CLOEXEC unavailable"
    );
    Ok(())
}

fn receive<T: serde::de::DeserializeOwned>(
    fd: &OwnedFd,
    pid: i32,
    uid: u32,
    deadline: Instant,
) -> Result<T> {
    loop {
        ensure!(Instant::now() < deadline, "Tor lifecycle receive deadline");
        let mut bytes = [0u8; 4097];
        let mut control = [0usize; 32];
        let mut iov = libc::iovec {
            iov_base: bytes.as_mut_ptr().cast(),
            iov_len: bytes.len(),
        };
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = std::mem::size_of_val(&control);
        let count = unsafe {
            libc::recvmsg(
                fd.as_raw_fd(),
                &mut msg,
                libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC,
            )
        };
        if count < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        let mut credentials = 0;
        let mut refused = false;
        unsafe {
            let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
            while !cmsg.is_null() {
                let header = &*cmsg;
                let size = header.cmsg_len.saturating_sub(libc::CMSG_LEN(0) as usize);
                if header.cmsg_level == libc::SOL_SOCKET && header.cmsg_type == libc::SCM_RIGHTS {
                    for index in 0..size / std::mem::size_of::<i32>() {
                        libc::close(std::ptr::read_unaligned(
                            libc::CMSG_DATA(cmsg).cast::<i32>().add(index),
                        ));
                    }
                    refused = true;
                } else if header.cmsg_level == libc::SOL_SOCKET
                    && header.cmsg_type == libc::SCM_CREDENTIALS
                    && size == std::mem::size_of::<libc::ucred>()
                {
                    let peer =
                        std::ptr::read_unaligned(libc::CMSG_DATA(cmsg).cast::<libc::ucred>());
                    credentials += 1;
                    refused |= peer.pid != pid || peer.uid != uid || (uid == 0 && peer.gid != 0);
                } else {
                    refused = true;
                }
                cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
            }
        }
        ensure!(
            count > 0
                && count <= 4096
                && msg.msg_flags & !libc::MSG_CMSG_CLOEXEC == 0
                && !refused
                && credentials == 1,
            "Tor lifecycle framing or peer refused"
        );
        return Ok(serde_json::from_slice(&bytes[..count as usize])?);
    }
}

fn send(fd: &OwnedFd, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(bytes.len() <= 4096, "Tor lifecycle packet bound");
    ensure!(
        unsafe {
            libc::send(
                fd.as_raw_fd(),
                bytes.as_ptr().cast(),
                bytes.len(),
                libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
            )
        } == bytes.len() as isize,
        "Tor lifecycle send uncertain"
    );
    Ok(())
}

struct Client {
    fd: OwnedFd,
    owner_pid: i32,
    sequence: Option<u64>,
    frozen: bool,
}
static CLIENT: OnceLock<std::sync::Mutex<Client>> = OnceLock::new();

/// Only after the supervisor's authenticated grant has appointed the exact root
/// worker PID. `fd` is a distinct inherited endpoint, never the HostOwner FD6.
pub(crate) fn install(fd: OwnedFd, owner_pid: i32) -> Result<()> {
    ensure!(
        unsafe { libc::geteuid() } != 0 && owner_pid > 1,
        "invalid Tor lifecycle appointment"
    );
    let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of_val(&peer) as libc::socklen_t;
    ensure!(
        unsafe {
            libc::getsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut peer as *mut libc::ucred).cast(),
                &mut len,
            )
        } == 0
            && peer.pid == unsafe { libc::getppid() }
            && peer.uid == 0
            && peer.gid == 0,
        "Tor supervisor endpoint refused"
    );
    prepare(&fd)?;
    CLIENT
        .set(std::sync::Mutex::new(Client {
            fd,
            owner_pid,
            sequence: None,
            frozen: false,
        }))
        .map_err(|_| anyhow::anyhow!("Tor lifecycle already installed"))?;
    super::install_transport(|operation| {
        Box::pin(async move { tokio::task::spawn_blocking(move || request(operation)).await? })
    })
}

fn request(operation: Operation) -> Result<Outcome> {
    let mut client = CLIENT
        .get()
        .context("Tor lifecycle not installed")?
        .try_lock()
        .map_err(|_| anyhow::anyhow!("Tor lifecycle client poisoned"))?;
    ensure!(
        !client.frozen,
        "Tor lifecycle uncertain; no automatic retry"
    );
    client.frozen = true;
    let deadline = Instant::now() + BUDGET + Duration::from_secs(2);
    let previous = if let Some(sequence) = client.sequence {
        sequence
    } else {
        send(&client.fd, &Request::Status)?;
        let reply: Reply = receive(&client.fd, client.owner_pid, 0, deadline)?;
        ensure!(
            !reply.uncertain,
            "Tor lifecycle has a retained uncertain intent"
        );
        reply.sequence
    };
    let sequence = previous
        .checked_add(1)
        .context("Tor lifecycle sequence exhausted")?;
    send(
        &client.fd,
        &Request::Apply {
            sequence,
            operation,
        },
    )?;
    let reply: Reply = receive(&client.fd, client.owner_pid, 0, deadline)?;
    ensure!(
        reply.sequence == sequence && !reply.uncertain,
        "Tor lifecycle outcome uncertain"
    );
    let outcome = reply.outcome.context("Tor lifecycle outcome missing")?;
    client.sequence = Some(sequence);
    client.frozen = false;
    Ok(outcome)
}

/// Separate root worker entry, after supervisor validation of its root parent,
/// retained directories, host namespace and application pidfd/UID appointment.
/// Blocking service work is deliberately outside HostWatch. The owner must be
/// retained/reaped externally; losing the client never replays an uncertain job.
pub(crate) fn serve(
    fd: OwnedFd,
    control: OwnedFd,
    app_pid: i32,
    app_uid: u32,
    executor: Executor,
) -> Result<()> {
    ensure!(
        unsafe { libc::geteuid() } == 0 && app_pid > 1 && app_uid != 0,
        "invalid Tor worker appointment"
    );
    prepare(&fd)?;
    let mut daemon = SystemDaemon::new()?;
    send(
        &control,
        &Progress {
            version: 1,
            sequence: 0,
            deadline_boottime_ns: 0,
            phase: Phase::Ready,
        },
    )?;
    loop {
        // Idle waiting has no admitted operation. The supervisor owns/reaps the
        // endpoint lifetime; each admitted effect retains its own finite budget.
        let mut poll = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        ensure!(
            unsafe { libc::poll(&mut poll, 1, -1) } > 0,
            "Tor endpoint lifetime ended"
        );
        let request: Request = receive(
            &fd,
            app_pid,
            app_uid,
            Instant::now() + Duration::from_secs(1),
        )?;
        let sequence = match request {
            Request::Status => 0,
            Request::Apply { sequence, .. } => sequence,
        };
        let end = Instant::now() + BUDGET;
        send(
            &control,
            &Progress {
                version: 1,
                sequence,
                deadline_boottime_ns: end.0,
                phase: Phase::Begin,
            },
        )?;
        let reply = match request {
            Request::Status => match executor.status()? {
                Some(record) => Reply {
                    sequence: record.sequence,
                    uncertain: record.outcome.is_none(),
                    outcome: record.outcome,
                },
                None => Reply {
                    sequence: 0,
                    uncertain: false,
                    outcome: None,
                },
            },
            Request::Apply {
                sequence,
                operation,
            } => match executor.execute(sequence, operation, &mut daemon) {
                Ok(outcome) => Reply {
                    sequence,
                    uncertain: false,
                    outcome: Some(outcome),
                },
                Err(_) => Reply {
                    sequence,
                    uncertain: true,
                    outcome: None,
                },
            },
        };
        ensure!(
            Instant::now() < end,
            "Tor owner exceeded its admitted lifecycle budget"
        );
        send(
            &control,
            &Progress {
                version: 1,
                sequence,
                deadline_boottime_ns: end.0,
                phase: if reply.uncertain {
                    Phase::Uncertain
                } else {
                    Phase::Complete
                },
            },
        )?;
        send(&fd, &reply)?;
        if reply.uncertain {
            anyhow::bail!("Tor lifecycle retained uncertain outcome");
        }
    }
}

#[derive(Serialize)]
enum Phase {
    Ready,
    Begin,
    Complete,
    Uncertain,
}
#[derive(Serialize)]
struct Progress {
    version: u32,
    sequence: u64,
    deadline_boottime_ns: u64,
    phase: Phase,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    version: u32,
    process_id: u32,
    application_pid: i32,
    application_uid: u32,
    // Config, key-root, exports, journal: exact root-appointed retained objects.
    directories: [(u64, u64); 4],
}

/// Proposed native selector `tor-owner-v1`. All eight low descriptors must be
/// reserved before invoking this entry. No environment paths or argv parameters.
pub(crate) fn run_owner() -> Result<()> {
    use std::os::fd::FromRawFd;
    use std::os::unix::fs::MetadataExt;
    ensure!(
        std::env::args_os().len() == 2,
        "Tor owner accepts no path/command arguments"
    );
    let (mut r, mut e, mut s) = (0, 0, 0);
    ensure!(
        unsafe { libc::getresuid(&mut r, &mut e, &mut s) } == 0 && (r, e, s) == (0, 0, 0),
        "Tor owner root credentials required"
    );
    ensure!(
        unsafe { libc::getresgid(&mut r, &mut e, &mut s) } == 0 && (r, e, s) == (0, 0, 0),
        "Tor owner root groups required"
    );
    ensure!(
        unsafe { libc::prctl(libc::PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) } == 1,
        "Tor owner requires NNP"
    );
    let parent = unsafe { libc::getppid() };
    ensure!(parent > 1, "Tor supervisor absent");
    ensure!(
        unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } == 0,
        "Tor inspection exclusion failed"
    );
    ensure!(
        unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) } == 0
            && unsafe { libc::getppid() } == parent,
        "Tor supervisor lifetime changed"
    );
    fn inherited(fd: i32) -> Result<OwnedFd> {
        let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 32) };
        ensure!(copy >= 0, "Tor inherited capability missing");
        let copy = unsafe { OwnedFd::from_raw_fd(copy) };
        ensure!(
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == 0,
            "Tor inherited CLOEXEC failed"
        );
        Ok(copy)
    }
    let control = inherited(3)?;
    prepare(&control)?;
    let grant: Grant = receive(&control, parent, 0, Instant::now() + Duration::from_secs(2))?;
    ensure!(
        grant.version == 1 && grant.process_id == std::process::id(),
        "Tor grant process/version mismatch"
    );
    let channel = inherited(4)?;
    let mut dirs = Vec::new();
    for (index, (device, inode)) in grant.directories.iter().enumerate() {
        let file = std::fs::File::from(inherited(5 + index as i32)?);
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_dir() && metadata.dev() == *device && metadata.ino() == *inode,
            "Tor retained directory binding mismatch"
        );
        dirs.push(file);
    }
    let journal = dirs.pop().unwrap();
    let exports = dirs.pop().unwrap();
    let keys = dirs.pop().unwrap();
    let config = dirs.pop().unwrap();
    let own_net = std::fs::metadata("/proc/self/ns/net")?;
    let host_net = std::fs::metadata("/proc/1/ns/net")?;
    ensure!(
        (own_net.dev(), own_net.ino()) == (host_net.dev(), host_net.ino()),
        "Tor owner requires host network namespace"
    );
    serve(
        channel,
        control,
        grant.application_pid,
        grant.application_uid,
        Executor::new(config, keys, exports, journal)?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;

    #[test]
    fn tor_owner_packet_requires_exact_nonroot_sender_and_finite_fields() {
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        for wire in [
            r#"{"Apply":{"sequence":1,"operation":"Heal","path":"/etc/tor/torrc"}}"#,
            r#"{"Apply":{"sequence":1,"operation":{"Reload":{"argv":["start"]}}}}"#,
        ] {
            assert!(serde_json::from_str::<Request>(wire).is_err());
        }
        let mut fds = [-1; 2];
        assert_eq!(
            unsafe {
                libc::socketpair(
                    libc::AF_UNIX,
                    libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                    0,
                    fds.as_mut_ptr(),
                )
            },
            0
        );
        let owner = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let app = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        prepare(&owner).unwrap();
        let packet = serde_json::to_vec(&Request::Status).unwrap();
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            unsafe {
                libc::close(owner.as_raw_fd());
                if libc::setgroups(0, std::ptr::null()) != 0
                    || libc::setgid(65534) != 0
                    || libc::setuid(65534) != 0
                {
                    libc::_exit(2);
                }
                for _ in 0..2 {
                    if libc::send(
                        app.as_raw_fd(),
                        packet.as_ptr().cast(),
                        packet.len(),
                        libc::MSG_NOSIGNAL,
                    ) != packet.len() as isize
                    {
                        libc::_exit(3);
                    }
                }
                libc::_exit(0);
            }
        }
        drop(app);
        assert!(
            receive::<Request>(&owner, pid, 0, Instant::now() + Duration::from_secs(2)).is_err()
        );
        assert!(matches!(
            receive::<Request>(&owner, pid, 65534, Instant::now() + Duration::from_secs(2))
                .unwrap(),
            Request::Status
        ));
        let mut status = 0;
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        assert_eq!(status, 0);
    }
}
