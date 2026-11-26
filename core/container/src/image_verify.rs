//! Container image signature verification (cosign).
//!
//! The manifest/catalog `image_signature` field is a *claim* that the image
//! is signed with the fleet's cosign key. Verification runs at the pull
//! choke points (`PodmanClient::pull_image`, `DockerRuntime::pull_image`);
//! a declared signature that cannot be verified hard-fails the pull.
//!
//! Every pull requires a real claim, an immutable SHA-256 image reference,
//! the provisioned pinned public key and successful cosign verification.
//! Missing signing prerequisites block pulls; they never enable a migration
//! bypass. A digest binds verification to the exact bytes the runtime pulls.

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// The literal placeholder every pre-ceremony manifest carries.
pub const SIGNATURE_PLACEHOLDER: &str = "cosign://...";

/// Env override for the pinned cosign public key path (tests, staging).
pub const COSIGN_PUBKEY_ENV: &str = "ARCHIPELAGO_COSIGN_PUBKEY";

const DEFAULT_PUBKEY_PATH: &str = "/opt/archipelago/scripts/cosign.pub";
// Compatibility filename: the .26 signed scripts transaction marks *.sh
// executable and restores the entire directory on rollback. These bytes are
// a pinned native ELF, never interpreted as shell or trusted by their suffix.
const PACKAGED_VERIFIER: &str = "/opt/archipelago/scripts/cosign-native.sh";
const FLEET_KEY_SHA256: &str = "a5338686c3c831b1b0a13b7bc99c416fb5fc69c735042b04934f2586c7ef02fc";

fn require_root_custody(path: &Path) -> Result<()> {
    for entry in path.ancestors() {
        let metadata = std::fs::symlink_metadata(entry)?;
        anyhow::ensure!(
            !metadata.file_type().is_symlink()
                && metadata.uid() == 0
                && metadata.mode() & 0o022 == 0,
            "image verifier inputs require immutable root custody"
        );
    }
    Ok(())
}

fn check_verifier_bytes(raw: &[u8], architecture: &str, expected: &str) -> Result<()> {
    let machine: u16 = match architecture {
        "x86_64" => 62,
        "aarch64" => 183,
        _ => bail!("unsupported image verifier architecture"),
    };
    anyhow::ensure!(
        raw.len() >= 64
            && raw[..6] == *b"\x7fELF\x02\x01"
            && u16::from_le_bytes([raw[18], raw[19]]) == machine,
        "image verifier is not a native ELF"
    );
    anyhow::ensure!(
        format!("{:x}", Sha256::digest(raw)) == expected,
        "image verifier differs from qualified Debian input"
    );
    Ok(())
}

fn validate_packaged_verifier() -> Result<()> {
    let binary = Path::new(PACKAGED_VERIFIER);
    let key = Path::new(DEFAULT_PUBKEY_PATH);
    require_root_custody(binary)?;
    require_root_custody(key)?;
    let expected = match std::env::consts::ARCH {
        "x86_64" => "4fed14e55f861dc2ca99a76f43609da58f3f8f1b8159166f751e9d2f6680287a",
        "aarch64" => "bbdb4fb5d3dfc525df8016efb9de0c940a9511f82451d69ce18864ebe8a3e4fb",
        _ => bail!("unsupported image verifier architecture"),
    };
    check_verifier_bytes(&std::fs::read(binary)?, std::env::consts::ARCH, expected)?;
    anyhow::ensure!(
        format!("{:x}", Sha256::digest(std::fs::read(key)?)) == FLEET_KEY_SHA256,
        "unapproved fleet public key"
    );
    Ok(())
}

const COSIGN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureClaim {
    /// No signature declared (field absent or empty).
    None,
    /// The literal `cosign://...` placeholder — manifest predates real signing.
    Placeholder,
    /// A real declared signature reference; MUST verify or the pull fails.
    Declared(String),
}

pub fn classify_signature(signature: Option<&str>) -> SignatureClaim {
    match signature.map(str::trim) {
        None | Some("") => SignatureClaim::None,
        Some(SIGNATURE_PLACEHOLDER) => SignatureClaim::Placeholder,
        Some(s) => SignatureClaim::Declared(s.to_string()),
    }
}

fn pinned_pubkey_path() -> PathBuf {
    std::env::var(COSIGN_PUBKEY_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(DEFAULT_PUBKEY_PATH))
}

