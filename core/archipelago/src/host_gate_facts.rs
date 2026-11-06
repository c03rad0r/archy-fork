//! Fixed, read-only observation of the independently owned authentication gates.
use anyhow::{ensure, Result};
use serde::Deserialize;
use std::{
    io::Read,
    net::IpAddr,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    time::Duration,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Gate {
    pub app_id: String,
    pub port: u16,
    pub target_port: u16,
    pub addresses: Vec<IpAddr>,
    pub pid: u32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Facts {
    pub policy_sha256: String,
    pub gates: Vec<Gate>,
}

pub(super) fn capture(main_pid: i32, end: Duration) -> Result<Vec<u8>> {
    use sha2::{Digest, Sha256};
    let mut policy = Vec::new();
    std::fs::File::open("/etc/archipelago-c01/endpoints.json")?
        .take(65537)
        .read_to_end(&mut policy)?;
    ensure!(policy.len() <= 65536, "endpoint policy exceeds bound");
    let policy_sha256 = format!("{:x}", Sha256::digest(&policy));
    let raw = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    ensure!(raw >= 0, "network observation socket unavailable");
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as _;
    for (slot, byte) in addr
        .sun_path
        .iter_mut()
        .zip(b"/run/archipelago-c01-network/control.sock\0")
    {
        *slot = *byte as _;
    }
    ensure!(
        unsafe {
            libc::connect(
                raw,
                (&addr as *const libc::sockaddr_un).cast(),
                std::mem::size_of_val(&addr) as _,
            )
        } == 0,
        "network owner connection unavailable"
    );
    let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of_val(&peer) as libc::socklen_t;
    ensure!(
        unsafe {
            libc::getsockopt(
                raw,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut peer as *mut libc::ucred).cast(),
                &mut len,
            )
        } == 0
            && peer.pid == main_pid
            && peer.uid == 0
            && peer.gid == 0
            && main_pid > 1,
        "network owner identity differs"
    );
    let mut peer_fd: i32 = -1;
    len = std::mem::size_of_val(&peer_fd) as _;
    ensure!(
        unsafe {
            libc::getsockopt(
                raw,
                libc::SOL_SOCKET,
                77,
                (&mut peer_fd as *mut i32).cast(),
                &mut len,
            )
        } == 0,
        "network owner pidfd unavailable"
    );
    let peer_fd = unsafe { OwnedFd::from_raw_fd(peer_fd) };
    let request = serde_json::to_vec(
        &serde_json::json!({"method":"gate-status","policy_sha256":policy_sha256}),
    )?;
    super::super::send(&fd, &request, end)?;
    let bytes = super::super::receive(&fd, end)?;
    ensure!(bytes.len() <= 8192, "public gate observation exceeds bound");
    let facts: Facts = serde_json::from_slice(&bytes)?;
    ensure!(
        facts.policy_sha256 == policy_sha256 && facts.gates.len() <= 128,
        "public gate observation binding"
    );
    for gate in &facts.gates {
        ensure!(
            gate.pid > 1
                && gate.port != 0
                && gate.target_port != 0
                && !gate.addresses.is_empty()
                && gate.addresses.len() <= 16
                && gate.app_id.len() <= 64,
            "public gate observation bounds"
        );
    }
    let mut poll = libc::pollfd {
        fd: peer_fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    ensure!(
        unsafe { libc::poll(&mut poll, 1, 0) } == 0,
        "network owner exited during observation"
    );
    Ok(bytes.to_vec())
}
