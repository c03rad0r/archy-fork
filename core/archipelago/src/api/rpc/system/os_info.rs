//! Read-only current host facts, separate from signed OS transaction evidence.
use super::super::RpcHandler;
use anyhow::Result;
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;

async fn read_small(path: &str) -> Option<String> {
    let file = tokio::fs::File::open(path).await.ok()?;
    let mut bytes = Vec::new();
    file.take(8193).read_to_end(&mut bytes).await.ok()?;
    if bytes.len() > 8192 {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn os_name(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let value = line.strip_prefix("PRETTY_NAME=")?.trim().trim_matches('"');
        (!value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control))
            .then(|| value.to_string())
    })
}

impl RpcHandler {
    pub(in crate::api::rpc) async fn handle_system_os_info(&self) -> Result<Value> {
        // Protected managers must not label their isolated root as the host OS.
        // Their installed/boot facts remain the authenticated updater projection.
        if crate::host_access::installed() {
            return Ok(json!({"available": false}));
        }
        let name = read_small("/etc/os-release")
            .await
            .and_then(|text| os_name(&text));
        let kernel = read_small("/proc/sys/kernel/osrelease")
            .await
            .map(|text| text.trim().to_string());
        let output = tokio::time::timeout(std::time::Duration::from_secs(15), async {
            use std::process::Stdio;
            let mut child = tokio::process::Command::new("/usr/bin/apt")
                .args(["list", "--upgradable"])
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
                .take(262145)
                .read_to_end(&mut bytes)
                .await
                .ok()?;
            if bytes.len() > 262144 || !child.wait().await.ok()?.success() {
                return None;
            }
            String::from_utf8(bytes).ok()
        })
        .await
        .ok()
        .flatten();
        let updates = output.map(|text| {
            text.lines()
                .filter(|line| line.contains("[upgradable from:"))
                .count()
        });
        Ok(
            json!({"available": true, "os": name, "running_kernel": kernel,
            "cached_package_updates": updates,
            "observed_at": chrono::Utc::now().to_rfc3339()}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn os_label_is_data_not_shell_input() {
        assert_eq!(
            os_name("NAME=Debian\nPRETTY_NAME=\"Debian GNU/Linux 13 (trixie)\"\n"),
            Some("Debian GNU/Linux 13 (trixie)".into())
        );
        assert_eq!(os_name("PRETTY_NAME=\"\""), None);
        assert_eq!(os_name("PRETTY_NAME=Debian\u{1b}[31m"), None);
    }
}