/// Verify a declared image signature with the fleet's pinned cosign key.
/// Any failure — missing key, missing cosign binary, verification error —
/// is a hard error: an image that CLAIMS to be signed must never be pulled
/// on a node that can't prove the claim.
pub async fn verify_declared_signature(
    image: &str,
    sig_ref: &str,
    allow_insecure_registry: bool,
) -> Result<()> {
    verify_with_key_path(
        image,
        sig_ref,
        &pinned_pubkey_path(),
        allow_insecure_registry,
    )
    .await
}

async fn verify_with_key_path(
    image: &str,
    sig_ref: &str,
    key_path: &std::path::Path,
    allow_insecure_registry: bool,
) -> Result<()> {
    anyhow::ensure!(
        !allow_insecure_registry,
        "Registry TLS verification is required"
    );
    require_immutable_image(image)?;
    if !key_path.is_file() {
        bail!(
            "Image '{image}' declares signature '{sig_ref}' but the pinned cosign \
             public key is missing at {} (override with {COSIGN_PUBKEY_ENV}). \
             Refusing to pull an image whose signature claim cannot be verified.",
            key_path.display()
        );
    }

    // Self-managed key => signatures aren't in the public Rekor transparency
    // log, so tlog verification must be disabled explicitly (cosign v2
    // defaults it on and would fail every private-key signature otherwise).
    tokio::task::spawn_blocking(validate_packaged_verifier).await??;
    verify_with_command(image, sig_ref, key_path, PACKAGED_VERIFIER, COSIGN_TIMEOUT).await
}

async fn verify_with_command(
    image: &str,
    sig_ref: &str,
    key_path: &std::path::Path,
    executable: &str,
    timeout: std::time::Duration,
) -> Result<()> {
    let mut cmd = tokio::process::Command::new(executable);
    cmd.kill_on_drop(true);
    cmd.arg("verify")
        .arg("--key")
        .arg(key_path)
        .arg("--insecure-ignore-tlog=true");
    cmd.arg(image);

    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "cosign verify timed out after {}s for image '{image}'",
                timeout.as_secs()
            )
        })?
        .with_context(|| {
            format!(
                "Failed to run cosign for image '{image}' which declares signature \
                 '{sig_ref}' — is cosign installed? A declared signature cannot be \
                 skipped."
            )
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "Signature verification FAILED for image '{image}' (declared: '{sig_ref}'): \
             {stderr}"
        );
    }

    tracing::info!("cosign signature verified for image {image}");
    Ok(())
}

/// Require an explicit registry and immutable digest. Verifying a mutable tag
/// and then pulling it would allow the tag to change between those operations.
pub fn require_immutable_image(image: &str) -> Result<()> {
    let (repository, digest) = image.rsplit_once("@sha256:").context(
        "Signed images require an immutable registry/repository@sha256:digest reference",
    )?;
    let (host, path) = repository
        .split_once('/')
        .context("Image requires an explicit registry")?;
    anyhow::ensure!(
        !host.is_empty()
            && (host.contains('.') || host.contains(':') || host == "localhost")
            && !path.is_empty()
            && !repository.contains('@')
            && !image.chars().any(char::is_whitespace)
            && !image.contains("://")
            && !image.starts_with('-')
            && digest.len() == 64
            && digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "Invalid immutable image reference"
    );
    Ok(())
}

