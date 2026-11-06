//! Kernel/ABI tests and explicitly guarded PID1 fixture entries. Not deployment.
use super::*;
use std::os::unix::process::CommandExt;
use std::process::Command;

#[test]
fn os_wire_extension_keeps_legacy_strict_and_rejects_false_boot_success() {
    let mut response = json!({"schema_version":1,"status":"NO_D09_TRANSACTION","reason":"NONE",
        "challenge":"a".repeat(64),"target_binding_digest":"b".repeat(64),
        "admission_epoch_id":null,"head_digest":null,"head_sequence":null,
        "receipt":null,"receipt_digest":null,"transaction_id":null});
    assert!(validate("inspect_response", &response).is_ok());
    response["os_update"] = json!({"version":1,"supported":true,"plan_sha256":"c".repeat(64),
        "phase":"REBOOT_REQUIRED","installed_os":"Debian trixie","installed_kernel":"new",
        "running_kernel":"old","reboot_required":true,"post_boot_verified":false});
    assert!(validate("inspect_response", &response).is_ok());
    response["os_update"]["supported"] = json!(1);
    assert!(validate("inspect_response", &response).is_err());
    response["os_update"]["supported"] = json!(true);
    response["os_update"]["phase"] = json!("POSTBOOT_CONFIRMED");
    response["os_update"]["post_boot_verified"] = json!(true);
    response["os_update"]["reboot_required"] = json!(false);
    assert!(validate("inspect_response", &response).is_err());
    response["os_update"]["running_kernel"] = json!("new");
    assert!(validate("inspect_response", &response).is_ok());
    response["os_update"]["unsigned_fallback"] = json!(true);
    assert!(validate("inspect_response", &response).is_err());
}

fn pair() -> (OwnedFd, OwnedFd) {
    let mut raw = [-1; 2];
    assert_eq!(
        unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                0,
                raw.as_mut_ptr(),
            )
        },
        0
    );
    unsafe { (OwnedFd::from_raw_fd(raw[0]), OwnedFd::from_raw_fd(raw[1])) }
}

fn transaction_client(directory: &Path) -> (Client, OwnedFd) {
    let (endpoint, peer) = pair();
    passcred(endpoint.as_raw_fd());
    let pid = unsafe { libc::getpid() };
    let session = Session {
        version: 1,
        session: "a".repeat(64),
        owner_pid: pid,
        owner_start_ticks: ticks(pid).unwrap(),
        boot_id: std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .unwrap()
            .trim()
            .replace('-', ""),
        owner_incarnation: "b".repeat(32),
        owner_invocation_id: "c".repeat(32),
        supervisor_pid: pid,
        supervisor_start_ticks: ticks(pid).unwrap(),
        application_pid: pid,
        application_start_ticks: ticks(pid).unwrap(),
        service_invocation_id: "d".repeat(32),
        application_abi: 4,
    };
    let client = Client {
        owner: peer_pidfd(endpoint.as_raw_fd()).unwrap(),
        channel: endpoint,
        session,
        directory: File::open(directory).unwrap(),
        sequence: 1,
        frozen: false,
    };
    (client, peer)
}

#[test]
fn queued_apply_expiry_and_cancellation_never_dispatch_or_persist() {
    use crate::d09_lifecycle::{run_scoped, Invocation};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    for cancel in [false, true] {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let (mut client, peer) = transaction_client(directory.path());
        let executed = Arc::new(AtomicUsize::new(0));
        runtime.block_on(async {
            let (release, held) = std::sync::mpsc::channel();
            let (started, ready) = tokio::sync::oneshot::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                held.recv().unwrap();
            });
            ready.await.unwrap();
            let mut invocation = Invocation::new("activate-admitted");
            invocation.deadline = Instant::now() + Duration::from_millis(80);
            let count = executed.clone();
            let task = tokio::spawn(run_scoped(invocation, move |invocation| {
                count.fetch_add(1, Ordering::SeqCst);
                invoke_client(&mut client, "activate-admitted", &[], &invocation)
            }));
            if cancel {
                tokio::time::sleep(Duration::from_millis(20)).await;
                task.abort();
                assert!(task.await.unwrap_err().is_cancelled());
            } else {
                assert!(task
                    .await
                    .unwrap()
                    .unwrap_err()
                    .to_string()
                    .contains("deadline"));
            }
            release.send(()).unwrap();
            blocker.await.unwrap();
            // Flush the one-worker queue: the expired/cancelled closure has now
            // actually been scheduled and must still not reach invoke_client.
            tokio::task::spawn_blocking(|| ()).await.unwrap();
        });
        assert_eq!(executed.load(Ordering::SeqCst), 0);
        let mut byte = [0u8; 1];
        // EOF is also acceptable after the rejected worker drops its endpoint.
        assert!(
            unsafe {
                libc::recv(
                    peer.as_raw_fd(),
                    byte.as_mut_ptr().cast(),
                    1,
                    libc::MSG_DONTWAIT,
                )
            } <= 0
        );
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }
}

