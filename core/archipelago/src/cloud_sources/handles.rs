//! Short-lived opaque byte handles are bound to the node data root and owner
//! session. They contain no credentials and cannot grant public/peer access.
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::Path,
    sync::OnceLock,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StreamRequest {
    pub connection_id: String,
    pub upstream_id: String,
    pub revision: String,
    pub locator: Option<Vec<String>>,
    #[serde(default)]
    pub download: bool,
}
impl StreamRequest {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            uuid::Uuid::parse_str(&self.connection_id).is_ok(),
            "Invalid Cloud connection"
        );
        ensure!(
            !self.upstream_id.is_empty()
                && self.upstream_id.len() <= 128
                && !self.upstream_id.chars().any(char::is_control),
            "Invalid source item"
        );
        ensure!(
            !self.revision.is_empty() && self.revision.len() <= 1024,
            "Invalid source revision"
        );
        if let Some(path) = &self.locator {
            ensure!(
                path.len() <= 64 && path.iter().map(String::len).sum::<usize>() <= 4096,
                "Source path exceeds limit"
            );
            for part in path {
                ensure!(
                    !part.is_empty()
                        && part != "."
                        && part != ".."
                        && !part
                            .chars()
                            .any(|c| c.is_control() || c == '/' || c == '\\'),
                    "Invalid source path"
                );
            }
        }
        Ok(())
    }
}
struct Handle {
    representation: Option<super::stream::Representation>,
    scope: [u8; 32],
    expires: Instant,
    request: StreamRequest,
}
static HANDLES: OnceLock<Mutex<HashMap<String, Handle>>> = OnceLock::new();
fn scope(data_dir: &Path, session: &str) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"cloud-owner-stream-handle-v1\0");
    hash.update(data_dir.as_os_str().as_encoded_bytes());
    hash.update([0]);
    hash.update(session.as_bytes());
    hash.finalize().into()
}
pub(crate) async fn create(
    data_dir: &Path,
    session: &str,
    request: StreamRequest,
) -> Result<String> {
    request.validate()?;
    ensure!(!session.is_empty(), "Owner session required");
    let mut handles = HANDLES.get_or_init(Default::default).lock().await;
    let now = Instant::now();
    handles.retain(|_, handle| handle.expires > now);
    ensure!(
        handles.len() < 128,
        "Too many active Cloud streams; close previews or retry after existing streams expire (up to one hour)"
    );
    let id = uuid::Uuid::new_v4().to_string();
    handles.insert(
        id.clone(),
        Handle {
            representation: None,
            scope: scope(data_dir, session),
            expires: now + Duration::from_secs(3600),
            request,
        },
    );
    Ok(id)
}
pub(crate) async fn lookup(data_dir: &Path, session: &str, id: &str) -> Result<StreamRequest> {
    ensure!(
        uuid::Uuid::parse_str(id).is_ok(),
        "Invalid source stream handle"
    );
    let mut handles = HANDLES.get_or_init(Default::default).lock().await;
    let now = Instant::now();
    handles.retain(|_, handle| handle.expires > now);
    let handle = handles
        .get(id)
        .context("Cloud preview expired; open it again")?;
    ensure!(
        handle.scope == scope(data_dir, session),
        "Cloud preview belongs to another owner session"
    );
    Ok(handle.request.clone())
}

pub(super) async fn bind_representation(
    data_dir: &Path,
    session: &str,
    id: &str,
    representation: &super::stream::Representation,
) -> Result<()> {
    let mut handles = HANDLES.get_or_init(Default::default).lock().await;
    let handle = handles
        .get_mut(id)
        .context("Cloud preview expired; open it again")?;
    ensure!(
        handle.expires > Instant::now() && handle.scope == scope(data_dir, session),
        "Cloud preview expired or session changed"
    );
    if let Some(expected) = &handle.representation {
        ensure!(
            expected == representation,
            "Source representation changed; open it again"
        );
    } else {
        handle.representation = Some(representation.clone());
    }
    Ok(())
}

