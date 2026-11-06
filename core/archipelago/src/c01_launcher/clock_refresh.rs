//! Normal FD3 clock-only handover. No lifecycle/power grant, key transfer,
//! pathname discovery, or helper-created application socket is accepted.
use super::*;
use std::sync::MutexGuard;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Configuration {
    pub version: u32,
    pub address: String,
}
impl Configuration {
    pub(crate) fn validate(&self) -> Result<()> {
        let suffix = self
            .address
            .strip_prefix("archy-c01-authority-")
            .context("clock refresh address prefix")?;
        ensure!(
            self.version == 1
                && suffix.len() == 32
                && suffix
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
            "clock refresh address/version"
        );
        Ok(())
    }
}

pub(super) fn passcred(fd: &OwnedFd) -> Result<()> {
    let one = 1i32;
    ensure!(
        unsafe {
            libc::setsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PASSCRED,
                (&one as *const i32).cast(),
                std::mem::size_of_val(&one) as _,
            )
        } == 0,
        "clock control credentials unavailable"
    );
    Ok(())
}
pub(super) fn receive_parent(fd: &OwnedFd, end: u64) -> Result<Vec<u8>> {
    let parent = PeerIdentity {
        pid: unsafe { libc::getppid() },
        uid: 0,
        gid: 0,
    };
    crate::federation::platform_clock::independent_driver::check_peer(fd, parent)?;
    stage::wait(fd, end)?;
    let mut bytes = [0u8; 8193];
    let mut ancillary = [0usize; 32];
    let mut iov = libc::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: bytes.len(),
    };
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = ancillary.as_mut_ptr().cast();
    msg.msg_controllen = std::mem::size_of_val(&ancillary);
    let n = unsafe {
        libc::recvmsg(
            fd.as_raw_fd(),
            &mut msg,
            libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC,
        )
    };
    let mut credentials = None;
    let mut foreign = false;
    unsafe {
        let mut header = libc::CMSG_FIRSTHDR(&msg);
        while !header.is_null() {
            if (*header).cmsg_level == libc::SOL_SOCKET
                && (*header).cmsg_type == libc::SCM_CREDENTIALS
                && (*header).cmsg_len
                    == libc::CMSG_LEN(std::mem::size_of::<libc::ucred>() as _) as usize
                && credentials.is_none()
            {
                credentials = Some(std::ptr::read_unaligned(
                    libc::CMSG_DATA(header).cast::<libc::ucred>(),
                ));
            } else {
                foreign = true;
                if (*header).cmsg_level == libc::SOL_SOCKET
                    && (*header).cmsg_type == libc::SCM_RIGHTS
                {
                    let base = libc::CMSG_LEN(0) as usize;
                    if (*header).cmsg_len >= base {
                        for i in 0..((*header).cmsg_len - base) / std::mem::size_of::<i32>() {
                            libc::close(std::ptr::read_unaligned(
                                libc::CMSG_DATA(header).cast::<i32>().add(i),
                            ));
                        }
                    }
                }
            }
            header = libc::CMSG_NXTHDR(&msg, header);
        }
    }
    ensure!(
        n > 0 && n <= 8192 && !foreign && msg.msg_flags & !libc::MSG_CMSG_CLOEXEC == 0,
        "clock control framing"
    );
    let credential = credentials.context("clock control credential missing")?;
    ensure!(
        credential.pid == parent.pid
            && credential.uid == 0
            && credential.gid == 0
            && stage::now()? < end,
        "clock control sender/deadline"
    );
    Ok(bytes[..n as usize].to_vec())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Command {
    pub command: String,
    pub sequence: u64,
    pub nonce: [u8; 32],
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    status: String,
    sequence: u64,
    nonce: [u8; 32],
}
fn reply(fd: &OwnedFd, end: u64, expected: &str, sequence: u64, nonce: [u8; 32]) -> Result<()> {
    let message: Reply = serde_json::from_slice(&receive_parent(fd, end)?)?;
    ensure!(
        message.status == expected && message.sequence == sequence && message.nonce == nonce,
        "clock control replay/foreign phase"
    );
    Ok(())
}
fn send_status(fd: &OwnedFd, status: &str, sequence: u64, nonce: [u8; 32]) -> Result<()> {
    stage::send(
        fd,
        &serde_json::to_vec(
            &serde_json::json!({"status":status,"sequence":sequence,"nonce":nonce}),
        )?,
    )
}
fn connect(configuration: &Configuration, peer: PeerIdentity) -> Result<OwnedFd> {
    configuration.validate()?;
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
    ensure!(raw >= 0, "clock refresh socket allocation");
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as _;
    let bytes = configuration.address.as_bytes();
    ensure!(
        bytes.len() + 1 <= address.sun_path.len(),
        "clock address length"
    );
    for (dst, src) in address.sun_path[1..].iter_mut().zip(bytes) {
        *dst = *src as _;
    }
    let len = std::mem::offset_of!(libc::sockaddr_un, sun_path) + 1 + bytes.len();
    ensure!(
        unsafe {
            libc::connect(
                fd.as_raw_fd(),
                (&address as *const libc::sockaddr_un).cast(),
                len as _,
            )
        } == 0,
        "clock refresh connect refused"
    );
    crate::federation::platform_clock::independent_driver::check_peer(&fd, peer)?;
    Ok(fd)
}