#[test]
fn readiness_after_absolute_deadline_is_not_dispatch_permission() {
    let directory = tempfile::tempdir().unwrap();
    let (client, peer) = transaction_client(directory.path());
    let invocation = crate::d09_lifecycle::Invocation::new("activate-admitted");
    let end = Instant::now() + Duration::from_millis(5);
    let sender = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(10));
        assert_eq!(
            unsafe {
                libc::send(
                    peer.as_raw_fd(),
                    b"x".as_ptr().cast(),
                    1,
                    libc::MSG_NOSIGNAL,
                )
            },
            1
        );
        peer
    });
    assert!(client
        .wait_scoped(libc::POLLIN, end, &invocation)
        .unwrap_err()
        .to_string()
        .contains("deadline"));
    let _peer = sender.join().unwrap();
}

#[test]
fn recover_and_control_exchanges_keep_three_second_cap_inside_apply_invocation() {
    for (method, body) in [
        ("hello", json!({"application_abi":4})),
        ("submit", json!({"operation":"RECOVER"})),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let (mut client, peer) = transaction_client(directory.path());
        let invocation = crate::d09_lifecycle::Invocation::new("activate-admitted");
        let start = Instant::now();
        let error = client
            .exchange_scoped(method, body, &invocation)
            .err()
            .unwrap();
        assert!(error.to_string().contains("D09 exchange deadline"));
        assert!(
            start.elapsed() >= Duration::from_secs(3) && start.elapsed() < Duration::from_secs(6)
        );
        assert!(client.frozen);
        drop(peer);
    }
}

