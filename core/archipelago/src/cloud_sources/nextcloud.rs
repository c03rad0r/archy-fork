//! Namespace-aware parsing of account-root WebDAV listings. External entities,
//! failed property sets, remote hrefs and sibling-account paths are not data.
use anyhow::{bail, ensure, Context, Result};
use quick_xml::{events::Event, name::ResolveResult, reader::NsReader};
use std::collections::HashMap;

use super::{InstalledTarget, SourceIdentity, SourceItem, SourceKind, SourcePage};
use base64::Engine;
use reqwest::{header::HeaderValue, Method};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::time::Duration;

const LISTING_BYTES: usize = 16 * 1024 * 1024;
const LISTING_ITEMS: usize = 10_000;
const PAGE_ITEMS: usize = 250;

pub(crate) struct NextcloudAdapter {
    target: InstalledTarget,
    identity: SourceIdentity,
    authorization: HeaderValue,
    client: reqwest::Client,
}
impl NextcloudAdapter {
    pub fn new(
        target: InstalledTarget,
        identity: SourceIdentity,
        login: &str,
        password: &str,
    ) -> Result<Self> {
        ensure!(
            target.kind == SourceKind::Nextcloud && identity.kind == SourceKind::Nextcloud,
            "Cloud source type mismatch"
        );
        ensure!(
            target.installation == identity.installation,
            "Cloud source installation changed; reconnect this account"
        );
        ensure!(
            uuid::Uuid::parse_str(&identity.connection_id).is_ok(),
            "Invalid source connection identity"
        );
        validate_segment(&identity.account_id)?;
        ensure!(
            !login.is_empty()
                && login.len() <= 1024
                && !login.contains(':')
                && !login.chars().any(char::is_control),
            "Invalid Nextcloud login"
        );
        ensure!(
            !password.is_empty() && password.len() <= 4096,
            "Invalid Nextcloud app password"
        );
        let encoded =
            base64::engine::general_purpose::STANDARD.encode(format!("{login}:{password}"));
        let mut authorization = HeaderValue::from_str(&format!("Basic {encoded}"))?;
        authorization.set_sensitive(true);
        Ok(Self {
            target,
            identity,
            authorization,
            client: InstalledTarget::client()?,
        })
    }
    pub fn identity(&self) -> &SourceIdentity {
        &self.identity
    }
    pub async fn connect(target: InstalledTarget, login: &str, password: &str) -> Result<Self> {
        tokio::time::timeout(Duration::from_secs(30), async {
            let identity = SourceIdentity {
                connection_id: uuid::Uuid::new_v4().to_string(),
                kind: SourceKind::Nextcloud,
                installation: target.installation.clone(),
                account_id: "unverified".into(),
            };
            let mut adapter = Self::new(target, identity, login, password)?;
            adapter.identity.account_id = adapter.current_account().await?;
            Ok(adapter)
        })
        .await
        .context("Nextcloud account verification timed out")?
    }
    async fn response_bytes(
        &self,
        request: reqwest::RequestBuilder,
        expected: u16,
    ) -> Result<Vec<u8>> {
        self.response_bytes_limit(request, expected, 4 * 1024 * 1024)
            .await
    }
    async fn response_bytes_limit(
        &self,
        request: reqwest::RequestBuilder,
        expected: u16,
        limit: usize,
    ) -> Result<Vec<u8>> {
        let mut response = request
            .header("authorization", self.authorization.clone())
            .send()
            .await
            .context("Nextcloud request failed")?;
        ensure!(
            response.status().as_u16() == expected,
            "Nextcloud refused request (HTTP {})",
            response.status().as_u16()
        );
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                bytes.len() + chunk.len() <= limit,
                "Nextcloud response exceeds listing limit"
            );
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
    async fn verified_file(&self, request: &super::handles::StreamRequest) -> Result<reqwest::Url> {
        let locator = request
            .locator
            .as_ref()
            .context("Nextcloud item path unavailable")?;
        ensure!(
            !locator.is_empty()
                && locator.len() <= 64
                && locator.iter().map(String::len).sum::<usize>() <= 4096,
            "Invalid Nextcloud item path"
        );
        for segment in locator {
            validate_segment(segment)?;
        }
        let mut path = vec![
            "remote.php",
            "dav",
            "files",
            self.identity.account_id.as_str(),
        ];
        path.extend(locator.iter().map(String::as_str));
        let url = self.target.url(&path)?;
        let response = self.client.request(Method::from_bytes(b"PROPFIND")?, url.clone()).header("Depth", "0")
            .header("Content-Type", "application/xml; charset=utf-8")
            .body(r#"<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:prop><oc:fileid/><oc:permissions/><d:getetag/><d:resourcetype/></d:prop></d:propfind>"#);
        let bytes = self.response_bytes(response, 207).await?;
        let rows = parse_multistatus(std::str::from_utf8(&bytes)?)?;
        ensure!(rows.len() == 1, "Nextcloud item metadata is ambiguous");
        let row = &rows[0];
        ensure!(
            account_relative_href(&row.href, &url, &self.identity.account_id)? == *locator,
            "Nextcloud item path changed"
        );
        ensure!(
            !row.directory
                && row.properties.get(&(OC.into(), "fileid".into())) == Some(&request.upstream_id),
            "Nextcloud item identity changed"
        );
        ensure!(
            row.properties.get(&(DAV.into(), "getetag".into())) == Some(&request.revision),
            "Nextcloud item revision changed"
        );
        ensure!(
            row.properties
                .get(&(OC.into(), "permissions".into()))
                .is_some_and(|value| value.contains('G')),
            "Nextcloud item is no longer readable"
        );
        Ok(url)
    }
    pub(super) async fn delete(&self, request: &super::handles::StreamRequest) -> Result<()> {
        ensure!(
            self.current_account().await? == self.identity.account_id,
            "Nextcloud account changed"
        );
        let url = self.verified_file(request).await?;
        // Strong entity precondition prevents deleting a replacement at this path.
        ensure!(
            request.revision.starts_with('"') && request.revision.ends_with('"'),
            "File revision unavailable"
        );
        self.response_bytes(
            self.client
                .delete(url)
                .header("If-Match", &request.revision),
            204,
        )
        .await?;
        Ok(())
    }
    pub(super) async fn upload(
        &self,
        folder: &[String],
        name: &str,
        file: tokio::fs::File,
        length: u64,
    ) -> Result<()> {
        ensure!(
            self.current_account().await? == self.identity.account_id,
            "Nextcloud account changed"
        );
        ensure!(
            folder.len() <= 63 && folder.iter().map(String::len).sum::<usize>() <= 4096,
            "Invalid upload folder"
        );
        validate_segment(name)?;
        for segment in folder {
            validate_segment(segment)?;
        }
        let mut path = vec![
            "remote.php",
            "dav",
            "files",
            self.identity.account_id.as_str(),
        ];
        path.extend(folder.iter().map(String::as_str));
        path.push(name);
        let response = InstalledTarget::stream_client()?
            .put(self.target.url(&path)?)
            .header("authorization", self.authorization.clone())
            .header("If-None-Match", "*")
            .header("Content-Length", length)
            .header("Content-Type", "application/octet-stream")
            .body(reqwest::Body::wrap_stream(
                tokio_util::io::ReaderStream::new(file),
            ))
            .send()
            .await?;
        ensure!(
            response.status().as_u16() == 201,
            "Upload refused; check folder permissions or choose a new filename (HTTP {})",
            response.status().as_u16()
        );
        Ok(())
    }
    pub(super) async fn open_stream(
        &self,
        request: &super::handles::StreamRequest,
        headers: &hyper::HeaderMap,
    ) -> Result<(super::stream::Representation, hyper::Response<hyper::Body>)> {
        tokio::time::timeout(Duration::from_secs(30), async {
            ensure!(
                self.current_account().await? == self.identity.account_id,
                "Nextcloud account changed"
            );
            let url = self.verified_file(request).await?;
            let client = InstalledTarget::stream_client()?;
            let head = client
                .head(url.clone())
                .header("authorization", self.authorization.clone())
                .header("Accept-Encoding", "identity")
                .send()
                .await?;
            let representation = super::stream::Representation::from_head(&head)?;
            ensure!(
                representation.etag.to_str()? == request.revision,
                "Nextcloud byte revision differs from metadata"
            );
            let range = super::stream::selected_range(headers, representation.length)?;
            let upstream = representation
                .request(
                    client
                        .get(url)
                        .header("authorization", self.authorization.clone())
                        .header("Accept-Encoding", "identity"),
                    range,
                )?
                .send()
                .await?;
            let mime = upstream
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_owned();
            if !request.download {
                ensure!(
                    super::stream::inline_mime(&mime),
                    "Preview is unavailable for this file type; download it instead"
                );
            }
            self.verified_file(request).await?;
            let filename = request
                .locator
                .as_ref()
                .and_then(|path| path.last())
                .context("Nextcloud filename unavailable")?;
            let response = super::stream::response(
                upstream,
                representation.clone(),
                range,
                &mime,
                filename,
                request.download,
            )?;
            Ok((representation, response))
        })
        .await
        .context("Nextcloud stream preparation timed out")?
    }
    async fn current_account(&self) -> Result<String> {
        let status: Value = serde_json::from_slice(
            &self
                .response_bytes(self.client.get(self.target.url(&["status.php"])?), 200)
                .await?,
        )?;
        ensure!(
            status.get("installed").and_then(Value::as_bool) == Some(true)
                && status.get("maintenance").and_then(Value::as_bool) == Some(false)
                && status
                    .get("version")
                    .and_then(Value::as_str)
                    .is_some_and(|v| v.starts_with("29.")),
            "Nextcloud 29 is not ready or its API version is unsupported"
        );
        let mut url = self.target.url(&["ocs", "v2.php", "cloud", "user"])?;
        url.query_pairs_mut().append_pair("format", "json");
        let user: Value = serde_json::from_slice(
            &self
                .response_bytes(
                    self.client
                        .get(url)
                        .header("OCS-APIRequest", "true")
                        .header("Accept", "application/json"),
                    200,
                )
                .await?,
        )?;
        ensure!(
            user.pointer("/ocs/meta/status").and_then(Value::as_str) == Some("ok"),
            "Nextcloud account authorization failed"
        );
        let id = user
            .pointer("/ocs/data/id")
            .and_then(Value::as_str)
            .context("Nextcloud account identity unavailable")?;
        validate_segment(id)?;
        Ok(id.into())
    }
    pub async fn list(
        &self,
        folder: &[String],
        page: u32,
        expected_revision: Option<&str>,
    ) -> Result<SourcePage> {
        validate_page_request(page, expected_revision)?;
        tokio::time::timeout(
            Duration::from_secs(30),
            self.list_inner(folder, page, expected_revision),
        )
        .await
        .context("Nextcloud listing timed out")?
    }
    async fn list_inner(
        &self,
        folder: &[String],
        page: u32,
        expected_revision: Option<&str>,
    ) -> Result<SourcePage> {
        ensure!(
            folder.len() <= 64 && folder.iter().map(String::len).sum::<usize>() <= 4096,
            "Nextcloud folder path exceeds limit"
        );
        for part in folder {
            validate_segment(part)?;
        }
        ensure!(
            self.current_account().await? == self.identity.account_id,
            "Nextcloud account changed; reconnect this source"
        );
        let mut path = vec![
            "remote.php",
            "dav",
            "files",
            self.identity.account_id.as_str(),
        ];
        path.extend(folder.iter().map(String::as_str));
        let mut url = self.target.url(&path)?;
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("Invalid source path"))?
            .push("");
        let request = self.client.request(Method::from_bytes(b"PROPFIND")?, url.clone()).header("Depth", "1").header("Content-Type", "application/xml; charset=utf-8")
            .body(r#"<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:prop><oc:fileid/><oc:permissions/><d:getetag/><d:getcontenttype/><d:getcontentlength/><d:resourcetype/></d:prop></d:propfind>"#);
        let bytes = self
            .response_bytes_limit(request, 207, LISTING_BYTES)
            .await?;
        let rows = parse_multistatus(std::str::from_utf8(&bytes)?)?;
        let mut items = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for row in rows {
            let Some(relative) =
                validate_listing_href(&row.href, &url, &self.identity.account_id, folder)?
            else {
                continue;
            };
            let property = |ns: &str, key: &str| row.properties.get(&(ns.into(), key.into()));
            let id =
                property(OC, "fileid").context("Nextcloud stable file identity unavailable")?;
            ensure!(
                !id.is_empty() && id.len() <= 64 && id.bytes().all(|v| v.is_ascii_digit()),
                "Invalid Nextcloud file identity"
            );
            ensure!(seen.insert(id.clone()), "Duplicate Nextcloud file identity");
            let revision =
                property(DAV, "getetag").context("Nextcloud file revision unavailable")?;
            ensure!(
                !revision.is_empty() && revision.len() <= 1024,
                "Invalid Nextcloud file revision"
            );
            let readable = property(OC, "permissions").is_some_and(|v| v.contains('G'));
            if !readable {
                continue;
            }
            items.push(SourceItem {
                source: self.identity.clone(),
                upstream_id: id.clone(),
                locator: Some(relative.clone()),
                name: relative.last().unwrap().clone(),
                preview_kind: None,
                mime_type: property(DAV, "getcontenttype").cloned(),
                size: property(DAV, "getcontentlength")
                    .map(|v| v.parse::<u64>())
                    .transpose()?,
                revision: revision.clone(),
                directory: row.directory,
                preview: !row.directory
                    && property(DAV, "getcontenttype")
                        .is_some_and(|mime| super::stream::inline_mime(mime)),
                download: !row.directory,
                deletable: !row.directory
                    && property(OC, "permissions").is_some_and(|v| v.contains('D')),
            });
        }
        paginate_listing(&self.identity, folder, items, page, expected_revision)
    }
}
// Depth-1 DAV has no portable continuation protocol. Re-read the bounded full
// listing on each request; fingerprint it before slicing so concurrent changes
// never silently skip or duplicate files across pages. No credentials/cached data
// cross an account boundary and no partial success escapes a parsing/size error.
fn validate_page_request(page: u32, expected_revision: Option<&str>) -> Result<()> {
    ensure!(
        (1..=(LISTING_ITEMS / PAGE_ITEMS) as u32).contains(&page),
        "Invalid Nextcloud page"
    );
    ensure!(
        page == 1 || expected_revision.is_some(),
        "Refresh this folder before requesting another page"
    );
    if let Some(revision) = expected_revision {
        ensure!(
            revision.len() == 64
                && revision
                    .bytes()
                    .all(|v| v.is_ascii_digit() || (b'a'..=b'f').contains(&v)),
            "Invalid Nextcloud listing revision"
        );
    }
    Ok(())
}
fn paginate_listing(
    identity: &SourceIdentity,
    folder: &[String],
    mut items: Vec<SourceItem>,
    page: u32,
    expected_revision: Option<&str>,
) -> Result<SourcePage> {
    validate_page_request(page, expected_revision)?;
    ensure!(
        items.len() <= LISTING_ITEMS,
        "Nextcloud folder exceeds bounded listing size"
    );
    // Stable identity ordering survives upstream response order changes.
    items.sort_by(|a, b| a.upstream_id.cmp(&b.upstream_id));
    let revision = hex::encode(Sha256::digest(serde_json::to_vec(&(
        identity, folder, &items,
    ))?));
    if let Some(expected) = expected_revision {
        ensure!(
            expected == revision,
            "This folder changed; refresh it before continuing"
        );
    }
    let offset = (page as usize - 1) * PAGE_ITEMS;
    ensure!(
        page == 1 || offset < items.len(),
        "Nextcloud page is no longer available; refresh this folder"
    );
    let next_page = (offset + PAGE_ITEMS < items.len()).then_some(page + 1);
    let items = items.into_iter().skip(offset).take(PAGE_ITEMS).collect();
    Ok(SourcePage {
        upload: true,
        items,
        next_page,
        listing_revision: Some(revision),
        albums: None,
    })
}

fn validate_segment(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value.len() <= 1024
            && value != "."
            && value != ".."
            && !value
                .chars()
                .any(|c| c.is_control() || c == '/' || c == '\\'),
        "Invalid Nextcloud account or path component"
    );
    Ok(())
}

