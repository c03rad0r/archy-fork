//! Dedicated FD11 transport; no caller-selected endpoint or command fallback.
use super::{Mutation, Receipt, Request, RequestOperation, Ticket, Transport};
use anyhow::{ensure, Result};
use serde::Deserialize;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    OnceLock,
};
use tokio::sync::Mutex;
static CLIENT: OnceLock<Client> = OnceLock::new();
static SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
static UNCERTAIN: AtomicBool = AtomicBool::new(false);
pub(crate) struct Client {
    state: Mutex<State>,
}
struct State {
    fd: OwnedFd,
    owner_pid: i32,
    sequence: u64,
    frozen: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    version: u32,
    sequence: u64,
    receipt: Receipt,
}

pub(crate) fn install(fd: OwnedFd, owner_pid: i32) -> Result<()> {
    ensure!(
        unsafe { libc::geteuid() } != 0 && owner_pid > 1,
        "network settings owner grant refused"
    );
    let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of_val(&peer) as libc::socklen_t;
    ensure!(
        unsafe {
            libc::getsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                &mut peer as *mut _ as *mut _,
                &mut len,
            )
        } == 0
            && peer.pid == unsafe { libc::getppid() }
            && peer.pid > 1
            && peer.uid == 0
            && peer.gid == 0,
        "network supervisor peer refused"
    );
    let mut kind: libc::c_int = 0;
    len = std::mem::size_of_val(&kind) as _;
    ensure!(
        unsafe {
            libc::getsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_TYPE,
                &mut kind as *mut _ as *mut _,
                &mut len,
            )
        } == 0
            && kind == libc::SOCK_SEQPACKET,
        "network packet socket required"
    );
    let enabled: libc::c_int = 1;
    ensure!(
        unsafe {
            libc::setsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PASSCRED,
                &enabled as *const _ as *const _,
                std::mem::size_of_val(&enabled) as _,
            )
        } == 0,
        "network credentials unavailable"
    );
    ensure!(
        unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == 0,
        "network CLOEXEC unavailable"
    );
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    ensure!(
        flags >= 0
            && unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } == 0,
        "network nonblocking unavailable"
    );
    CLIENT
        .set(Client {
            state: Mutex::new(State {
                fd,
                owner_pid,
                sequence: 0,
                frozen: false,
            }),
        })
        .map_err(|_| anyhow::anyhow!("network transport already installed"))
}

