//! Opt-in actual HTTP handler -> private tmux -> WebSocket qualification.
//! Synthetic owner bootstrap is not installed login, tool or device acceptance.
use super::ApiHandler;
use anyhow::{anyhow, ensure, Context, Result};
use futures_util::{SinkExt, StreamExt};
use hyper::{
    service::{make_service_fn, service_fn},
    Body, Client, Method, Request, Response, StatusCode,
};
use serde_json::{json, Value};
use std::{
    convert::Infallible,
    ffi::OsString,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Message},
    MaybeTlsStream, WebSocketStream,
};

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

struct PrivateSessionGuard {
    directory: PathBuf,
    old_env: Vec<(&'static str, Option<OsString>)>,
    server: Option<tokio::task::AbortHandle>,
}
impl Drop for PrivateSessionGuard {
    fn drop(&mut self) {
        if let Some(server) = &self.server {
            server.abort();
        }
        // This directory is unique and is inside the isolated runtime's /tmp.
        let _ = std::process::Command::new("timeout")
            .args(["3s", "/usr/bin/tmux", "kill-server"])
            .env("TMUX_TMPDIR", &self.directory)
            .env_remove("TMUX")
            .output();
        for (name, value) in &self.old_env {
            if let Some(value) = value {
                std::env::set_var(name, value);
            } else {
                std::env::remove_var(name);
            }
        }
    }
}

async fn request(
    base: &str,
    path: &str,
    method: Method,
    token: Option<&str>,
    origin: Option<&str>,
    body: Value,
) -> Result<Response<Body>> {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("{base}{path}"))
        .header("Content-Type", "application/json");
    if let Some(origin) = origin {
        request = request.header("Origin", origin);
    }
    if let Some(token) = token {
        let csrf = crate::api::rpc::derive_csrf_token(token).await?;
        request = request
            .header("Cookie", format!("session={token}; csrf_token={csrf}"))
            .header("X-CSRF-Token", csrf);
    }
    Ok(Client::new()
        .request(request.body(Body::from(body.to_string()))?)
        .await?)
}

async fn attach(base: &str, id: &str, token: &str) -> Result<Socket> {
    let mut request = format!(
        "{}/ws/terminal?session={id}",
        base.replacen("http://", "ws://", 1)
    )
    .into_client_request()?;
    request.headers_mut().insert("Origin", base.parse()?);
    request
        .headers_mut()
        .insert("Cookie", format!("session={token}").parse()?);
    Ok(connect_async(request).await?.0)
}

async fn snapshot_with(socket: &mut Socket, marker: &str) -> Result<String> {
    tokio::time::timeout(Duration::from_secs(8), async {
        while let Some(frame) = socket.next().await {
            if let Message::Text(text) = frame? {
                let packet: Value = serde_json::from_str(&text)?;
                if packet["type"] == "output" {
                    if let Some(data) = packet["data"].as_str() {
                        if data.contains(marker) {
                            return Ok(data.to_owned());
                        }
                    }
                }
            }
        }
        Err(anyhow!("socket closed before expected synthetic output"))
    })
    .await
    .context("terminal output deadline")?
}

async fn fixture_response(
    request: Request<Body>,
    handler: Arc<ApiHandler>,
    token: String,
    csrf: String,
) -> Response<Body> {
    let path = request.uri().path();
    if path == "/"
        || (path.starts_with("/assets/")
            && Path::new(path.trim_start_matches('/'))
                .components()
                .all(|part| matches!(part, Component::Normal(_))))
    {
        let file = if path == "/" {
            "index.html"
        } else {
            path.trim_start_matches('/')
        };
        if let Ok(bytes) = tokio::fs::read(Path::new("/terminal/dist").join(file)).await {
            let mime = if file.ends_with(".html") {
                "text/html"
            } else if file.ends_with(".js") {
                "application/javascript"
            } else if file.ends_with(".css") {
                "text/css"
            } else {
                "application/octet-stream"
            };
            let mut response = Response::builder()
                .header("Content-Type", mime)
                .header("Cache-Control", "no-store");
            if path == "/" {
                response = response
                    .header(
                        "Set-Cookie",
                        format!("session={token}; Path=/; HttpOnly; SameSite=Strict"),
                    )
                    .header(
                        "Set-Cookie",
                        format!("csrf_token={csrf}; Path=/; SameSite=Strict"),
                    );
            }
            return response.body(Body::from(bytes)).unwrap();
        }
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Body::empty())
            .unwrap();
    }
    // All API and WebSocket requests use the unmodified production handler.
    handler
        .handle_request(request)
        .await
        .unwrap_or_else(|error| {
            Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                // Only synthetic fixture state is exposed; bind failure assertions
                // to the intended branch rather than accepting an unrelated 500.
                .body(Body::from(format!("fixture handler error: {error:#}")))
                .unwrap()
        })
}