fn transaction_packet(peer: &OwnedFd) -> Value {
    let mut poll = libc::pollfd {
        fd: peer.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    assert_eq!(unsafe { libc::poll(&mut poll, 1, 5000) }, 1);
    let mut raw = vec![0u8; MAX];
    let count = unsafe { libc::recv(peer.as_raw_fd(), raw.as_mut_ptr().cast(), raw.len(), 0) };
    assert!(count > 0);
    parse(&raw[..count as usize]).unwrap()
}

fn transaction_reply(peer: &OwnedFd, envelope: &Value, result: Value) {
    let binding = json!({"activation_state":"STARTED","target_binding_digest":"b".repeat(64),
        "composition_digest":"c".repeat(64),"transaction_id":"e".repeat(32),
        "artifacts":{"backend":"d".repeat(64),"frontend":"f".repeat(64)},
        "restore_artifacts":{"backend":"d".repeat(64),"frontend":"f".repeat(64)},
        "release_identity":["test",[["archipelago","test","d".repeat(64),1]]],
        "grants":{"AUTOMATIC":"a".repeat(64),"MANUAL":"a".repeat(64),"UPDATER":"a".repeat(64)}});
    let raw = canonical(&json!({"version":1,"session":envelope["session"],"sequence":envelope["sequence"],"result":result,"binding":binding})).unwrap();
    assert_eq!(
        unsafe {
            libc::send(
                peer.as_raw_fd(),
                raw.as_ptr().cast(),
                raw.len(),
                libc::MSG_NOSIGNAL,
            )
        },
        raw.len() as isize
    );
}

fn transaction_inspect(request: &Value) -> Value {
    let target = request
        .get("target_binding_digest")
        .unwrap_or(&request["request"]["target_binding_digest"]);
    json!({"schema_version":1,"status":"NO_D09_TRANSACTION","reason":"NONE",
        "challenge":request["challenge"],"target_binding_digest":target,
        "transaction_id":null,"admission_epoch_id":"a".repeat(32),"head_sequence":0,
        "head_digest":"a".repeat(64),"receipt":null,"receipt_digest":null})
}

fn transaction_greeting(peer: &OwnedFd) {
    let hello = transaction_packet(peer);
    assert_eq!(hello["method"], "hello");
    transaction_reply(peer, &hello, json!({"hello":true}));
    let inspect = transaction_packet(peer);
    assert_eq!(inspect["method"], "inspect");
    transaction_reply(peer, &inspect, transaction_inspect(&inspect["body"]));
}

#[test]
fn cancelled_dispatched_apply_keeps_identity_and_retries_only_lookup() {
    use crate::d09_lifecycle::{run_scoped, Invocation};
    use std::sync::{Arc, Mutex};
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let (client, peer) = transaction_client(directory.path());
    let client = Arc::new(Mutex::new(client));
    let (submitted, observed) = tokio::sync::oneshot::channel();
    let (release, held) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        transaction_greeting(&peer);
        let packet = transaction_packet(&peer);
        assert_eq!(packet["method"], "submit");
        assert_eq!(packet["body"]["operation"], "APPLY");
        submitted.send(packet["body"].clone()).unwrap();
        held.recv().unwrap();
        peer
    });
    let original = runtime.block_on(async {
        let worker = client.clone();
        let task = tokio::spawn(run_scoped(
            Invocation::new("activate-admitted"),
            move |invocation| {
                invoke_client(
                    &mut worker.lock().unwrap(),
                    "activate-admitted",
                    &[],
                    &invocation,
                )
            },
        ));
        let original = observed.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        // Wait for cancellation to be observed by the actual socket worker.
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(guard) = client.try_lock() {
                    assert!(guard.frozen);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        original
    });
    let key = format!("UPDATER-{}.json", "e".repeat(32));
    let cached = std::fs::read(directory.path().join(&key)).unwrap();
    assert_eq!(parse(&cached).unwrap(), original);
    let error = invoke_client(
        &mut client.lock().unwrap(),
        "activate-admitted",
        &[],
        &Invocation::new("activate-admitted"),
    )
    .unwrap_err();
    assert!(error.to_string().contains("frozen"));
    release.send(()).unwrap();
    let _peer = server.join().unwrap();
    // A new authenticated session still cannot resubmit a persisted request.
    // Repeated UNKNOWN lookups retain the exact request ID and grant bytes.
    for _ in 0..2 {
        let (mut next, peer) = transaction_client(directory.path());
        let expected = original.clone();
        let server = std::thread::spawn(move || {
            transaction_greeting(&peer);
            let lookup = transaction_packet(&peer);
            assert_eq!(lookup["method"], "lookup");
            assert_eq!(lookup["body"]["request"], expected);
            transaction_reply(
                &peer,
                &lookup,
                json!({"schema_version":1,"challenge":lookup["body"]["challenge"],
                "request_digest":lookup["body"]["request_digest"],"status":"UNKNOWN","acceptance":null,
                "current":transaction_inspect(&lookup["body"])}),
            );
            peer
        });
        assert!(invoke_client(
            &mut next,
            "activate-admitted",
            &[],
            &Invocation::new("activate-admitted")
        )
        .is_err());
        let _peer = server.join().unwrap();
        assert_eq!(std::fs::read(directory.path().join(&key)).unwrap(), cached);
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }
}
fn passcred(fd: i32) {
    let yes = 1i32;
    assert_eq!(
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PASSCRED,
                (&yes as *const i32).cast(),
                4,
            )
        },
        0
    );
}
fn send_right(fd: i32, raw: &[u8], right: i32) {
    let mut io = libc::iovec {
        iov_base: raw.as_ptr() as *mut _,
        iov_len: raw.len(),
    };
    let mut buffer = [0u64; 8];
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut io;
    message.msg_iovlen = 1;
    message.msg_control = buffer.as_mut_ptr().cast();
    message.msg_controllen = unsafe { libc::CMSG_SPACE(4) } as usize;
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(4) as usize;
        std::ptr::write_unaligned(libc::CMSG_DATA(header).cast::<i32>(), right);
        assert_eq!(
            libc::sendmsg(fd, &message, libc::MSG_NOSIGNAL),
            raw.len() as isize
        );
    }
}
fn setup_receive(fd: i32, sender: i32) -> (Vec<u8>, OwnedFd) {
    let mut raw = vec![0u8; 8193];
    let mut anc = [0u64; 32];
    let mut io = libc::iovec {
        iov_base: raw.as_mut_ptr().cast(),
        iov_len: raw.len(),
    };
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut io;
    message.msg_iovlen = 1;
    message.msg_control = anc.as_mut_ptr().cast();
    message.msg_controllen = std::mem::size_of_val(&anc);
    let count = unsafe { libc::recvmsg(fd, &mut message, libc::MSG_CMSG_CLOEXEC) };
    let mut rights = Vec::new();
    let mut credentials = 0;
    unsafe {
        let mut header = libc::CMSG_FIRSTHDR(&message);
        while !header.is_null() {
            let h = &*header;
            if h.cmsg_level == libc::SOL_SOCKET && h.cmsg_type == libc::SCM_RIGHTS {
                let n = (h.cmsg_len - libc::CMSG_LEN(0) as usize) / 4;
                for i in 0..n {
                    rights.push(OwnedFd::from_raw_fd(std::ptr::read_unaligned(
                        libc::CMSG_DATA(header).cast::<i32>().add(i),
                    )));
                }
            } else {
                assert_eq!(
                    (h.cmsg_level, h.cmsg_type),
                    (libc::SOL_SOCKET, libc::SCM_CREDENTIALS)
                );
                let value = std::ptr::read_unaligned(libc::CMSG_DATA(header).cast::<libc::ucred>());
                assert_eq!((value.pid, value.uid, value.gid), (sender, 0, 0));
                credentials += 1;
            }
            header = libc::CMSG_NXTHDR(&message, header);
        }
    }
    assert_eq!(credentials, 1);
    assert_eq!(rights.len(), 1);
    assert!(count > 0 && count <= 8192 && message.msg_flags & !libc::MSG_CMSG_CLOEXEC == 0);
    raw.truncate(count as usize);
    (raw, rights.remove(0))
}

