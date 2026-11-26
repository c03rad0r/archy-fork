//! Pinned FIPS package handoff carried by the signed application binary OTA.
//! The public-profile host fixup calls this once per startup. A retained intent
//! stops automatic retries after an uncertain dpkg outcome.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

const TARGET: &str = "0.5.3+archy.handoff1";
const JOURNAL: &str = "fips-0.5.3-handoff1-ota.json";
#[cfg(target_arch = "x86_64")]
const PACKAGE_SHA256: &str = "69a029196555a5d729a4c9e4448e319bc5b927cbb33859acff20fa651ea047d7";
#[cfg(target_arch = "aarch64")]
const PACKAGE_SHA256: &str = "15cfd6d1d16f0ac63e66f16e20fed83f679931987f2240d1395108a17c248f35";
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const PACKAGE_SHA256: &str = "unsupported-architecture";

#[cfg(target_arch = "x86_64")]
const PACKAGE: &[u8] = include_bytes!("../../assets/fips/fips_0.5.3+archy.handoff1_amd64.deb");
#[cfg(target_arch = "x86_64")]
const PACKAGE_NAME: &str = "fips_0.5.3+archy.handoff1_amd64.deb";
#[cfg(target_arch = "aarch64")]
const PACKAGE: &[u8] = include_bytes!("../../assets/fips/fips_0.5.3+archy.handoff1_arm64.deb");
#[cfg(target_arch = "aarch64")]
const PACKAGE_NAME: &str = "fips_0.5.3+archy.handoff1_arm64.deb";

#[derive(Debug, Clone, PartialEq, Eq)]
enum Installed {
    Missing,
    Version(String),
}

#[derive(Debug, Serialize, Deserialize)]
struct Intent {
    target: String,
    package_sha256: String,
    state: String,
}

fn parse_installed(output: &str) -> Result<Installed> {
    let (version, status) = output
        .split_once('\t')
        .context("Unexpected FIPS dpkg-query response")?;
    anyhow::ensure!(
        status.trim() == "ii",
        "FIPS package is not fully configured: {status:?}"
    );
    anyhow::ensure!(!version.trim().is_empty(), "FIPS package version missing");
    Ok(Installed::Version(version.trim().to_string()))
}

async fn installed() -> Result<Installed> {
    let out = Command::new("dpkg-query")
        .args(["-W", "-f=${Version}\t${db:Status-Abbrev}", "fips"])
        .output()
        .await
        .context("Inspect installed FIPS package")?;
    if out.status.success() {
        return parse_installed(
            &String::from_utf8(out.stdout).context("FIPS dpkg output is not UTF-8")?,
        );
    }
    let error = String::from_utf8_lossy(&out.stderr);
    anyhow::ensure!(
        error.contains("no packages found matching fips"),
        "dpkg-query failed: {error}"
    );
    Ok(Installed::Missing)
}

async fn is_newer(version: &str) -> Result<bool> {
    let status = Command::new("dpkg")
        .args(["--compare-versions", version, "gt", TARGET])
        .status()
        .await
        .context("Compare FIPS package versions")?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        code => anyhow::bail!("dpkg version comparison failed: {code:?}"),
    }
}

async fn read_intent(path: &Path) -> Result<Option<Intent>> {
    let metadata = match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("Inspect FIPS update intent"),
    };
    anyhow::ensure!(
        metadata.file_type().is_file() && metadata.len() <= 4096,
        "FIPS update intent has unexpected type or size"
    );
    let intent: Intent = serde_json::from_slice(&tokio::fs::read(path).await?)
        .context("Parse FIPS update intent")?;
    anyhow::ensure!(
        intent.target == TARGET && intent.package_sha256 == PACKAGE_SHA256,
        "FIPS update intent differs from signed release"
    );
    Ok(Some(intent))
}

async fn write_intent(path: &Path, state: &str) -> Result<()> {
    let intent = Intent {
        target: TARGET.to_string(),
        package_sha256: PACKAGE_SHA256.to_string(),
        state: state.to_string(),
    };
    let staging = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging)
        .await
        .context("Stage FIPS update intent")?;
    file.write_all(&serde_json::to_vec(&intent)?).await?;
    file.sync_all().await?;
    drop(file);
    tokio::fs::rename(&staging, path)
        .await
        .context("Commit FIPS update intent")?;
    Ok(())
}

async fn preflight() -> Result<()> {
    let audit = Command::new("dpkg")
        .arg("--audit")
        .output()
        .await
        .context("Audit dpkg state")?;
    anyhow::ensure!(
        audit.status.success() && audit.stdout.is_empty() && audit.stderr.is_empty(),
        "dpkg has unresolved state; administrator reconciliation required"
    );
    Ok(())
}

/// Apply the exact embedded package on an older public-profile node.
/// Protected installations must use their independently admitted OS owner.
pub async fn ensure(data_dir: &Path) -> Result<bool> {
    anyhow::ensure!(
        !crate::host_access::installed(),
        "Protected OS update owner must handle FIPS"
    );
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        let _ = data_dir;
        anyhow::bail!("No qualified FIPS {TARGET} package for this architecture");
    }
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    {
        let path = data_dir.join(JOURNAL);
        let current = installed().await?;
        let intent = read_intent(&path).await?;
        if current == Installed::Version(TARGET.to_string()) {
            if intent.as_ref().is_some_and(|i| i.state != "verified") {
                anyhow::ensure!(super::service::unit_state(super::service::active_unit().await).await == "active",
                    "FIPS package installed but service is not active; administrator reconciliation required");
                write_intent(&path, "verified").await?;
            }
            return Ok(false);
        }
        if let Installed::Version(ref version) = current {
            if is_newer(version).await? {
                return Ok(false);
            }
        }
        anyhow::ensure!(
            intent.is_none(),
            "Earlier FIPS OTA attempt is unresolved; administrator reconciliation required"
        );
        preflight().await?;
        let actual = hex::encode(Sha256::digest(PACKAGE));
        anyhow::ensure!(
            actual == PACKAGE_SHA256,
            "Embedded FIPS package digest differs from reviewed package"
        );
        write_intent(&path, "attempting").await?;
        super::update::install_verified_deb(PACKAGE_NAME, PACKAGE).await?;
        anyhow::ensure!(installed().await? == Installed::Version(TARGET.to_string()),
            "FIPS package did not reach the exact target version; administrator reconciliation required");
        anyhow::ensure!(super::service::unit_state(super::service::active_unit().await).await == "active",
            "FIPS service is not active after package update; administrator reconciliation required");
        write_intent(&path, "verified").await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_partial_dpkg_state() {
        assert_eq!(
            parse_installed("0.4.1-1\tii ").unwrap(),
            Installed::Version("0.4.1-1".into())
        );
        assert!(parse_installed("0.5.3+archy.handoff1\tiU ").is_err());
        assert!(parse_installed("0.5.3+archy.handoff1\trc ").is_err());
    }

    #[test]
    fn embedded_package_is_exact_reviewed_artifact() {
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        assert_eq!(hex::encode(Sha256::digest(PACKAGE)), PACKAGE_SHA256);
    }
}