const DAV: &str = "DAV:";
const OC: &str = "http://owncloud.org/ns";
#[derive(Default, Debug)]
pub(super) struct DavEntry {
    pub href: String,
    pub properties: HashMap<(String, String), String>,
    pub directory: bool,
    href_seen: bool,
}

pub(super) fn parse_multistatus(xml: &str) -> Result<Vec<DavEntry>> {
    ensure!(
        xml.len() <= LISTING_BYTES,
        "Nextcloud listing exceeds bounded response size"
    );
    let mut reader = NsReader::from_str(xml);
    reader.config_mut().expand_empty_elements = true;
    let mut stack: Vec<(String, String)> = Vec::new();
    let mut result = Vec::new();
    let mut current: Option<DavEntry> = None;
    let mut properties = HashMap::new();
    let mut status = String::new();
    let mut collection = false;
    let mut root_seen = false;
    loop {
        let (namespace, event) = reader.read_resolved_event()?;
        let ns = match namespace {
            ResolveResult::Bound(ns) => std::str::from_utf8(ns.as_ref())?.to_owned(),
            ResolveResult::Unbound => String::new(),
            ResolveResult::Unknown(_) => bail!("Unbound namespace in Nextcloud response"),
        };
        match event {
            Event::Start(start) => {
                let name = (
                    ns,
                    std::str::from_utf8(start.local_name().as_ref())?.to_owned(),
                );
                if stack.is_empty() {
                    ensure!(
                        !root_seen && name == (DAV.into(), "multistatus".into()),
                        "Invalid Nextcloud listing root"
                    );
                    root_seen = true
                }
                ensure!(stack.len() < 32, "Nextcloud XML exceeds nesting limit");
                if name == (DAV.into(), "response".into()) {
                    ensure!(
                        stack.len() == 1 && current.is_none(),
                        "Invalid nested WebDAV response"
                    );
                    current = Some(DavEntry::default());
                }
                if name == (DAV.into(), "href".into())
                    && stack.last() == Some(&(DAV.into(), "response".into()))
                {
                    let row = current.as_mut().context("WebDAV href without response")?;
                    ensure!(!row.href_seen, "Duplicate WebDAV href");
                    row.href_seen = true;
                }
                if name == (DAV.into(), "propstat".into()) {
                    ensure!(
                        stack.last() == Some(&(DAV.into(), "response".into())),
                        "Invalid WebDAV property status"
                    );
                    properties.clear();
                    status.clear();
                    collection = false;
                }
                if name == (DAV.into(), "collection".into())
                    && stack.last() == Some(&(DAV.into(), "resourcetype".into()))
                {
                    collection = true;
                }
                stack.push(name);
            }
            Event::Text(text) => append_text(
                &stack,
                // quick-xml 0.39's xml_content() was an XML 1.1 alias.
                // Keep its normalization when using the explicit 0.41 API.
                &text.xml11_content()?,
                &mut current,
                &mut properties,
                &mut status,
            )?,
            Event::CData(text) => append_text(
                &stack,
                &text.decode()?,
                &mut current,
                &mut properties,
                &mut status,
            )?,
            Event::GeneralRef(entity) => {
                let text = if let Some(character) = entity.resolve_char_ref()? {
                    character.to_string()
                } else {
                    let name: &[u8] = entity.as_ref();
                    match name {
                        b"amp" => "&",
                        b"lt" => "<",
                        b"gt" => ">",
                        b"quot" => "\"",
                        b"apos" => "'",
                        _ => bail!("External or unknown XML entity is not allowed"),
                    }
                    .into()
                };
                append_text(&stack, &text, &mut current, &mut properties, &mut status)?;
            }
            Event::End(_) => {
                let name = stack.pop().context("Unexpected WebDAV XML close")?;
                if name == (DAV.into(), "propstat".into())
                    && status.split_whitespace().nth(1) == Some("200")
                {
                    let row = current
                        .as_mut()
                        .context("WebDAV properties without response")?;
                    for (key, value) in properties.drain() {
                        ensure!(
                            !row.properties.contains_key(&key),
                            "Duplicate WebDAV property"
                        );
                        row.properties.insert(key, value);
                    }
                    row.directory |= collection;
                }
                if name == (DAV.into(), "response".into()) {
                    ensure!(
                        result.len() < LISTING_ITEMS + 1,
                        "Nextcloud folder exceeds bounded listing size"
                    );
                    result.push(current.take().context("Missing WebDAV response")?);
                }
            }
            Event::DocType(_) => bail!("DTD is not allowed in Nextcloud response"),
            Event::Eof => break,
            Event::Decl(_) | Event::Comment(_) | Event::PI(_) => {}
            Event::Empty(_) => unreachable!("reader expands empty elements"),
        }
    }
    ensure!(
        root_seen && stack.is_empty() && current.is_none(),
        "Incomplete Nextcloud listing"
    );
    Ok(result)
}
fn append_text(
    stack: &[(String, String)],
    text: &str,
    current: &mut Option<DavEntry>,
    properties: &mut HashMap<(String, String), String>,
    status: &mut String,
) -> Result<()> {
    let Some(last) = stack.last() else {
        ensure!(text.trim().is_empty(), "Text outside WebDAV root");
        return Ok(());
    };
    let parent = stack.get(stack.len().saturating_sub(2));
    if last == &(DAV.into(), "href".into()) && parent == Some(&(DAV.into(), "response".into())) {
        let href = &mut current
            .as_mut()
            .context("WebDAV href without response")?
            .href;
        ensure!(href.len() + text.len() <= 8192, "WebDAV href exceeds limit");
        href.push_str(text);
    } else if last == &(DAV.into(), "status".into())
        && parent == Some(&(DAV.into(), "propstat".into()))
    {
        status.push_str(text);
    } else if parent == Some(&(DAV.into(), "prop".into())) && matches!(last.0.as_str(), DAV | OC) {
        properties.entry(last.clone()).or_default().push_str(text);
    }
    Ok(())
}

