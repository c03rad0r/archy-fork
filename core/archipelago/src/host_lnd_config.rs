//! Fixed-destination LND config I/O. No wallet files, executable or path fields.
//! The transport is installed by host_access after authenticating its channel.
//! Until that integration is installed, protected callers fail closed.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::future::Future;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;
use std::pin::Pin;
use std::sync::OnceLock;

pub(crate) const MAX_CONFIG: usize = 4096;

// Bound during decoding, not after allocating a caller-provided array. Both
// requests together fit the existing 64KiB host packet even with JSON escaping.
#[derive(Clone, Serialize)]
#[serde(transparent)]
pub(crate) struct ConfigBytes(Vec<u8>);
impl Drop for ConfigBytes {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}
impl<'de> Deserialize<'de> for ConfigBytes {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct Bounded;
        impl<'de> serde::de::Visitor<'de> for Bounded {
            type Value = ConfigBytes;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("at most 4096 LND configuration bytes")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut bytes = ConfigBytes(Vec::new());
                while let Some(byte) = seq.next_element::<u8>()? {
                    if bytes.0.len() == MAX_CONFIG {
                        return Err(serde::de::Error::custom("LND configuration exceeds bound"));
                    }
                    bytes.0.push(byte);
                }
                Ok(bytes)
            }
        }
        d.deserialize_seq(Bounded)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum Operation {
    Read,
    Replace {
        expected: Option<ConfigBytes>,
        contents: ConfigBytes,
    },
}

type TransportFuture = Pin<Box<dyn Future<Output = Result<Vec<u8>>> + Send>>;
type Transport = fn(Operation) -> TransportFuture;
static TRANSPORT: OnceLock<Transport> = OnceLock::new();

/// Only the authenticated host_access installer calls this; no alternate I/O.
pub(crate) fn install_transport(transport: Transport) -> Result<()> {
    TRANSPORT
        .set(transport)
        .map_err(|_| anyhow::anyhow!("LND config transport already installed"))
}

async fn request(operation: Operation) -> Result<Vec<u8>> {
    TRANSPORT
        .get()
        .context("protected LND config capability not integrated")?(operation)
    .await
}

pub(crate) async fn read() -> Result<Option<String>> {
    let response = zeroize::Zeroizing::new(request(Operation::Read).await?);
    // A one-byte presence marker distinguishes absence from empty content and
    // from an unavailable/failed read. Never interpret Unavailable as absent.
    match response.split_first() {
        Some((0, rest)) if rest.is_empty() => Ok(None),
        Some((1, rest)) if rest.len() <= MAX_CONFIG => {
            Ok(Some(std::str::from_utf8(rest)?.to_owned()))
        }
        _ => anyhow::bail!("invalid protected LND config response"),
    }
}

pub(crate) async fn replace(expected: Option<&str>, contents: &str) -> Result<()> {
    validate(contents.as_bytes())?;
    if let Some(old) = expected {
        validate(old.as_bytes())?;
    }
    let reply = request(Operation::Replace {
        expected: expected.map(|s| ConfigBytes(s.as_bytes().to_vec())),
        contents: ConfigBytes(contents.as_bytes().to_vec()),
    })
    .await?;
    ensure!(
        reply == b"ok",
        "invalid protected LND config write acknowledgement"
    );
    Ok(())
}

fn validate(bytes: &[u8]) -> Result<()> {
    ensure!(
        bytes.len() <= MAX_CONFIG && !bytes.contains(&0),
        "invalid/bounded LND configuration required"
    );
    std::str::from_utf8(bytes).context("LND configuration is not UTF-8")?;
    Ok(())
}

fn open_at(parent: &File, name: &std::ffi::CStr, flags: i32, mode: u32) -> std::io::Result<File> {
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
            mode,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn current(dir: &File) -> Result<Option<(ConfigBytes, std::fs::Metadata)>> {
    let file = match open_at(dir, c"lnd.conf", libc::O_RDONLY, 0) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).context("opening runtime LND config"),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1 && metadata.len() <= MAX_CONFIG as u64,
        "LND config must be bounded, regular and single-link"
    );
    ensure!(
        metadata.mode() & 0o7022 == 0,
        "LND config has unsafe permissions"
    );
    let mut bytes = ConfigBytes(Vec::new());
    (&file)
        .take(MAX_CONFIG as u64 + 1)
        .read_to_end(&mut bytes.0)?;
    let after = file.metadata()?;
    ensure!(
        bytes.0.len() as u64 == metadata.len()
            && after.nlink() == 1
            && after.len() == metadata.len()
            && (
                after.mtime(),
                after.mtime_nsec(),
                after.ctime(),
                after.ctime_nsec()
            ) == (
                metadata.mtime(),
                metadata.mtime_nsec(),
                metadata.ctime(),
                metadata.ctime_nsec()
            ),
        "LND config changed during read"
    );
    validate(&bytes.0)?;
    Ok(Some((bytes, metadata)))
}

