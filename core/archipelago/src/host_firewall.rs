//! The only writable firewall object is the generated FIPS website drop-in.
//! Ports are a 32-bit bitmap, not nft text, paths or an arbitrary network range.
use super::{executable, now, open_at, protected, run, Program};
use anyhow::{ensure, Result};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;
use std::time::Duration;

const NAME: &std::ffi::CStr = c"86-websites.nft";
const BASELINE: &str = "/etc/fips/fips.nft";
const MARKER: &str = "# Owned by Archipelago website publishing.\n";

fn render(mask: u32) -> String {
    let mut value = MARKER.to_owned();
    for bit in 0..32 {
        if mask & (1 << bit) != 0 {
            value.push_str(&format!(
                "iifname \"fips0\" tcp dport {} accept\n",
                32000 + bit
            ));
        }
    }
    value
}

fn validate_previous(contents: &str) -> Result<()> {
    let mut mask = 0u32;
    let body = contents
        .strip_prefix(MARKER)
        .ok_or_else(|| anyhow::anyhow!("foreign firewall configuration preserved"))?;
    for line in body.lines() {
        let port: u16 = line
            .strip_prefix("iifname \"fips0\" tcp dport ")
            .and_then(|s| s.strip_suffix(" accept"))
            .ok_or_else(|| anyhow::anyhow!("unknown firewall rule preserved"))?
            .parse()?;
        ensure!(
            (32000..32032).contains(&port),
            "foreign firewall port preserved"
        );
        mask |= 1 << (port - 32000);
    }
    ensure!(
        render(mask) == contents,
        "noncanonical firewall rules preserved"
    );
    Ok(())
}

fn directory() -> Result<File> {
    let mut file = File::open("/")?;
    for component in ["etc", "fips", "fips.d"] {
        file = open_at(&file, component, true)?;
        ensure!(
            protected(&file.metadata()?),
            "unprotected firewall ancestry"
        );
    }
    Ok(file)
}

fn previous(directory: &File) -> Result<Option<String>> {
    let raw = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            NAME.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        ensure!(
            std::io::Error::last_os_error().kind() == std::io::ErrorKind::NotFound,
            "firewall object open refused"
        );
        return Ok(None);
    }
    let file = unsafe { File::from_raw_fd(raw) };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && metadata.len() <= 4096
            && protected(&metadata),
        "unsafe firewall object"
    );
    let mut value = String::new();
    file.take(4097).read_to_string(&mut value)?;
    ensure!(value.len() <= 4096, "firewall object exceeds bound");
    validate_previous(&value)?;
    Ok(Some(value))
}

fn replace(directory: &File, contents: &str, end: Duration) -> Result<()> {
    let name = std::ffi::CString::new(format!(".websites-{}", uuid::Uuid::new_v4()))?;
    let raw = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o644,
        )
    };
    ensure!(raw >= 0, "firewall staging failed");
    let mut file = unsafe { File::from_raw_fd(raw) };
    let result = (|| -> Result<()> {
        ensure!(
            unsafe { libc::fchmod(file.as_raw_fd(), 0o644) } == 0,
            "firewall file mode failed"
        );
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        ensure!(now()? < end, "firewall deadline before replacement");
        ensure!(
            unsafe {
                libc::renameat(
                    directory.as_raw_fd(),
                    name.as_ptr(),
                    directory.as_raw_fd(),
                    NAME.as_ptr(),
                )
            } == 0,
            "firewall replacement failed"
        );
        directory.sync_all()?;
        Ok(())
    })();
    unsafe {
        libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0);
    }
    result
}

pub(super) fn reconcile(mask: u32, end: Duration) -> Result<()> {
    // The supervisor itself uses the managed network namespace. Its root I/O
    // child must be placed in the externally retained host namespace before
    // exec. Never report successful host firewall changes in a private netns.
    let current = File::open("/proc/self/ns/net")
        .map_err(|_| super::Unavailable)?
        .metadata()?;
    let initial = File::open("/proc/1/ns/net")
        .map_err(|_| super::Unavailable)?
        .metadata()?;
    if (current.dev(), current.ino()) != (initial.dev(), initial.ino()) {
        return Err(super::Unavailable.into());
    }
    // Pin the executable and verify the fixed baseline before changing any file.
    let nft = executable(Program::Nft)?;
    let mut base = File::open("/")?;
    for component in ["etc", "fips"] {
        base = open_at(&base, component, true)?;
        ensure!(
            protected(&base.metadata()?),
            "unprotected FIPS baseline ancestry"
        );
    }
    let baseline = open_at(&base, "fips.nft", false)?;
    let metadata = baseline.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && metadata.len() <= 65536
            && protected(&metadata),
        "unsafe FIPS baseline"
    );
    let mut contents = String::new();
    baseline.take(65537).read_to_string(&mut contents)?;
    ensure!(
        contents.len() <= 65536
            && contents.contains("/etc/fips/fips.d/*.nft")
            && contents.contains("table inet fips"),
        "unsupported FIPS baseline preserved"
    );
    let directory = directory()?;
    let old = previous(&directory)?;
    let next = render(mask);
    if old.is_none() && mask == 0 {
        return Ok(());
    }
    // A previous owner may have retired after persisting this exact file but
    // before observing nft completion. Equal bytes do not prove kernel state.
    replace(&directory, &next, end)?;
    // Check failure has no kernel effects. Restore the prior persistent file
    // before reporting refusal. An apply timeout is uncertain and is NOT retried
    // or rolled back: the channel/worker retires and external reconciliation is
    // needed to observe the actual kernel state.
    if let Err(error) = run(
        nft.try_clone()?,
        vec!["--check".into(), "--file".into(), BASELINE.into()],
        end,
    ) {
        if let Some(old) = old {
            replace(&directory, &old, end)?;
        } else {
            ensure!(
                unsafe { libc::unlinkat(directory.as_raw_fd(), NAME.as_ptr(), 0) } == 0,
                "firewall check rollback failed"
            );
            directory.sync_all()?;
        }
        return Err(error);
    }
    run(nft, vec!["--file".into(), BASELINE.into()], end)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bitmap_cannot_open_management_wallet_or_other_interfaces() {
        assert_eq!(render(0), MARKER);
        let full = render(u32::MAX);
        assert_eq!(full.lines().count(), 33);
        assert!(full.contains("32000 accept") && full.contains("32031 accept"));
        validate_previous(&full).unwrap();
        for text in [
            format!("{MARKER}flush ruleset\n"),
            format!("{MARKER}iifname \"fips0\" tcp dport 22 accept\n"),
            "foreign".into(),
        ] {
            assert!(validate_previous(&text).is_err());
        }
    }
    #[test]
    fn retained_dropin_refuses_links_and_preserves_other_files() {
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        let root = tempfile::tempdir().unwrap();
        let directory = File::open(root.path()).unwrap();
        let foreign = root.path().join("85-app-ports.nft");
        std::fs::write(&foreign, "preserve").unwrap();
        assert!(previous(&directory).unwrap().is_none());
        replace(
            &directory,
            &render(5),
            now().unwrap() + Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(previous(&directory).unwrap().unwrap(), render(5));
        let path = root.path().join("86-websites.nft");
        std::fs::hard_link(&path, root.path().join("alias")).unwrap();
        assert!(previous(&directory).is_err());
        assert_eq!(std::fs::read_to_string(foreign).unwrap(), "preserve");
    }
}