/// Decode exactly once and keep every segment below the verified account root.
/// Validate before URL parsing, whose normalization would otherwise hide `..`.
fn account_relative_href(
    href: &str,
    requested: &reqwest::Url,
    account: &str,
) -> Result<Vec<String>> {
    ensure!(
        !href.is_empty() && href.len() <= 8192,
        "Invalid WebDAV href"
    );
    ensure!(
        !href.chars().any(|c| c.is_control() || c == '\\'),
        "Invalid WebDAV href characters"
    );
    let raw_path = if href.starts_with('/') {
        ensure!(
            !href.starts_with("//"),
            "Network-relative WebDAV href is forbidden"
        );
        href
    } else {
        let prefix = requested.origin().ascii_serialization();
        let tail = href
            .strip_prefix(&prefix)
            .context("WebDAV href origin mismatch")?;
        ensure!(tail.starts_with('/'), "Invalid absolute WebDAV href");
        tail
    };
    ensure!(!raw_path.contains(['?', '#']), "WebDAV href must be a path");
    let mut decoded = Vec::new();
    for segment in raw_path.trim_end_matches('/').split('/').skip(1) {
        ensure!(!segment.is_empty(), "Empty WebDAV path component");
        let bytes = segment.as_bytes();
        for (i, byte) in bytes.iter().enumerate() {
            if *byte == b'%' {
                ensure!(
                    bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
                        && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit),
                    "Malformed WebDAV path encoding"
                );
            }
        }
        let value = percent_encoding::percent_decode_str(segment)
            .decode_utf8()?
            .into_owned();
        ensure!(
            value != "."
                && value != ".."
                && !value
                    .chars()
                    .any(|c| c.is_control() || c == '/' || c == '\\'),
            "Unsafe WebDAV path component"
        );
        decoded.push(value);
    }
    ensure!(
        decoded.len() >= 4
            && decoded[0] == "remote.php"
            && decoded[1] == "dav"
            && decoded[2] == "files"
            && decoded[3] == account,
        "WebDAV href escapes the authorized account"
    );
    Ok(decoded.split_off(4))
}