/// Shared pull-site gate; missing claims and pre-ceremony placeholders fail
/// before network access. The selected runtime cannot weaken this policy.
pub async fn enforce_signature_claim(
    image: &str,
    signature: Option<&str>,
    allow_insecure_registry: bool,
) -> Result<()> {
    match classify_signature(signature) {
        SignatureClaim::None => {
            bail!("Image '{image}' has no signature claim; refusing unverified image")
        }
        SignatureClaim::Placeholder => {
            bail!("Image '{image}' has a placeholder signature; release signing is required")
        }
        SignatureClaim::Declared(sig_ref) => {
            verify_declared_signature(image, &sig_ref, allow_insecure_registry).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_and_empty_signatures_are_no_claim() {
        assert_eq!(classify_signature(None), SignatureClaim::None);
        assert_eq!(classify_signature(Some("")), SignatureClaim::None);
        assert_eq!(classify_signature(Some("   ")), SignatureClaim::None);
    }

    #[test]
    fn literal_placeholder_is_not_a_claim() {
        assert_eq!(
            classify_signature(Some("cosign://...")),
            SignatureClaim::Placeholder
        );
        assert_eq!(
            classify_signature(Some("  cosign://...  ")),
            SignatureClaim::Placeholder
        );
    }

    #[test]
    fn packaged_elf_requires_native_architecture_and_exact_hash() {
        let mut raw = [0u8; 64];
        raw[..6].copy_from_slice(b"\x7fELF\x02\x01");
        raw[18..20].copy_from_slice(&62u16.to_le_bytes());
        let hash = format!("{:x}", Sha256::digest(raw));
        check_verifier_bytes(&raw, "x86_64", &hash).unwrap();
        assert!(check_verifier_bytes(&raw, "aarch64", &hash).is_err());
        assert!(check_verifier_bytes(&raw, "x86_64", &"0".repeat(64)).is_err());
        assert!(check_verifier_bytes(b"#!/bin/sh", "x86_64", &hash).is_err());
    }

    #[test]
    fn real_values_are_declared_claims() {
        assert_eq!(
            classify_signature(Some("cosign://sha256-abc.sig")),
            SignatureClaim::Declared("cosign://sha256-abc.sig".to_string())
        );
        // Unknown schemes still count as a claim — better to fail closed on
        // a value we don't understand than to pull unverified.
        assert_eq!(
            classify_signature(Some("sigstore://whatever")),
            SignatureClaim::Declared("sigstore://whatever".to_string())
        );
    }

    #[tokio::test]
    async fn declared_signature_without_pinned_key_hard_fails() {
        let err = verify_with_key_path(
            &format!("registry.example/app@sha256:{}", "a".repeat(64)),
            "cosign://sha256-abc.sig",
            std::path::Path::new("/nonexistent/cosign.pub"),
            false,
        )
        .await
        .unwrap_err();
        assert!(err
            .to_string()
            .contains("pinned cosign public key is missing"));
    }

    #[tokio::test]
    async fn unsigned_and_placeholder_claims_fail_the_gate() {
        for claim in [
            None,
            Some(""),
            Some("   "),
            Some("cosign://..."),
            Some(" cosign://... "),
        ] {
            assert!(
                enforce_signature_claim("registry.example/app:1.0", claim, false)
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn mutable_images_and_tls_bypass_fail_before_verifier() {
        assert!(
            verify_declared_signature("registry.example/app:1", "cosign://signed", false)
                .await
                .is_err()
        );
        assert!(verify_declared_signature(
            &format!("registry.example/app@sha256:{}", "a".repeat(64)),
            "cosign://signed",
            true
        )
        .await
        .is_err());
        for image in [
            "app@sha256:abcd",
            "https://registry.example/app@sha256:abcd",
            "registry.example/app:1",
        ] {
            assert!(require_immutable_image(image).is_err());
        }
        require_immutable_image(&format!("registry.example/app@sha256:{}", "a".repeat(64)))
            .unwrap();
    }

    #[tokio::test]
    async fn unavailable_verifier_fails_closed() {
        assert!(verify_with_command(
            "registry.example/app",
            "cosign://signed",
            std::path::Path::new("/unused"),
            "/no/such/cosign",
            std::time::Duration::from_secs(1)
        )
        .await
        .is_err());
    }

    // These fixtures test subprocess admission, not cosign cryptography or a
    // production signature. Registry-backed cosign qualification is a release gate.
    #[cfg(unix)]
    #[tokio::test]
    async fn verifier_failure_timeout_and_success_are_distinguished() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("image-verifier-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let executable = dir.join("verifier");
        for (script, timeout, succeeds) in [
            ("#!/bin/sh\nexit 1\n", 1000, false),
            ("#!/bin/sh\nexec sleep 5\n", 10, false),
            ("#!/bin/sh\nexit 0\n", 1000, true),
        ] {
            std::fs::write(&executable, script).unwrap();
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
            let result = verify_with_command(
                "registry.example/app",
                "cosign://signed",
                std::path::Path::new("/unused"),
                executable.to_str().unwrap(),
                std::time::Duration::from_millis(timeout),
            )
            .await;
            assert_eq!(result.is_ok(), succeeds, "{result:?}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