#[tokio::test]
#[ignore = "requires separately admitted private namespace, empty state and pinned tmux/browser runtime"]
async fn actual_handler_private_tmux_history_and_reconnect() -> Result<()> {
    ensure!(
        std::env::var("ARCHY_TEST_ISOLATED").as_deref() == Ok("1"),
        "isolated runner required"
    );
    let canary = std::env::var("ARCHY_TEST_HOST_CANARY")?;
    ensure!(
        canary.starts_with("/tmp/archy-")
            && canary.ends_with("/host-only-canary")
            && !canary.contains(".."),
        "invalid canary"
    );
    ensure!(!Path::new(&canary).exists(), "host canary leaked");
    for forbidden in [
        "/workspace/.git",
        "/run/podman/podman.sock",
        "/run/dbus/system_bus_socket",
    ] {
        ensure!(!Path::new(forbidden).exists(), "host authority exposed");
    }
    for directory in ["/var/lib/containers", "/var/lib/archipelago", "/root"] {
        ensure!(
            std::fs::read_dir(directory)?.next().is_none(),
            "runtime state must be empty"
        );
    }
    ensure!(
        std::env::var_os("TMUX").is_none(),
        "inherited tmux attachment forbidden"
    );
    let version = tokio::process::Command::new("/usr/bin/tmux")
        .arg("-V")
        .output()
        .await
        .context("pinned tmux runtime required")?;
    ensure!(version.status.success(), "tmux version probe failed");
    println!(
        "Private fixture runtime: {}",
        String::from_utf8_lossy(&version.stdout).trim()
    );
    let data = tempfile::tempdir()?;
    let tmux_dir = data.path().join("tmux");
    let workspace = data.path().join("workspace");
    std::fs::create_dir(&tmux_dir)?;
    std::fs::create_dir(&workspace)?;
    let mut guard = PrivateSessionGuard {
        directory: tmux_dir.clone(),
        server: None,
        old_env: ["ARCHY_SESSION_STATE_DIR", "TMUX_TMPDIR", "SHELL"]
            .into_iter()
            .map(|name| (name, std::env::var_os(name)))
            .collect(),
    };
    std::env::set_var("ARCHY_SESSION_STATE_DIR", data.path().join("sessions"));
    std::env::set_var("TMUX_TMPDIR", &tmux_dir);
    std::env::set_var("SHELL", "/bin/sh");
    let mut config = crate::config::Config::default();
    config.data_dir = data.path().to_owned();
    config.dev_mode = false;
    std::fs::write(
        data.path().join("user.json"),
        json!({
            "password_hash":"synthetic-not-used", "setup_complete":true,
            "onboarding_complete":true, "totp":null, "role":"admin"
        })
        .to_string(),
    )?;
    let handler = Arc::new(
        ApiHandler::new(
            config,
            Arc::new(crate::state::StateManager::new()),
            Arc::new(crate::monitoring::MetricsStore::new()),
            None,
            None,
        )
        .await?,
    );
    let token = handler.session_store.create().await;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let base = format!("http://{}", listener.local_addr()?);
    let fixture_token = token.clone();
    let fixture_csrf = crate::api::rpc::derive_csrf_token(&token).await?;
    let server =
        hyper::Server::from_tcp(listener)?.serve(make_service_fn(move |_| {
            let handler = handler.clone();
            let token = fixture_token.clone();
            let csrf = fixture_csrf.clone();
            async move {
                Ok::<_, Infallible>(service_fn(move |request| {
                    let handler = handler.clone();
                    let token = token.clone();
                    let csrf = csrf.clone();
                    async move {
                        Ok::<_, Infallible>(fixture_response(request, handler, token, csrf).await)
                    }
                }))
            }
        }));
    let task = tokio::spawn(server);
    guard.server = Some(task.abort_handle());
    let path = "/api/terminal/sessions";
    ensure!(
        request(&base, path, Method::GET, None, Some(&base), Value::Null)
            .await?
            .status()
            == StatusCode::UNAUTHORIZED
    );
    ensure!(
        request(
            &base,
            path,
            Method::GET,
            Some(&token),
            Some("https://foreign.invalid"),
            Value::Null
        )
        .await?
        .status()
            == StatusCode::FORBIDDEN
    );
    let body = json!({"name":"synthetic-history", "workspace":workspace});
    ensure!(
        request(
            &base,
            path,
            Method::POST,
            Some(&token),
            Some("https://foreign.invalid"),
            body.clone()
        )
        .await?
        .status()
            == StatusCode::FORBIDDEN
    );
    let response = request(&base, path, Method::POST, Some(&token), Some(&base), body).await?;
    ensure!(
        response.status() == StatusCode::CREATED,
        "actual terminal creation failed"
    );
    let record: super::terminal::SessionRecord =
        serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await?)?;
    // A persistence failure must roll back only the newly created tmux
    // session. Keep the existing session/record and the blocking file intact.
    let existing_record_path = data
        .path()
        .join("sessions")
        .join(format!("{}.json", record.id));
    let existing_record = std::fs::read(&existing_record_path)?;
    let blocked_state = data.path().join("blocked-state");
    std::fs::write(&blocked_state, b"preserve-existing-file")?;
    std::env::set_var("ARCHY_SESSION_STATE_DIR", &blocked_state);
    let refused = request(
        &base,
        path,
        Method::POST,
        Some(&token),
        Some(&base),
        json!({"name":"persistence-refused", "workspace":workspace}),
    )
    .await;
    std::env::set_var("ARCHY_SESSION_STATE_DIR", data.path().join("sessions"));
    let refused = refused?;
    ensure!(refused.status() == StatusCode::INTERNAL_SERVER_ERROR);
    let refused_body = hyper::body::to_bytes(refused.into_body()).await?;
    let failure = std::str::from_utf8(&refused_body)?;
    ensure!(
        failure.contains("terminal session metadata persistence failed")
            && !failure.contains("cleanup of new session"),
        "expected persistence failure with successful rollback, not another 500: {failure}"
    );
    ensure!(std::fs::read(&blocked_state)? == b"preserve-existing-file");
    ensure!(std::fs::read(&existing_record_path)? == existing_record);
    let remaining = tokio::process::Command::new("/usr/bin/tmux")
        .args(["list-sessions", "-F", "#{session_name}"])
        .output()
        .await?;
    ensure!(remaining.status.success(), "existing session was destroyed");
    ensure!(
        String::from_utf8_lossy(&remaining.stdout)
            .lines()
            .collect::<Vec<_>>()
            == vec![record.tmux.as_str()],
        "failed persistence leaked a session or changed existing ownership"
    );
    let ws_path = format!("/ws/terminal?session={}", record.id);
    ensure!(
        request(&base, &ws_path, Method::GET, None, Some(&base), Value::Null)
            .await?
            .status()
            == StatusCode::UNAUTHORIZED
    );
    ensure!(
        request(
            &base,
            &ws_path,
            Method::GET,
            Some(&token),
            Some("https://foreign.invalid"),
            Value::Null
        )
        .await?
        .status()
            == StatusCode::FORBIDDEN
    );
    let mut socket = attach(&base, &record.id, &token).await?;
    socket
        .send(Message::Text(
            json!({"type":"resize", "cols":80, "rows":24}).to_string(),
        ))
        .await?;
    // The typed command does not itself contain any expanded marker.
    let command =
        "i=0; while [ \"$i\" -lt 100 ]; do printf 'D09-LINE-%04d\\n' \"$i\"; i=$((i+1)); done";
    socket
        .send(Message::Text(
            json!({"type":"input", "data":command}).to_string(),
        ))
        .await?;
    socket
        .send(Message::Text(
            json!({"type":"input", "data":"\r"}).to_string(),
        ))
        .await?;
    let snapshot = snapshot_with(&mut socket, "D09-LINE-0099").await?;
    ensure!(
        snapshot.matches("D09-LINE-0000").count() == 1,
        "actual handler discarded or duplicated history"
    );
    let visible = tokio::process::Command::new("tmux")
        .args(["capture-pane", "-p", "-t", &record.tmux])
        .output()
        .await?;
    ensure!(
        visible.status.success()
            && !String::from_utf8_lossy(&visible.stdout).contains("D09-LINE-0000"),
        "fixture did not exceed visible pane"
    );
    socket.close(None).await?;
    drop(socket);
    let listed = request(
        &base,
        path,
        Method::GET,
        Some(&token),
        Some(&base),
        Value::Null,
    )
    .await?;
    ensure!(listed.status() == StatusCode::OK);
    let sessions: Vec<super::terminal::SessionRecord> =
        serde_json::from_slice(&hyper::body::to_bytes(listed.into_body()).await?)?;
    ensure!(
        sessions.len() == 1 && sessions[0].id == record.id,
        "detaching lost or duplicated session"
    );
    let mut socket = attach(&base, &record.id, &token).await?;
    let recovered = snapshot_with(&mut socket, "D09-LINE-0099").await?;
    ensure!(
        recovered.matches("D09-LINE-0000").count() == 1,
        "reconnect did not preserve exact history"
    );
    socket.close(None).await?;
    drop(socket);
    let mut browser = tokio::process::Command::new("node");
    browser
        .args([
            "/workspace/tests/apps/terminal-handler/check.cjs",
            &base,
            &record.id,
        ])
        .env("NODE_PATH", "/browser/node_modules")
        .kill_on_drop(true);
    let browser_status = tokio::time::timeout(Duration::from_secs(60), browser.status())
        .await
        .context("actual terminal browser deadline")??;
    ensure!(
        browser_status.success(),
        "actual-handler browser qualification failed"
    );
    let stopped = tokio::process::Command::new("tmux")
        .args(["kill-session", "-t", &record.tmux])
        .output()
        .await?;
    ensure!(stopped.status.success());
    ensure!(
        request(
            &base,
            &ws_path,
            Method::GET,
            Some(&token),
            Some(&base),
            Value::Null
        )
        .await?
        .status()
            == StatusCode::CONFLICT,
        "dead session must not silently create a replacement"
    );
    task.abort();
    let _ = task.await;
    println!("PASS actual terminal HTTP auth/origin, session creation, tmux input/resize, history WebSocket/reconnect and dead-session refusal; synthetic owner, not installed acceptance");
    Ok(())
}
