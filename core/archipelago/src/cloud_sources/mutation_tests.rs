//! Opt-in checks against disposable upstream apps, never a user's library.
use super::*;
use anyhow::{Context, Result};
use tokio::io::AsyncWriteExt;

async fn fixture_file(bytes: &[u8]) -> Result<tokio::fs::File> {
    let mut file = tokio::fs::File::from_std(tempfile::tempfile()?);
    file.write_all(bytes).await?;
    use tokio::io::AsyncSeekExt;
    file.rewind().await?;
    Ok(file)
}
fn descriptor(item: &SourceItem) -> handles::StreamRequest {
    handles::StreamRequest {
        connection_id: item.source.connection_id.clone(),
        upstream_id: item.upstream_id.clone(),
        revision: item.revision.clone(),
        locator: item.locator.clone(),
        download: true,
    }
}
#[tokio::test]
#[ignore = "requires disposable Nextcloud and CLOUD_TEST_NEXTCLOUD_CREDENTIAL"]
async fn nextcloud_upload_no_overwrite_revision_and_delete() -> Result<()> {
    let credential: serde_json::Value = serde_json::from_slice(&std::fs::read(std::env::var(
        "CLOUD_TEST_NEXTCLOUD_CREDENTIAL",
    )?)?)?;
    let port = std::env::var("CLOUD_TEST_NEXTCLOUD_PORT")?.parse()?;
    let adapter = NextcloudAdapter::connect(
        InstalledTarget::fixture(SourceKind::Nextcloud, port),
        credential["login"].as_str().context("login")?,
        credential["password"].as_str().context("password")?,
    )
    .await?;
    let name = format!("archy-{}.txt", uuid::Uuid::new_v4());
    let bytes = b"Cloud adapter upload verification";
    adapter
        .upload(&[], &name, fixture_file(bytes).await?, bytes.len() as u64)
        .await?;
    assert!(adapter
        .upload(&[], &name, fixture_file(b"replacement").await?, 11)
        .await
        .is_err());
    let page = adapter.list(&[], 1, None).await?;
    let item = page
        .items
        .iter()
        .find(|item| item.name == name)
        .context("uploaded item missing")?;
    assert!(item.deletable);
    let request = descriptor(item);
    let mut stale = request.clone();
    stale.revision = "\"stale\"".into();
    assert!(adapter.delete(&stale).await.is_err());
    let (_, response) = adapter
        .open_stream(&request, &hyper::HeaderMap::new())
        .await?;
    assert_eq!(
        hyper::body::to_bytes(response.into_body()).await?.as_ref(),
        bytes
    );
    adapter.delete(&request).await?;
    assert!(!adapter
        .list(&[], 1, None)
        .await?
        .items
        .iter()
        .any(|item| item.name == name));
    Ok(())
}
#[tokio::test]
#[ignore = "requires disposable Immich and CLOUD_TEST_IMMICH_CREDENTIAL"]
async fn immich_upload_read_and_trash() -> Result<()> {
    let credential: serde_json::Value = serde_json::from_slice(&std::fs::read(std::env::var(
        "CLOUD_TEST_IMMICH_CREDENTIAL",
    )?)?)?;
    let port = std::env::var("CLOUD_TEST_IMMICH_PORT")?.parse()?;
    let adapter = ImmichAdapter::connect(
        InstalledTarget::fixture(SourceKind::Immich, port),
        credential["key"].as_str().context("key")?,
    )
    .await?;
    let name = format!("archy-{}.png", uuid::Uuid::new_v4());
    let bytes = std::fs::read(std::env::var("CLOUD_TEST_IMAGE")?)?;
    adapter
        .upload(&[], &name, fixture_file(&bytes).await?, bytes.len() as u64)
        .await?;
    let page = adapter.list(1).await?;
    assert!(page.upload);
    let item = page
        .items
        .iter()
        .find(|item| item.name == name)
        .context("uploaded asset missing")?;
    assert!(item.deletable);
    let request = descriptor(item);
    let mut stale = request.clone();
    stale.revision = "stale".into();
    assert!(adapter.delete(&stale).await.is_err());
    let (_, response) = adapter
        .open_stream(&request, &hyper::HeaderMap::new())
        .await?;
    assert_eq!(
        hyper::body::to_bytes(response.into_body()).await?.as_ref(),
        bytes.as_slice()
    );
    adapter.delete(&request).await?;
    assert!(!adapter
        .list(1)
        .await?
        .items
        .iter()
        .any(|item| item.upstream_id == request.upstream_id));
    Ok(())
}
