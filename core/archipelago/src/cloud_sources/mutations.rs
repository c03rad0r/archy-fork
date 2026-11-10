//! Mutations stay within the encrypted connection's verified account/runtime.
use super::{store, InstalledTarget, SourceCredential};
use anyhow::{ensure, Context, Result};
use hyper::body::HttpBody;
use serde::Deserialize;
use std::path::Path;
use tokio::io::AsyncWriteExt;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UploadRequest {
    pub connection_id: String,
    pub folder: Vec<String>,
    pub name: String,
}
static UPLOADS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

pub(crate) async fn delete(
    data_dir: &Path,
    orchestrator: &dyn crate::container::ContainerOrchestrator,
    request: super::handles::StreamRequest,
) -> Result<()> {
    request.validate()?;
    let record = store::load_connection(data_dir, &request.connection_id).await?;
    let target = InstalledTarget::resolve(record.identity.kind, orchestrator).await?;
    match &record.credential {
        SourceCredential::Nextcloud { login, password } => {
            super::NextcloudAdapter::new(target, record.identity, login, password)?
                .delete(&request)
                .await
        }
        SourceCredential::Immich { key } => {
            super::ImmichAdapter::new(target, record.identity, key)?
                .delete(&request)
                .await
        }
    }
}

pub(crate) async fn upload(
    data_dir: &Path,
    orchestrator: &dyn crate::container::ContainerOrchestrator,
    request: UploadRequest,
    length: u64,
    mut body: hyper::Body,
) -> Result<()> {
    ensure!(
        length <= 20 * 1024 * 1024 * 1024,
        "Cloud upload exceeds 20 GiB"
    );
    ensure!(
        !request.name.is_empty()
            && request.name.len() <= 255
            && request.name != "."
            && request.name != ".."
            && !request
                .name
                .chars()
                .any(|c| c.is_control() || c == '/' || c == '\\'),
        "Invalid upload filename"
    );
    let _slot = UPLOADS
        .try_acquire()
        .context("Two Cloud uploads are already active")?;
    let record = store::load_connection(data_dir, &request.connection_id).await?;
    let target = InstalledTarget::resolve(record.identity.kind, orchestrator).await?;
    ensure!(
        target.installation == record.identity.installation,
        "App installation changed; reconnect"
    );
    // Buffer on disk, never in RAM. A cancelled/incomplete input is never sent
    // to the app. Anonymous temporary files are removed even on cancellation.
    let temporary = tempfile::tempfile_in(data_dir)?;
    let mut output = tokio::fs::File::from_std(temporary);
    let mut received = 0u64;
    while let Some(chunk) = body.data().await {
        let chunk = chunk.context("Upload interrupted")?;
        received = received
            .checked_add(chunk.len() as u64)
            .context("Upload too large")?;
        ensure!(received <= length, "Upload exceeds declared length");
        output.write_all(&chunk).await?;
    }
    ensure!(received == length, "Upload incomplete");
    use tokio::io::AsyncSeekExt;
    output.rewind().await?;
    match &record.credential {
        SourceCredential::Nextcloud { login, password } => {
            super::NextcloudAdapter::new(target, record.identity, login, password)?
                .upload(&request.folder, &request.name, output, length)
                .await
        }
        SourceCredential::Immich { key } => {
            super::ImmichAdapter::new(target, record.identity, key)?
                .upload(&request.folder, &request.name, output, length)
                .await
        }
    }
}