fn receive(fd: i32, owner_pid: i32) -> Result<Option<Response>> {
    let mut bytes = zeroize::Zeroizing::new(vec![0u8; 4097]);
    let mut control = [0usize; 32];
    let mut iov = libc::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: bytes.len(),
    };
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = std::mem::size_of_val(&control);
    let count = unsafe {
        libc::recvmsg(
            fd,
            &mut message,
            libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC,
        )
    };
    if count < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock {
        return Ok(None);
    }
    let mut credentials = 0;
    let mut refused = false;
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&message);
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
                let peer = std::ptr::read_unaligned(libc::CMSG_DATA(cmsg).cast::<libc::ucred>());
                credentials += 1;
                refused |= peer.pid != owner_pid || peer.uid != 0 || peer.gid != 0;
            } else {
                refused = true;
            }
            cmsg = libc::CMSG_NXTHDR(&message, cmsg);
        }
    }
    ensure!(
        count > 0
            && count <= 4096
            && message.msg_flags & !libc::MSG_CMSG_CLOEXEC == 0
            && !refused
            && credentials == 1,
        "network response framing/peer refused"
    );
    Ok(Some(
        serde_json::from_slice(&bytes[..count as usize])
            .map_err(|_| anyhow::anyhow!("network response refused"))?,
    ))
}
impl Client {
    async fn exchange(&self, operation: RequestOperation) -> Result<Receipt> {
        let mut state = self.state.lock().await;
        ensure!(!state.frozen, "network channel uncertain; no retry");
        state.frozen = true; // Cancellation permanently fences this exchange.
        state.sequence = state
            .sequence
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("network sequence exhausted"))?;
        let request = Request {
            version: 1,
            sequence: state.sequence,
            operation,
        };
        let packet = request.encode()?;
        let count = unsafe {
            libc::send(
                state.fd.as_raw_fd(),
                packet.as_ptr().cast(),
                packet.len(),
                libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
            )
        };
        ensure!(
            count == packet.len() as isize,
            "network submission uncertain"
        );
        drop(packet);
        drop(request);
        loop {
            if let Some(response) = receive(state.fd.as_raw_fd(), state.owner_pid)? {
                ensure!(
                    response.version == 1 && response.sequence == state.sequence,
                    "network response sequence refused"
                );
                state.frozen = false;
                return Ok(response.receipt);
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }
}
#[async_trait::async_trait]
impl Transport for Client {
    async fn submit(&self, mutation: Mutation) -> Result<Receipt> {
        self.exchange(RequestOperation::Submit(mutation)).await
    }
    async fn status(&self, ticket: Ticket) -> Result<Receipt> {
        self.exchange(RequestOperation::Status(ticket)).await
    }
}
pub(crate) const UNAVAILABLE_MESSAGE: &str = "Network settings are unavailable on this node. Use the local operating system network settings, or install an update that provisions the protected network settings service. No change was submitted.";

pub(crate) fn available() -> bool {
    CLIENT.get().is_some()
}

pub(crate) async fn apply(mutation: Mutation) -> Result<()> {
    mutation.validate()?;
    let client = CLIENT
        .get()
        .ok_or_else(|| anyhow::anyhow!(UNAVAILABLE_MESSAGE))?;
    let _slot = SLOT
        .try_acquire()
        .map_err(|_| anyhow::anyhow!("Network settings operation already pending"))?;
    ensure!(
        !UNCERTAIN.swap(true, Ordering::AcqRel),
        "Network settings outcome uncertain; no retry"
    );
    // Error/cancellation retains the fence. Root journal survives restart.
    let result = super::complete(client, mutation).await;
    if result.is_ok()
        || result
            .as_ref()
            .err()
            .is_some_and(|error| error.is::<super::Rejected>())
    {
        UNCERTAIN.store(false, Ordering::Release);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;
    fn pair() -> (OwnedFd, OwnedFd) {
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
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
        let enabled: i32 = 1;
        assert_eq!(
            unsafe {
                libc::setsockopt(
                    pair[0],
                    libc::SOL_SOCKET,
                    libc::SO_PASSCRED,
                    &enabled as *const _ as *const _,
                    4,
                )
            },
            0
        );
        unsafe { (OwnedFd::from_raw_fd(pair[0]), OwnedFd::from_raw_fd(pair[1])) }
    }
    fn client(fd: OwnedFd) -> Client {
        Client {
            state: Mutex::new(State {
                fd,
                owner_pid: unsafe { libc::getpid() },
                sequence: 0,
                frozen: false,
            }),
        }
    }
    #[tokio::test]
    async fn network_settings_transport_authenticated_completion() {
        let (fd, server) = pair();
        let client = client(fd);
        let worker = std::thread::spawn(move || {
            let mut bytes = [0u8; 4096];
            let count = unsafe {
                libc::recv(
                    server.as_raw_fd(),
                    bytes.as_mut_ptr().cast(),
                    bytes.len(),
                    0,
                )
            };
            let request =
                Request::decode(zeroize::Zeroizing::new(bytes[..count as usize].to_vec()), 1)
                    .unwrap();
            assert!(matches!(request.operation, RequestOperation::Submit(_)));
            let response = serde_json::json!({"version":1,"sequence":1,"receipt":{"ticket":{"epoch":vec![1u8;16],"sequence":1},"phase":"Succeeded"}}).to_string();
            assert_eq!(
                unsafe {
                    libc::send(
                        server.as_raw_fd(),
                        response.as_ptr().cast(),
                        response.len(),
                        libc::MSG_NOSIGNAL,
                    )
                },
                response.len() as isize
            );
        });
        super::super::complete(&client, Mutation::dhcp("eth0").unwrap())
            .await
            .unwrap();
        worker.join().unwrap();
    }
    #[tokio::test(start_paused = true)]
    async fn network_settings_transport_timeout_fences_resubmit() {
        let (fd, _server) = pair();
        let client = client(fd);
        assert!(
            super::super::complete(&client, Mutation::dhcp("eth0").unwrap())
                .await
                .is_err()
        );
        assert!(client.state.lock().await.frozen);
        assert!(client
            .submit(Mutation::dhcp("eth0").unwrap())
            .await
            .is_err());
        assert_eq!(client.state.lock().await.sequence, 1);
    }
    #[test]
    fn network_settings_transport_wrong_peer_refused() {
        let (fd, server) = pair();
        let bytes = b"{}";
        assert_eq!(
            unsafe {
                libc::send(
                    server.as_raw_fd(),
                    bytes.as_ptr().cast(),
                    bytes.len(),
                    libc::MSG_NOSIGNAL,
                )
            },
            bytes.len() as isize
        );
        assert!(receive(fd.as_raw_fd(), unsafe { libc::getpid() } + 1).is_err());
    }
    #[test]
    fn network_settings_disposable_nm_bus_and_owner() {
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/tests/test_network_settings_executor.py");
        let mut command = std::process::Command::new("/usr/bin/python3");
        command
            .args(["-B", script.to_str().unwrap(), "-v"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("ARCHY_TEST_ISOLATED", "1")
            .env("ARCHY_NETWORK_TEST_EXE", std::env::current_exe().unwrap());
        if option_env!("ARCHY_NETWORK_NATIVE_FIXTURE") == Some("1") {
            let executable = std::env::current_exe().unwrap();
            let native = executable
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("archipelago");
            assert!(
                native.is_file(),
                "qualification driver must compile native role first"
            );
            command.env("ARCHY_NETWORK_NATIVE_EXE", native);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        println!("{}", String::from_utf8_lossy(&output.stderr));
        println!("{}", String::from_utf8_lossy(&output.stdout));
    }

    #[tokio::test]
    async fn network_settings_transport_application_child() {
        let Ok(owner) = std::env::var("ARCHY_NETWORK_OWNER_PID") else {
            return;
        };
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        assert_ne!(unsafe { libc::geteuid() }, 0);
        install(unsafe { OwnedFd::from_raw_fd(11) }, owner.parse().unwrap()).unwrap();
        apply(Mutation::dhcp("eth0").unwrap()).await.unwrap();
        println!("verified");
    }
}
