//! Local necessary conditions for the supervisor's isolation attestation.
//! These do not establish executable selection, writer exclusion, or the safety
//! of privileged services reachable over IPC; those remain supervisor duties.
use anyhow::{ensure, Context, Result};

#[repr(C)]
struct CapabilityHeader {
    version: u32,
    pid: libc::c_int,
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
struct CapabilityData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

struct Privileges {
    uids: [libc::uid_t; 3],
    gids: [libc::gid_t; 3],
    groups: Vec<libc::gid_t>,
    no_new_privileges: libc::c_int,
    capabilities: [CapabilityData; 2],
}

impl Privileges {
    fn read() -> Result<Self> {
        let (mut real_uid, mut effective_uid, mut saved_uid) = (0, 0, 0);
        let (mut real_gid, mut effective_gid, mut saved_gid) = (0, 0, 0);
        ensure!(
            unsafe { libc::getresuid(&mut real_uid, &mut effective_uid, &mut saved_uid) } == 0
                && unsafe { libc::getresgid(&mut real_gid, &mut effective_gid, &mut saved_gid) }
                    == 0,
            "C01 process credentials unavailable"
        );
        let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
        ensure!(count >= 0, "C01 supplementary credentials unavailable");
        let mut groups = vec![0; count as usize];
        ensure!(
            unsafe { libc::getgroups(count, groups.as_mut_ptr()) } == count,
            "C01 supplementary credentials changed"
        );
        // Linux capability ABI v3 uses two 32-bit words. pid=0 reads this thread,
        // without trusting procfs paths or environment-provided observations.
        let mut header = CapabilityHeader {
            version: 0x2008_0522,
            pid: 0,
        };
        let mut capabilities = [CapabilityData::default(); 2];
        ensure!(
            unsafe { libc::syscall(libc::SYS_capget, &mut header, capabilities.as_mut_ptr()) } == 0,
            "C01 process capabilities unavailable"
        );
        Ok(Self {
            uids: [real_uid, effective_uid, saved_uid],
            gids: [real_gid, effective_gid, saved_gid],
            groups,
            no_new_privileges: unsafe { libc::prctl(libc::PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) },
            capabilities,
        })
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.uids[0] != 0
                && self.uids.iter().all(|id| *id == self.uids[0])
                && self.gids[0] != 0
                && self.gids.iter().all(|id| *id == self.gids[0])
                && !self.groups.contains(&0),
            "C01 requires permanently dropped non-root credentials"
        );
        ensure!(
            self.no_new_privileges == 1,
            "C01 requires no-new-privileges"
        );
        // Ambient capabilities are a subset of permitted and inheritable, so
        // requiring all three sets empty also excludes ambient authority.
        ensure!(
            self.capabilities
                .iter()
                .all(|set| set.effective == 0 && set.permitted == 0 && set.inheritable == 0),
            "C01 requires empty process capabilities"
        );
        Ok(())
    }
}

pub(super) fn require_unprivileged() -> Result<()> {
    Privileges::read()
        .context("C01 isolation inspection failed")?
        .validate()
}

/// Protected managers must not start an old backend/interpreter or an arbitrary
/// user-service client with their identity's file access. Host/terminal/container
/// execution belongs to separately credentialed, typed supervisor operations.
/// Install before receiving any key and before creating application threads.
#[cfg(test)]
pub(super) fn deny_further_exec() -> Result<()> {
    executable_syscalls(true)
}

