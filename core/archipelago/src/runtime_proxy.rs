//! Exact statically linked command relay, built from the same source as backend.
use anyhow::{ensure, Result};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::OpenOptionsExt;

pub(crate) const BYTES: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/archipelago-runtime-proxy"));
const EXEC_PROFILE: &str =
    include_str!("../../../image-recipe/configs/archipelago-manager-exec.profile.in");

pub(crate) fn profile_name() -> String {
    format!(
        "archipelago-manager-exec-{}",
        hex::encode(Sha256::digest(EXEC_PROFILE.as_bytes()))
    )
}

pub(crate) fn export_profile() -> Result<()> {
    ensure!(
        std::env::args_os().len() == 2,
        "execution profile export accepts no arguments"
    );
    std::io::stdout().lock().write_all(
        EXEC_PROFILE
            .replace("@PROFILE@", &profile_name())
            .as_bytes(),
    )?;
    Ok(())
}

pub(crate) fn require_anonymous_exec_guard() -> Result<()> {
    // AppArmor proc attributes address a task. /proc/self selects the thread
    // group leader, so a non-leader's write is refused even while unconfined.
    let path = "/proc/thread-self/attr/apparmor/current";
    let wanted = format!("{} (enforce)", profile_name());
    let read = || -> Result<String> {
        let mut value = String::new();
        std::fs::File::open(path)?
            .take(1025)
            .read_to_string(&mut value)?;
        ensure!(
            value.len() <= 1024,
            "execution policy identity exceeds bound"
        );
        Ok(value.trim().to_owned())
    };
    if read()? != wanted {
        // This can only enter the exact root-loaded policy. No profile creation,
        // replacement, complain mode or environment-selected fallback is allowed.
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)?
            .write_all(format!("changeprofile {}", profile_name()).as_bytes())?;
    }
    ensure!(
        read()? == wanted,
        "required anonymous-execution guard is not enforcing"
    );
    Ok(())
}

pub(crate) fn export() -> Result<()> {
    ensure!(
        std::env::args_os().len() == 2 && !BYTES.is_empty(),
        "runtime proxy export unavailable"
    );
    std::io::stdout().lock().write_all(BYTES)?;
    Ok(())
}

pub(crate) fn verify(fd: &OwnedFd) -> Result<()> {
    ensure!(
        !BYTES.is_empty(),
        "runtime proxy unavailable for this platform"
    );
    let retained = std::fs::File::from(fd.try_clone()?);
    let identity = retained.metadata()?;
    ensure!(
        identity.is_file(),
        "runtime proxy capability is not a regular file"
    );
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    ensure!(
        flags >= 0 && flags & libc::O_PATH != 0,
        "runtime proxy requires an O_PATH capability"
    );
    // Reopen the retained capability, not a caller-selected pathname. O_PATH
    // supports Landlock; this read-only alias authenticates its exact contents.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(format!("/proc/self/fd/{}", fd.as_raw_fd()))?;
    let before = file.metadata()?;
    ensure!(
        identity.dev() == before.dev() && identity.ino() == before.ino(),
        "runtime proxy capability changed"
    );
    ensure!(
        before.is_file()
            && before.uid() == 0
            && before.nlink() == 1
            && before.mode() & 0o6022 == 0
            && before.mode() & 0o005 == 0o005
            && before.len() == BYTES.len() as u64,
        "runtime proxy is not a protected executable"
    );
    let mut bytes = Vec::with_capacity(BYTES.len() + 1);
    (&file)
        .take(BYTES.len() as u64 + 1)
        .read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    ensure!(
        bytes == BYTES
            && before.dev() == after.dev()
            && before.ino() == after.ino()
            && before.mode() == after.mode()
            && before.uid() == after.uid()
            && before.nlink() == after.nlink()
            && before.mtime_nsec() == after.mtime_nsec()
            && before.mtime() == after.mtime()
            && before.ctime_nsec() == after.ctime_nsec()
            && before.ctime() == after.ctime(),
        "runtime proxy differs from the pinned backend artifact"
    );
    Ok(())
}
