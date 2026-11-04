//! One-shot File Browser descriptor admission in the runtime's rootless userns.
//! FD0 is a private inherited packet channel, routed as stdin by the existing
//! runtime proxy. No root executor, listener, shell, or pathname read fallback.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::unix::AsyncFd, time::Instant};

const MAX_PACKET: usize = 8192;
const WAIT: Duration = Duration::from_secs(30);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u8,
    nonce: String,
    root: PathBuf,
    device: u64,
    inode: u64,
    relative: PathBuf,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    version: u8,
    nonce: String,
    device: u64,
    inode: u64,
}

/// Pin even a mode0700 source directory without reading/searching inside it.
/// Every ancestor lookup is no-follow; no canonicalize-and-reopen step exists.
pub(crate) fn pin_root(path: &Path) -> Result<File> {
    ensure!(path.is_absolute(), "Runtime read root must be absolute");
    let mut root = crate::media_registration::open_directory(Path::new("/"))?;
    for part in path.components() {
        match part {
            Component::RootDir => {}
            Component::Normal(name) => {
                root = crate::media_registration::open_at(
                    &root,
                    name.to_str().context("Runtime root encoding")?,
                    libc::O_PATH | libc::O_DIRECTORY,
                    0,
                )?
            }
            _ => anyhow::bail!("Runtime root traversal refused"),
        }
    }
    Ok(root)
}

fn validate(request: &Request, root: &File) -> Result<()> {
    ensure!(
        request.version == 1
            && request.nonce.len() == 64
            && request.nonce.bytes().all(|b| b.is_ascii_hexdigit()),
        "Runtime read request binding refused"
    );
    // This is the sole filesystem source delegated by content_server. A future
    // Work/other source needs explicit admission, never an arbitrary root path.
    ensure!(
        request.root.file_name() == Some(std::ffi::OsStr::new("filebrowser"))
            && request.root.is_absolute()
            && request
                .root
                .components()
                .all(|c| matches!(c, Component::RootDir | Component::Normal(_))),
        "Runtime read source class refused"
    );
    ensure!(
        !request.relative.as_os_str().is_empty()
            && request
                .relative
                .components()
                .all(|c| matches!(c, Component::Normal(_))),
        "Runtime read selection refused"
    );
    let flags = unsafe { libc::fcntl(root.as_raw_fd(), libc::F_GETFL) };
    let meta = root.metadata()?;
    ensure!(
        flags >= 0
            && flags & libc::O_PATH != 0
            && meta.is_dir()
            && (meta.dev(), meta.ino()) == (request.device, request.inode),
        "Runtime read root capability mismatch"
    );
    Ok(())
}

fn packet_channel(fd: i32) -> Result<()> {
    let mut kind: libc::c_int = 0;
    let mut size = std::mem::size_of_val(&kind) as libc::socklen_t;
    ensure!(
        unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_TYPE,
                (&mut kind as *mut libc::c_int).cast(),
                &mut size,
            )
        } == 0
            && kind == libc::SOCK_SEQPACKET,
        "Private runtime packet channel required"
    );
    let timeout = libc::timeval {
        tv_sec: WAIT.as_secs() as _,
        tv_usec: 0,
    };
    for option in [libc::SO_RCVTIMEO, libc::SO_SNDTIMEO] {
        ensure!(
            unsafe {
                libc::setsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    option,
                    (&timeout as *const libc::timeval).cast(),
                    std::mem::size_of_val(&timeout) as _,
                )
            } == 0,
            "Runtime packet deadline unavailable"
        );
    }
    Ok(())
}