/// Holds the normal APP_READY status mutex through quiescence/installation.
/// Thus startup cannot advertise readiness in the middle of a clock handover.
pub(crate) struct Attempt {
    status: MutexGuard<'static, stage::ApplicationStatus>,
    channel: Option<OwnedFd>,
    nonce: [u8; 32],
    sequence: u64,
    complete: bool,
}
impl Attempt {
    pub(crate) fn channel(&mut self) -> Result<OwnedFd> {
        self.channel
            .take()
            .context("clock channel already consumed")
    }
    pub(crate) fn complete(mut self) -> Result<()> {
        send_status(
            &self.status.control,
            "CLOCK_RESUMED",
            self.sequence,
            self.nonce,
        )?;
        self.complete = true;
        Ok(())
    }
}
impl Drop for Attempt {
    fn drop(&mut self) {
        if !self.complete {
            let _ = send_status(
                &self.status.control,
                "CLOCK_REFRESH_FAILED",
                self.sequence,
                self.nonce,
            );
        }
    }
}
pub(crate) fn begin(configuration: &Configuration, peer: PeerIdentity) -> Result<Attempt> {
    configuration.validate()?;
    let mut status = stage::APPLICATION
        .get()
        .context("staged parent control missing")?
        .lock()
        .map_err(|_| anyhow::anyhow!("parent status poisoned"))?;
    status.clock_sequence = status
        .clock_sequence
        .checked_add(1)
        .context("clock refresh sequence exhausted")?;
    let sequence = status.clock_sequence;
    let mut nonce = [0; 32];
    crate::entropy::draw_key_bytes(&mut rand::rngs::OsRng, &mut nonce)
        .map_err(|_| anyhow::anyhow!("clock refresh entropy unavailable"))?;
    ensure!(nonce != [0; 32], "clock refresh nonce unavailable");
    let mut attempt = Attempt {
        status,
        channel: None,
        nonce,
        sequence,
        complete: false,
    };
    let end = stage::now()?
        .checked_add(120_000_000_000)
        .context("clock refresh setup overflow")?;
    send_status(&attempt.status.control, "CLOCK_REFRESH", sequence, nonce)?;
    reply(
        &attempt.status.control,
        end,
        "CLOCK_CONNECT",
        sequence,
        nonce,
    )?;
    attempt.channel = Some(connect(configuration, peer)?);
    send_status(&attempt.status.control, "CLOCK_CONNECTED", sequence, nonce)?;
    reply(
        &attempt.status.control,
        end,
        "CLOCK_AUTHORIZED",
        sequence,
        nonce,
    )?;
    Ok(attempt)
}

pub(crate) fn failed() {
    let _ = stage::application_recovered(false);
}

pub(super) fn authority_handover(
    authority: &mut service::AuthorityService,
    session: &mut service::Session,
    listener: &OwnedFd,
    control: &OwnedFd,
    app: PeerIdentity,
    binding: &Binding,
    command: Command,
    last: &mut u64,
) -> Result<()> {
    ensure!(
        command.command == "CLOCK_REFRESH"
            && command.sequence == last.checked_add(1).context("clock sequence exhausted")?
            && command.nonce != [0; 32],
        "clock refresh command replay"
    );
    *last = command.sequence; // consumed on failure as well
    authority.retire_for_refresh(session)?;
    send_status(control, "CLOCK_RETIRED", command.sequence, command.nonce)?;
    let end = stage::now()?
        .checked_add(120_000_000_000)
        .context("clock handover overflow")?;
    stage::epoch_administrator_control(control, authority)?;
    let accepted: Command = serde_json::from_slice(&receive_parent(control, end)?)?;
    ensure!(
        accepted.command == "CLOCK_ACCEPT"
            && accepted.sequence == command.sequence
            && accepted.nonce == command.nonce,
        "clock accept replay"
    );
    stage::wait(listener, end)?;
    let fd = unsafe {
        libc::accept4(
            listener.as_raw_fd(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            libc::SOCK_CLOEXEC,
        )
    };
    ensure!(fd >= 0, "clock application connection missing");
    *session =
        service::Session::from_launcher(unsafe { OwnedFd::from_raw_fd(fd) }, app, binding.clone())?;
    let challenge = authority.prepare_epoch_recovery(session)?;
    stage::send(
        control,
        &serde_json::to_vec(
            &serde_json::json!({"status":"CLOCK_CONTEXT","sequence":command.sequence,"nonce":command.nonce,"challenge":challenge}),
        )?,
    )?;
    stage::epoch_administrator_control(control, authority)?;
    let (admin, peer) = stage::accept_administrator(control, listener.try_clone()?)?;
    authority.authorize_epoch_recovery(admin, peer.identity(), session)?;
    send_status(control, "CLOCK_AUTHORIZED", command.sequence, command.nonce)
}

#[cfg(test)]
#[path = "clock_refresh_tests.rs"]
mod tests;