/// Called only by HostOwner with its retained FD5 runtime directory, within its
/// existing serialized, supervised deadline. An error after rename is uncertain;
/// the channel must retire, never retry automatically. This does not start LND.
pub(crate) fn execute(root: &File, operation: Operation) -> Result<Vec<u8>> {
    // Installation must prepare the app directory using runtime ownership. Do
    // not create/chown arbitrary app or wallet directories as root here.
    let dir = open_at(root, c"lnd", libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
    let old = current(&dir)?;
    match operation {
        Operation::Read => {
            let mut reply = vec![u8::from(old.is_some())];
            if let Some((bytes, _)) = old {
                reply.extend_from_slice(&bytes.0);
            }
            Ok(reply)
        }
        Operation::Replace { expected, contents } => {
            validate(&contents.0)?;
            ensure!(
                old.as_ref().map(|(b, _)| b.0.as_slice())
                    == expected.as_ref().map(|b| b.0.as_slice()),
                "LND config changed since read; replacement refused"
            );
            let name = std::ffi::CString::new(format!(".lnd-config-{}", uuid::Uuid::new_v4()))?;
            let mut staged = open_at(
                &dir,
                &name,
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                0o600,
            )?;
            let result = (|| -> Result<()> {
                staged.write_all(&contents.0)?;
                if let Some((_, metadata)) = &old {
                    ensure!(
                        unsafe { libc::fchown(staged.as_raw_fd(), metadata.uid(), metadata.gid()) }
                            == 0,
                        "preserving LND config owner failed"
                    );
                    ensure!(
                        unsafe { libc::fchmod(staged.as_raw_fd(), metadata.mode() & 0o777) } == 0,
                        "preserving LND config mode failed"
                    );
                } else {
                    // Fresh config belongs to the prepared app directory owner,
                    // not root by accident. No caller-supplied UID/GID is admitted.
                    let owner = dir.metadata()?;
                    ensure!(
                        unsafe { libc::fchown(staged.as_raw_fd(), owner.uid(), owner.gid()) } == 0,
                        "setting initial LND config owner failed"
                    );
                }
                staged.sync_all()?;
                let check = current(&dir)?;
                ensure!(
                    check.as_ref().map(|(b, m)| (
                        &b.0,
                        m.dev(),
                        m.ino(),
                        m.uid(),
                        m.gid(),
                        m.mode()
                    )) == old.as_ref().map(|(b, m)| (
                        &b.0,
                        m.dev(),
                        m.ino(),
                        m.uid(),
                        m.gid(),
                        m.mode()
                    )),
                    "LND config changed during replacement"
                );
                ensure!(
                    unsafe {
                        libc::renameat(
                            dir.as_raw_fd(),
                            name.as_ptr(),
                            dir.as_raw_fd(),
                            c"lnd.conf".as_ptr(),
                        )
                    } == 0,
                    "atomic LND config replacement failed"
                );
                dir.sync_all()?;
                Ok(())
            })();
            // Only the randomly named staging entry created by this operation.
            unsafe {
                libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0);
            }
            result?;
            Ok(b"ok".to_vec())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn fixture() -> (tempfile::TempDir, File) {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("lnd")).unwrap();
        let root = File::open(temp.path()).unwrap();
        (temp, root)
    }
    fn write(root: &File, old: Option<&[u8]>, new: &[u8]) -> Result<Vec<u8>> {
        execute(
            root,
            Operation::Replace {
                expected: old.map(|b| ConfigBytes(b.to_vec())),
                contents: ConfigBytes(new.to_vec()),
            },
        )
    }
    #[test]
    fn fixed_runtime_atomic_preservation_and_stale_refusal() {
        let (temp, root) = fixture();
        assert_eq!(execute(&root, Operation::Read).unwrap(), [0]);
        write(&root, None, b"alias=original\n").unwrap();
        let path = temp.path().join("lnd/lnd.conf");
        let before = path.metadata().unwrap();
        assert_eq!(before.mode() & 0o777, 0o600);
        assert!(write(&root, None, b"stale").is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        write(
            &root,
            Some(b"alias=original\n"),
            b"alias=$(not-a-command)\n",
        )
        .unwrap();
        let after = path.metadata().unwrap();
        assert_eq!((before.uid(), before.gid()), (after.uid(), after.gid()));
        assert_eq!(after.mode() & 0o777, 0o640);
        assert_ne!(before.ino(), after.ino());
        assert_eq!(std::fs::read(path).unwrap(), b"alias=$(not-a-command)\n");
    }
    #[test]
    fn refuses_links_special_files_and_oversize_without_touching_target() {
        let (temp, root) = fixture();
        let target = temp.path().join("canary");
        std::fs::write(&target, b"wallet-canary").unwrap();
        let path = temp.path().join("lnd/lnd.conf");
        symlink(&target, &path).unwrap();
        assert!(write(&root, None, b"new").is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::hard_link(&target, &path).unwrap();
        assert!(execute(&root, Operation::Read).is_err());
        std::fs::remove_file(&path).unwrap();
        let cpath = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);
        assert!(execute(&root, Operation::Read).is_err());
        std::fs::remove_file(&path).unwrap();
        assert!(write(&root, None, &vec![b'a'; MAX_CONFIG + 1]).is_err());
        assert!(write(&root, None, b"bad\0config").is_err());
        assert!(!path.exists());
        assert_eq!(std::fs::read(target).unwrap(), b"wallet-canary");
    }
    #[test]
    fn pins_runtime_root_and_refuses_symlink_app_directory() {
        let (temp, root) = fixture();
        let moved = temp.path().join("retained-lnd");
        std::fs::rename(temp.path().join("lnd"), &moved).unwrap();
        symlink(&moved, temp.path().join("lnd")).unwrap();
        assert!(execute(&root, Operation::Read).is_err());
        assert!(!moved.join("lnd.conf").exists());
    }
    #[test]
    fn wire_rejects_commands_paths_unknown_fields_and_oversized_bytes() {
        for wire in [
            r#"{"Read":{"path":"/etc/shadow"}}"#,
            r#"{"Replace":{"expected":null,"contents":[],"path":"/etc/shadow"}}"#,
            r#"{"Command":"id"}"#,
        ] {
            assert!(serde_json::from_str::<Operation>(wire).is_err());
        }
        let wire =
            serde_json::json!({"Replace":{"expected":null,"contents":vec![0; MAX_CONFIG + 1]}});
        assert!(serde_json::from_value::<Operation>(wire).is_err());
    }
}