/// Depth-one listing may contain the folder itself and its direct children only.
fn validate_listing_href(
    href: &str,
    requested: &reqwest::Url,
    account: &str,
    folder: &[String],
) -> Result<Option<Vec<String>>> {
    let path = account_relative_href(href, requested, account)?;
    ensure!(
        path.starts_with(folder),
        "WebDAV listing returned a sibling folder"
    );
    if path == folder {
        return Ok(None);
    }
    ensure!(
        path.len() == folder.len() + 1,
        "WebDAV listing exceeded requested depth"
    );
    Ok(Some(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn authenticated_listing_derives_uid_and_refuses_revoked_account() {
        use hyper::{
            service::{make_service_fn, service_fn},
            Body, Request, Response, Server,
        };
        use std::{
            convert::Infallible,
            sync::{
                atomic::{AtomicBool, AtomicUsize, Ordering},
                Arc,
            },
        };
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        let revoked = Arc::new(AtomicBool::new(false));
        let listings = Arc::new(AtomicUsize::new(0));
        let observed_revoked = revoked.clone();
        let observed_listings = listings.clone();
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        socket.set_nonblocking(true).unwrap();
        let port = socket.local_addr().unwrap().port();
        let service = make_service_fn(move |_| {
            let revoked = observed_revoked.clone();
            let listings = observed_listings.clone();
            async move {
                Ok::<_, Infallible>(service_fn(move |request: Request<Body>| {
                    let revoked = revoked.clone();
                    let listings = listings.clone();
                    async move {
                        let expected = format!(
                            "Basic {}",
                            base64::engine::general_purpose::STANDARD
                                .encode("login@example.test:synthetic-password")
                        );
                        if revoked.load(Ordering::SeqCst)
                            || request
                                .headers()
                                .get("authorization")
                                .and_then(|v| v.to_str().ok())
                                != Some(expected.as_str())
                        {
                            return Ok::<_, Infallible>(
                                Response::builder().status(401).body(Body::empty()).unwrap(),
                            );
                        }
                        let (status, body) = match request.uri().path() {
                            "/status.php" => (
                                200,
                                r#"{"installed":true,"maintenance":false,"version":"29.0.0.0"}"#,
                            ),
                            "/ocs/v2.php/cloud/user" => {
                                assert_eq!(request.headers()["OCS-APIRequest"], "true");
                                (
                                    200,
                                    r#"{"ocs":{"meta":{"status":"ok"},"data":{"id":"alice"}}}"#,
                                )
                            }
                            "/remote.php/dav/files/alice/" => {
                                assert_eq!(request.method().as_str(), "PROPFIND");
                                assert_eq!(request.headers()["Depth"], "1");
                                listings.fetch_add(1, Ordering::SeqCst);
                                (
                                    207,
                                    r#"<d:multistatus xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:response><d:href>/remote.php/dav/files/alice/a.txt</d:href><d:propstat><d:prop><oc:fileid>42</oc:fileid><oc:permissions>G</oc:permissions><d:getetag>&quot;revision&quot;</d:getetag><d:getcontenttype>text/plain</d:getcontenttype><d:getcontentlength>9</d:getcontentlength></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#,
                                )
                            }
                            "/remote.php/dav/files/alice/a.txt" => {
                                match request.method().as_str() {
                                    "PROPFIND" => {
                                        assert_eq!(request.headers()["Depth"], "0");
                                        (
                                            207,
                                            r#"<d:multistatus xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:response><d:href>/remote.php/dav/files/alice/a.txt</d:href><d:propstat><d:prop><oc:fileid>42</oc:fileid><oc:permissions>G</oc:permissions><d:getetag>&quot;revision&quot;</d:getetag><d:getcontenttype>text/plain</d:getcontenttype><d:getcontentlength>9</d:getcontentlength></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#,
                                        )
                                    }
                                    "HEAD" => {
                                        return Ok(Response::builder()
                                            .status(200)
                                            .header("etag", "\"revision\"")
                                            .header("content-length", "9")
                                            .body(Body::empty())
                                            .unwrap())
                                    }
                                    "GET" => {
                                        assert_eq!(request.headers()["if-match"], "\"revision\"");
                                        assert_eq!(request.headers()["range"], "bytes=2-5");
                                        return Ok(Response::builder()
                                            .status(206)
                                            .header("etag", "\"revision\"")
                                            .header("content-length", "4")
                                            .header("content-range", "bytes 2-5/9")
                                            .header("content-type", "text/plain")
                                            .body(Body::from("cdef"))
                                            .unwrap());
                                    }
                                    _ => panic!("Unexpected synthetic Nextcloud method"),
                                }
                            }
                            _ => panic!("Unexpected synthetic Nextcloud route"),
                        };
                        Ok(Response::builder()
                            .status(status)
                            .body(Body::from(body))
                            .unwrap())
                    }
                }))
            }
        });
        let task = tokio::spawn(async move {
            Server::from_tcp(socket)
                .unwrap()
                .serve(service)
                .await
                .unwrap()
        });
        let adapter = NextcloudAdapter::connect(
            InstalledTarget::fixture(SourceKind::Nextcloud, port),
            "login@example.test",
            "synthetic-password",
        )
        .await
        .unwrap();
        assert_eq!(adapter.identity().account_id, "alice");
        let page = adapter.list(&[], 1, None).await.unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].upstream_id, "42");
        assert_eq!(page.items[0].name, "a.txt");
        assert!(page.items[0].download);
        let request = super::super::handles::StreamRequest {
            connection_id: adapter.identity().connection_id.clone(),
            upstream_id: "42".into(),
            revision: page.items[0].revision.clone(),
            locator: Some(vec!["a.txt".into()]),
            download: true,
        };
        let mut headers = hyper::HeaderMap::new();
        headers.insert("range", "bytes=2-5".parse().unwrap());
        let (_, response) = adapter.open_stream(&request, &headers).await.unwrap();
        assert_eq!(response.status(), 206);
        assert_eq!(response.headers()["content-range"], "bytes 2-5/9");
        assert_eq!(
            &hyper::body::to_bytes(response.into_body()).await.unwrap()[..],
            b"cdef"
        );
        revoked.store(true, Ordering::SeqCst);
        assert!(adapter.open_stream(&request, &headers).await.is_err());
        assert!(adapter.list(&[], 1, None).await.is_err());
        assert_eq!(listings.load(Ordering::SeqCst), 1);
        task.abort();
    }
    fn many_items(count: usize) -> (SourceIdentity, Vec<SourceItem>) {
        let identity = SourceIdentity {
            connection_id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".into(),
            kind: SourceKind::Nextcloud,
            installation: "synthetic-install".into(),
            account_id: "alice".into(),
        };
        let items = (0..count)
            .map(|n| SourceItem {
                source: identity.clone(),
                upstream_id: format!("{n:06}"),
                locator: Some(vec![format!("file{n}.txt")]),
                name: format!("file{n}.txt"),
                preview_kind: None,
                mime_type: Some("text/plain".into()),
                size: Some(3),
                revision: "revision".into(),
                directory: false,
                preview: true,
                download: true,
                deletable: false,
            })
            .collect();
        (identity, items)
    }
    #[test]
    fn bounded_large_folder_pages_cover_each_item_once_despite_dav_order_changes() {
        let (identity, mut items) = many_items(1251);
        let first = paginate_listing(&identity, &[], items.clone(), 1, None).unwrap();
        assert_eq!(first.items.len(), PAGE_ITEMS);
        assert_eq!(first.next_page, Some(2));
        let revision = first.listing_revision.unwrap();
        let mut seen: Vec<_> = first.items.into_iter().map(|v| v.upstream_id).collect();
        for page in 2..=6 {
            items.reverse();
            let result =
                paginate_listing(&identity, &[], items.clone(), page, Some(&revision)).unwrap();
            assert_eq!(result.next_page, (page < 6).then_some(page + 1));
            seen.extend(result.items.into_iter().map(|v| v.upstream_id));
        }
        assert_eq!(seen.len(), 1251);
        assert_eq!(
            seen.iter().collect::<std::collections::HashSet<_>>().len(),
            1251
        );
    }
    #[test]
    fn page_revision_refuses_changed_content_account_installation_and_folder() {
        let (identity, items) = many_items(251);
        let revision = paginate_listing(&identity, &[], items.clone(), 1, None)
            .unwrap()
            .listing_revision
            .unwrap();
        let mut changed = items.clone();
        changed[0].revision = "updated".into();
        assert!(paginate_listing(&identity, &[], changed, 2, Some(&revision)).is_err());
        assert!(paginate_listing(&identity, &[], items[1..].to_vec(), 2, Some(&revision)).is_err());
        for field in ["account", "installation", "connection"] {
            let mut other = identity.clone();
            match field {
                "account" => other.account_id = "bob".into(),
                "installation" => other.installation = "recreated".into(),
                _ => other.connection_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".into(),
            }
            assert!(paginate_listing(&other, &[], items.clone(), 2, Some(&revision)).is_err());
        }
        assert!(paginate_listing(&identity, &["other".into()], items, 2, Some(&revision)).is_err());
    }
    #[test]
    fn invalid_or_oversized_pages_never_return_partial_success() {
        let (identity, items) = many_items(LISTING_ITEMS + 1);
        assert!(paginate_listing(&identity, &[], items, 1, None).is_err());
        for page in [0, 41, u32::MAX] {
            assert!(validate_page_request(page, None).is_err());
        }
        assert!(validate_page_request(2, None).is_err());
        assert!(validate_page_request(2, Some("bad")).is_err());
        let (identity, items) = many_items(250);
        let result = paginate_listing(&identity, &[], items.clone(), 1, None).unwrap();
        assert_eq!(result.next_page, None);
        assert!(
            paginate_listing(&identity, &[], items, 2, result.listing_revision.as_deref()).is_err()
        );
        assert!(paginate_listing(&identity, &[], Vec::new(), 1, None)
            .unwrap()
            .items
            .is_empty());
    }
    #[test]
    fn dav_parser_accepts_more_than_old_limit_but_refuses_total_ceiling() {
        let row = "<d:response><d:href>/remote.php/dav/files/alice/x</d:href></d:response>";
        let document = |count| {
            format!(
                "<d:multistatus xmlns:d=\"DAV:\">{}</d:multistatus>",
                row.repeat(count)
            )
        };
        assert_eq!(parse_multistatus(&document(1251)).unwrap().len(), 1251);
        assert!(parse_multistatus(&document(LISTING_ITEMS + 2)).is_err());
        assert!(parse_multistatus(&" ".repeat(LISTING_BYTES + 1)).is_err());
    }
    #[test]
    fn hrefs_cannot_escape_verified_origin_account_or_listing_depth() {
        let root =
            reqwest::Url::parse("http://127.0.0.1:8085/remote.php/dav/files/alice/").unwrap();
        assert_eq!(
            validate_listing_href("/remote.php/dav/files/alice/a%20b.txt", &root, "alice", &[])
                .unwrap(),
            Some(vec!["a b.txt".into()])
        );
        assert_eq!(
            validate_listing_href(root.as_str(), &root, "alice", &[]).unwrap(),
            None
        );
        for href in [
            "http://127.0.0.1:80850/remote.php/dav/files/alice/x",
            "https://attacker.invalid/remote.php/dav/files/alice/x",
            "//attacker.invalid/remote.php/dav/files/alice/x",
            "/remote.php/dav/files/bob/x",
            "/remote.php/dav/files/alice/../bob/x",
            "/remote.php/dav/files/alice/%2e%2e/x",
            "/remote.php/dav/files/alice/a%2fb",
            "/remote.php/dav/files/alice/a%5cb",
            "/remote.php/dav/files/alice/a%00b",
            "/remote.php/dav/files/alice/a%xx",
            "/remote.php/dav/files/alice/x?secret=y",
            "/remote.php/dav/files/alice/deep/file.txt",
        ] {
            assert!(
                validate_listing_href(href, &root, "alice", &[]).is_err(),
                "{href}"
            );
        }
        assert!(validate_listing_href(
            "/remote.php/dav/files/alice/other/file",
            &root,
            "alice",
            &["folder".into()]
        )
        .is_err());
    }
    #[test]
    fn namespaces_and_property_status_define_authorized_metadata() {
        let rows = parse_multistatus(r#"<x:multistatus xmlns:x="DAV:" xmlns:o="http://owncloud.org/ns"><x:response><x:href>/remote.php/dav/files/alice/a%20b.txt</x:href><x:propstat><x:prop><o:fileid>42</o:fileid><x:getetag>&quot;revision&quot;</x:getetag><x:displayname>a &amp; b</x:displayname></x:prop><x:status>HTTP/1.1 200 OK</x:status></x:propstat><x:propstat><x:prop><o:permissions>G</o:permissions></x:prop><x:status>HTTP/1.1 403 Forbidden</x:status></x:propstat></x:response></x:multistatus>"#).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0]
                .properties
                .get(&(OC.into(), "fileid".into()))
                .unwrap(),
            "42"
        );
        assert_eq!(
            rows[0]
                .properties
                .get(&(DAV.into(), "getetag".into()))
                .unwrap(),
            "\"revision\""
        );
        assert!(!rows[0]
            .properties
            .contains_key(&(OC.into(), "permissions".into())));
    }
    #[test]
    fn text_normalization_entities_and_cdata_keep_existing_listing_semantics() {
        let xml = "<d:multistatus xmlns:d=\"DAV:\"><d:response><d:href>/file</d:href><d:propstat><d:prop><d:displayname>A\r\nB\u{85}C\u{2028}D &amp; <![CDATA[E\rF]]></d:displayname></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>";
        let rows = parse_multistatus(xml).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].href, "/file");
        assert_eq!(
            rows[0]
                .properties
                .get(&(DAV.into(), "displayname".into()))
                .unwrap(),
            "A\nB\nC\nD & E\rF"
        );
    }

    #[test]
    fn malformed_or_entity_expanding_documents_are_rejected() {
        for xml in [
            r#"<!DOCTYPE x [<!ENTITY secret SYSTEM "file:///etc/passwd">]><x/>"#,
            r#"<multistatus xmlns="http://attacker.invalid"/>"#,
            r#"<d:multistatus xmlns:d="DAV:"><d:response>"#,
            r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>&secret;</d:href></d:response></d:multistatus>"#,
        ] {
            assert!(parse_multistatus(xml).is_err());
        }
    }
}