pub(super) fn restrict_execution_to_proxy(proxy: &std::os::fd::OwnedFd) -> Result<()> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::OpenOptionsExt;
    crate::runtime_proxy::verify(proxy)?;
    crate::runtime_proxy::require_anonymous_exec_guard()?;
    #[repr(C)]
    struct Ruleset {
        handled_access_fs: u64,
    }
    #[repr(C, packed)]
    struct PathRule {
        allowed_access: u64,
        parent_fd: i32,
    }
    let abi = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<u8>(),
            0,
            1,
        )
    };
    ensure!(abi >= 2, "C01 requires Landlock REFER support");
    const REFER: u64 = 1 << 13;
    let attributes = Ruleset {
        handled_access_fs: 1 | REFER,
    };
    let raw = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &attributes,
            std::mem::size_of::<Ruleset>(),
            0,
        )
    };
    ensure!(raw >= 0, "C01 executable confinement unavailable");
    let ruleset = unsafe { OwnedFd::from_raw_fd(raw as i32) };
    let rule = PathRule {
        allowed_access: 1,
        parent_fd: proxy.as_raw_fd(),
    };
    ensure!(
        unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                ruleset.as_raw_fd(),
                1,
                &rule,
                0,
            )
        } == 0,
        "C01 proxy executable rule refused"
    );
    // REFER is denied implicitly even when omitted from handled rights. Preserve
    // ordinary DAC-governed reparenting/restore; grant NO directory-wide EXECUTE.
    let root = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open("/")?;
    let refer = PathRule {
        allowed_access: REFER,
        parent_fd: root.as_raw_fd(),
    };
    ensure!(
        unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                ruleset.as_raw_fd(),
                1,
                &refer,
                0,
            )
        } == 0,
        "C01 filesystem reparent rule refused"
    );
    ensure!(
        unsafe { libc::syscall(libc::SYS_landlock_restrict_self, ruleset.as_raw_fd(), 0) } == 0,
        "C01 executable confinement failed"
    );
    executable_syscalls(false)
}

