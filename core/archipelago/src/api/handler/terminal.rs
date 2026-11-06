//! Owner-authenticated terminal sessions backed by private tmux processes.
//!
//! Browser connections are disposable attachments. The tmux process and its
//! metadata remain on the node so a reconnect resumes the same workspace.

use anyhow::{anyhow, Result};
use futures_util::{SinkExt, StreamExt};
use hyper::{Request, Response, StatusCode};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tokio::process::Command;
use tokio_tungstenite::tungstenite::Message;

fn tmux_key_for_input(data: &str) -> Option<&'static str> {
    match data {
        "\u{3}" => Some("C-c"),
        "\u{4}" => Some("C-d"),
        "\r" | "\n" => Some("Enter"),
        "\u{7f}" => Some("BSpace"),
        "\t" => Some("Tab"),
        "\u{1b}[A" => Some("Up"),
        "\u{1b}[B" => Some("Down"),
        "\u{1b}[C" => Some("Right"),
        "\u{1b}[D" => Some("Left"),
        "\u{1b}[H" => Some("Home"),
        "\u{1b}[F" => Some("End"),
        "\u{1b}[3~" => Some("DC"),
        _ => None,
    }
}
use uuid::Uuid;

use super::{build_response, ApiHandler};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SessionRecord {
    pub schema: u8,
    pub id: String,
    pub name: String,
    pub workspace: String,
    pub state: String,
    pub tmux: String,
    pub updated_at: i64,
}

#[derive(Debug, Deserialize)]
struct CreateRequest {
    name: Option<String>,
    workspace: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ClientMessage {
    #[serde(rename = "type")]
    kind: String,
    data: Option<String>,
    cols: Option<u16>,
    rows: Option<u16>,
}

pub(crate) fn state_dir() -> Result<PathBuf> {
    if crate::host_access::installed() {
        return Ok(crate::session::session_root()?.join("sessions"));
    }
    Ok(std::env::var_os("ARCHY_SESSION_STATE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            if let Some(xdg) = std::env::var_os("XDG_STATE_HOME") {
                PathBuf::from(xdg).join("archipelago/sessions")
            } else if let Some(home) = std::env::var_os("HOME") {
                let user_dir = PathBuf::from(home).join(".local/state/archipelago/sessions");
                if user_dir.exists() {
                    user_dir
                } else {
                    PathBuf::from("/var/lib/archipelago/sessions")
                }
            } else {
                PathBuf::from("/var/lib/archipelago/sessions")
            }
        }))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

async fn read_record(dir: &Path, id: &str) -> Result<SessionRecord> {
    if !valid_id(id) {
        return Err(anyhow!("invalid session id"));
    }
    let bytes = tokio::fs::read(dir.join(format!("{id}.json"))).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

async fn tmux_alive(name: &str) -> bool {
    Command::new("tmux")
        .current_dir("/")
        .args(["has-session", "-t", name])
        .output()
        .await
        .map(|out| out.status.success())
        .unwrap_or(false)
}

async fn write_record(dir: &Path, record: &SessionRecord) -> Result<()> {
    tokio::fs::create_dir_all(dir).await?;
    let tmp = dir.join(format!(".{}.tmp-{}", record.id, Uuid::new_v4()));
    let final_path = dir.join(format!("{}.json", record.id));
    tokio::fs::write(&tmp, serde_json::to_vec_pretty(record)?).await?;
    tokio::fs::rename(tmp, final_path).await?;
    Ok(())
}

pub(crate) async fn list(dir: &Path) -> Result<Vec<SessionRecord>> {
    let mut out = Vec::new();
    let mut entries = match tokio::fs::read_dir(dir).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(error) => return Err(error.into()),
    };
    while let Some(entry) = entries.next_entry().await? {
        if entry.path().extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = tokio::fs::read(entry.path()).await else {
            continue;
        };
        let Ok(mut record) = serde_json::from_slice::<SessionRecord>(&bytes) else {
            continue;
        };
        record.state = if tmux_alive(&record.tmux).await {
            "detached".into()
        } else if record.state == "running" {
            "interrupted".into()
        } else {
            record.state.clone()
        };
        out.push(record);
    }
    out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(out)
}

pub(crate) async fn list_response() -> Result<Response<hyper::Body>> {
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", "application/json")
        .body(hyper::Body::from(serde_json::to_vec(
            &list(&state_dir()?).await?,
        )?))?)
}

fn default_workspace() -> PathBuf {
    // Supplied by the supervisor from the qualified runtime config. Manager
    // HOME is a private metadata view and must never be exported to the runtime.
    std::env::var_os("ARCHIPELAGO_RUNTIME_WORKSPACE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp"))
                .join("Work")
        })
}

