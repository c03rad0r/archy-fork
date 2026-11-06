//! Real credential/packet and disposable file checks. Mandatory isolated runner.
use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

static EXPIRE_BEFORE_ACCEPTANCE: AtomicBool = AtomicBool::new(false);

#[test]
#[ignore = "requires the disposable network composition"]
fn network_fixture_owner() {
    assert_eq!(std::env::var("C01_NETWORK_FIXTURE").unwrap(), "1");
    assert!(Path::new("/run/.containerenv").exists());
    assert_eq!(
        std::fs::read_to_string("/run/c01-network-fixture").unwrap(),
        "private-network-composition\n"
    );
    assert_eq!(unsafe { libc::geteuid() }, 0);
    let app: Peer =
        serde_json::from_slice(&std::fs::read("/run/c01-fixture-hostio/peer.json").unwrap())
            .unwrap();
    let fd = unsafe { OwnedFd::from_raw_fd(3) };
    let mut owner = HostOwner::new(fd, app, Path::new("/run/c01-fixture-hostio/data")).unwrap();
    std::fs::write("/run/c01-fixture-managed/host-ready", b"ready").unwrap();
    loop {
        let mut poll = libc::pollfd {
            fd: owner.fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut poll, 1, -1) } != 1 || owner.serve_one().is_err() {
            break;
        }
    }
}
pub(super) fn before_acceptance() {
    if EXPIRE_BEFORE_ACCEPTANCE.swap(false, Ordering::SeqCst) {
        std::thread::sleep(WAIT + Duration::from_millis(50));
    }
}

fn macaroon(root: &Path) -> std::path::PathBuf {
    let directory = root.join("lnd/data/chain/bitcoin/mainnet");
    std::fs::create_dir_all(&directory).unwrap();
    directory.join("admin.macaroon")
}

#[test]
fn bounded_reader_refuses_links_special_files_and_oversize() {
    let dir = tempfile::tempdir().unwrap();
    let data = File::open(dir.path()).unwrap();
    let path = macaroon(dir.path());
    std::fs::write(&path, b"synthetic-macaroon").unwrap();
    assert_eq!(
        read_macaroon(&data, now().unwrap() + WAIT).unwrap().0,
        b"synthetic-macaroon"
    );
    let alias = dir.path().join("alias");
    std::fs::hard_link(&path, &alias).unwrap();
    assert!(read_macaroon(&data, now().unwrap() + WAIT).is_err());
    std::fs::remove_file(&path).unwrap();
    symlink(&alias, &path).unwrap();
    assert!(read_macaroon(&data, now().unwrap() + WAIT).is_err());
    std::fs::remove_file(&path).unwrap();
    let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    assert!(read_macaroon(&data, now().unwrap() + WAIT).is_err()); // O_NONBLOCK: no FIFO wait.
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, vec![0; MAX_SECRET + 1]).unwrap();
    assert!(read_macaroon(&data, now().unwrap() + WAIT).is_err());
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, b"").unwrap();
    assert!(read_macaroon(&data, now().unwrap() + WAIT).is_err());
    let moved = dir.path().join("moved-lnd");
    std::fs::rename(dir.path().join("lnd"), &moved).unwrap();
    symlink(moved, dir.path().join("lnd")).unwrap();
    assert!(read_macaroon(&data, now().unwrap() + WAIT).is_err());
}

