//! Authenticated setup statuses on the retained root-parent FD3.
use super::*;
use std::sync::{Mutex, OnceLock};

pub(super) struct ApplicationStatus {
    pub(super) control: OwnedFd,
    pub(super) clock_sequence: u64,
    recovered: bool,
    listening: Option<OwnedFd>,
    sent: bool,
}
pub(super) static APPLICATION: OnceLock<Mutex<ApplicationStatus>> = OnceLock::new();

pub(super) fn send(control: &OwnedFd, bytes: &[u8]) -> Result<()> {
    ensure!(
        unsafe {
            libc::send(
                control.as_raw_fd(),
                bytes.as_ptr().cast(),
                bytes.len(),
                libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
            )
        } == bytes.len() as isize,
        "C01 supervisor status delivery failed"
    );
    Ok(())
}

pub(super) fn install_application(control: OwnedFd) -> Result<()> {
    super::clock_refresh::passcred(&control)?;
    APPLICATION
        .set(Mutex::new(ApplicationStatus {
            control,
            clock_sequence: 0,
            recovered: false,
            listening: None,
            sent: false,
        }))
        .map_err(|_| anyhow::anyhow!("C01 application status already installed"))
}

fn update(recovered: bool, listening: Option<OwnedFd>, failed: bool) -> Result<()> {
    if let Some(status) = APPLICATION.get() {
        let mut status = status
            .lock()
            .map_err(|_| anyhow::anyhow!("C01 status poisoned"))?;
        if failed {
            send(&status.control, b"FAILED")?;
            anyhow::bail!("C01 protected recovery failed");
        }
        status.recovered |= recovered;
        if status.listening.is_none() {
            status.listening = listening;
        }
        if status.recovered && status.listening.is_some() && !status.sent {
            let ready = serde_json::to_vec(&serde_json::json!({
                "status": "APP_READY",
                "listener_fd": status.listening.as_ref().unwrap().as_raw_fd(),
            }))?;
            send(&status.control, &ready)?;
            status.sent = true;
        }
    }
    Ok(())
}

pub(super) fn application_recovered(ok: bool) -> Result<()> {
    update(ok, None, !ok)
}
pub(crate) fn application_listening(listener: &impl std::os::fd::AsFd) -> Result<()> {
    // Retain the exact socket until process retirement; an FD number alone can
    // be recycled before the root supervisor duplicates it with pidfd_getfd.
    if APPLICATION.get().is_none() {
        return Ok(());
    }
    update(false, Some(listener.as_fd().try_clone_to_owned()?), false)
}

pub(super) fn now() -> Result<u64> {
    let mut value: libc::timespec = unsafe { std::mem::zeroed() };
    ensure!(
        unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut value) } == 0 && value.tv_sec >= 0,
        "C01 setup clock unavailable"
    );
    (value.tv_sec as u64)
        .checked_mul(1_000_000_000)
        .and_then(|s| s.checked_add(value.tv_nsec as u64))
        .context("C01 setup clock overflow")
}

pub(super) fn wait(fd: &OwnedFd, end: u64) -> Result<()> {
    loop {
        ensure!(now()? < end, "C01 setup deadline expired");
        let mut poll = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let result = unsafe { libc::poll(&mut poll, 1, 50) };
        ensure!(now()? < end, "C01 setup deadline expired");
        if result < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        ensure!(result >= 0, "C01 setup poll failed");
        if result > 0 {
            ensure!(
                poll.revents == libc::POLLIN,
                "C01 setup channel disconnected"
            );
            return Ok(());
        }
    }
}

pub(super) fn check_admin(peer: &Peer) -> Result<()> {
    ensure!(
        peer.pid > 1
            && peer.pid != unsafe { libc::getpid() }
            && peer.uid == unsafe { libc::geteuid() }
            && peer.gid == unsafe { libc::getegid() },
        "C01 recovery administrator identity refused"
    );
    Ok(())
}

pub(super) fn require_listener(listener: &OwnedFd) -> Result<()> {
    let mut value = 0i32;
    let mut size = std::mem::size_of_val(&value) as libc::socklen_t;
    ensure!(
        unsafe {
            libc::getsockopt(
                listener.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_ACCEPTCONN,
                (&mut value as *mut i32).cast(),
                &mut size,
            )
        } == 0
            && value == 1,
        "C01 staged administrator listener required"
    );
    // Nonblocking accept even if readiness was spurious or a peer disappeared.
    let flags = unsafe { libc::fcntl(listener.as_raw_fd(), libc::F_GETFL) };
    ensure!(
        flags >= 0
            && unsafe {
                libc::fcntl(
                    listener.as_raw_fd(),
                    libc::F_SETFL,
                    flags | libc::O_NONBLOCK,
                )
            } == 0,
        "C01 staged listener flags failed"
    );
    Ok(())
}