async fn runtime_workspace(workspace: &str, create_default: bool) -> Result<Option<String>> {
    if !Path::new(workspace).is_absolute() || workspace.contains('\0') {
        return Ok(None);
    }
    // `sh` is an exact proxy alias in the managed view. Positional arguments
    // preserve spaces/metacharacters; no caller text becomes shell source.
    // cd tests actual traversal rights and pwd rejects aliases resolving to /.
    let mut command = Command::new("sh");
    command.current_dir("/").kill_on_drop(true).args([
        "-c",
        "set -eu; if [ \"$2\" = create ]; then mkdir -p -- \"$1\"; fi; cd -P -- \"$1\"; [ \"$PWD\" != / ]; printf '%s' \"$PWD\"",
        "archy-terminal-workspace",
        workspace,
        if create_default { "create" } else { "existing" },
    ]);
    let output =
        tokio::time::timeout(std::time::Duration::from_secs(10), command.output()).await??;
    if !output.status.success() {
        return Ok(None);
    }
    let canonical = String::from_utf8(output.stdout)?;
    if canonical.is_empty()
        || canonical.len() > 4096
        || !Path::new(&canonical).is_absolute()
        || canonical == "/"
        || canonical.contains('\0')
    {
        return Err(anyhow!("invalid runtime workspace response"));
    }
    Ok(Some(canonical))
}

async fn remove_new_session(name: &str) -> Result<()> {
    let mut command = Command::new("tmux");
    command
        .current_dir("/")
        .kill_on_drop(true)
        .args(["kill-session", "-t", name]);
    let output =
        tokio::time::timeout(std::time::Duration::from_secs(3), command.output()).await??;
    if !output.status.success() {
        return Err(anyhow!("cleanup of new terminal session failed"));
    }
    Ok(())
}