fn send(fd: i32, bytes: &[u8], right: i32) -> std::io::Result<()> {
    if bytes.is_empty() || bytes.len() > MAX_PACKET {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Runtime packet size",
        ));
    }
    let mut control = [0usize; 8];
    let mut io = libc::iovec {
        iov_base: bytes.as_ptr() as *mut _,
        iov_len: bytes.len(),
    };
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut io;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = unsafe { libc::CMSG_SPACE(std::mem::size_of::<i32>() as _) } as usize;
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<i32>() as _) as usize;
        std::ptr::write_unaligned(libc::CMSG_DATA(header).cast::<i32>(), right);
        let count = libc::sendmsg(fd, &message, libc::MSG_NOSIGNAL);
        if count < 0 {
            return Err(std::io::Error::last_os_error());
        }
        if count != bytes.len() as isize {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "Runtime capability send incomplete",
            ));
        }
    }
    Ok(())
}

fn receive(fd: i32) -> std::io::Result<(Vec<u8>, File)> {
    let mut bytes = vec![0u8; MAX_PACKET];
    let mut control = [0usize; 32];
    let mut io = libc::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: bytes.len(),
    };
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut io;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = std::mem::size_of_val(&control);
    let count = unsafe { libc::recvmsg(fd, &mut message, libc::MSG_CMSG_CLOEXEC) };
    if count < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // Own all installed rights BEFORE rejecting truncation/extra controls.
    let mut rights = Vec::new();
    let mut unexpected = false;
    unsafe {
        let mut header = libc::CMSG_FIRSTHDR(&message);
        while !header.is_null() {
            if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
                let length = (*header)
                    .cmsg_len
                    .saturating_sub(libc::CMSG_LEN(0) as usize);
                for index in 0..length / std::mem::size_of::<i32>() {
                    rights.push(OwnedFd::from_raw_fd(std::ptr::read_unaligned(
                        libc::CMSG_DATA(header).cast::<i32>().add(index),
                    )));
                }
            } else {
                unexpected = true;
            }
            header = libc::CMSG_NXTHDR(&message, header);
        }
    }
    if count <= 0
        || unexpected
        || message.msg_flags & !libc::MSG_CMSG_CLOEXEC != 0
        || rights.len() != 1
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Runtime capability packet truncated, closed or malformed",
        ));
    }
    bytes.truncate(count as usize);
    Ok((bytes, File::from(rights.pop().unwrap())))
}

fn async_channel(channel: OwnedFd) -> Result<AsyncFd<OwnedFd>> {
    packet_channel(channel.as_raw_fd())?;
    let flags = unsafe { libc::fcntl(channel.as_raw_fd(), libc::F_GETFL) };
    ensure!(
        flags >= 0
            && unsafe { libc::fcntl(channel.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) }
                == 0,
        "Runtime nonblocking channel unavailable"
    );
    Ok(AsyncFd::new(channel)?)
}

async fn send_async(channel: &AsyncFd<OwnedFd>, bytes: &[u8], right: &File) -> std::io::Result<()> {
    loop {
        let mut ready = channel.writable().await?;
        match ready.try_io(|channel| send(channel.get_ref().as_raw_fd(), bytes, right.as_raw_fd()))
        {
            Ok(result) => return result,
            Err(_) => continue,
        }
    }
}

async fn receive_async(channel: &AsyncFd<OwnedFd>) -> std::io::Result<(Vec<u8>, File)> {
    loop {
        let mut ready = channel.readable().await?;
        match ready.try_io(|channel| receive(channel.get_ref().as_raw_fd())) {
            Ok(result) => return result,
            Err(_) => continue,
        }
    }
}

// All manager capabilities belong to this future, never to a detached worker.
// Dropping it (including timeout) closes the endpoint and any unsent root or
// received right immediately. Only this endpoint is nonblocking: the inherited
// helper endpoint still uses the synchronous, bounded one-shot protocol.
async fn packet_transaction(
    parent: OwnedFd,
    root: File,
    request: Request,
    deadline: Instant,
) -> Result<File> {
    tokio::time::timeout_at(deadline, async move {
        ensure!(Instant::now() < deadline, "Runtime reader deadline");
        let parent = async_channel(parent)?;
        send_async(&parent, &serde_json::to_vec(&request)?, &root).await?;
        drop(root);
        let (bytes, file) = receive_async(&parent).await?;
        let reply: Reply = serde_json::from_slice(&bytes)?;
        ensure!(
            reply.version == 1
                && reply.nonce == request.nonce
                && (reply.device, reply.inode) == (request.device, request.inode),
            "Runtime read response binding mismatch"
        );
        let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
        ensure!(
            flags >= 0
                && flags & libc::O_ACCMODE == libc::O_RDONLY
                && flags & libc::O_PATH == 0
                && file.metadata()?.is_file(),
            "Runtime reader did not return a read-only regular file"
        );
        // timeout_at can poll a ready inner future before observing its timer.
        // Never accept an already queued reply after the absolute deadline.
        ensure!(Instant::now() < deadline, "Runtime reader deadline");
        Ok(file)
    })
    .await
    .context("Runtime reader deadline")?
}

