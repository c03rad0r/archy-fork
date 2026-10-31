//! Opt-in real browser/component→production HTTP/RPC→disposable Nextcloud.
//! Session bootstrap and installed-runtime binding are synthetic, NOT installed
//! lifecycle, operator login, nginx pairing or independent acceptance evidence.
use super::ApiHandler;
use anyhow::{Context, Result};
use hyper::{
    service::{make_service_fn, service_fn},
    Body, Response, StatusCode,
};
use std::{
    convert::Infallible,
    path::{Component, Path},
    sync::Arc,
};

#[tokio::test]
#[ignore = "requires validated isolated Nextcloud namespace and browser fixture image"]
async fn nextcloud_browser_rpc_without_filebrowser() -> Result<()> {
    browser_rpc(crate::cloud_sources::SourceKind::Nextcloud).await
}

#[tokio::test]
#[ignore = "requires validated isolated Immich namespace and browser fixture image"]
async fn immich_browser_rpc_without_filebrowser() -> Result<()> {
    browser_rpc(crate::cloud_sources::SourceKind::Immich).await
}

async fn browser_rpc(kind: crate::cloud_sources::SourceKind) -> Result<()> {
    let (upstream, runtime_id, driver) = match kind {
        crate::cloud_sources::SourceKind::Nextcloud => (
            "nextcloud29",
            "disposable-nextcloud-runtime",
            "/workspace/tests/cloud/browser/drive.cjs",
        ),
        crate::cloud_sources::SourceKind::Immich => (
            "immich274",
            "disposable-immich-runtime",
            "/workspace/tests/cloud/browser/drive-immich.cjs",
        ),
    };
    anyhow::ensure!(
        std::env::var("ARCHY_TEST_ISOLATED").as_deref() == Ok("1"),
        "Isolated runner required"
    );
    anyhow::ensure!(
        std::env::var("ARCHY_TEST_CLOUD_UPSTREAM").as_deref() == Ok(upstream),
        "Validated upstream required"
    );
    let canary = std::env::var("ARCHY_TEST_HOST_CANARY")?;
    anyhow::ensure!(
        canary.starts_with("/tmp/archy-cloud-test.")
            && canary.ends_with("/host-only-canary")
            && !canary.contains(".."),
        "Invalid canary"
    );
    assert!(!Path::new(&canary).exists());
    for forbidden in [
        "/workspace/.git",
        "/run/podman/podman.sock",
        "/run/dbus/system_bus_socket",
    ] {
        assert!(!Path::new(forbidden).exists());
    }
    for directory in ["/var/lib/containers", "/var/lib/archipelago", "/root"] {
        assert!(std::fs::read_dir(directory)?.next().is_none());
    }
    let data = tempfile::tempdir()?;
    let mut config = crate::config::Config::default();
    config.data_dir = data.path().to_owned();
    config.dev_mode = false;
    std::fs::write(
        data.path().join("user.json"),
        serde_json::json!({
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
            Some(Arc::new(
                crate::cloud_sources::upstream_tests::ReadOnlyFixture { runtime_id, kind },
            )),
            None,
        )
        .await?,
    );
    let token = handler.session_store.create().await;
    let csrf = crate::api::rpc::derive_csrf_token(&token).await?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let url = format!("http://{}", listener.local_addr()?);
    let server = hyper::Server::from_tcp(listener)?.serve(make_service_fn(move |_| {
        let handler = handler.clone();
        let token = token.clone();
        let csrf = csrf.clone();
        async move {
            Ok::<_, Infallible>(service_fn(move |request: hyper::Request<Body>| {
                let handler = handler.clone();
                let token = token.clone();
                let csrf = csrf.clone();
                async move {
                    let path = request.uri().path();
                    let response = if path == "/rpc/v1" || path.starts_with("/api/blob/cloud-source/") {
                        handler.handle_request(request).await.unwrap_or_else(|_| {
                            Response::builder().status(StatusCode::INTERNAL_SERVER_ERROR)
                                .body(Body::from("Fixture request failed")).unwrap()
                        })
                    } else if path == "/" || (path.starts_with("/assets/")
                        && Path::new(path.trim_start_matches('/')).components().all(|p| matches!(p, Component::Normal(_)))) {
                        let file = if path == "/" { "index.html" } else { path.trim_start_matches('/') };
                        match tokio::fs::read(Path::new("/cloud-pagination/dist").join(file)).await {
                            Ok(bytes) => {
                                let mime = if file.ends_with(".html") { "text/html" }
                                    else if file.ends_with(".js") { "application/javascript" }
                                    else if file.ends_with(".css") { "text/css" } else { "application/octet-stream" };
                                let mut response = Response::builder().header("Content-Type", mime)
                                    .header("Cache-Control", "no-store");
                                if path == "/" {
                                    response = response.header("Set-Cookie", format!("session={token}; Path=/; HttpOnly; SameSite=Strict"))
                                        .header("Set-Cookie", format!("csrf_token={csrf}; Path=/; SameSite=Strict"));
                                }
                                response.body(Body::from(bytes)).unwrap()
                            }
                            Err(_) => Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap(),
                        }
                    } else {
                        Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap()
                    };
                    Ok::<_, Infallible>(response)
                }
            }))
        }
    }));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(server.with_graceful_shutdown(async {
        let _ = stopped.await;
    }));
    let status = tokio::process::Command::new("node")
        .arg(driver)
        .arg(&url)
        .kill_on_drop(true)
        .status()
        .await
        .context("Start isolated browser driver");
    let _ = stop.send(());
    task.await??;
    anyhow::ensure!(status?.success(), "Browser qualification failed");
    Ok(())
}