#[test]
fn finite_lnd_public_reads_use_only_pinned_runtime_objects() {
    for (operation, relative) in [
        (Operation::ReadLndTlsCertificate, "lnd/tls.cert"),
        (Operation::ReadLndOnionAddress, "tor-hostnames/lnd"),
        (
            Operation::ReadTorHostname(capabilities::OnionService::Archipelago),
            "tor-hostnames/archipelago",
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let data = File::open(root.path()).unwrap();
        let path = root.path().join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        assert!(read_operation(&data, operation.clone(), now().unwrap() + WAIT).is_err());
        std::fs::write(&path, b"synthetic-public-data").unwrap();
        let before = path.metadata().unwrap();
        assert_eq!(
            read_operation(&data, operation.clone(), now().unwrap() + WAIT)
                .unwrap()
                .0,
            b"synthetic-public-data"
        );
        assert_eq!(path.metadata().unwrap().ino(), before.ino());
        assert!(read_operation(&data, operation.clone(), Duration::ZERO).is_err());
        let alias = root.path().join("foreign");
        std::fs::hard_link(&path, &alias).unwrap();
        assert!(read_operation(&data, operation.clone(), now().unwrap() + WAIT).is_err());
        std::fs::remove_file(&path).unwrap();
        symlink(&alias, &path).unwrap();
        assert!(read_operation(&data, operation.clone(), now().unwrap() + WAIT).is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, vec![0; MAX_SECRET + 1]).unwrap();
        assert!(read_operation(&data, operation, now().unwrap() + WAIT).is_err());
    }
}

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
fn qualification_uses_authenticated_sequenced_channel_and_progress() {
    let dir = tempfile::tempdir().unwrap();
    let (client, server) = pair();
    let mut owner = HostOwner {
        fd: server,
        app: Peer {
            pid: unsafe { libc::getpid() },
            uid: unsafe { libc::geteuid() },
            gid: unsafe { libc::getegid() },
        },
        data: File::open(dir.path()).unwrap(),
        sequence: 0,
        frozen: false,
    };
    let raw = br#"{"version":1,"sequence":1,"operation":{"Host":"Qualify"}}"#;
    send(&client, raw, now().unwrap() + WAIT).unwrap();
    let mut events = vec![];
    owner
        .serve_one_with_progress(|event, sequence, _| {
            events.push((event, sequence));
            Ok(())
        })
        .unwrap();
    assert_eq!(events, [(2, 1), (3, 1)]);
    let reply: Response =
        serde_json::from_slice(&receive(&client, now().unwrap() + WAIT).unwrap()).unwrap();
    assert_eq!(reply.sequence, 1);
    match reply.result {
        Reply::Bytes(value) => {
            let measured: capabilities::Qualification = serde_json::from_slice(&value.0).unwrap();
            assert_eq!(measured.version, 1);
        }
        _ => panic!("qualification was unavailable"),
    }
    send(&client, raw, now().unwrap() + WAIT).unwrap();
    assert!(owner.serve_one().is_err());
    assert!(owner.frozen);
}

#[test]
fn unsupported_command_path_fields_replay_and_version_freeze_before_read() {
    for raw in [
        br#"{"version":1,"sequence":1,"operation":"Execute","command":"id"}"#.as_slice(),
        br#"{"version":1,"sequence":1,"operation":"ReadLndAdminMacaroon","path":"/etc/shadow"}"#,
        br#"{"version":1,"sequence":1,"operation":"ReadLndTlsCertificate","path":"/etc/shadow"}"#,
        br#"{"version":1,"sequence":1,"operation":"ReadLndOnionAddress","command":"cat"}"#,
        br#"{"version":1,"sequence":1,"operation":{"ReadTorHostname":"../../etc/shadow"}}"#,
        br#"{"version":1,"sequence":1,"operation":{"LndConfig":{"Replace":{"expected":null,"contents":[],"path":"/etc/shadow"}}}}"#,
        br#"{"version":1,"sequence":1,"operation":{"FipsWg":{"FipsIdentity":{"public":[1,2],"path":"/etc/fips/fips.key"}}}}"#,
        br#"{"version":1,"sequence":1,"operation":{"FipsWg":"FipsActive"},"command":"systemctl start archipelago-fips"}"#,
        br#"{"version":1,"sequence":0,"operation":"ReadLndAdminMacaroon"}"#,
        br#"{"version":2,"sequence":1,"operation":"ReadLndAdminMacaroon"}"#,
        br#"{"version":1,"version":1,"sequence":1,"operation":"ReadLndAdminMacaroon"}"#,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (client, server) = pair();
        // Same-process constructor is fixture-only: production new() rejects root app.
        let mut owner = HostOwner {
            fd: server,
            app: Peer {
                pid: unsafe { libc::getpid() },
                uid: unsafe { libc::geteuid() },
                gid: unsafe { libc::getegid() },
            },
            data: File::open(dir.path()).unwrap(),
            sequence: 0,
            frozen: false,
        };
        send(&client, raw, now().unwrap() + WAIT).unwrap();
        assert!(owner.serve_one().is_err());
        assert!(owner.frozen);
        assert!(owner.serve_one().is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}

#[test]
fn packet_size_and_ancillary_capabilities_are_refused() {
    let (client, server) = pair();
    let oversized = vec![0; MAX_PACKET + 1];
    assert_eq!(
        unsafe {
            libc::send(
                client.as_raw_fd(),
                oversized.as_ptr().cast(),
                oversized.len(),
                libc::MSG_NOSIGNAL,
            )
        },
        oversized.len() as isize
    );
    assert!(receive(&server, now().unwrap() + WAIT).is_err());
    let rights = File::open("/dev/null").unwrap();
    let mut byte = 1u8;
    let mut io = libc::iovec {
        iov_base: (&mut byte as *mut u8).cast(),
        iov_len: 1,
    };
    let mut ancillary = [0usize; 8];
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut io;
    message.msg_iovlen = 1;
    message.msg_control = ancillary.as_mut_ptr().cast();
    message.msg_controllen =
        unsafe { libc::CMSG_SPACE(std::mem::size_of::<i32>() as u32) } as usize;
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<i32>() as u32) as usize;
        std::ptr::write_unaligned(libc::CMSG_DATA(header).cast::<i32>(), rights.as_raw_fd());
        assert_eq!(
            libc::sendmsg(client.as_raw_fd(), &message, libc::MSG_NOSIGNAL),
            1
        );
    }
    assert!(receive(&server, now().unwrap() + WAIT).is_err());
}

#[test]
fn wrong_peer_and_deadline_do_not_authorize_a_request() {
    let (client, _server) = pair();
    let exact = Peer {
        pid: unsafe { libc::getpid() },
        uid: unsafe { libc::geteuid() },
        gid: unsafe { libc::getegid() },
    };
    check_peer(&client, exact).unwrap();
    for wrong in [
        Peer {
            pid: exact.pid + 1,
            ..exact
        },
        Peer {
            uid: exact.uid + 1,
            ..exact
        },
        Peer {
            gid: exact.gid + 1,
            ..exact
        },
    ] {
        assert!(check_peer(&client, wrong).is_err());
    }
    assert!(send(&client, b"must-not-send", now().unwrap()).is_err());
    let (stream, _) = std::os::unix::net::UnixStream::pair().unwrap();
    assert!(check_peer(&stream.into(), exact).is_err());
}

fn address(name: &str) -> (libc::sockaddr_un, libc::socklen_t) {
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as _;
    assert!(name.len() + 1 < address.sun_path.len());
    for (dst, src) in address.sun_path[1..].iter_mut().zip(name.bytes()) {
        *dst = src as _;
    }
    (
        address,
        (std::mem::offset_of!(libc::sockaddr_un, sun_path) + 1 + name.len()) as _,
    )
}

#[test]
fn application_child() {
    let Ok(name) = std::env::var("ARCHY_HOST_CAP_APP") else {
        return;
    };
    assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
    assert_eq!(unsafe { libc::geteuid() }, 65533);
    assert!(!installed());
    assert!(std::fs::read(std::env::var("ARCHY_HOST_CAP_DENIED_FILE").unwrap()).is_err());
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
    assert!(raw >= 0);
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let (address, length) = address(&name);
    assert_eq!(
        unsafe {
            libc::connect(
                fd.as_raw_fd(),
                (&address as *const libc::sockaddr_un).cast(),
                length,
            )
        },
        0
    );
    install(fd).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        assert_eq!(
            super::read_lnd_admin_macaroon().await.unwrap(),
            b"first-synthetic-credential"
        );
        assert!(super::read_lnd_admin_macaroon().await.is_err());
        assert_eq!(
            super::read_lnd_admin_macaroon().await.unwrap(),
            b"rotated-synthetic-credential"
        );
        // The shared production wallet reader must use the same capability.
        assert_eq!(
            crate::api::rpc::lnd::read_lnd_admin_macaroon()
                .await
                .unwrap(),
            b"rotated-synthetic-credential"
        );
        assert!(crate::update::host_sudo(&["true"]).await.is_err());
        assert!(crate::update::host_sudo_with_input(&["true"], b"")
            .await
            .is_err());
        assert!(crate::update::host_sudo_output(&["true"]).await.is_err());

        // The non-root child cannot access the owner's runtime tree directly.
        // Configuration uses the same inherited, sequenced host capability.
        assert_eq!(lnd_config::read().await.unwrap(), None);
        lnd_config::replace(None, "alias=isolated-fixture\n")
            .await
            .unwrap();
        assert_eq!(
            lnd_config::read().await.unwrap().as_deref(),
            Some("alias=isolated-fixture\n")
        );

        for cancel in [true, false] {
            let (started, ready) = std::sync::mpsc::channel();
            let (release, hold) = std::sync::mpsc::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                hold.recv().unwrap();
            });
            ready.recv_timeout(Duration::from_secs(1)).unwrap();
            let pending = tokio::spawn(super::read_lnd_admin_macaroon());
            tokio::task::yield_now().await;
            assert_eq!(READ_SLOT.available_permits(), 0);
            if cancel {
                pending.abort();
                assert!(pending.await.unwrap_err().is_cancelled());
            } else {
                assert!(pending.await.unwrap().is_err());
            }
            // Cancellation/timeout cannot release ownership of queued socket work.
            assert_eq!(READ_SLOT.available_permits(), 0);
            assert!(super::read_lnd_admin_macaroon().await.is_err());
            release.send(()).unwrap();
            blocker.await.unwrap();
            tokio::time::timeout(Duration::from_secs(1), async {
                while READ_SLOT.available_permits() == 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let client = CLIENT.get().unwrap().lock().unwrap();
            assert_eq!(
                client.sequence, 7,
                "cancelled/expired queue work must not transmit"
            );
            assert!(
                !client.frozen,
                "no transmission means no uncertain connection"
            );
        }
        // Neither expired/cancelled queued call transmitted a request.
        assert_eq!(
            super::read_lnd_admin_macaroon().await.unwrap(),
            b"rotated-synthetic-credential"
        );
        EXPIRE_BEFORE_ACCEPTANCE.store(true, Ordering::SeqCst);
        assert!(super::read_lnd_admin_macaroon().await.is_err());
        tokio::time::timeout(Duration::from_secs(1), async {
            while READ_SLOT.available_permits() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(CLIENT.get().unwrap().lock().unwrap().frozen);
        assert!(
            !EXPIRE_BEFORE_ACCEPTANCE.load(Ordering::SeqCst),
            "late acceptance hook was not reached"
        );
        assert!(super::read_lnd_admin_macaroon().await.is_err());
    });
}

#[test]
fn root_owner_child() {
    if std::env::var("ARCHY_HOST_CAP_OWNER").as_deref() != Ok("1") {
        return;
    }
    assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
    assert_eq!(unsafe { libc::geteuid() }, 0);
    let dir = tempfile::tempdir().unwrap();
    let path = macaroon(dir.path());
    std::fs::write(&path, b"first-synthetic-credential").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let name = format!("archy-host-test-{}", uuid::Uuid::new_v4());
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
    assert!(raw >= 0);
    let listener = unsafe { OwnedFd::from_raw_fd(raw) };
    let (address, length) = address(&name);
    assert_eq!(
        unsafe { libc::bind(raw, (&address as *const libc::sockaddr_un).cast(), length) },
        0
    );
    assert_eq!(unsafe { libc::listen(raw, 1) }, 0);
    let executable = File::open(std::env::current_exe().unwrap()).unwrap();
    let mut command = Command::new(format!("/proc/self/fd/{}", executable.as_raw_fd()));
    command
        .args([
            "--exact",
            "host_access::tests::application_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("ARCHY_HOST_CAP_APP", name)
        .env("ARCHY_HOST_CAP_DENIED_FILE", &path)
        .stdin(Stdio::null());
    unsafe {
        command.pre_exec(|| {
            if libc::setgroups(0, std::ptr::null()) != 0
                || libc::setresgid(65533, 65533, 65533) != 0
                || libc::setresuid(65533, 65533, 65533) != 0
                || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().unwrap();
    let result = (|| -> Result<()> {
        wait(&listener, libc::POLLIN, now()? + Duration::from_secs(10))?;
        let raw = unsafe {
            libc::accept4(
                listener.as_raw_fd(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                libc::SOCK_CLOEXEC,
            )
        };
        ensure!(raw >= 0, "fixture accept failed");
        // Constructor must normalize a valid socket even if accept lacked CLOEXEC.
        assert_eq!(unsafe { libc::fcntl(raw, libc::F_SETFD, 0) }, 0);
        let mut owner = HostOwner::new(
            unsafe { OwnedFd::from_raw_fd(raw) },
            Peer {
                pid: child.id() as i32,
                uid: 65533,
                gid: 65533,
            },
            dir.path(),
        )?;
        assert_ne!(
            unsafe { libc::fcntl(owner.fd.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
        owner.serve_one()?;
        std::fs::remove_file(&path)?;
        owner.serve_one()?;
        std::fs::write(&path, b"rotated-synthetic-credential")?;
        owner.serve_one()?;
        owner.serve_one()?;
        owner.serve_one()?; // Config absence is distinct from unavailable.
        owner.serve_one()?; // Atomic replacement at the retained runtime root.
        owner.serve_one()?; // Non-root readback through the capability.
        assert_eq!(
            std::fs::read(dir.path().join("lnd/lnd.conf"))?,
            b"alias=isolated-fixture\n"
        );
        // Idle waiting is outside the bounded transaction; cancellation/queue
        // tests take longer than a request budget but send nothing meanwhile.
        wait(&owner.fd, libc::POLLIN, now()? + Duration::from_secs(10))?;
        owner.serve_one()?;
        owner.serve_one()?; // Receipt arrives, but client acceptance is forced late.
        Ok(())
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().unwrap();
    result.unwrap();
    assert!(status.success());
}

#[test]
fn real_root_parent_and_nonroot_application_use_bounded_wallet_capability() {
    assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "host_access::tests::root_owner_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("ARCHY_HOST_CAP_OWNER", "1")
        .spawn()
        .unwrap();
    let end = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if std::time::Instant::now() >= end {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("host capability fixture timed out");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