pub(super) fn accept_administrator(
    control: &OwnedFd,
    listener: OwnedFd,
) -> Result<(OwnedFd, Peer)> {
    // This is a setup budget, not the fresh observation/challenge budget. No
    // observation is loaded or reanchored here. FD3's peer is the root parent.
    let end = now()?
        .checked_add(120_000_000_000)
        .context("C01 setup deadline overflow")?;
    wait(control, end)?;
    let mut bytes = [0u8; 257];
    let count = unsafe {
        libc::recv(
            control.as_raw_fd(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            libc::MSG_DONTWAIT | libc::MSG_TRUNC,
        )
    };
    ensure!(
        count > 0 && count <= 256,
        "C01 staged administrator grant refused"
    );
    let peer: Peer = serde_json::from_slice(&bytes[..count as usize])?;
    check_admin(&peer)?;
    wait(&listener, end)?;
    let fd = unsafe {
        libc::accept4(
            listener.as_raw_fd(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            libc::SOCK_CLOEXEC,
        )
    };
    ensure!(fd >= 0, "C01 administrator connection missing");
    let channel = unsafe { OwnedFd::from_raw_fd(fd) };
    crate::federation::platform_clock::independent_driver::check_peer(&channel, peer.identity())?;
    Ok((channel, peer))
}

/// A power request can arrive while the collector is still waiting for a new
/// network reference. Revoke through the same mutable owner before accepting
/// an administrator; do not wait for a readiness timeout or mint an approval.
pub(super) fn epoch_administrator_control(
    control: &OwnedFd,
    authority: &mut service::AuthorityService,
) -> Result<()> {
    let end = now()?
        .checked_add(120_000_000_000)
        .context("epoch setup deadline overflow")?;
    wait(control, end)?;
    let mut bytes = [0u8; 32];
    let count = unsafe {
        libc::recv(
            control.as_raw_fd(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            libc::MSG_PEEK | libc::MSG_TRUNC,
        )
    };
    if count == 12 && &bytes[..12] == b"SLEEP_REVOKE" {
        let count = unsafe {
            libc::recv(
                control.as_raw_fd(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
                libc::MSG_TRUNC,
            )
        };
        ensure!(count == 12, "epoch control changed");
        let result = authority.revoke_for_sleep();
        send(
            control,
            if result.is_ok() {
                b"EPOCH_REVOKED"
            } else {
                b"REVOKE_UNCERTAIN"
            },
        )?;
        result?;
        anyhow::bail!("epoch revoked during startup; fresh lifetime required");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (OwnedFd, OwnedFd) {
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
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    #[test]
    fn readiness_needs_recovery_and_listener_and_failure_is_terminal() {
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        let (parent, child) = pair();
        install_application(child).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        application_listening(&listener).unwrap();
        let mut bytes = [0u8; 128];
        assert_eq!(
            unsafe {
                libc::recv(
                    parent.as_raw_fd(),
                    bytes.as_mut_ptr().cast(),
                    bytes.len(),
                    libc::MSG_DONTWAIT,
                )
            },
            -1
        );
        application_recovered(true).unwrap();
        let count = unsafe {
            libc::recv(
                parent.as_raw_fd(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
                libc::MSG_DONTWAIT,
            )
        };
        let ready: serde_json::Value = serde_json::from_slice(&bytes[..count as usize]).unwrap();
        assert_eq!(ready["status"], "APP_READY");
        let fd = ready["listener_fd"].as_i64().unwrap() as i32;
        assert!(unsafe { libc::fcntl(fd, libc::F_GETFD) } >= 0);
        application_listening(&listener).unwrap();
        assert_eq!(
            unsafe {
                libc::recv(
                    parent.as_raw_fd(),
                    bytes.as_mut_ptr().cast(),
                    bytes.len(),
                    libc::MSG_DONTWAIT,
                )
            },
            -1
        );
        assert!(application_recovered(false).is_err());
        let count = unsafe {
            libc::recv(
                parent.as_raw_fd(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
                libc::MSG_DONTWAIT,
            )
        };
        assert_eq!(&bytes[..count as usize], b"FAILED");
    }

    #[test]
    fn staged_administrator_requires_listening_capability_and_distinct_pid() {
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        let (connected, _) = pair();
        assert!(require_listener(&connected).is_err());
        assert!(check_admin(&Peer {
            pid: unsafe { libc::getpid() },
            uid: 0,
            gid: 0
        })
        .is_err());
        assert!(check_admin(&Peer {
            pid: 42,
            uid: u32::MAX,
            gid: 0
        })
        .is_err());
    }

    #[test]
    #[ignore = "requires fresh native artifact and isolated synthetic authority store"]
    fn staged_authority_process() {
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        assert_eq!(unsafe { libc::geteuid() }, 0);
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let store = root.path().join("store");
        std::fs::create_dir(&data).unwrap();
        std::fs::create_dir(&store).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700)).unwrap();
        let binding = Binding {
            local_identity: [1; 32],
            incarnation: [2; 32],
            reader_schema: 2,
            writer_schema: 2,
        };
        drop(service::AuthorityStore::provision(&store, [7; 32], binding).unwrap());
        for path in [&store, &store.join("anchor")] {
            let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
            assert_eq!(unsafe { libc::chown(name.as_ptr(), 60002, 60002) }, 0);
        }
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/regression/c01-staged-authority.py");
        let status = std::process::Command::new("/usr/bin/python3")
            .arg("-B")
            .arg(fixture)
            .arg(std::env::var_os("ARCHY_TEST_C01_BINARY").unwrap())
            .arg(root.path())
            .status()
            .unwrap();
        assert!(status.success(), "staged authority process fixture failed");
    }
}
