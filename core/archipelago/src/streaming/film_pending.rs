//! Own only the temporary name allocated by this operation. Dropping a cancelled
//! staging future must not retain partial private film bytes, and must never
//! remove a previously published segment or registration.
use crate::media_registration as io;
use anyhow::Result;
use std::{ffi::CString, fs::File, os::fd::AsRawFd};
pub(crate) struct Pending<'a> {
    directory: &'a File,
    pub name: String,
    pub file: File,
}
pub(crate) fn create(directory: &File) -> Result<Pending<'_>> {
    let (name, file) = io::temporary(directory)?;
    Ok(Pending {
        directory,
        name,
        file,
    })
}
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        // name came from temporary(), never from an app or peer request. If it
        // was already published/unlinked, ENOENT is harmless. Do not follow or
        // delete the committed destination, including after a partial link/fsync.
        if let Ok(name) = CString::new(self.name.as_str()) {
            unsafe {
                libc::unlinkat(self.directory.as_raw_fd(), name.as_ptr(), 0);
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[tokio::test]
    async fn cancelled_film_stage_removes_only_its_unpublished_partial_bytes() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("seg_000.ts"),
            b"already published original",
        )
        .unwrap();
        let path = root.path().to_owned();
        let (send, ready) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let directory = io::open_directory(&path)?;
            let mut partial = create(&directory)?;
            partial.file.write_all(b"interrupted private bytes")?;
            send.send(partial.name.clone()).unwrap();
            std::future::pending::<()>().await;
            Ok::<_, anyhow::Error>(())
        });
        let name = ready.await.unwrap();
        assert!(root.path().join(&name).exists());
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(!root.path().join(name).exists());
        assert_eq!(
            std::fs::read(root.path().join("seg_000.ts")).unwrap(),
            b"already published original"
        );
    }
    #[test]
    fn completed_film_stage_survives_temporary_cleanup() {
        let root = tempfile::tempdir().unwrap();
        let directory = io::open_directory(root.path()).unwrap();
        let temporary_name;
        {
            let mut pending = create(&directory).unwrap();
            temporary_name = pending.name.clone();
            pending.file.write_all(b"complete verified bytes").unwrap();
            pending.file.sync_all().unwrap();
            io::publish_file(&directory, &pending.name, "seg_001.ts").unwrap();
        }
        assert!(!root.path().join(temporary_name).exists());
        assert_eq!(
            std::fs::read(root.path().join("seg_001.ts")).unwrap(),
            b"complete verified bytes"
        );
    }
}
