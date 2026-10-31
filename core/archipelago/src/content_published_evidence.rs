//! Durable signed-reply bytes, not a creation/dispatch capability.
//! Kept outside the legacy64KiB envelope: a valid64KiB signed reply may exceed
//! that limit after JSON escaping. Caller still needs the complete original,
//! request proof, phase and independently dispositioned key/restore policy.
use super::Journal;
use crate::native_publication_admission::response::VerifiedAdmissionEvidence;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::PathBuf,
};

const MAX_REPLY_BYTES: usize = 64 * 1024;

/// A content-addressed locator and association, never authenticated evidence.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetainedAdmissionReference {
    version: u8,
    creation_sha256: String,
    request_sha256: String,
    service_public_key: String,
    reply_sha256: String,
}

fn hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Journal {
    fn admission_blob_path(&self, digest: &str) -> Result<PathBuf> {
        anyhow::ensure!(hex64(digest), "Invalid retained admission digest");
        Ok(self
            .directory
            .join(format!("publication-evidence-{digest}.json")))
    }
    fn read_admission_blob(&self, digest: &str, ensure_durable: bool) -> Result<Vec<u8>> {
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.admission_blob_path(digest)?)?;
        let metadata = file.metadata()?;
        anyhow::ensure!(
            metadata.is_file() && metadata.permissions().mode() & 0o077 == 0,
            "Invalid private admission evidence file"
        );
        let mut bytes = Vec::new();
        (&file)
            .take((MAX_REPLY_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        anyhow::ensure!(
            bytes.len() <= MAX_REPLY_BYTES && hex::encode(Sha256::digest(&bytes)) == digest,
            "Retained admission evidence damaged"
        );
        if ensure_durable {
            file.sync_all()?;
        }
        Ok(bytes)
    }
    /// Global invoice journal lock remains held. No repair/overwrite of an
    /// existing damaged blob; interrupted writes stay fail-closed and retained.
    pub(crate) fn retain_admission_evidence(
        &self,
        evidence: &VerifiedAdmissionEvidence,
        creation_sha256: &str,
        request_sha256: &str,
        service_public_key: &str,
    ) -> Result<RetainedAdmissionReference> {
        evidence.check_retention_binding(creation_sha256, request_sha256, service_public_key)?;
        let bytes = evidence.signed_reply_bytes();
        anyhow::ensure!(
            bytes.len() <= MAX_REPLY_BYTES,
            "Admission evidence too large"
        );
        let reply_sha256 = hex::encode(Sha256::digest(bytes));
        let path = self.admission_blob_path(&reply_sha256)?;
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(bytes)?;
                file.sync_all()?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                anyhow::ensure!(
                    self.read_admission_blob(&reply_sha256, true)? == bytes,
                    "Existing admission evidence changed"
                );
            }
            Err(error) => return Err(error.into()),
        }
        fs::File::open(&self.directory)?.sync_all()?;
        Ok(RetainedAdmissionReference {
            version: 1,
            creation_sha256: creation_sha256.to_owned(),
            request_sha256: request_sha256.to_owned(),
            service_public_key: service_public_key.to_owned(),
            reply_sha256,
        })
    }
    /// Raw historical bytes only. A caller must independently verify the saved
    /// request/signature/key context; this never restores VerifiedAdmissionEvidence
    /// or a live one-shot token, and never evaluates current publication/readiness.
    pub(crate) fn read_retained_admission_bytes(
        &self,
        reference: &RetainedAdmissionReference,
        creation_sha256: &str,
        request_sha256: &str,
        service_public_key: &str,
    ) -> Result<Vec<u8>> {
        anyhow::ensure!(
            reference.version == 1
                && hex64(&reference.creation_sha256)
                && hex64(&reference.request_sha256)
                && hex64(&reference.service_public_key)
                && reference.creation_sha256 == creation_sha256
                && reference.request_sha256 == request_sha256
                && reference.service_public_key == service_public_key,
            "Retained admission reference association changed"
        );
        self.read_admission_blob(&reference.reply_sha256, false)
            .context("Original admission evidence unavailable; do not create again")
    }
}