fn executable_syscalls(deny_exec: bool) -> Result<()> {
    #[cfg(target_arch = "x86_64")]
    const ARCH: u32 = 0xc000003e;
    #[cfg(target_arch = "aarch64")]
    const ARCH: u32 = 0xc00000b7;
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    anyhow::bail!("C01 executable exclusion is unqualified for this architecture");
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    {
        let statement = |code, k| libc::sock_filter {
            code,
            jt: 0,
            jf: 0,
            k,
        };
        let jump = |k, jt, jf| libc::sock_filter {
            code: 0x15,
            jt,
            jf,
            k,
        };
        let mut filter = vec![
            statement(0x20, 4), // seccomp_data.arch
            jump(ARCH, 1, 0),
            statement(0x06, 0x80000000), // KILL_PROCESS for foreign syscall ABI
            statement(0x20, 0),          // seccomp_data.nr
        ];
        #[cfg(target_arch = "x86_64")]
        filter.extend([
            libc::sock_filter {
                code: 0x45,
                jt: 0,
                jf: 1,
                k: 0x40000000,
            }, // x32 syscall bit
            statement(0x06, 0x00050000 | libc::EPERM as u32),
        ]);
        // A manager cannot change the clock/mount/user namespace after admission.
        // clone3's flags live behind a pointer, so request the standard libc
        // fallback and inspect clone's flags instead. Ordinary threads still work.
        for syscall in [libc::SYS_unshare, libc::SYS_setns] {
            filter.extend([
                jump(syscall as u32, 0, 1),
                statement(0x06, 0x00050000 | libc::EPERM as u32),
            ]);
        }
        filter.extend([
            jump(libc::SYS_clone3 as u32, 0, 1),
            statement(0x06, 0x00050000 | libc::ENOSYS as u32),
        ]);
        filter.extend([
            jump(libc::SYS_clone as u32, 0, 4),
            statement(0x20, 16), // args[0], little-endian low word of clone flags
            libc::sock_filter {
                code: 0x45,
                jt: 0,
                jf: 1,
                k: 0x7e020080,
            },
            statement(0x06, 0x00050000 | libc::EPERM as u32),
            statement(0x06, 0x7fff0000),
        ]);
        if deny_exec {
            filter.extend([
                jump(libc::SYS_execve as u32, 2, 0),
                jump(libc::SYS_execveat as u32, 1, 0),
                statement(0x06, 0x7fff0000),
                statement(0x06, 0x00050000 | libc::EPERM as u32),
            ]);
        } else {
            filter.push(statement(0x06, 0x7fff0000)); // Landlock handles executable identity.
        }
        let program = libc::sock_fprog {
            len: filter.len() as u16,
            filter: filter.as_mut_ptr(),
        };
        ensure!(
            unsafe { libc::syscall(libc::SYS_seccomp, 1, 1, &program) } == 0,
            "C01 executable exclusion unavailable"
        ); // SET_MODE_FILTER / TSYNC
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn static_probe() -> Vec<u8> {
        let mut bytes = vec![0u8; 132];
        bytes[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        bytes[16..18].copy_from_slice(&2u16.to_le_bytes());
        #[cfg(target_arch = "x86_64")]
        let (machine, code): (u16, [u8; 12]) =
            (62, [0xb8, 60, 0, 0, 0, 0xbf, 77, 0, 0, 0, 0x0f, 0x05]);
        #[cfg(target_arch = "aarch64")]
        let (machine, code): (u16, [u8; 12]) = (
            183,
            [
                0xa0, 0x09, 0x80, 0xd2, 0xa8, 0x0b, 0x80, 0xd2, 0x01, 0, 0, 0xd4,
            ],
        );
        bytes[18..20].copy_from_slice(&machine.to_le_bytes());
        bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
        bytes[24..32].copy_from_slice(&(0x400000u64 + 120).to_le_bytes());
        bytes[32..40].copy_from_slice(&64u64.to_le_bytes());
        bytes[52..54].copy_from_slice(&64u16.to_le_bytes());
        bytes[54..56].copy_from_slice(&56u16.to_le_bytes());
        bytes[56..58].copy_from_slice(&1u16.to_le_bytes());
        bytes[64..68].copy_from_slice(&1u32.to_le_bytes());
        bytes[68..72].copy_from_slice(&5u32.to_le_bytes());
        bytes[80..88].copy_from_slice(&0x400000u64.to_le_bytes());
        bytes[96..104].copy_from_slice(&132u64.to_le_bytes());
        bytes[104..112].copy_from_slice(&132u64.to_le_bytes());
        bytes[112..120].copy_from_slice(&4096u64.to_le_bytes());
        bytes[120..].copy_from_slice(&code);
        bytes
    }

    fn executable_memfd(name: &str) -> std::os::fd::OwnedFd {
        use std::io::Write;
        use std::os::fd::{AsRawFd, FromRawFd};
        let name = std::ffi::CString::new(name).unwrap();
        let raw = unsafe { libc::syscall(libc::SYS_memfd_create, name.as_ptr(), 0x10) } as i32; // MFD_EXEC
        assert!(raw >= 0);
        let mut file = unsafe { std::fs::File::from_raw_fd(raw) };
        file.write_all(&static_probe()).unwrap();
        assert_eq!(unsafe { libc::fchmod(raw, 0o755) }, 0);
        let readonly = std::fs::File::open(format!("/proc/self/fd/{raw}")).unwrap();
        assert_eq!(
            unsafe { libc::fcntl(readonly.as_raw_fd(), libc::F_SETFD, 0) },
            0
        );
        readonly.into()
    }

    fn try_probe(fd: i32, proc_path: bool) -> i64 {
        let program = std::ffi::CString::new(if proc_path {
            format!("/proc/self/fd/{fd}")
        } else {
            String::new()
        })
        .unwrap();
        let name = std::ffi::CString::new("static-execution-probe").unwrap();
        let argv = [name.as_ptr(), std::ptr::null()];
        let env: [*const libc::c_char; 1] = [std::ptr::null()];
        unsafe {
            if proc_path {
                libc::syscall(
                    libc::SYS_execve,
                    program.as_ptr(),
                    argv.as_ptr(),
                    env.as_ptr(),
                )
            } else {
                libc::syscall(
                    libc::SYS_execveat,
                    fd,
                    program.as_ptr(),
                    argv.as_ptr(),
                    env.as_ptr(),
                    libc::AT_EMPTY_PATH,
                )
            }
        }
    }

    fn transfer_descriptor(socket: i32, descriptor: Option<i32>) -> i32 {
        // Exercise acquisition after policy entry, not only descriptors inherited
        // across exec. The sending endpoint remains in the unconfined parent.
        let mut byte = [1u8];
        let mut vector = libc::iovec {
            iov_base: byte.as_mut_ptr().cast(),
            iov_len: 1,
        };
        let mut control = [0usize; 8];
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        message.msg_iov = &mut vector;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen =
            unsafe { libc::CMSG_SPACE(std::mem::size_of::<i32>() as u32) } as usize;
        unsafe {
            let header = libc::CMSG_FIRSTHDR(&message);
            if let Some(fd) = descriptor {
                (*header).cmsg_level = libc::SOL_SOCKET;
                (*header).cmsg_type = libc::SCM_RIGHTS;
                (*header).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<i32>() as u32) as usize;
                std::ptr::write_unaligned(libc::CMSG_DATA(header).cast::<i32>(), fd);
                assert_eq!(libc::sendmsg(socket, &message, libc::MSG_NOSIGNAL), 1);
                fd
            } else {
                assert_eq!(
                    libc::recvmsg(
                        socket,
                        &mut message,
                        libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC
                    ),
                    1
                );
                assert_eq!(message.msg_flags & (libc::MSG_CTRUNC | libc::MSG_TRUNC), 0);
                let header = libc::CMSG_FIRSTHDR(&message);
                assert!(!header.is_null());
                assert_eq!((*header).cmsg_level, libc::SOL_SOCKET);
                assert_eq!((*header).cmsg_type, libc::SCM_RIGHTS);
                std::ptr::read_unaligned(libc::CMSG_DATA(header).cast::<i32>())
            }
        }
    }

    fn unprivileged() -> Privileges {
        Privileges {
            uids: [65534; 3],
            gids: [65534; 3],
            groups: vec![],
            no_new_privileges: 1,
            capabilities: [CapabilityData::default(); 2],
        }
    }

    #[test]
    fn refuses_retained_credentials_and_elevation() {
        assert!(unprivileged().validate().is_ok());
        for index in 0..3 {
            let mut state = unprivileged();
            state.uids[index] = 0;
            assert!(state.validate().is_err());
            let mut state = unprivileged();
            state.gids[index] = 0;
            assert!(state.validate().is_err());
        }
        let mut state = unprivileged();
        state.uids[2] = 1234;
        assert!(state.validate().is_err());
        let mut state = unprivileged();
        state.groups.push(0);
        assert!(state.validate().is_err());
        for flag in [-1, 0] {
            let mut state = unprivileged();
            state.no_new_privileges = flag;
            assert!(state.validate().is_err());
        }
        for word in 0..2 {
            for field in 0..3 {
                let mut state = unprivileged();
                match field {
                    0 => state.capabilities[word].effective = 1,
                    1 => state.capabilities[word].permitted = 1,
                    _ => state.capabilities[word].inheritable = 1,
                }
                assert!(state.validate().is_err());
            }
        }
    }

    #[test]
    fn kernel_credentials_child() {
        let Ok(case) = std::env::var("ARCHY_C01_ISOLATION_CHILD") else {
            return;
        };
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        assert!(matches!(
            case.as_str(),
            "dropped"
                | "saved-root"
                | "root-group"
                | "exec-denied"
                | "proxy-only"
                | "managed-proxy"
                | "memfd-control"
        ));
        // Drop inside this disposable child, after exec: exec itself resets
        // saved IDs and would otherwise erase the retained-root test condition.
        let group: libc::gid_t = 0;
        let group_count = if case == "root-group" { 1 } else { 0 };
        let saved = if case == "saved-root" { 0 } else { 65534 };
        unsafe {
            assert_eq!(libc::setgroups(group_count, &group), 0);
            assert_eq!(libc::setresgid(65534, 65534, 65534), 0);
            assert_eq!(libc::setresuid(65534, 65534, saved), 0);
            assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
        }
        assert_eq!(Privileges::read().unwrap().uids, [65534, 65534, saved]);
        let result = require_unprivileged();
        match case.as_str() {
            "dropped" | "exec-denied" | "proxy-only" | "managed-proxy" | "memfd-control" => {
                result.expect("permanently dropped process should qualify")
            }
            "saved-root" | "root-group" => assert!(result.is_err()),
            _ => panic!("unknown child case"),
        }
        let inherited: i32 = std::env::var("ARCHY_C01_MEMFD").unwrap().parse().unwrap();
        if case == "memfd-control" {
            try_probe(inherited, false);
            panic!("unconfined static memfd control did not execute");
        }
        if case == "exec-denied" {
            deny_further_exec().unwrap();
            assert_eq!(
                std::process::Command::new("/usr/bin/true")
                    .status()
                    .unwrap_err()
                    .raw_os_error(),
                Some(libc::EPERM)
            );
            let path = std::ffi::CString::new("/usr/bin/true").unwrap();
            let args = [path.as_ptr(), std::ptr::null()];
            let env: [*const libc::c_char; 1] = [std::ptr::null()];
            assert_eq!(
                unsafe {
                    libc::syscall(
                        libc::SYS_execveat,
                        libc::AT_FDCWD,
                        path.as_ptr(),
                        args.as_ptr(),
                        env.as_ptr(),
                        0,
                    )
                },
                -1
            );
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::EPERM)
            );
            #[cfg(target_arch = "x86_64")]
            {
                assert_eq!(unsafe { libc::syscall(libc::SYS_getpid | 0x40000000) }, -1);
                assert_eq!(
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(libc::EPERM)
                );
            }
            println!("EXEC_DENIAL_CHECKED");
        }
        if matches!(case.as_str(), "proxy-only" | "managed-proxy") {
            use std::io::Write;
            use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
            use std::os::unix::fs::OpenOptionsExt;
            let path = std::env::var_os("ARCHY_C01_PROXY_PATH").unwrap();
            let wrong = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
                .open("/usr/bin/true")
                .unwrap();
            assert!(crate::runtime_proxy::verify(&wrong.into()).is_err());
            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
                .open(&path)
                .unwrap();
            restrict_execution_to_proxy(&file.into()).unwrap();
            match std::fs::OpenOptions::new()
                .write(true)
                .open("/proc/thread-self/attr/apparmor/current")
            {
                Ok(mut control) => assert!(control.write_all(b"changeprofile unconfined").is_err()),
                Err(error) => assert!(
                    matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
                    ),
                    "unexpected AppArmor control error: {error}"
                ),
            }
            let import_socket: i32 = std::env::var("ARCHY_C01_IMPORT_SOCKET")
                .unwrap()
                .parse()
                .unwrap();
            let imported =
                unsafe { OwnedFd::from_raw_fd(transfer_descriptor(import_socket, None)) };
            assert!(std::process::Command::new("/usr/bin/true")
                .status()
                .is_err());
            assert!(std::process::Command::new("/bin/sh")
                .args(["-c", "exit 0"])
                .status()
                .is_err());
            let status = std::process::Command::new(&path)
                .args(["--", "/usr/bin/true"])
                .env("LD_PRELOAD", "/unavailable-test-preload.so")
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(125)); // Executes relay, then refuses absent endpoint.
            for label in ["created", "/../../usr/bin/probe", "../../tmp/probe"] {
                let created = executable_memfd(label);
                for fd in [inherited, imported.as_raw_fd(), created.as_raw_fd()] {
                    for proc_path in [false, true] {
                        assert_eq!(try_probe(fd, proc_path), -1);
                        assert_eq!(
                            std::io::Error::last_os_error().raw_os_error(),
                            Some(libc::EACCES)
                        );
                    }
                }
            }
            let data = tempfile::tempdir().unwrap();
            std::fs::create_dir(data.path().join("a")).unwrap();
            std::fs::create_dir(data.path().join("b")).unwrap();
            std::fs::write(data.path().join("a/file"), b"reparent").unwrap();
            std::fs::rename(data.path().join("a/file"), data.path().join("b/file")).unwrap();
            std::fs::hard_link(data.path().join("b/file"), data.path().join("a/link")).unwrap();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let node = data.path().join("node");
                tokio::fs::create_dir_all(node.join("identity"))
                    .await
                    .unwrap();
                tokio::fs::write(
                    node.join("identity/nostr_secret"),
                    b"synthetic-backup-identity",
                )
                .await
                .unwrap();
                let backup =
                    crate::backup::full::create_full_backup(&node, "fixture-passphrase", None)
                        .await
                        .unwrap();
                tokio::fs::write(node.join("identity/nostr_secret"), b"replaced-fixture")
                    .await
                    .unwrap();
                crate::backup::full::restore_full_backup(&node, &backup.id, "fixture-passphrase")
                    .await
                    .unwrap();
                assert_eq!(
                    tokio::fs::read(node.join("identity/nostr_secret"))
                        .await
                        .unwrap(),
                    b"synthetic-backup-identity"
                );
            });
            assert_eq!(std::thread::spawn(|| 42).join().unwrap(), 42);
            assert_eq!(unsafe { libc::syscall(libc::SYS_unshare, 0) }, -1);
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::EPERM)
            );
            assert_eq!(unsafe { libc::syscall(libc::SYS_setns, -1, 0) }, -1);
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::EPERM)
            );
            assert_eq!(
                unsafe { libc::syscall(libc::SYS_clone3, std::ptr::null::<u8>(), 0) },
                -1
            );
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ENOSYS)
            );
            println!("PROXY_ONLY_CHECKED");
        }
    }

    #[test]
    fn checks_real_kernel_credentials_in_disposable_children() {
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        assert_eq!(
            unsafe { libc::geteuid() },
            0,
            "isolated runner must provide namespace root"
        );
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let proxy = directory.path().join("archipelago-runtime-proxy");
        std::fs::write(&proxy, crate::runtime_proxy::BYTES).unwrap();
        std::fs::set_permissions(&proxy, std::fs::Permissions::from_mode(0o555)).unwrap();
        // Exercise the actual supervisor alias as well as a temporary executable
        // path. The former is an exact AppArmor exception, not directory-wide exec.
        let managed_directory = std::path::Path::new("/run/archipelago-c01/bin");
        std::fs::create_dir_all(managed_directory).unwrap();
        std::fs::set_permissions(
            managed_directory.parent().unwrap(),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        std::fs::set_permissions(managed_directory, std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let managed_proxy = managed_directory.join("archipelago-runtime-proxy");
        std::fs::write(&managed_proxy, crate::runtime_proxy::BYTES).unwrap();
        std::fs::set_permissions(&managed_proxy, std::fs::Permissions::from_mode(0o555)).unwrap();
        use std::os::fd::AsRawFd;
        let inherited = executable_memfd("inherited");
        for case in [
            "dropped",
            "saved-root",
            "root-group",
            "exec-denied",
            "memfd-control",
            "proxy-only",
            "managed-proxy",
        ] {
            let (sender, receiver) = std::os::unix::net::UnixDatagram::pair().unwrap();
            assert_eq!(
                unsafe { libc::fcntl(receiver.as_raw_fd(), libc::F_SETFD, 0) },
                0
            );
            transfer_descriptor(sender.as_raw_fd(), Some(inherited.as_raw_fd()));
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "c01_launcher::isolation::tests::kernel_credentials_child",
                    "--nocapture",
                ])
                .env("ARCHY_C01_ISOLATION_CHILD", case)
                .env(
                    "ARCHY_C01_PROXY_PATH",
                    if case == "managed-proxy" {
                        &managed_proxy
                    } else {
                        &proxy
                    },
                )
                .env("ARCHY_C01_MEMFD", inherited.as_raw_fd().to_string())
                .env("ARCHY_C01_IMPORT_SOCKET", receiver.as_raw_fd().to_string());
            let output = command.output().unwrap();
            if case == "memfd-control" {
                assert_eq!(output.status.code(), Some(77));
                continue;
            }
            assert!(
                output.status.success(),
                "case {case}: {} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            if case == "exec-denied" {
                assert!(String::from_utf8_lossy(&output.stdout).contains("EXEC_DENIAL_CHECKED"));
            }
            if matches!(case, "proxy-only" | "managed-proxy") {
                assert!(String::from_utf8_lossy(&output.stdout).contains("PROXY_ONLY_CHECKED"));
            }
        }
        std::fs::remove_file(managed_proxy).unwrap();
    }
}