async fn pane_in_workspace(target: &str, workspace: &str) -> bool {
    // The server can acknowledge new-session before its child has run chdir.
    // Bound the observation, but allow that scheduling race to settle.
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let mut inspect = Command::new("tmux");
            inspect.current_dir("/").kill_on_drop(true).args([
                "display-message",
                "-p",
                "-t",
                target,
                "#{pane_current_path}",
            ]);
            if let Ok(out) = inspect.output().await {
                if out.status.success()
                    && out.stdout.strip_suffix(b"\n") == Some(workspace.as_bytes())
                {
                    return;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok()
}

pub(crate) async fn create(body: &[u8]) -> Result<Response<hyper::Body>> {
    let metadata_dir = state_dir()?;
    let request: CreateRequest = serde_json::from_slice(body).unwrap_or(CreateRequest {
        name: None,
        workspace: None,
    });
    let workspace_was_requested = request.workspace.is_some();
    let workspace = request
        .workspace
        .unwrap_or_else(|| default_workspace().to_string_lossy().into_owned());
    let Some(workspace) = runtime_workspace(&workspace, !workspace_was_requested).await? else {
        return Ok(build_response(
            StatusCode::BAD_REQUEST,
            "application/json",
            hyper::Body::from(r#"{"error":"workspace must be an existing non-root directory"}"#),
        ));
    };
    let id = format!("s-{}", Uuid::new_v4().simple());
    let tmux_name = format!("archy-{id}");
    // tmux's -c is a format string even when passed as a separate argv value.
    // Both session and pane cwd independently expand this original argument.
    let literal_workspace = workspace.replace('#', "##");
    let output = match Command::new("tmux")
        .current_dir("/")
        .args([
            "new-session",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-s",
            &tmux_name,
            "-c",
            &literal_workspace,
        ])
        .output()
        .await
    {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(build_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "application/json",
                hyper::Body::from(r#"{"error":"Terminal runtime is not installed on this node"}"#),
            ));
        }
        Err(error) => return Err(error.into()),
    };
    if !output.status.success() {
        return Ok(build_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "application/json",
            hyper::Body::from(r#"{"error":"tmux could not start the session"}"#),
        ));
    }
    // tmux silently falls back to HOME or / if -c cannot be entered. Check the
    // actual pane before claiming/persisting a workspace, including a directory
    // disappearing between runtime validation and the server's spawn.
    let pane = std::str::from_utf8(&output.stdout)
        .ok()
        .and_then(|s| s.strip_suffix('\n'));
    let pane = pane.filter(|s| {
        s.strip_prefix('%')
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
    });
    if pane.is_none() || !pane_in_workspace(pane.unwrap(), &workspace).await {
        remove_new_session(&tmux_name).await?;
        return Ok(build_response(
            StatusCode::CONFLICT,
            "application/json",
            hyper::Body::from(r#"{"error":"terminal workspace changed or could not be entered"}"#),
        ));
    }
    let name = request
        .name
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "Work".into());
    let record = SessionRecord {
        schema: 1,
        id,
        name,
        workspace,
        state: "running".into(),
        tmux: tmux_name,
        updated_at: chrono::Utc::now().timestamp(),
    };
    if let Err(error) = write_record(&metadata_dir, &record).await {
        // This request created exactly this session. Failed persistence must
        // not leave an untracked shell, or disturb any pre-existing session.
        match remove_new_session(&record.tmux).await {
            Ok(()) => {
                return Err(error.context("terminal session metadata persistence failed"));
            }
            _ => {
                return Err(anyhow!(
                    "terminal metadata failed ({error}); cleanup of new session {} failed or timed out",
                    record.id
                ));
            }
        }
    }
    Ok(Response::builder()
        .status(StatusCode::CREATED)
        .header("Content-Type", "application/json")
        .body(hyper::Body::from(serde_json::to_vec(&record)?))?)
}

pub(crate) async fn websocket(req: Request<hyper::Body>) -> Result<Response<hyper::Body>> {
    let id = req
        .uri()
        .query()
        .and_then(|query| {
            query
                .split('&')
                .find_map(|part| part.strip_prefix("session="))
        })
        .unwrap_or("")
        .to_string();
    let record = read_record(&state_dir()?, &id).await?;
    if !tmux_alive(&record.tmux).await {
        return Ok(build_response(
            StatusCode::CONFLICT,
            "application/json",
            hyper::Body::from(r#"{"error":"session is not running"}"#),
        ));
    }
    let (response, ws_fut) =
        hyper_ws_listener::create_ws(req).map_err(|e| anyhow!("WebSocket upgrade failed: {e}"))?;
    if let Some(ws_fut) = ws_fut {
        tokio::spawn(async move {
            let Ok(Ok(stream)) = ws_fut.await else { return };
            let (mut tx, mut rx) = stream.split();
            let mut interval = tokio::time::interval(std::time::Duration::from_millis(150));
            let mut last = String::new();
            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        // Each message replaces the client's terminal buffer;
                        // visible-only snapshots therefore lose all scrollback.
                        // Include at most 1000 retained history lines plus the
                        // visible pane. tmux clamps this start to actual history
                        // (it does not pad missing history with blank rows).
                        let output = Command::new("tmux").current_dir("/").args(["capture-pane", "-p", "-e", "-S", "-1000", "-t", &record.tmux]).output().await;
                        if let Ok(output) = output {
                            let text = String::from_utf8_lossy(&output.stdout).into_owned();
                            if text != last { last = text.clone(); if tx.send(Message::Text(serde_json::json!({"type":"output", "data":text}).to_string())).await.is_err() { break; } }
                        } else { break; }
                    }
                    message = rx.next() => match message {
                        Some(Ok(Message::Text(text))) => {
                            let Ok(message) = serde_json::from_str::<ClientMessage>(&text) else { continue };
                            match message.kind.as_str() {
                                "input" => if let Some(data) = message.data { let mut command = Command::new("tmux"); command.current_dir("/").args(["send-keys", "-t", &record.tmux]); if let Some(key) = tmux_key_for_input(&data) { command.arg(key); } else { command.args(["-l", "--", &data]); } let _ = command.output().await; },
                                "resize" => if let (Some(cols), Some(rows)) = (message.cols, message.rows) { let _ = Command::new("tmux").current_dir("/").args(["resize-window", "-t", &record.tmux, "-x", &cols.to_string(), "-y", &rows.to_string()]).output().await; },
                                "ping" => { let _ = tx.send(Message::Text(r#"{"type":"pong"}"#.into())).await; },
                                _ => {}
                            }
                        }
                        Some(Ok(Message::Close(_))) | None => break,
                        Some(Err(_)) => break,
                        _ => {}
                    }
                }
            }
        });
    }
    Ok(response)
}

impl ApiHandler {
    pub(super) async fn handle_terminal_websocket(
        req: Request<hyper::Body>,
    ) -> Result<Response<hyper::Body>> {
        websocket(req).await
    }
}

#[cfg(test)]
mod runtime_workspace_tests {
    use super::*;
    use anyhow::ensure;

    #[tokio::test]
    #[ignore = "requires runtime_service_fixture private manager view, proxy and persistent runtime tmux"]
    async fn actual_runtime_workspace_contract() -> Result<()> {
        ensure!(std::env::var("ARCHY_RUNTIME_TERMINAL_FIXTURE").as_deref() == Ok("1"));
        ensure!(unsafe { libc::geteuid() } == 61001);
        ensure!(std::env::var("HOME")? == "/run/archipelago-c01/manager");
        let workspace = default_workspace();
        ensure!(workspace == Path::new("/home/runtime-fixture/Work"));
        ensure!(
            !workspace.exists(),
            "runtime workspace leaked into manager mount view"
        );
        ensure!(!Path::new("/run/archipelago-c01/manager/Work").exists());
        for option in ["base-index", "pane-base-index"] {
            ensure!(Command::new("tmux")
                .current_dir("/")
                .args(["set-option", "-g", option, "1"])
                .output()
                .await?
                .status
                .success());
        }
        let mut records = Vec::new();
        for body in [
            serde_json::json!({}),
            serde_json::json!({"workspace": workspace.join("explicit ; literal")}),
            serde_json::json!({"workspace": workspace.join("literal##dir")}),
            serde_json::json!({"workspace": workspace.join("literal#{pane_id}###")}),
        ] {
            let response = create(&serde_json::to_vec(&body)?).await?;
            ensure!(
                response.status() == StatusCode::CREATED,
                "workspace creation refused"
            );
            let record: SessionRecord =
                serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await?)?;
            let expected = body["workspace"]
                .as_str()
                .unwrap_or("/home/runtime-fixture/Work");
            ensure!(record.workspace == expected);
            ensure!(pane_in_workspace(&record.tmux, expected).await);
            let output = Command::new("tmux")
                .current_dir("/")
                .args([
                    "send-keys",
                    "-t",
                    &record.tmux,
                    "printf 'WORKSPACE=%s\\n' \"$PWD\"; cat preserved",
                    "Enter",
                ])
                .output()
                .await?;
            ensure!(output.status.success());
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let output = Command::new("tmux")
                        .current_dir("/")
                        .args(["capture-pane", "-p", "-t", &record.tmux])
                        .output()
                        .await?;
                    let text = String::from_utf8_lossy(&output.stdout);
                    if text.contains(&format!("WORKSPACE={expected}"))
                        && text.contains("preserved-work-inode")
                    {
                        return Ok::<_, anyhow::Error>(());
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            })
            .await??;
            let saved = read_record(&state_dir()?, &record.id).await?;
            ensure!(saved.workspace == expected && saved.tmux == record.tmux);
            records.push(record);
        }
        for workspace in [
            "/",
            "/home/runtime-fixture/missing",
            "/home/runtime-fixture/Work/preserved",
            "/home/runtime-fixture/root-alias",
            "relative",
            "/run/archipelago-c01/manager",
        ] {
            let response = create(&serde_json::to_vec(
                &serde_json::json!({"workspace": workspace}),
            )?)
            .await?;
            ensure!(
                response.status() == StatusCode::BAD_REQUEST,
                "invalid runtime workspace accepted: {workspace}"
            );
        }
        // Exercise tmux's real silent fallback, then the same observation gate
        // used by create(). It must not count a running shell as correct cwd.
        let fallback = format!("archy-fallback-{}", Uuid::new_v4().simple());
        let started = Command::new("tmux")
            .current_dir("/")
            .args([
                "new-session",
                "-d",
                "-s",
                &fallback,
                "-c",
                "/home/runtime-fixture/missing",
            ])
            .output()
            .await?;
        ensure!(started.status.success());
        ensure!(!pane_in_workspace(&fallback, "/home/runtime-fixture/missing").await);
        remove_new_session(&fallback).await?;
        ensure!(
            runtime_workspace("/home/runtime-fixture/created-default", true).await?
                == Some("/home/runtime-fixture/created-default".into())
        );
        let listed = list(&state_dir()?).await?;
        ensure!(listed.len() == records.len());
        for record in records {
            let reconnected = listed.iter().find(|item| item.id == record.id).unwrap();
            ensure!(reconnected.workspace == record.workspace && reconnected.tmux == record.tmux);
            ensure!(tmux_alive(&record.tmux).await);
            remove_new_session(&record.tmux).await?;
        }
        ensure!(!Path::new("/run/archipelago-c01/manager/Work").exists());
        let marker = Command::new("sh")
            .current_dir("/")
            .args([
                "-c",
                "printf passed > /var/lib/runtime-data/native-terminal-pass",
            ])
            .output()
            .await?;
        ensure!(marker.status.success());
        Ok(())
    }
}