fn rootless_namespace() -> Result<()> {
    ensure!(
        unsafe { libc::geteuid() } == 0 && unsafe { libc::getegid() } == 0,
        "Runtime reader requires rootless userns root"
    );
    for path in ["/proc/self/uid_map", "/proc/self/gid_map"] {
        let map = std::fs::read_to_string(path)?;
        ensure!(
            !map.is_empty() && map.len() < 4096,
            "Runtime reader mapping unavailable"
        );
        for row in map.lines() {
            let values = row
                .split_whitespace()
                .map(str::parse::<u64>)
                .collect::<std::result::Result<Vec<_>, _>>()?;
            ensure!(
                values.len() == 3 && values[1] > 0 && values[2] > 0,
                "Host-root runtime reader refused"
            );
        }
    }
    Ok(())
}

/// Fixed early CLI, before Tokio/config/identity. It receives exactly one pinned
/// directory and one relative selection, returns one readable regular-file FD,
/// and exits. The inherited socket is private; no public endpoint is created.
pub(crate) fn run_reader() -> Result<()> {
    ensure!(
        std::env::args_os().len() == 2,
        "Runtime reader accepts no path arguments"
    );
    rootless_namespace()?;
    ensure!(
        unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } == 0,
        "Runtime reader inspection exclusion failed"
    );
    serve(0)
}

fn serve(channel: i32) -> Result<()> {
    packet_channel(channel)?;
    let (bytes, pinned) = receive(channel)?;
    let request: Request = serde_json::from_slice(&bytes)?;
    validate(&request, &pinned)?;
    // The received idmapped manager-view root may have unmapped ownership here.
    // Obtain the runtime's OWN view, then require the exact pinned inode before
    // any child lookup/read. Symlink/ancestor replacement cannot redirect it.
    let own_root = pin_root(&request.root)?;
    validate(&request, &own_root)?;
    let file = crate::media_registration::open_cloud_file(&own_root, &request.relative)?;
    let reply = Reply {
        version: 1,
        nonce: request.nonce,
        device: request.device,
        inode: request.inode,
    };
    Ok(send(
        channel,
        &serde_json::to_vec(&reply)?,
        file.as_raw_fd(),
    )?)
}

pub(crate) async fn read(root: File, root_path: PathBuf, relative: PathBuf) -> Result<File> {
    let helper = std::env::current_exe()?;
    #[cfg(test)]
    let helper = if std::env::var_os("ARCHY_RUNTIME_READ_ROLE").is_some() {
        ensure!(
            std::env::var("ARCHY_TEST_ISOLATED").as_deref() == Ok("1"),
            "isolated reader fixture required"
        );
        PathBuf::from("/opt/read-helper")
    } else {
        helper
    };
    read_with_helper(root, root_path, relative, helper).await
}

