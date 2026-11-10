//! Bounded diagnostic capture. No raw command output or private identifiers are persisted.
use serde_json::{json, Value};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::io::AsyncReadExt;

const COMMAND_BYTES: u64 = 64 * 1024;
fn unavailable() -> Value {
    json!({"status":"unavailable"})
}

async fn read(path: &Path, maximum: u64) -> Option<String> {
    let file = tokio::fs::File::open(path).await.ok()?;
    let mut bytes = Vec::new();
    file.take(maximum + 1).read_to_end(&mut bytes).await.ok()?;
    if bytes.len() as u64 > maximum {
        return None;
    }
    String::from_utf8(bytes).ok()
}

async fn command(program: &str, args: &[&str]) -> Option<String> {
    let capture = async {
        let mut child = tokio::process::Command::new(program)
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let mut bytes = Vec::new();
        child
            .stdout
            .take()?
            .take(COMMAND_BYTES + 1)
            .read_to_end(&mut bytes)
            .await
            .ok()?;
        if bytes.len() as u64 > COMMAND_BYTES {
            let _ = child.kill().await;
            return None;
        }
        if !child.wait().await.ok()?.success() {
            return None;
        }
        String::from_utf8(bytes).ok()
    };
    tokio::time::timeout(Duration::from_secs(5), capture)
        .await
        .ok()
        .flatten()
}

fn safe_version(value: &str) -> Option<&str> {
    let value = value.trim().trim_matches('"');
    (value.len() <= 80
        && !value.is_empty()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c)))
    .then_some(value)
}

fn numeric_table(text: Option<String>, keys: &[&str]) -> Value {
    let Some(text) = text else {
        return unavailable();
    };
    let mut result = serde_json::Map::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let key = fields.next().unwrap_or_default().trim_end_matches(':');
        if keys.contains(&key) {
            if let Some(number) = fields.next().and_then(|s| s.parse::<u64>().ok()) {
                result.insert(key.to_string(), json!(number));
            }
        }
    }
    if result.is_empty() {
        unavailable()
    } else {
        json!({"status":"captured", "values":result})
    }
}

fn disk(text: Option<String>) -> Value {
    let Some(text) = text else {
        return unavailable();
    };
    let Some(line) = text.lines().nth(1) else {
        return unavailable();
    };
    // Never retain the device, mount path or label.
    let values: Vec<_> = line
        .split_whitespace()
        .skip(1)
        .take(3)
        .map(str::parse::<u64>)
        .collect();
    if values.len() != 3 || values.iter().any(Result::is_err) {
        return unavailable();
    }
    json!({"status":"captured","total":values[0].as_ref().ok(),"used":values[1].as_ref().ok(),"available":values[2].as_ref().ok()})
}

fn logs(text: Option<String>) -> Value {
    let Some(text) = text else {
        return unavailable();
    };
    let mut observations = Vec::new();
    let mut omitted = 0;
    for line in text.lines().take(200) {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            omitted += 1;
            continue;
        };
        let Some(message) = event.get("MESSAGE").and_then(Value::as_str) else {
            omitted += 1;
            continue;
        };
        // No arbitrary MESSAGE bytes leave this local capture, even if they
        // happen not to match a secret pattern. Bare hostnames/names are not
        // reliably redactable. Only finite vocabulary and numeric evidence
        // may enter the public preview.
        let lower = message.to_ascii_lowercase();
        let category = if lower.contains("out of memory") || lower.contains("oom-kill") {
            "memory"
        } else if lower.contains("restart") {
            "restart"
        } else if lower.contains("panic") || lower.contains("crash") {
            "crash"
        } else if lower.contains("timed out") || lower.contains("timeout") {
            "timeout"
        } else if lower.contains("connection refused") {
            "connection-refused"
        } else if lower.contains("permission denied") {
            "permission-denied"
        } else {
            "service"
        };
        let codes: Vec<&str> = [
            "ENOMEM",
            "ECONNREFUSED",
            "ETIMEDOUT",
            "EADDRINUSE",
            "EIO",
            "ENOENT",
            "SIGTERM",
            "SIGKILL",
            "CSRF",
        ]
        .into_iter()
        .filter(|code| {
            message
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|word| word == *code)
        })
        .collect();
        let priority = event
            .get("PRIORITY")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<u8>().ok())
            .filter(|n| *n <= 7);
        let micros = event
            .get("__REALTIME_TIMESTAMP")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|n| *n <= i64::MAX as u64);
        observations.push(json!({"category":category,"codes":codes,"priority":priority,"timestamp_unix_microseconds":micros}));
        if observations.len() >= 40 {
            break;
        }
    }
    json!({"status":"captured", "window_seconds":900,"maximum_lines":200,"observations":observations,"omitted":omitted,"message_text":"excluded from public diagnostics"})
}

async fn updater() -> Value {
    match tokio::time::timeout(Duration::from_secs(6), crate::d09_lifecycle::inspect()).await {
        Ok(Ok(status)) => {
            let hash = |s: &str| {
                (s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())).then(|| s.to_string())
            };
            json!({"status":"captured", "transaction_phase":super::redact(&status.state),"reason_code":super::redact(&status.reason),"receiving_backend_sha256":hash(&status.receiving_backend_sha256),"paired_frontend_sha256":hash(&status.paired_frontend_sha256),"selected_release_digest":hash(&status.selected_release_digest),"os_phase":status.os_update.as_ref().map(|os| super::redact(&os.phase))})
        }
        _ => unavailable(),
    }
}