#[test]
fn canonical_schema_and_historical_bindings_are_strict() {
    assert!(parse(br#"{"a":1,"a":1}"#).is_err());
    assert!(parse(br#"{ "a":1}"#).is_err());
    assert!(parse(b"[[[[[[[[[0]]]]]]]]]").is_err());
    let request = json!({"schema_version":1,"operation":"APPLY","route":"UPDATER","reason":"APPLY_REQUEST",
        "transaction_id":"1".repeat(32),"request_id":"2".repeat(32),"target_binding_digest":"a".repeat(64),
        "composition_digest":"b".repeat(64),"grant_digest":"c".repeat(64),"expected_sequence":0,
        "requester_invocation_id":"3".repeat(32),"observer_receipt_digest":null,
        "selected_release_digest":"d".repeat(64),"staging_generation":"4".repeat(32)});
    validate("submit_request", &request).unwrap();
    let a = json!({"schema_version":1,"transaction_id":request["transaction_id"],"request_id":request["request_id"],
        "operation":"APPLY","target_binding_digest":request["target_binding_digest"],"composition_digest":request["composition_digest"],
        "grant_digest":request["grant_digest"],"request_digest":hash(&request).unwrap(),"accepted_sequence":1,"admission_epoch_id":"5".repeat(32)});
    acceptance_bound(&request, &a).unwrap();
    let mut changed = request.clone();
    changed["requester_invocation_id"] = json!("6".repeat(32));
    assert!(acceptance_bound(&changed, &a).is_err());
    changed = request.clone();
    changed["unknown"] = json!(true);
    assert!(validate("submit_request", &changed).is_err());
}

#[test]
fn fd10_negative_child() {
    let Ok(mode) = std::env::var("D09_FD10_NEGATIVE") else {
        return;
    };
    unsafe {
        libc::close(10);
    }
    let before = unsafe { libc::fcntl(3, libc::F_GETFD) };
    assert!(before >= 0);
    if mode == "control-alias" {
        assert_eq!(unsafe { libc::dup2(3, 10) }, 10);
        passcred(10);
    }
    assert!(take_fd10().is_err());
    assert_eq!(unsafe { libc::fcntl(3, libc::F_GETFD) }, before);
    assert!(unsafe { libc::fcntl(8, libc::F_GETFD) } >= 0);
    assert!(unsafe { libc::fcntl(9, libc::F_GETFD) } >= 0);
}

#[test]
fn absent_fd10_cannot_be_filled_by_other_inherited_capabilities() {
    println!(
        "D09_NATIVE_TEST_BINARY={}",
        std::env::current_exe().unwrap().display()
    );
    for mode in ["missing", "control-alias"] {
        let (a, b) = pair();
        let source = unsafe { libc::fcntl(b.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 64) };
        assert!(source >= 64);
        let source = unsafe { OwnedFd::from_raw_fd(source) };
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "d09_transport::tests::fd10_negative_child",
                "--nocapture",
            ])
            .env("D09_FD10_NEGATIVE", mode);
        unsafe {
            command.pre_exec(move || {
                for slot in [3, 8, 9] {
                    if libc::dup2(source.as_raw_fd(), slot) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                libc::close(10);
                Ok(())
            });
        }
        assert!(command.status().unwrap().success());
        drop(a);
    }
}

#[test]
fn buffered_owner_child() {
    if std::env::var("D09_BUFFERED_OWNER").as_deref() != Ok("1") {
        return;
    }
    let (server, endpoint) = pair();
    passcred(endpoint.as_raw_fd());
    let metadata =
        canonical(&json!({"start_ticks":ticks(unsafe{libc::getpid()}).unwrap()})).unwrap();
    send_right(3, &metadata, endpoint.as_raw_fd());
    drop(endpoint);
    let bytes = b"queued-former-owner-reply";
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
    let mut release = 0u8;
    assert_eq!(
        unsafe { libc::recv(3, (&mut release as *mut u8).cast(), 1, 0) },
        1
    );
}

#[test]
fn dead_creator_pidfd_rejects_buffered_reply_even_with_retained_endpoint_copy() {
    let (parent, child) = pair();
    passcred(parent.as_raw_fd());
    let raw = unsafe { libc::fcntl(child.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 64) };
    assert!(raw >= 64);
    let source = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "d09_transport::tests::buffered_owner_child",
            "--nocapture",
        ])
        .env("D09_BUFFERED_OWNER", "1");
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(source.as_raw_fd(), 3) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().unwrap();
    drop(command);
    let (metadata, endpoint) = setup_receive(parent.as_raw_fd(), child.id() as i32);
    let lifetime = peer_pidfd(endpoint.as_raw_fd()).unwrap();
    let alias = unsafe { libc::fcntl(endpoint.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 32) };
    assert!(alias >= 32);
    let _alias = unsafe { OwnedFd::from_raw_fd(alias) };
    assert_ne!(
        unsafe { libc::fcntl(lifetime.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC,
        0
    );
    let release = b"X";
    assert_eq!(
        unsafe { libc::send(parent.as_raw_fd(), release.as_ptr().cast(), 1, 0) },
        1
    );
    assert!(child.wait().unwrap().success());
    let mut queued = libc::pollfd {
        fd: endpoint.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    assert_eq!(unsafe { libc::poll(&mut queued, 1, 0) }, 1);
    assert_ne!(queued.revents & libc::POLLIN, 0);
    let directory = tempfile::tempdir().unwrap();
    let session = Session {
        version: 1,
        session: "a".repeat(64),
        owner_pid: child.id() as i32,
        owner_start_ticks: parse(&metadata).unwrap()["start_ticks"].as_u64().unwrap(),
        boot_id: std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .unwrap()
            .trim()
            .replace('-', ""),
        owner_incarnation: "b".repeat(32),
        owner_invocation_id: "c".repeat(32),
        supervisor_pid: unsafe { libc::getpid() },
        supervisor_start_ticks: 1,
        application_pid: unsafe { libc::getpid() },
        application_start_ticks: 1,
        service_invocation_id: "d".repeat(32),
        application_abi: 4,
    };
    let client = Client {
        channel: endpoint,
        owner: lifetime,
        session,
        directory: File::open(directory.path()).unwrap(),
        sequence: 1,
        frozen: false,
    };
    assert!(
        client.alive().is_err(),
        "a queued reply and retained socket copy cannot revive the dead creator"
    );
}

fn deny_exec() {
    let filter = [
        libc::sock_filter {
            code: 0x20,
            jt: 0,
            jf: 0,
            k: 0,
        },
        libc::sock_filter {
            code: 0x15,
            jt: 2,
            jf: 0,
            k: libc::SYS_execve as u32,
        },
        libc::sock_filter {
            code: 0x15,
            jt: 1,
            jf: 0,
            k: libc::SYS_execveat as u32,
        },
        libc::sock_filter {
            code: 0x06,
            jt: 0,
            jf: 0,
            k: 0x7fff0000,
        },
        libc::sock_filter {
            code: 0x06,
            jt: 0,
            jf: 0,
            k: 0x00050000 | libc::EPERM as u32,
        },
    ];
    let program = libc::sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_ptr() as *mut _,
    };
    assert_eq!(
        unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) },
        0
    );
    assert_eq!(unsafe { libc::prctl(libc::PR_SET_SECCOMP, 2, &program) }, 0);
}

#[test]
#[ignore = "requires owned disposable real PID1/D09 owner fixture"]
fn native_application() {
    assert_eq!(std::env::var("D09_NATIVE_PID1").as_deref(), Ok("1"));
    assert!(
        Path::new("/run/.containerenv").exists()
            || std::env::var("D09_PRIVATE_RUN").as_deref() == Ok("1")
    );
    assert_eq!(unsafe { libc::geteuid() }, 61001);
    let parent = unsafe { libc::getppid() };
    let (raw, fd) = setup_receive(3, parent);
    let session: Session = serde_json::from_value(parse(&raw).unwrap()).unwrap();
    assert_eq!(unsafe { libc::dup2(fd.as_raw_fd(), 10) }, 10);
    if fd.as_raw_fd() != 10 {
        drop(fd);
    }
    let endpoint = take_fd10().unwrap(); // production extraction, before runtime allocation
    deny_exec();
    install(endpoint, session, Path::new("/var/lib/d09-native/manager")).unwrap();
    assert!(Command::new("/usr/bin/python3").arg("-V").status().is_err());
    assert!(!Path::new("/run/archipelago-d09/c01.sock").exists());
    let status = invoke("inspect", &[]).unwrap();
    assert!(matches!(
        status.state.as_str(),
        "NO_D09_TRANSACTION" | "PENDING"
    ));
    let wrong = r#"["wrong",[["archipelago","wrong","aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",1]]]"#;
    assert!(invoke(
        "prepare",
        &[
            "--selected-release",
            wrong,
            "--staging-generation",
            &"a".repeat(32)
        ]
    )
    .is_err());
    {
        let mut client = CLIENT.get().unwrap().lock().unwrap();
        let (_, b) = client
            .exchange("hello", json!({"application_abi":4}))
            .unwrap();
        let bad = json!({"schema_version":1,"operation":"APPLY","route":"UPDATER","reason":"APPLY_REQUEST",
            "transaction_id":b.transaction_id,"request_id":"f".repeat(32),"target_binding_digest":b.target_binding_digest,
            "composition_digest":b.composition_digest,"grant_digest":b.grants["UPDATER"],"expected_sequence":0,
            "requester_invocation_id":"f".repeat(32),"observer_receipt_digest":null,
            "selected_release_digest":hash(&b.release_identity).unwrap(),"staging_generation":"b".repeat(32)});
        let (refused, _) = client.exchange("submit", bad).unwrap();
        assert_eq!(refused["status"], "REFUSED");
        assert_eq!(refused["reason"], "AUTHORIZATION");
    }
    let response=canonical(&json!({"native_hello":true,"python_exec_denied":true,"host_run_hidden":true,"state":status.state})).unwrap();
    assert_eq!(
        unsafe {
            libc::send(
                3,
                response.as_ptr().cast(),
                response.len(),
                libc::MSG_NOSIGNAL,
            )
        },
        response.len() as isize
    );
    // Stay alive until the root fixture explicitly retires the real service.
    loop {
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
#[ignore = "requires owned disposable real PID1/D09 owner fixture"]
fn pid1_supervisor() {
    assert_eq!(std::env::var("D09_NATIVE_PID1").as_deref(), Ok("1"));
    assert_eq!(unsafe { libc::geteuid() }, 0);
    assert!(Path::new("/run/.containerenv").exists());
    let group = Path::new("/sys/fs/cgroup/system.slice/archipelago.service/c01-application");
    std::fs::create_dir(group).unwrap();
    let (parent, child) = pair();
    passcred(child.as_raw_fd());
    let source = unsafe { libc::fcntl(child.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 64) };
    assert!(source >= 64);
    let source = unsafe { OwnedFd::from_raw_fd(source) };
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--ignored",
            "--exact",
            "d09_transport::tests::native_application",
            "--nocapture",
        ])
        .env("D09_PRIVATE_RUN", "1");
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(source.as_raw_fd(), 3) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::unshare(libc::CLONE_NEWNS) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::mount(
                std::ptr::null(),
                c"/".as_ptr(),
                std::ptr::null(),
                libc::MS_REC | libc::MS_PRIVATE,
                std::ptr::null(),
            ) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            if libc::mount(
                c"tmpfs".as_ptr(),
                c"/run".as_ptr(),
                c"tmpfs".as_ptr(),
                libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
                c"mode=755".as_ptr().cast(),
            ) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            if libc::setgroups(0, std::ptr::null()) != 0
                || libc::setresgid(61001, 61001, 61001) != 0
                || libc::setresuid(61001, 61001, 61001) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut app = command.spawn().unwrap();
    drop(command); // pre_exec closure owns a duplicate; it must not conceal child EOF
    drop(child);
    // Before appointment, the exact child is still in the wrong sibling group.
    // Neither a nominated root PID nor matching UID JSON can substitute.
    for nominated in [unsafe { libc::getpid() }, app.id() as i32] {
        let raw =
            unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
        assert!(raw >= 0);
        let channel = unsafe { OwnedFd::from_raw_fd(raw) };
        passcred(raw);
        let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        address.sun_family = libc::AF_UNIX as _;
        for (slot, byte) in address
            .sun_path
            .iter_mut()
            .zip(b"/run/archipelago-d09/c01.sock\0")
        {
            *slot = *byte as _;
        }
        assert_eq!(
            unsafe {
                libc::connect(
                    raw,
                    (&address as *const libc::sockaddr_un).cast(),
                    std::mem::size_of_val(&address) as _,
                )
            },
            0
        );
        let group_meta = group.metadata().unwrap();
        let request = canonical(&json!({"version":1,"application_pid":nominated,"group_device":group_meta.dev(),"group_inode":group_meta.ino()})).unwrap();
        assert_eq!(
            unsafe {
                libc::send(
                    raw,
                    request.as_ptr().cast(),
                    request.len(),
                    libc::MSG_NOSIGNAL,
                )
            },
            request.len() as isize
        );
        let mut byte = 0u8;
        assert_eq!(
            unsafe { libc::recv(raw, (&mut byte as *mut u8).cast(), 1, 0) },
            0
        );
        drop(channel);
    }
    std::fs::write(group.join("cgroup.procs"), app.id().to_string()).unwrap();
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
    assert!(raw >= 0);
    let registration = unsafe { OwnedFd::from_raw_fd(raw) };
    passcred(raw);
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as _;
    for (slot, byte) in addr
        .sun_path
        .iter_mut()
        .zip(b"/run/archipelago-d09/c01.sock\0")
    {
        *slot = *byte as _;
    }
    assert_eq!(
        unsafe {
            libc::connect(
                raw,
                (&addr as *const libc::sockaddr_un).cast(),
                std::mem::size_of_val(&addr) as _,
            )
        },
        0
    );
    let group_meta = group.metadata().unwrap();
    let request = canonical(&json!({"version":1,"application_pid":app.id(),"group_device":group_meta.dev(),"group_inode":group_meta.ino()})).unwrap();
    assert_eq!(
        unsafe {
            libc::send(
                raw,
                request.as_ptr().cast(),
                request.len(),
                libc::MSG_NOSIGNAL,
            )
        },
        request.len() as isize
    );
    let creator = peer(raw).unwrap();
    let (metadata, endpoint) = setup_receive(raw, creator.pid);
    send_right(parent.as_raw_fd(), &metadata, endpoint.as_raw_fd());
    drop(endpoint);
    drop(registration);
    let mut bytes = [0u8; 8192];
    let count = unsafe {
        libc::recv(
            parent.as_raw_fd(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            0,
        )
    };
    assert!(count > 0);
    let proof = parse(&bytes[..count as usize]).unwrap();
    std::fs::write(
        "/var/lib/d09-native/native-proof.json",
        canonical(&proof).unwrap(),
    )
    .unwrap();
    // Deliberately exceed the old 30/40-second readiness ceilings.
    std::thread::sleep(Duration::from_secs(45));
    let notify = std::env::var("NOTIFY_SOCKET").unwrap();
    let sock = std::os::unix::net::UnixDatagram::unbound().unwrap();
    sock.connect(notify).unwrap();
    sock.send(b"READY=1").unwrap();
    let status = app.wait().unwrap();
    assert!(status.success());
}
