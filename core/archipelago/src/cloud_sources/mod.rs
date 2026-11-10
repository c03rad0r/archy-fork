//! Account-scoped Cloud adapters. No File Browser dependency.
//! Connections must be resolved from an installed runtime by the authenticated
//! caller; neither an arbitrary upstream URL nor a filesystem path is accepted.
pub(crate) mod automatic;
pub(crate) mod handles;
mod immich;
#[cfg(test)]
mod mutation_tests;
pub(crate) mod mutations;
mod nextcloud;
pub(crate) mod origin;
mod store;
mod stream;
mod target;
#[cfg(test)]
pub(crate) mod upstream_tests;

pub(crate) use immich::ImmichAdapter;
pub(crate) use nextcloud::NextcloudAdapter;
use serde::{Deserialize, Serialize};
pub(crate) use target::InstalledTarget;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SourceKind {
    Immich,
    Nextcloud,
}
impl SourceKind {
    pub fn app_id(self) -> &'static str {
        match self {
            Self::Immich => "immich",
            Self::Nextcloud => "nextcloud",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SourceIdentity {
    pub connection_id: String,
    pub kind: SourceKind,
    pub installation: String,
    pub account_id: String,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PreviewKind {
    Image,
    Video,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct SourceItem {
    pub source: SourceIdentity,
    pub upstream_id: String,
    pub locator: Option<Vec<String>>,
    pub name: String,
    pub mime_type: Option<String>,
    /// Derived preview kind may differ from the original file MIME.
    pub preview_kind: Option<PreviewKind>,
    pub size: Option<u64>,
    pub revision: String,
    pub directory: bool,
    pub preview: bool,
    pub download: bool,
    #[serde(default)]
    pub deletable: bool,
}
#[derive(Clone, Debug, Serialize)]
pub(crate) struct SourceAlbum {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct SourcePage {
    pub items: Vec<SourceItem>,
    pub upload: bool,
    pub next_page: Option<u32>,
    /// Nextcloud full-listing fingerprint; required for subsequent pages.
    pub listing_revision: Option<String>,
    /// Authorized Immich albums; None when the key cannot read albums.
    pub albums: Option<Vec<SourceAlbum>>,
}

use anyhow::{Context, Result};
use std::path::Path;
pub(crate) use store::SourceCredential;

static CONNECTION_MUTATION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Only authenticated owner-facing RPC may invoke these operations. There is no
/// background export/index/share operation for external account content.
pub(crate) async fn connect(
    data_dir: &Path,
    orchestrator: &dyn crate::container::ContainerOrchestrator,
    credential: SourceCredential,
) -> Result<SourceIdentity> {
    let _mutation = CONNECTION_MUTATION
        .try_lock()
        .context("Another Cloud connection change is in progress")?;
    let kind = match &credential {
        SourceCredential::Immich { .. } => SourceKind::Immich,
        SourceCredential::Nextcloud { .. } => SourceKind::Nextcloud,
    };
    let existing_connections = store::connection_ids(data_dir).await?;
    let target = InstalledTarget::resolve(kind, orchestrator).await?;
    let mut identity = match &credential {
        SourceCredential::Immich { key } => ImmichAdapter::connect(target, key)
            .await?
            .identity()
            .clone(),
        SourceCredential::Nextcloud { login, password } => {
            NextcloudAdapter::connect(target, login, password)
                .await?
                .identity()
                .clone()
        }
    };
    // Repeating setup after a lost reply reconnects the same verified account
    // instead of multiplying identical libraries. Never merge by display name.
    for connection in &existing_connections {
        if let Ok(existing) = store::load_connection(data_dir, connection).await {
            if existing.identity.kind == identity.kind
                && existing.identity.account_id == identity.account_id
                && existing.identity.installation == identity.installation
            {
                identity.connection_id = existing.identity.connection_id;
                break;
            }
        }
    }
    anyhow::ensure!(
        existing_connections.len() < 64 || existing_connections.contains(&identity.connection_id),
        "Cloud source limit exceeded"
    );
    store::save(
        data_dir,
        &store::ConnectionRecord::new(identity.clone(), credential),
    )
    .await?;
    Ok(identity)
}
#[derive(Serialize)]
pub(crate) struct ConfiguredSource {
    connection_id: String,
    identity: Option<SourceIdentity>,
    error: Option<&'static str>,
}
pub(crate) async fn configured(data_dir: &Path) -> Result<Vec<ConfiguredSource>> {
    let mut output = Vec::new();
    for connection_id in store::connection_ids(data_dir).await? {
        let (identity, error) = match store::load_connection(data_dir, &connection_id).await {
            Ok(record) => (Some(record.identity), None),
            Err(_) => (
                None,
                Some("Saved connection unavailable; reconnect or remove this source"),
            ),
        };
        output.push(ConfiguredSource {
            connection_id,
            identity,
            error,
        });
    }
    Ok(output)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BrowseRequest {
    pub connection_id: String,
    pub page: Option<u32>,
    pub folder: Option<Vec<String>>,
    pub listing_revision: Option<String>,
    pub album_id: Option<String>,
}
pub(crate) async fn browse(
    data_dir: &Path,
    orchestrator: &dyn crate::container::ContainerOrchestrator,
    request: BrowseRequest,
) -> Result<SourcePage> {
    let record = store::load_connection(data_dir, &request.connection_id).await?;
    let target = InstalledTarget::resolve(record.identity.kind, orchestrator).await?;
    match &record.credential {
        SourceCredential::Immich { key } => {
            anyhow::ensure!(
                request.folder.as_ref().is_none_or(Vec::is_empty),
                "Immich folder navigation is unsupported"
            );
            ImmichAdapter::new(target, record.identity, key)?
                .list_album(request.page.unwrap_or(1), request.album_id.as_deref())
                .await
        }
        SourceCredential::Nextcloud { login, password } => {
            anyhow::ensure!(
                request.album_id.is_none(),
                "Album selection is only supported for Immich"
            );
            NextcloudAdapter::new(target, record.identity, login, password)?
                .list(
                    &request.folder.unwrap_or_default(),
                    request.page.unwrap_or(1),
                    request.listing_revision.as_deref(),
                )
                .await
        }
    }
    .context("Cloud source is unavailable")
}
pub(crate) async fn disconnect(data_dir: &Path, connection: &str) -> Result<()> {
    // Remove this node's saved connection only. No upstream account/password,
    // source file, installed app or other connection is modified.
    let _mutation = CONNECTION_MUTATION
        .try_lock()
        .context("Another Cloud connection change is in progress")?;
    if let Ok(record) = store::load_connection(data_dir, connection).await {
        store::set_automatic_disabled(data_dir, record.identity.kind, true).await?;
    }
    store::remove(data_dir, connection).await
}

pub(crate) use stream::RangeNotSatisfiable;
pub(crate) async fn prepare_stream(
    data_dir: &Path,
    session: &str,
    request: handles::StreamRequest,
) -> Result<String> {
    // Validate the saved record before issuing any handle; each actual byte
    // request loads it again and rechecks the upstream account and permissions.
    store::load_connection(data_dir, &request.connection_id).await?;
    handles::create(data_dir, session, request).await
}
pub(crate) async fn open_stream(
    data_dir: &Path,
    orchestrator: &dyn crate::container::ContainerOrchestrator,
    session: &str,
    handle: &str,
    headers: &hyper::HeaderMap,
) -> Result<hyper::Response<hyper::Body>> {
    let request = handles::lookup(data_dir, session, handle).await?;
    let record = store::load_connection(data_dir, &request.connection_id).await?;
    let target = InstalledTarget::resolve(record.identity.kind, orchestrator).await?;
    let (representation, response) = match &record.credential {
        SourceCredential::Immich { key } => {
            ImmichAdapter::new(target, record.identity, key)?
                .open_stream(&request, headers)
                .await?
        }
        SourceCredential::Nextcloud { login, password } => {
            NextcloudAdapter::new(target, record.identity, login, password)?
                .open_stream(&request, headers)
                .await?
        }
    };
    // Pin the first representation before releasing any bytes. Concurrent seek
    // requests cannot join different upstream validators under the same handle.
    handles::bind_representation(data_dir, session, handle, &representation).await?;
    Ok(response)
}