async fn measured_backend() -> Value {
    use sha2::{Digest, Sha256};
    let measured = async {
        let mut file = tokio::fs::File::open("/proc/self/exe").await.ok()?;
        let maximum = 256 * 1024 * 1024;
        if file.metadata().await.ok()?.len() > maximum {
            return None;
        }
        let mut hash = Sha256::new();
        let mut bytes = [0u8; 64 * 1024];
        let mut length = 0;
        loop {
            let n = file.read(&mut bytes).await.ok()?;
            if n == 0 {
                break;
            }
            length += n;
            if length > maximum as usize {
                return None;
            }
            hash.update(&bytes[..n]);
        }
        Some(format!("{:x}", hash.finalize()))
    };
    match tokio::time::timeout(Duration::from_secs(8), measured).await {
        Ok(Some(hash)) => {
            json!({"status":"measured","backend_sha256":hash,"release_signature_verified":false,"meaning":"running executable bytes; not release attestation"})
        }
        _ => unavailable(),
    }
}

pub async fn collect(root: &Path) -> Value {
    let path = root.to_str().unwrap_or("/");
    let (update, artifact) = tokio::join!(updater(), measured_backend());
    let disk_args = ["-P", "-B1", path];
    let inode_args = ["-Pi", path];
    let (uptime, memory, load, os, kernel, disk_bytes, inodes, journal, kernel_journal) = tokio::join!(
        read(Path::new("/proc/uptime"), 128),
        read(Path::new("/proc/meminfo"), 16 * 1024),
        read(Path::new("/proc/loadavg"), 256),
        read(Path::new("/etc/os-release"), 4096),
        read(Path::new("/proc/sys/kernel/osrelease"), 128),
        command("/usr/bin/df", &disk_args),
        command("/usr/bin/df", &inode_args),
        command(
            "/usr/bin/journalctl",
            &[
                "-u",
                "archipelago.service",
                "--since=-15min",
                "-n",
                "200",
                "--no-pager",
                "-o",
                "json"
            ]
        ),
        command(
            "/usr/bin/journalctl",
            &[
                "-k",
                "--since=-15min",
                "-p",
                "warning",
                "-n",
                "200",
                "--no-pager",
                "-o",
                "json"
            ]
        )
    );
    let uptime = uptime
        .and_then(|s| {
            s.split_whitespace()
                .next()
                .and_then(|n| n.parse::<f64>().ok())
        })
        .filter(|n| n.is_finite() && *n >= 0.0);
    let load: Option<Vec<f64>> = load
        .and_then(|s| {
            s.split_whitespace()
                .take(3)
                .map(str::parse::<f64>)
                .collect::<Result<Vec<_>, _>>()
                .ok()
        })
        .filter(|v| v.len() == 3 && v.iter().all(|n| n.is_finite() && *n >= 0.0));
    let os_version = os.and_then(|s| {
        s.lines().find_map(|line| {
            line.strip_prefix("VERSION_ID=")
                .and_then(safe_version)
                .map(str::to_string)
        })
    });
    json!({
        "captured_at_utc":chrono::Utc::now().to_rfc3339(), "timezone":"UTC",
        "release":env!("CARGO_PKG_VERSION"), "source_commit":option_env!("GIT_HASH").filter(|v| v.len() <= 64 && v.bytes().all(|c| c.is_ascii_hexdigit())),
        "architecture":std::env::consts::ARCH, "os":std::env::consts::OS,
        "os_version":os_version, "kernel":kernel.as_deref().and_then(safe_version),
        "hardware_class":if std::env::consts::ARCH == "aarch64" {"ARM64"} else {"general-purpose"},
        "uptime":uptime.map(|seconds| json!({"status":"captured","seconds":seconds as u64})).unwrap_or_else(unavailable),
        "load":load.map(|v| json!({"status":"captured","one_five_fifteen":v})).unwrap_or_else(unavailable),
        "memory_kib":numeric_table(memory, &["MemTotal", "MemAvailable", "SwapTotal", "SwapFree"]),
        "data_disk_bytes":disk(disk_bytes), "data_disk_inodes":disk(inodes),
        "service_errors":logs(journal), "kernel_errors":logs(kernel_journal),
        "installed_artifact_verification":artifact, "update":update,
        "screenshots":{"status":"not captured","reason":"explicit capture and pixel review required"}
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_capture_never_becomes_zero_health() {
        assert_eq!(disk(None)["status"], "unavailable");
        assert_eq!(
            numeric_table(Some("bad data".into()), &["MemTotal"])["status"],
            "unavailable"
        );
        assert_eq!(logs(None)["status"], "unavailable");
    }
    #[test]
    fn arbitrary_identifiers_and_unlabelled_secrets_never_leave_log_capture() {
        let marker = "private-machine-name-unique";
        let value = logs(Some(format!(
            r#"{{"MESSAGE":"worker started on {marker} opaque-unlabelled-secret","_HOSTNAME":"{marker}"}}"#
        )));
        assert!(!value.to_string().contains(marker));
        assert!(!value.to_string().contains("opaque-unlabelled-secret"));
        assert_eq!(value["observations"][0]["category"], "service");
    }
    #[test]
    fn disk_devices_and_log_host_identifiers_are_not_retained() {
        let d = disk(Some(
            "Filesystem total used avail use mount\\n/dev/private 100 20 80 20% /secret"
                .replace("\\n", "\n"),
        ));
        assert_eq!(d["total"], 100);
        assert!(!d.to_string().contains("private"));
        let result = logs(Some("{\"MESSAGE\":\"token=secret\",\"_HOSTNAME\":\"private\"}\n{\"MESSAGE\":\"service crashed\",\"_HOSTNAME\":\"private\"}".into()));
        assert_eq!(result["observations"].as_array().unwrap().len(), 2);
        assert!(!result.to_string().contains("secret"));
        assert!(!result.to_string().contains("private"));
    }
}