pub(crate) async fn release(data_dir: &Path, session: &str, id: &str) -> Result<()> {
    let mut handles = HANDLES.get_or_init(Default::default).lock().await;
    if let Some(handle) = handles.get(id) {
        ensure!(
            handle.scope == scope(data_dir, session),
            "Cloud preview belongs to another owner session"
        );
        handles.remove(id);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn stream_handle_never_grants_another_session_or_node_access() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let request = StreamRequest {
            connection_id: uuid::Uuid::new_v4().to_string(),
            upstream_id: "42".into(),
            revision: "revision".into(),
            locator: Some(vec!["same-name.txt".into()]),
            download: true,
        };
        let id = create(root.path(), "synthetic-session-a", request)
            .await
            .unwrap();
        assert_eq!(
            lookup(root.path(), "synthetic-session-a", &id)
                .await
                .unwrap()
                .upstream_id,
            "42"
        );
        assert!(lookup(root.path(), "synthetic-session-b", &id)
            .await
            .is_err());
        assert!(lookup(other.path(), "synthetic-session-a", &id)
            .await
            .is_err());
        assert!(release(root.path(), "synthetic-session-b", &id)
            .await
            .is_err());
        assert!(lookup(root.path(), "synthetic-session-a", &id)
            .await
            .is_ok());
        release(root.path(), "synthetic-session-a", &id)
            .await
            .unwrap();
        assert!(lookup(root.path(), "synthetic-session-a", &id)
            .await
            .is_err());
    }
    #[tokio::test]
    async fn expired_cloud_handle_refuses_lookup_and_late_representation_binding() {
        let root = tempfile::tempdir().unwrap();
        let request = StreamRequest {
            connection_id: uuid::Uuid::new_v4().to_string(),
            upstream_id: "42".into(),
            revision: "revision".into(),
            locator: None,
            download: false,
        };
        let id = create(root.path(), "expiry-session", request)
            .await
            .unwrap();
        {
            let mut handles = HANDLES.get().unwrap().lock().await;
            handles.get_mut(&id).unwrap().expires = Instant::now() - Duration::from_secs(1);
        }
        let representation = super::super::stream::Representation {
            length: 8,
            etag: "\"original\"".parse().unwrap(),
            modified: None,
        };
        assert!(
            bind_representation(root.path(), "expiry-session", &id, &representation)
                .await
                .is_err()
        );
        assert!(lookup(root.path(), "expiry-session", &id).await.is_err());
        release(root.path(), "expiry-session", &id).await.unwrap();
    }
    #[tokio::test]
    async fn source_seeks_cannot_replace_the_first_validated_representation() {
        let root = tempfile::tempdir().unwrap();
        let id = create(
            root.path(),
            "synthetic-range-session",
            StreamRequest {
                connection_id: uuid::Uuid::new_v4().to_string(),
                upstream_id: "42".into(),
                revision: "listed-revision".into(),
                locator: Some(vec!["file.txt".into()]),
                download: false,
            },
        )
        .await
        .unwrap();
        let original = super::super::stream::Representation {
            length: 8,
            etag: "\"original\"".parse().unwrap(),
            modified: None,
        };
        bind_representation(root.path(), "synthetic-range-session", &id, &original)
            .await
            .unwrap();
        let mut changed = original.clone();
        changed.length = 9;
        assert!(
            bind_representation(root.path(), "synthetic-range-session", &id, &changed)
                .await
                .is_err()
        );
        changed = original.clone();
        changed.etag = "\"changed\"".parse().unwrap();
        assert!(
            bind_representation(root.path(), "synthetic-range-session", &id, &changed)
                .await
                .is_err()
        );
        assert!(
            bind_representation(root.path(), "other-session", &id, &original)
                .await
                .is_err()
        );
        bind_representation(root.path(), "synthetic-range-session", &id, &original)
            .await
            .unwrap();
        release(root.path(), "synthetic-range-session", &id)
            .await
            .unwrap();
    }
}
