//! Authenticated setup statuses on the retained root-parent FD3.
use super::*;
use std::sync::{Mutex, OnceLock};

struct ApplicationStatus { control: OwnedFd, recovered: bool, listening: bool, sent: bool }
static APPLICATION: OnceLock<Mutex<ApplicationStatus>> = OnceLock::new();

pub(super) fn send(control: &OwnedFd, bytes: &[u8]) -> Result<()> {
    ensure!(unsafe { libc::send(control.as_raw_fd(), bytes.as_ptr().cast(), bytes.len(),
        libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL) } == bytes.len() as isize,
        "C01 supervisor status delivery failed");
    Ok(())
}

pub(super) fn install_application(control: OwnedFd) -> Result<()> {
    APPLICATION.set(Mutex::new(ApplicationStatus { control, recovered: false, listening: false, sent: false }))
        .map_err(|_| anyhow::anyhow!("C01 application status already installed"))
}

fn update(recovered: bool, listening: bool, failed: bool) -> Result<()> {
    if let Some(status) = APPLICATION.get() {
        let mut status = status.lock().map_err(|_| anyhow::anyhow!("C01 status poisoned"))?;
        if failed { send(&status.control, b"FAILED")?; anyhow::bail!("C01 protected recovery failed"); }
        status.recovered |= recovered;
        status.listening |= listening;
        if status.recovered && status.listening && !status.sent {
            send(&status.control, b"APP_READY")?;
            status.sent = true;
        }
    }
    Ok(())
}

pub(super) fn application_recovered(ok: bool) -> Result<()> { update(ok, false, !ok) }
pub(crate) fn application_listening() -> Result<()> { update(false, true, false) }

fn now() -> Result<u64> {
    let mut value: libc::timespec = unsafe { std::mem::zeroed() };
    ensure!(unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut value) } == 0 && value.tv_sec >= 0,
        "C01 setup clock unavailable");
    (value.tv_sec as u64).checked_mul(1_000_000_000).and_then(|s| s.checked_add(value.tv_nsec as u64))
        .context("C01 setup clock overflow")
}

fn wait(fd: &OwnedFd, end: u64) -> Result<()> {
    loop {
        ensure!(now()? < end, "C01 setup deadline expired");
        let mut poll = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let result = unsafe { libc::poll(&mut poll, 1, 50) };
        ensure!(now()? < end, "C01 setup deadline expired");
        if result < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted { continue; }
        ensure!(result >= 0, "C01 setup poll failed");
        if result > 0 {
            ensure!(poll.revents == libc::POLLIN, "C01 setup channel disconnected");
            return Ok(());
        }
    }
}

pub(super) fn check_admin(peer: &Peer) -> Result<()> {
    ensure!(peer.pid > 1 && peer.pid != unsafe { libc::getpid() } &&
        peer.uid == unsafe { libc::geteuid() } && peer.gid == unsafe { libc::getegid() },
        "C01 recovery administrator identity refused");
    Ok(())
}

pub(super) fn require_listener(listener: &OwnedFd) -> Result<()> {
    let mut value = 0i32;
    let mut size = std::mem::size_of_val(&value) as libc::socklen_t;
    ensure!(unsafe { libc::getsockopt(listener.as_raw_fd(), libc::SOL_SOCKET, libc::SO_ACCEPTCONN,
        (&mut value as *mut i32).cast(), &mut size) } == 0 && value == 1,
        "C01 staged administrator listener required");
    // Nonblocking accept even if readiness was spurious or a peer disappeared.
    let flags = unsafe { libc::fcntl(listener.as_raw_fd(), libc::F_GETFL) };
    ensure!(flags >= 0 && unsafe { libc::fcntl(listener.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } == 0,
        "C01 staged listener flags failed");
    Ok(())
}

pub(super) fn accept_administrator(control: &OwnedFd, listener: OwnedFd) -> Result<(OwnedFd, Peer)> {
    // This is a setup budget, not the fresh observation/challenge budget. No
    // observation is loaded or reanchored here. FD3's peer is the root parent.
    let end = now()?.checked_add(120_000_000_000).context("C01 setup deadline overflow")?;
    wait(control, end)?;
    let mut bytes = [0u8; 257];
    let count = unsafe { libc::recv(control.as_raw_fd(), bytes.as_mut_ptr().cast(), bytes.len(),
        libc::MSG_DONTWAIT | libc::MSG_TRUNC) };
    ensure!(count > 0 && count <= 256, "C01 staged administrator grant refused");
    let peer: Peer = serde_json::from_slice(&bytes[..count as usize])?;
    check_admin(&peer)?;
    wait(&listener, end)?;
    let fd = unsafe { libc::accept4(listener.as_raw_fd(), std::ptr::null_mut(), std::ptr::null_mut(), libc::SOCK_CLOEXEC) };
    ensure!(fd >= 0, "C01 administrator connection missing");
    let channel = unsafe { OwnedFd::from_raw_fd(fd) };
    crate::federation::platform_clock::independent_driver::check_peer(&channel, peer.identity())?;
    Ok((channel, peer))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (OwnedFd, OwnedFd) {
        let mut fds = [-1; 2];
        assert_eq!(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0, fds.as_mut_ptr()) }, 0);
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    #[test]
    fn readiness_needs_recovery_and_listener_and_failure_is_terminal() {
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        let (parent, child) = pair();
        install_application(child).unwrap();
        application_listening().unwrap();
        let mut bytes = [0u8; 32];
        assert_eq!(unsafe { libc::recv(parent.as_raw_fd(), bytes.as_mut_ptr().cast(), bytes.len(), libc::MSG_DONTWAIT) }, -1);
        application_recovered(true).unwrap();
        let count = unsafe { libc::recv(parent.as_raw_fd(), bytes.as_mut_ptr().cast(), bytes.len(), libc::MSG_DONTWAIT) };
        assert_eq!(&bytes[..count as usize], b"APP_READY");
        application_listening().unwrap();
        assert_eq!(unsafe { libc::recv(parent.as_raw_fd(), bytes.as_mut_ptr().cast(), bytes.len(), libc::MSG_DONTWAIT) }, -1);
        assert!(application_recovered(false).is_err());
        let count = unsafe { libc::recv(parent.as_raw_fd(), bytes.as_mut_ptr().cast(), bytes.len(), libc::MSG_DONTWAIT) };
        assert_eq!(&bytes[..count as usize], b"FAILED");
    }

    #[test]
    fn staged_administrator_requires_listening_capability_and_distinct_pid() {
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        let (connected, _) = pair();
        assert!(require_listener(&connected).is_err());
        assert!(check_admin(&Peer { pid: unsafe { libc::getpid() }, uid: 0, gid: 0 }).is_err());
        assert!(check_admin(&Peer { pid: 42, uid: u32::MAX, gid: 0 }).is_err());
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
        let binding = Binding { local_identity: [1; 32], incarnation: [2; 32], reader_schema: 2, writer_schema: 2 };
        drop(service::AuthorityStore::provision(&store, [7; 32], binding).unwrap());
        for path in [&store, &store.join("anchor")] {
            let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
            assert_eq!(unsafe { libc::chown(name.as_ptr(), 60002, 60002) }, 0);
        }
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/regression/c01-staged-authority.py");
        let status = std::process::Command::new("/usr/bin/python3").arg("-B").arg(fixture)
            .arg(std::env::var_os("ARCHY_TEST_C01_BINARY").unwrap()).arg(root.path()).status().unwrap();
        assert!(status.success(), "staged authority process fixture failed");
    }
}
