//! Fixed public FIPS observations from the host owner's actual network namespace.
//! No path, command, unit name or private key is accepted from the application.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{io::Read, net::Ipv6Addr};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Facts {
    pub installed: bool,
    pub version: Option<String>,
    pub service_state: String,
    pub upstream_service_state: String,
    pub managed_unit_present: bool,
    pub upstream_unit_present: bool,
    pub key_present: bool,
    pub npub: Option<String>,
    pub address: Option<Ipv6Addr>,
}

fn bounded(path: &str, limit: usize) -> Result<String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= limit,
        "FIPS public observation exceeds bound"
    );
    Ok(String::from_utf8(bytes)?)
}

fn state(text: &str, unit: &str) -> Result<String> {
    let stanza = text
        .split("\n\n")
        .find(|s| s.lines().any(|l| l == format!("Id={unit}")))
        .context("FIPS unit observation absent")?;
    let value = stanza
        .lines()
        .find_map(|l| l.strip_prefix("ActiveState="))
        .context("FIPS active state absent")?;
    ensure!(
        matches!(
            value,
            "active"
                | "inactive"
                | "failed"
                | "activating"
                | "deactivating"
                | "reloading"
                | "maintenance"
                | "refreshing"
        ),
        "unknown FIPS active state"
    );
    Ok(value.to_owned())
}

fn unit_present(text: &str, unit: &str) -> Result<bool> {
    let stanza = text
        .split("\n\n")
        .find(|s| s.lines().any(|l| l == format!("Id={unit}")))
        .context("FIPS unit observation absent")?;
    let load = stanza
        .lines()
        .find_map(|l| l.strip_prefix("LoadState="))
        .context("FIPS unit load state absent")?;
    ensure!(
        matches!(
            load,
            "loaded" | "not-found" | "masked" | "error" | "bad-setting" | "stub" | "merged"
        ),
        "unknown FIPS unit load state"
    );
    Ok(load != "not-found")
}

pub(crate) fn address(text: &str) -> Result<Option<Ipv6Addr>> {
    let mut addresses = Vec::new();
    for line in text.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        ensure!(fields.len() == 6, "invalid host interface observation");
        if fields[5] != "fips0" {
            continue;
        }
        let flags = u32::from_str_radix(fields[4], 16)?;
        ensure!(
            flags & (0x08 | 0x40) == 0,
            "FIPS IPv6 address tentative or failed"
        );
        ensure!(fields[0].len() == 32, "invalid FIPS IPv6 address");
        let ip = Ipv6Addr::from(u128::from_str_radix(fields[0], 16)?);
        if crate::fips::iface::is_ula(&ip) {
            addresses.push(ip);
        }
    }
    ensure!(addresses.len() <= 1, "ambiguous host FIPS IPv6 identity");
    Ok(addresses.pop())
}

pub(crate) fn capture(units: &str, version: Option<String>) -> Result<Facts> {
    use nostr_sdk::ToBech32;
    use std::os::unix::fs::MetadataExt;
    let here = std::fs::metadata("/proc/self/ns/net")?;
    let host = std::fs::metadata("/proc/1/ns/net")?;
    ensure!(
        (here.dev(), here.ino()) == (host.dev(), host.ino()),
        "FIPS observation outside host namespace"
    );
    let packages = bounded("/var/lib/dpkg/status", 16 * 1024 * 1024)?;
    let installed = packages.split("\n\n").any(|s| {
        s.lines().any(|l| l == "Package: fips")
            && s.lines().any(|l| l == "Status: install ok installed")
    });
    let npub = match bounded("/etc/fips/fips.pub", 256) {
        Ok(text) => Some(nostr_sdk::PublicKey::parse(text.trim())?.to_bech32()?),
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            None
        }
        Err(e) => return Err(e),
    };
    let key_present = match std::fs::symlink_metadata("/etc/fips/fips.key") {
        Ok(m) => {
            ensure!(
                m.is_file() && m.uid() == 0 && m.mode() & 0o077 == 0,
                "FIPS key custody differs"
            );
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    Ok(Facts {
        installed,
        version,
        service_state: state(units, "archipelago-fips.service")?,
        upstream_service_state: state(units, "fips.service")?,
        key_present,
        npub,
        managed_unit_present: unit_present(units, "archipelago-fips.service")?,
        upstream_unit_present: unit_present(units, "fips.service")?,
        address: address(&bounded("/proc/net/if_inet6", 65536)?)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interface_facts_distinguish_absence_from_invalid_or_ambiguous_state() {
        let line = "fd000020000000000000000000000002 04 80 00 80 fips0\n";
        assert_eq!(address(line).unwrap().unwrap().to_string(), "fd00:20::2");
        assert_eq!(address("").unwrap(), None);
        assert!(address(&line.repeat(2)).is_err());
        assert!(address(&line.replace("00 80", "00 40")).is_err());
        assert!(address("garbage").is_err());
    }
    #[test]
    fn service_states_are_observed_not_inferred_from_namespace_address() {
        let text = "Id=archipelago-fips.service\nActiveState=failed\n\nId=fips.service\nActiveState=inactive\n";
        assert_eq!(state(text, "archipelago-fips.service").unwrap(), "failed");
        assert_eq!(state(text, "fips.service").unwrap(), "inactive");
        assert!(state("", "fips.service").is_err());
    }
}
