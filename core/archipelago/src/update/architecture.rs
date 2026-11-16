//! Architecture is release authorization, not a transport/filename hint.
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub(super) fn validate_document(document: &Value, target: &str) -> Result<()> {
    ensure!(
        matches!(target, "x86_64" | "aarch64"),
        "OTA is unavailable for this architecture"
    );
    // Historical signed releases are x86-only. Missing metadata must never
    // make them available to ARM, including through overrides and caches.
    let offered = match document.get("architecture") {
        None => "x86_64",
        Some(Value::String(value)) => value,
        Some(_) => anyhow::bail!("Invalid signed update architecture"),
    };
    ensure!(
        offered == target,
        "Update architecture {offered} does not match this node ({target})"
    );
    Ok(())
}

pub(super) fn validate_elf(header: &[u8], target: &str) -> Result<()> {
    let machine = match target {
        "x86_64" => 62u16,
        "aarch64" => 183u16,
        _ => anyhow::bail!("OTA is unavailable for this architecture"),
    };
    ensure!(
        header.len() >= 64
            && &header[..7] == b"\x7fELF\x02\x01\x01"
            && matches!(u16::from_le_bytes([header[16], header[17]]), 2 | 3)
            && u16::from_le_bytes([header[18], header[19]]) == machine
            && header[20..24] == [1, 0, 0, 0]
            && u16::from_le_bytes([header[52], header[53]]) == 64,
        "Update backend is not a compatible ELF64 executable for {target}"
    );
    Ok(())
}

pub(super) fn validate_backend(path: &Path) -> Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(
        file.metadata()?.is_file(),
        "Update backend must be a regular file"
    );
    let mut header = [0; 64];
    file.read_exact(&mut header)
        .context("Update backend ELF header is incomplete")?;
    validate_elf(&header, std::env::consts::ARCH)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(crate) fn elf(target: &str) -> Vec<u8> {
        let mut bytes = vec![0; 64];
        bytes[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        bytes[16] = 3;
        bytes[18..20]
            .copy_from_slice(&(if target == "aarch64" { 183u16 } else { 62u16 }).to_le_bytes());
        bytes[20] = 1;
        bytes[52] = 64;
        bytes
    }

    #[test]
    fn signed_target_and_legacy_compatibility_matrix() {
        for target in ["x86_64", "aarch64"] {
            for offered in ["x86_64", "aarch64", "arm", "amd64", "unknown"] {
                assert_eq!(
                    validate_document(&serde_json::json!({"architecture": offered}), target)
                        .is_ok(),
                    target == offered
                );
            }
            assert_eq!(
                validate_document(&serde_json::json!({}), target).is_ok(),
                target == "x86_64"
            );
            for invalid in [Value::Null, Value::Bool(true), serde_json::json!([target])] {
                assert!(
                    validate_document(&serde_json::json!({"architecture": invalid}), target)
                        .is_err()
                );
            }
        }
        assert!(validate_document(&serde_json::json!({"architecture": "arm"}), "arm").is_err());
    }

    #[test]
    fn backend_bytes_must_match_target_even_when_manifest_claims_it() {
        for target in ["x86_64", "aarch64"] {
            let bytes = elf(target);
            assert!(validate_elf(&bytes, target).is_ok());
            assert!(validate_elf(
                &bytes,
                if target == "x86_64" {
                    "aarch64"
                } else {
                    "x86_64"
                }
            )
            .is_err());
            for length in 0..64 {
                assert!(validate_elf(&bytes[..length], target).is_err());
            }
            for offset in [0, 4, 5, 6, 16, 18, 20, 52] {
                let mut corrupt = bytes.clone();
                corrupt[offset] ^= 0xff;
                assert!(validate_elf(&corrupt, target).is_err());
            }
        }
    }
}
