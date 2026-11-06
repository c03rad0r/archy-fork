//! Explicit, data-only import of hash-appointed legacy display rows.
//! This is not authenticated recovery of an existing C01 store. The coordinator
//! must hold writer exclusion and preserve the original source. No time grant,
//! signature, replay receipt, or absent historical incarnation is manufactured.
use super::*;
use crate::federation::protected_storage::Prepared;
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Appointment {
    pub source_device: u64,
    pub source_inode: u64,
    pub source_uid: u32,
    pub source_gid: u32,
    pub source_sha256: [u8; 32],
    pub approval_sha256: [u8; 32],
    /// Explicit first C01 floor supplied by reviewed migration authority.
    /// It is not inferred from legacy row timestamps or supplied to a clock.
    pub approved_watermark: u64,
}

pub(super) fn prepare(
    appointment: &Appointment,
    source: OwnedFd,
    binding: &Binding,
    key: &[u8; 32],
) -> Result<Prepared> {
    ensure!(
        appointment.approval_sha256 != [0; 32]
            && appointment.source_sha256 != [0; 32]
            && appointment.approved_watermark > 0,
        "explicit nonzero migration approval/floor required"
    );
    ensure!(
        unsafe { libc::fcntl(source.as_raw_fd(), libc::F_GETFL) } & libc::O_ACCMODE
            == libc::O_RDONLY,
        "legacy source must be a read-only capability"
    );
    let mut file = std::fs::File::from(source);
    let before = file.metadata()?;
    ensure!(
        before.is_file()
            && before.nlink() == 1
            && (before.dev(), before.ino(), before.uid(), before.gid())
                == (
                    appointment.source_device,
                    appointment.source_inode,
                    appointment.source_uid,
                    appointment.source_gid
                )
            && before.len() <= 4 * 1024 * 1024,
        "legacy source custody/size differs"
    );
    file.seek(SeekFrom::Start(0))?;
    let mut bytes = zeroize::Zeroizing::new(Vec::new());
    (&mut file)
        .take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    ensure!(
        bytes.len() as u64 == before.len()
            && (
                before.dev(),
                before.ino(),
                before.len(),
                before.mtime_nsec(),
                before.mtime(),
                before.ctime_nsec(),
                before.ctime(),
                before.mode(),
                before.uid(),
                before.gid(),
                before.nlink()
            ) == (
                after.dev(),
                after.ino(),
                after.len(),
                after.mtime_nsec(),
                after.mtime(),
                after.ctime_nsec(),
                after.ctime(),
                after.mode(),
                after.uid(),
                after.gid(),
                after.nlink()
            )
            && <[u8; 32]>::from(Sha256::digest(&*bytes)) == appointment.source_sha256,
        "legacy source changed or differs from approved bytes"
    );
    let snapshot =
        crate::federation::pending::correlation::protected_owner::legacy_migration_snapshot(
            &bytes,
            &hex::encode(binding.local_identity),
        )?;
    Prepared::new(
        snapshot,
        binding.incarnation,
        1,
        appointment.approved_watermark,
        key,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy() -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({"requests":[{
            "id":"retained-row", "from_nostr_pubkey":"02".repeat(32),
            "from_nostr_npub":"retained-display-only", "from_did":"did:fixture:peer",
            "from_name":"retained peer", "message":"preserve the old request",
            "received_at":"2026-09-30T00:00:00Z", "state":"pending", "outbound":false
        }]}))
        .unwrap()
    }

    fn appointment(path: &Path, raw: &[u8]) -> Appointment {
        let m = std::fs::metadata(path).unwrap();
        Appointment {
            source_device: m.dev(),
            source_inode: m.ino(),
            source_uid: m.uid(),
            source_gid: m.gid(),
            source_sha256: Sha256::digest(raw).into(),
            approval_sha256: [4; 32],
            approved_watermark: 1793680000,
        }
    }

    fn binding() -> Binding {
        Binding {
            local_identity: [1; 32],
            incarnation: [3; 32],
            reader_schema: 2,
            writer_schema: 2,
        }
    }

    #[test]
    fn approved_nonempty_import_preserves_original_and_rejects_replaced_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("pending_requests.json");
        let raw = legacy();
        std::fs::write(&source, &raw).unwrap();
        let approved = appointment(&source, &raw);
        assert!(prepare(
            &approved,
            std::fs::File::open(&source).unwrap().into(),
            &binding(),
            &[7; 32]
        )
        .is_ok());
        assert_eq!(std::fs::read(&source).unwrap(), raw);
        std::fs::write(&source, b"{\"requests\":[]}").unwrap();
        assert!(prepare(
            &approved,
            std::fs::File::open(&source).unwrap().into(),
            &binding(),
            &[7; 32]
        )
        .is_err());
    }

    #[test]
    fn legacy_conversion_cannot_drop_watermark_unknown_fields_or_signed_provenance() {
        let raw = legacy();
        let original: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        for field in ["watermark", "incarnation", "protected", "unknown_field"] {
            let mut changed = original.clone();
            changed[field] = serde_json::json!(17);
            assert!(crate::federation::pending::correlation::protected_owner::legacy_migration_snapshot(
                &serde_json::to_vec(&changed).unwrap(), &hex::encode(binding().local_identity)).is_err());
        }
        let mut changed = original;
        changed["requests"][0]["source_event_id"] = serde_json::json!("09".repeat(32));
        assert!(
            crate::federation::pending::correlation::protected_owner::legacy_migration_snapshot(
                &serde_json::to_vec(&changed).unwrap(),
                &hex::encode(binding().local_identity)
            )
            .is_err()
        );
    }

    #[test]
    fn import_refuses_zero_floor_and_writable_source_capability() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy");
        let raw = legacy();
        std::fs::write(&path, &raw).unwrap();
        let mut approved = appointment(&path, &raw);
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        assert!(prepare(&approved, file.into(), &binding(), &[7; 32]).is_err());
        approved.approved_watermark = 0;
        assert!(prepare(
            &approved,
            std::fs::File::open(&path).unwrap().into(),
            &binding(),
            &[7; 32]
        )
        .is_err());
    }

    #[test]
    fn duplicate_legacy_keys_are_not_silently_collapsed() {
        let raw = String::from_utf8(legacy()).unwrap();
        let duplicate = raw.replacen("{\"requests\":", "{\"requests\":[],\"requests\":", 1);
        assert!(
            crate::federation::pending::correlation::protected_owner::legacy_migration_snapshot(
                duplicate.as_bytes(),
                &hex::encode(binding().local_identity)
            )
            .is_err()
        );
        let duplicate = raw.replacen(
            "\"id\":\"retained-row\"",
            "\"id\":\"discarded-row\",\"id\":\"retained-row\"",
            1,
        );
        assert_ne!(duplicate, raw);
        assert!(
            crate::federation::pending::correlation::protected_owner::legacy_migration_snapshot(
                duplicate.as_bytes(),
                &hex::encode(binding().local_identity)
            )
            .is_err()
        );
    }
}