async fn read_with_helper(
    root: File,
    root_path: PathBuf,
    relative: PathBuf,
    helper: PathBuf,
) -> Result<File> {
    use rand::RngCore;
    let mut nonce = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let meta = root.metadata()?;
    let request = Request {
        version: 1,
        nonce: hex::encode(nonce),
        root: root_path,
        device: meta.dev(),
        inode: meta.ino(),
        relative,
    };
    validate(&request, &root)?;
    let mut pair = [-1; 2];
    ensure!(
        unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                0,
                pair.as_mut_ptr(),
            )
        } == 0,
        "Runtime read channel unavailable"
    );
    let parent = unsafe { OwnedFd::from_raw_fd(pair[0]) };
    let child = unsafe { OwnedFd::from_raw_fd(pair[1]) };
    let deadline = Instant::now() + WAIT;
    let mut child = tokio::process::Command::new("podman")
        .arg("unshare")
        .arg(helper)
        .arg("runtime-read-v1")
        .current_dir("/")
        .stdin(Stdio::from(File::from(child)))
        .stdout(Stdio::null())
        .stderr(
            if cfg!(test) && std::env::var_os("ARCHY_RUNTIME_READ_ROLE").is_some() {
                Stdio::inherit()
            } else {
                Stdio::null()
            },
        )
        .kill_on_drop(true)
        .spawn()
        .context("Starting rootless runtime reader")?;
    let file = packet_transaction(parent, root, request, deadline).await?;
    ensure!(
        tokio::time::timeout(Duration::from_secs(2), child.wait())
            .await
            .context("Runtime reader retirement deadline")??
            .success(),
        "Runtime reader failed"
    );
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn pair() -> (OwnedFd, OwnedFd) {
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
        unsafe { (OwnedFd::from_raw_fd(pair[0]), OwnedFd::from_raw_fd(pair[1])) }
    }
    fn request(path: &Path, root: &File, relative: &str) -> Request {
        let meta = root.metadata().unwrap();
        Request {
            version: 1,
            nonce: "a".repeat(64),
            root: path.to_owned(),
            device: meta.dev(),
            inode: meta.ino(),
            relative: relative.into(),
        }
    }
    fn transaction(request: &Request, root: &File) -> Result<File> {
        let (client, server) = pair();
        packet_channel(client.as_raw_fd()).unwrap();
        let worker = std::thread::spawn(move || serve(server.as_raw_fd()));
        send(
            client.as_raw_fd(),
            &serde_json::to_vec(request)?,
            root.as_raw_fd(),
        )?;
        let response = receive(client.as_raw_fd());
        let result = worker.join().unwrap();
        result?;
        let (bytes, file) = response?;
        let reply: Reply = serde_json::from_slice(&bytes)?;
        assert_eq!(reply.nonce, request.nonce);
        assert_eq!((reply.device, reply.inode), (request.device, request.inode));
        Ok(file)
    }

    fn descriptor_identity(fd: i32) -> (u64, u64) {
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::fstat(fd, &mut stat) }, 0);
        (stat.st_dev as u64, stat.st_ino as u64)
    }

    fn assert_no_descriptor(identity: (u64, u64)) {
        // Per-inode checks tolerate unrelated tests opening/closing descriptors;
        // a global /proc/self/fd count (or an old fd number) would race them.
        for entry in std::fs::read_dir("/proc/self/fd").unwrap() {
            if let Ok(meta) = std::fs::metadata(entry.unwrap().path()) {
                assert_ne!(
                    (meta.dev(), meta.ino()),
                    identity,
                    "transaction retained a descriptor"
                );
            }
        }
    }

    fn assert_peer_closed(peer: &OwnedFd) {
        let mut byte = 0u8;
        let count = unsafe {
            libc::recv(
                peer.as_raw_fd(),
                (&mut byte as *mut u8).cast(),
                1,
                libc::MSG_DONTWAIT,
            )
        };
        assert!(
            count == 0
                || (count < 0
                    && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECONNRESET)),
            "manager endpoint still open"
        );
    }

    #[tokio::test]
    async fn unpolled_transaction_drop_releases_owned_capabilities() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("filebrowser");
        std::fs::create_dir(&path).unwrap();
        let root = pin_root(&path).unwrap();
        let req = request(&path, &root, "shared");
        let (parent, peer) = pair();
        let root_id = descriptor_identity(root.as_raw_fd());
        let socket_id = descriptor_identity(parent.as_raw_fd());
        let transaction = packet_transaction(parent, root, req, Instant::now() + WAIT);
        drop(transaction);
        assert_no_descriptor(root_id);
        assert_no_descriptor(socket_id);
        assert_peer_closed(&peer);
    }

    #[tokio::test]
    async fn stalled_send_timeout_and_drop_release_unsent_capabilities() {
        for expire in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("filebrowser");
            std::fs::create_dir(&path).unwrap();
            let root = pin_root(&path).unwrap();
            let req = request(&path, &root, "shared");
            let (parent, peer) = pair();
            let root_id = descriptor_identity(root.as_raw_fd());
            let socket_id = descriptor_identity(parent.as_raw_fd());
            // Fill the send queue without rights: the real request must wait
            // before handing any root capability to the non-reading peer.
            let bytes = [0u8; MAX_PACKET];
            loop {
                let count = unsafe {
                    libc::send(
                        parent.as_raw_fd(),
                        bytes.as_ptr().cast(),
                        bytes.len(),
                        libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                    )
                };
                if count < 0 {
                    assert_eq!(
                        std::io::Error::last_os_error().kind(),
                        std::io::ErrorKind::WouldBlock
                    );
                    break;
                }
                assert_eq!(count, bytes.len() as isize);
            }
            let deadline = Instant::now() + WAIT;
            let mut transaction =
                tokio_test::task::spawn(packet_transaction(parent, root, req, deadline));
            assert!(transaction.poll().is_pending());
            // O_NONBLOCK must not spread to the helper endpoint.
            assert_eq!(
                unsafe { libc::fcntl(peer.as_raw_fd(), libc::F_GETFL) } & libc::O_NONBLOCK,
                0
            );
            if expire {
                tokio::time::pause();
                tokio::time::advance(WAIT).await;
                let error = transaction.await.unwrap_err();
                assert!(error.to_string().contains("deadline"));
                tokio::time::resume();
            } else {
                drop(transaction);
            }
            assert_no_descriptor(root_id);
            assert_no_descriptor(socket_id);
            // Drop the peer's queued filler packets; none carried capabilities.
            drop(peer);
        }
    }

    #[tokio::test]
    async fn silent_receiver_timeout_and_drop_release_capabilities_and_refuse_late_reply() {
        for expire in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("filebrowser");
            std::fs::create_dir(&path).unwrap();
            std::fs::write(path.join("shared"), b"approved").unwrap();
            let root = pin_root(&path).unwrap();
            let req = request(&path, &root, "shared");
            let reply = serde_json::to_vec(&Reply {
                version: 1,
                nonce: req.nonce.clone(),
                device: req.device,
                inode: req.inode,
            })
            .unwrap();
            let (parent, peer) = pair();
            let root_id = descriptor_identity(root.as_raw_fd());
            let socket_id = descriptor_identity(parent.as_raw_fd());
            let peer = async_channel(peer).unwrap();
            let deadline = Instant::now() + WAIT;
            let mut transaction = Box::pin(packet_transaction(parent, root, req, deadline));
            // Drive the actual manager transaction until the peer receives its
            // request, then leave the manager waiting for a reply indefinitely.
            let (_, received_root) = tokio::time::timeout(Duration::from_secs(2), async {
                tokio::select! {
                    result = &mut transaction => panic!("transaction ended before request: {result:?}"),
                    packet = receive_async(&peer) => packet.unwrap(),
                }
            }).await.unwrap();
            drop(received_root);
            assert_no_descriptor(root_id);
            if expire {
                tokio::time::pause();
                tokio::time::advance(WAIT).await;
                let error = transaction.await.unwrap_err();
                assert!(error.to_string().contains("deadline"));
                tokio::time::resume();
            } else {
                drop(transaction);
            }
            assert_no_descriptor(root_id);
            assert_no_descriptor(socket_id);
            assert_peer_closed(peer.get_ref());
            let file = File::open(path.join("shared")).unwrap();
            let file_id = descriptor_identity(file.as_raw_fd());
            assert!(
                send(peer.get_ref().as_raw_fd(), &reply, file.as_raw_fd()).is_err(),
                "late reply accepted"
            );
            drop(file);
            assert_no_descriptor(file_id);
        }
    }

    #[tokio::test]
    async fn queued_reply_after_deadline_is_rejected_and_right_is_closed() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("filebrowser");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("shared"), b"approved").unwrap();
        let root = pin_root(&path).unwrap();
        let req = request(&path, &root, "shared");
        let reply = serde_json::to_vec(&Reply {
            version: 1,
            nonce: req.nonce.clone(),
            device: req.device,
            inode: req.inode,
        })
        .unwrap();
        let (parent, peer) = pair();
        let socket_id = descriptor_identity(parent.as_raw_fd());
        let peer = async_channel(peer).unwrap();
        let deadline = Instant::now() + WAIT;
        let mut transaction = Box::pin(packet_transaction(parent, root, req, deadline));
        let (_, received_root) = tokio::select! {
            result = &mut transaction => panic!("transaction ended before request: {result:?}"),
            packet = receive_async(&peer) => packet.unwrap(),
        };
        let root_id = descriptor_identity(received_root.as_raw_fd());
        drop(received_root);
        // Do not poll the transaction while time passes. Queue a valid reply
        // before resuming it, so readiness can compete with the expired timer.
        tokio::time::pause();
        tokio::time::advance(WAIT).await;
        let file = File::open(path.join("shared")).unwrap();
        let file_id = descriptor_identity(file.as_raw_fd());
        send(peer.get_ref().as_raw_fd(), &reply, file.as_raw_fd()).unwrap();
        drop(file);
        tokio::task::yield_now().await;
        assert!(transaction
            .await
            .unwrap_err()
            .to_string()
            .contains("deadline"));
        assert_no_descriptor(root_id);
        assert_no_descriptor(socket_id);
        assert_no_descriptor(file_id);
        assert_peer_closed(peer.get_ref());
    }

    #[tokio::test]
    async fn async_transaction_preserves_one_shot_helper_and_reply_guards() {
        for attack in ["none", "nonce", "inode", "writable", "opath"] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("filebrowser");
            std::fs::create_dir(&path).unwrap();
            std::fs::write(path.join("shared"), b"approved").unwrap();
            let root = pin_root(&path).unwrap();
            let req = request(&path, &root, "shared");
            let (parent, peer) = pair();
            let worker = std::thread::spawn(move || -> Result<()> {
                if attack == "none" {
                    return serve(peer.as_raw_fd());
                }
                packet_channel(peer.as_raw_fd())?;
                let (bytes, pinned) = receive(peer.as_raw_fd())?;
                let request: Request = serde_json::from_slice(&bytes)?;
                validate(&request, &pinned)?;
                let file = match attack {
                    "writable" => std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .open(request.root.join("shared"))?,
                    "opath" => {
                        crate::media_registration::open_at(&pinned, "shared", libc::O_PATH, 0)?
                    }
                    _ => File::open(request.root.join("shared"))?,
                };
                let reply = Reply {
                    version: 1,
                    nonce: if attack == "nonce" {
                        "b".repeat(64)
                    } else {
                        request.nonce
                    },
                    device: request.device,
                    inode: request.inode + u64::from(attack == "inode"),
                };
                Ok(send(
                    peer.as_raw_fd(),
                    &serde_json::to_vec(&reply)?,
                    file.as_raw_fd(),
                )?)
            });
            let result = packet_transaction(parent, root, req, Instant::now() + WAIT).await;
            worker.join().unwrap().unwrap();
            if attack == "none" {
                let mut file = result.unwrap();
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes).unwrap();
                assert_eq!(bytes, b"approved");
                assert_ne!(
                    unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC,
                    0
                );
            } else {
                assert!(result.is_err(), "{attack}");
                let file = File::open(path.join("shared")).unwrap();
                let identity = descriptor_identity(file.as_raw_fd());
                drop(file);
                assert_no_descriptor(identity);
            }
        }
    }

    #[test]
    fn returned_descriptor_survives_replacement_and_is_read_only() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("filebrowser");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("shared"), b"approved").unwrap();
        let root = pin_root(&path).unwrap();
        let mut file = transaction(&request(&path, &root, "shared"), &root).unwrap();
        assert_eq!(
            unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) } & libc::O_ACCMODE,
            libc::O_RDONLY
        );
        std::fs::rename(path.join("shared"), path.join("retained")).unwrap();
        std::fs::write(path.join("shared"), b"changed!").unwrap();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"approved");
    }

    #[test]
    fn private_manager_canary_root_ancestor_leaf_and_wrong_inode_are_refused() {
        for attack in [
            "leaf",
            "ancestor",
            "root",
            "replacement",
            "wrong-inode",
            "parent",
            "absolute",
            "private-class",
        ] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("runtime/filebrowser");
            let private = temp.path().join("manager");
            std::fs::create_dir_all(path.join("inside")).unwrap();
            std::fs::create_dir(&private).unwrap();
            std::fs::write(private.join("key"), b"private-canary").unwrap();
            std::fs::write(path.join("key"), b"public-canary!").unwrap();
            let root = pin_root(&path).unwrap();
            let mut req = request(&path, &root, "key");
            match attack {
                "leaf" => {
                    std::fs::remove_file(path.join("key")).unwrap();
                    std::os::unix::fs::symlink(private.join("key"), path.join("key")).unwrap();
                }
                "ancestor" => {
                    std::fs::remove_dir(path.join("inside")).unwrap();
                    std::os::unix::fs::symlink(&private, path.join("inside")).unwrap();
                    req.relative = "inside/key".into();
                }
                "root" => {
                    std::fs::rename(&path, path.with_extension("old")).unwrap();
                    std::os::unix::fs::symlink(&private, &path).unwrap();
                }
                "replacement" => {
                    std::fs::rename(&path, path.with_extension("old")).unwrap();
                    std::fs::create_dir(&path).unwrap();
                    std::fs::write(path.join("key"), b"replacement").unwrap();
                }
                "wrong-inode" => req.inode += 1,
                "parent" => req.relative = "../../manager/key".into(),
                "absolute" => req.relative = private.join("key"),
                "private-class" => req.root = private,
                _ => unreachable!(),
            }
            assert!(transaction(&req, &root).is_err(), "{attack}");
        }
    }

    #[test]
    fn malformed_requests_and_non_directory_rights_are_refused() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("filebrowser");
        std::fs::create_dir(&path).unwrap();
        let root = pin_root(&path).unwrap();
        for (version, nonce, relative) in [
            (2, "a".repeat(64), "x"),
            (1, "bad".into(), "x"),
            (1, "a".repeat(64), ""),
        ] {
            let mut req = request(&path, &root, relative);
            req.version = version;
            req.nonce = nonce;
            assert!(transaction(&req, &root).is_err());
        }
        let ordinary = File::open(&path).unwrap();
        assert!(transaction(&request(&path, &root, "x"), &ordinary).is_err());
    }

    #[test]
    fn initial_namespace_root_cannot_run_reader() {
        if unsafe { libc::geteuid() } == 0
            && std::fs::read_to_string("/proc/self/uid_map")
                .unwrap()
                .split_whitespace()
                .nth(1)
                == Some("0")
        {
            assert!(rootless_namespace().is_err());
        }
    }

    #[test]
    #[ignore = "requires a freshly built helper and a private delegated runtime fixture"]
    fn real_runtime_service_reader_fixture() {
        assert_eq!(
            std::env::var("ARCHY_RUNTIME_READ_FIXTURE").as_deref(),
            Ok("1")
        );
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        let status = std::process::Command::new("/usr/bin/python3")
            .args(["-B", "/opt/source/scripts/tests/runtime_read_fixture.py"])
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[tokio::test]
    #[ignore = "invoked only inside the private real-runtime fixture"]
    async fn manager_read_native_fixture() {
        use tokio::io::AsyncReadExt;
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        let role = std::env::var("ARCHY_RUNTIME_READ_ROLE").unwrap();
        assert!(matches!(role.as_str(), "protected" | "legacy"));
        let runtime = Path::new("/var/lib/runtime-data");
        let manager = if role == "legacy" {
            runtime
        } else {
            Path::new("/run/read-manager")
        };
        let root = pin_root(&runtime.join("filebrowser")).unwrap();
        assert_eq!(root.metadata().unwrap().uid(), unsafe { libc::geteuid() });
        // Parent is subuid-only too: an O_PATH leaf-only fallback cannot work.
        assert_eq!(
            std::fs::read(runtime.join("filebrowser/subuid/secret"))
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
        let mut item = crate::content_server::ContentItem {
            id: "shared".into(),
            filename: "subuid/secret".into(),
            mime_type: "application/octet-stream".into(),
            size_bytes: 32,
            description: String::new(),
            added_at: "now".into(),
            access: crate::content_server::AccessControl::Free,
            availability: crate::content_server::Availability::AllPeers,
        };
        let admitted = crate::content_server::admit_payment_source(manager, runtime, &item)
            .await
            .unwrap();
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        let snapshot = crate::content_snapshot::prepare(
            manager,
            "shared",
            admitted,
            &crate::media_registration::Limits {
                max_bytes: 1024,
                cancelled: &cancelled,
            },
            1024 * 1024,
            0,
            |_| Ok(()),
        )
        .unwrap();
        let mut bytes = Vec::new();
        File::from(snapshot.file).read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, vec![b'R'; 32]);
        crate::content_server::save_catalog(
            manager,
            &crate::content_server::ContentCatalog {
                items: vec![item.clone()],
            },
        )
        .await
        .unwrap();
        assert!(
            matches!(crate::content_server::serve_content_with_runtime(manager, runtime, "shared", None, None, None, None, false).await.unwrap(),
            crate::content_server::ServeResult::Ok(bytes, _) if bytes == vec![b'R';32])
        );
        assert!(
            matches!(crate::content_server::serve_content_preview_with_runtime(manager, runtime, "shared").await.unwrap(),
            crate::content_server::PreviewResult::FullContent(bytes, _) if bytes == vec![b'R';32])
        );
        // A runtime-owner-only leaf (searchable ancestors) follows the same path.
        item.filename = "leaf".into();
        let mut file = crate::content_server::open_shared_content(manager, runtime, &item.filename)
            .await
            .unwrap();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, vec![b'L'; 32]);
        // Legacy manager/runtime share UID/root: userns root COULD read the key
        // outside File Browser, so refusal must come from source confinement.
        std::fs::create_dir_all(manager.join("identity")).unwrap();
        std::fs::write(manager.join("identity/canary"), vec![b'K'; 32]).unwrap();
        std::os::unix::fs::symlink(
            manager.join("identity/canary"),
            runtime.join("filebrowser/escape"),
        )
        .unwrap();
        assert!(
            crate::content_server::open_shared_content(manager, runtime, "escape")
                .await
                .is_err()
        );
        let pinned = pin_root(&runtime.join("filebrowser")).unwrap();
        std::fs::rename(
            runtime.join("filebrowser"),
            runtime.join("filebrowser-retained"),
        )
        .unwrap();
        std::os::unix::fs::symlink(manager.join("identity"), runtime.join("filebrowser")).unwrap();
        assert!(read(pinned, runtime.join("filebrowser"), "canary".into())
            .await
            .is_err());
        std::fs::remove_file(runtime.join("filebrowser")).unwrap();
        std::fs::rename(
            runtime.join("filebrowser-retained"),
            runtime.join("filebrowser"),
        )
        .unwrap();
        std::fs::remove_file(runtime.join("filebrowser/escape")).unwrap();
        println!("PASS fresh native {role}: subuid ancestors/leaf, same-capability retained snapshot, download/preview, private canary/root-swap refusal");
    }
}
