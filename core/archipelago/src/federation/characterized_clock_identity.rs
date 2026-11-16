//! Fingerprint the actual CPU and board. This creates no clock qualification:
//! the existing authenticated model must still bind this identity and evidence.
use super::PlatformIdentity;
use anyhow::{ensure, Result};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

fn field(hash: &mut Sha256, key: &str, value: &str) -> Result<()> {
    ensure!(!value.is_empty(), "clock hardware identity incomplete");
    hash.update(key.as_bytes());
    hash.update([0]);
    hash.update(value.as_bytes());
    hash.update([0]);
    Ok(())
}

fn dmi(hash: &mut Sha256, read: &impl Fn(&str, u64) -> Result<String>) -> Result<()> {
    for key in [
        "sys_vendor",
        "product_name",
        "board_name",
        "bios_version",
        "bios_date",
    ] {
        field(hash, key, &read(&format!("/sys/class/dmi/id/{key}"), 1024)?)?;
    }
    Ok(())
}

fn arm_cpus(cpu: &str) -> Result<Vec<String>> {
    let keys = [
        "processor",
        "CPU implementer",
        "CPU architecture",
        "CPU variant",
        "CPU part",
        "CPU revision",
        "Features",
    ];
    let mut ids = BTreeSet::new();
    let mut records = Vec::new();
    for block in cpu.split("\n\n") {
        let mut values = BTreeMap::new();
        for line in block.lines() {
            if let Some((key, value)) = line.split_once(':') {
                let (key, value) = (key.trim(), value.trim());
                if keys.contains(&key) {
                    ensure!(
                        values.insert(key, value).is_none(),
                        "duplicate ARM clock CPU identity field"
                    );
                }
            }
        }
        if !values.contains_key("processor") {
            ensure!(values.is_empty(), "ARM clock CPU identity incomplete");
            continue;
        }
        ensure!(
            keys.iter()
                .all(|key| values.get(key).is_some_and(|value| !value.is_empty())),
            "ARM clock CPU identity incomplete"
        );
        let id: u32 = values["processor"].parse()?;
        ensure!(ids.insert(id), "duplicate ARM clock CPU identity");
        ensure!(
            values["CPU architecture"].parse::<u32>()? >= 8,
            "unsupported ARM clock CPU identity"
        );
        for key in ["CPU implementer", "CPU variant", "CPU part"] {
            let value = values[key]
                .strip_prefix("0x")
                .ok_or_else(|| anyhow::anyhow!("invalid ARM clock CPU identity"))?;
            u32::from_str_radix(value, 16)?;
        }
        values["CPU revision"].parse::<u32>()?;
        let features: BTreeSet<_> = values["Features"].split_whitespace().collect();
        ensure!(
            !features.is_empty()
                && features.iter().all(|value| value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')),
            "invalid ARM clock CPU features"
        );
        let features = features.into_iter().collect::<Vec<_>>().join(" ");
        let mut record = String::new();
        for key in keys {
            record.push_str(key);
            record.push('=');
            if key == "Features" {
                record.push_str(&features);
            } else {
                record.push_str(values[key]);
            }
            record.push('\0');
        }
        records.push(record);
    }
    ensure!(!records.is_empty(), "ARM clock CPU identity incomplete");
    records.sort();
    Ok(records)
}

pub(super) fn platform_identity_with(
    arch: &str,
    read: impl Fn(&str, u64) -> Result<String>,
) -> Result<PlatformIdentity> {
    ensure!(
        matches!(arch, "x86_64" | "aarch64"),
        "unsupported clock hardware architecture"
    );
    let release = read("/proc/sys/kernel/osrelease", 256)?;
    let version = read("/proc/sys/kernel/version", 1024)?;
    let source = read(
        "/sys/devices/system/clocksource/clocksource0/current_clocksource",
        128,
    )?;
    let mut hardware = Sha256::new();
    if arch == "x86_64" {
        // Preserve the exact historical x86 fingerprint; no requalification
        // shortcut or shared ARM/x86 hardware namespace is introduced.
        hardware.update(b"C01 hardware v1\0");
        dmi(&mut hardware, &read)?;
        let cpu = read("/proc/cpuinfo", 262144)?;
        let keys = [
            "vendor_id",
            "cpu family",
            "model",
            "model name",
            "stepping",
            "microcode",
        ];
        let rows: BTreeSet<String> = cpu
            .lines()
            .filter_map(|line| {
                let (key, value) = line.split_once(':')?;
                (keys.contains(&key.trim()) && !value.trim().is_empty())
                    .then(|| format!("{}={}", key.trim(), value.trim()))
            })
            .collect();
        ensure!(
            keys.iter()
                .all(|key| rows.iter().any(|row| row.starts_with(&format!("{key}=")))),
            "clock CPU identity incomplete"
        );
        for row in rows {
            hardware.update(row.as_bytes());
            hardware.update([0]);
        }
    } else {
        hardware.update(b"C01 hardware aarch64 v1\0");
        match read("/sys/firmware/devicetree/base/model", 1024) {
            Ok(model) => {
                let model = model.trim_end_matches('\0');
                ensure!(!model.contains('\0'), "invalid ARM board model");
                field(&mut hardware, "device-tree-model", model)?;
                let compatible = read("/sys/firmware/devicetree/base/compatible", 4096)?;
                let compatible = compatible.trim_end_matches('\0');
                ensure!(
                    compatible.split('\0').all(|item| !item.is_empty()
                        && item
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b",._+-".contains(&b))),
                    "invalid ARM board compatibility identity"
                );
                field(&mut hardware, "device-tree-compatible", compatible)?;
            }
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                dmi(&mut hardware, &read)?
            }
            Err(error) => return Err(error),
        }
        for record in arm_cpus(&read("/proc/cpuinfo", 262144)?)? {
            hardware.update(record.as_bytes());
            hardware.update([0]);
        }
    }
    Ok(PlatformIdentity {
        kernel: Sha256::digest(format!("{release}\0{version}").as_bytes()).into(),
        clocksource: Sha256::digest(source.as_bytes()).into(),
        hardware: hardware.finalize().into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const ARM: &str = "processor: 0\nCPU implementer: 0x41\nCPU architecture: 8\nCPU variant: 0x0\nCPU part: 0xd08\nCPU revision: 3\nFeatures: fp asimd aes\n";
    const X86: &str = "vendor_id: GenuineIntel\ncpu family: 6\nmodel: 1\nmodel name: fixture\nstepping: 2\nmicrocode: 0x3\n";
    fn fixture(path: &str, _: u64) -> Result<String> {
        Ok(match path {
            "/proc/cpuinfo" => ARM,
            "/sys/firmware/devicetree/base/model" => "test ARM board\0",
            "/sys/firmware/devicetree/base/compatible" => "test,board\0test,soc\0",
            _ => "fixture",
        }
        .into())
    }
    #[test]
    fn arm_identity_pins_all_cores_features_board_and_clocksource() {
        let identity = platform_identity_with("aarch64", fixture).unwrap();
        assert_eq!(
            hex::encode(identity.hardware),
            "630d4721b0f9b1ec2d24f91d68294f701b3917ca2c5dfa46a076a36007559f59"
        );
        for (path, value) in [
            ("/proc/cpuinfo", ARM.replace("0xd08", "0xd0b")),
            ("/proc/cpuinfo", ARM.replace(" aes", "")),
            (
                "/proc/cpuinfo",
                format!("{ARM}\n{}", ARM.replace("processor: 0", "processor: 1")),
            ),
            (
                "/sys/firmware/devicetree/base/model",
                "another board\0".into(),
            ),
            (
                "/sys/firmware/devicetree/base/compatible",
                "other,soc\0".into(),
            ),
        ] {
            let changed = platform_identity_with("aarch64", |p, limit| {
                if p == path {
                    Ok(value.clone())
                } else {
                    fixture(p, limit)
                }
            })
            .unwrap();
            assert_ne!(changed.hardware, identity.hardware);
        }
        assert!(
            platform_identity_with("aarch64", |p, limit| if p == "/proc/cpuinfo" {
                Ok(X86.into())
            } else {
                fixture(p, limit)
            })
            .is_err()
        );
        for key in [
            "CPU implementer",
            "CPU architecture",
            "CPU variant",
            "CPU part",
            "CPU revision",
            "Features",
        ] {
            let missing = ARM
                .lines()
                .filter(|line| !line.starts_with(key))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(arm_cpus(&missing).is_err());
        }
        assert!(arm_cpus(&format!("{ARM}\n{ARM}")).is_err());
        assert!(arm_cpus(&format!("{ARM}\n{}", ARM.replace("processor: 0\n", ""))).is_err());
    }
    #[test]
    fn x86_identity_stays_byte_compatible_and_arm_requires_board_identity() {
        let identity = platform_identity_with("x86_64", |p, limit| {
            if p == "/proc/cpuinfo" {
                Ok(X86.into())
            } else {
                fixture(p, limit)
            }
        })
        .unwrap();
        let mut old = Sha256::new();
        old.update(b"C01 hardware v1\0");
        dmi(&mut old, &fixture).unwrap();
        let rows: BTreeSet<String> = X86
            .lines()
            .map(|line| {
                let (k, v) = line.split_once(':').unwrap();
                format!("{}={}", k.trim(), v.trim())
            })
            .collect();
        for row in rows {
            old.update(row.as_bytes());
            old.update([0]);
        }
        assert_eq!(identity.hardware, <[u8; 32]>::from(old.finalize()));
        let absent = || anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::NotFound));
        assert!(platform_identity_with("aarch64", |p, limit| {
            if p.contains("devicetree") || p.contains("dmi") {
                Err(absent())
            } else {
                fixture(p, limit)
            }
        })
        .is_err());
        assert!(
            platform_identity_with("aarch64", |p, limit| if p.ends_with("/model") {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied).into())
            } else {
                fixture(p, limit)
            })
            .is_err()
        );
        assert!(platform_identity_with("arm", fixture).is_err());
    }
}
