//! Consumer-side URI and transport boundary for the connected-peer media bridge.
//! Local browser HTTP presentation is retained; no remote URL is handed through.
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::time::Duration;

const MEDIA: &str = "/api/public-indeehub-media/";
const KEY: &str = "/api/public-indeehub-key/";
const STREAM: &str = "/api/public-indeehub-stream/";
const POSTER: &str = "/api/public-indeehub-poster/";
pub(crate) const MAX_MANIFEST_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_CATALOG_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_KEY_BYTES: usize = 4096;
pub(crate) const MAX_POSTER_BYTES: usize = 8 * 1024 * 1024;

pub(crate) fn local_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()?)
}

pub(crate) async fn bounded_body(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            chunk.len() <= limit.saturating_sub(bytes.len()),
            "Peer media response exceeds limit"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(crate) fn media_type(value: &str) -> Result<(String, bool)> {
    let mime = value
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let hls = matches!(
        mime.as_str(),
        "application/vnd.apple.mpegurl"
            | "application/x-mpegurl"
            | "audio/mpegurl"
            | "audio/x-mpegurl"
    );
    ensure!(
        hls || mime.starts_with("video/")
            || mime.starts_with("audio/")
            || matches!(
                mime.as_str(),
                "application/octet-stream" | "text/vtt" | "text/plain"
            ),
        "Unsupported peer media type"
    );
    Ok((mime, hls))
}

fn valid_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|parsed| parsed.to_string() == id)
}

pub(crate) fn poster_id(id: &str) -> Result<()> {
    ensure!(valid_id(id), "Invalid poster identity");
    Ok(())
}

/// Only a poster owned by the catalog project may cross the peer boundary.
/// Decode once and rebuild the URL to reject encoded separators or traversal.
pub(crate) fn poster_path(value: &str, id: &str) -> Result<String> {
    poster_id(id)?;
    let prefix = format!("/storage/projects/{id}/poster/");
    let filename = value
        .strip_prefix(&prefix)
        .context("Poster is not owned by film")?;
    ensure!(
        !filename.is_empty()
            && !filename.contains('/')
            && !filename.contains('?')
            && !filename.contains('#')
            && !filename.contains('\\'),
        "Invalid poster path"
    );
    let decoded = percent_encoding::percent_decode_str(filename)
        .decode_utf8()
        .context("Invalid poster encoding")?;
    ensure!(
        !decoded.is_empty()
            && decoded != "."
            && decoded != ".."
            && decoded.len() <= 255
            && decoded
                .chars()
                .all(|character| character != '/' && character != '\\' && !character.is_control()),
        "Invalid poster filename"
    );
    let encoded =
        percent_encoding::utf8_percent_encode(&decoded, percent_encoding::NON_ALPHANUMERIC)
            .to_string();
    Ok(format!("{prefix}{encoded}"))
}

pub(crate) fn poster_type(value: &str) -> Result<&'static str> {
    let mime = value
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match mime.as_str() {
        "image/jpeg" => Ok("image/jpeg"),
        "image/png" => Ok("image/png"),
        "image/webp" => Ok("image/webp"),
        "image/avif" => Ok("image/avif"),
        _ => anyhow::bail!("Unsupported poster type"),
    }
}

pub(crate) fn poster_listing(listing: &Value, id: &str) -> Result<String> {
    poster_id(id)?;
    ensure!(
        listing.get("id").and_then(Value::as_str) == Some(id)
            && listing.get("status").and_then(Value::as_str) == Some("published"),
        "Film is not publicly listed"
    );
    let title = listing
        .get("title")
        .and_then(Value::as_str)
        .context("Missing film title")?;
    let signed = listing.get("offerEvent").context("Missing signed film")?;
    let bytes = serde_json::to_vec(signed)?;
    ensure!(bytes.len() <= 32 * 1024, "Signed film too large");
    let event: nostr_sdk::Event = serde_json::from_slice(&bytes)?;
    event.verify()?;
    let kind = signed
        .get("kind")
        .and_then(Value::as_u64)
        .context("Missing signed kind")?;
    ensure!(
        matches!(kind, 34235 | 34236),
        "Unsupported signed film kind"
    );
    let tags = signed
        .get("tags")
        .and_then(Value::as_array)
        .context("Missing film tags")?;
    ensure!(tags.len() <= 128, "Too many film tags");
    let unique = |name: &str| -> Result<&str> {
        let mut matches = tags.iter().filter_map(|tag| {
            let tag = tag.as_array()?;
            (tag.first()?.as_str()? == name).then_some(tag)
        });
        let tag = matches.next().context("Missing film tag")?;
        ensure!(
            tag.len() == 2 && matches.next().is_none(),
            "Ambiguous film tag"
        );
        tag[1].as_str().context("Invalid film tag")
    };
    ensure!(
        unique("d")? == id && unique("title")? == title,
        "Signed film identity does not match listing"
    );
    let protocol = unique("protocol")?;
    ensure!(
        matches!(protocol, "archipelago-rental-v1" | "archipelago-film-v2")
            && tags
                .iter()
                .any(|tag| tag.as_array().is_some_and(|parts| parts.len() == 2
                    && parts[0].as_str() == Some("t")
                    && parts[1].as_str() == Some(protocol))),
        "Unsupported signed film protocol"
    );
    let poster = listing
        .get("poster")
        .and_then(Value::as_str)
        .context("Missing poster")?;
    poster_path(poster, id)
}

fn valid_object(object: &str) -> bool {
    !object.is_empty()
        && object.len() <= 4096
        && object.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
}

fn validate_peer(peer: &str) -> Result<()> {
    ensure!(
        !peer.is_empty()
            && peer.len() <= 255
            && peer
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-.".contains(&b)),
        "Invalid media peer label"
    );
    Ok(())
}

pub(crate) fn key_query(query: &str) -> Result<String> {
    if query.is_empty() {
        return Ok(String::new());
    }
    let render = query
        .strip_prefix("render=")
        .context("Unsupported key query")?;
    ensure!(valid_id(render), "Invalid immutable render identity");
    Ok(format!("?{query}"))
}

fn key_tail(tail: &str) -> Result<&str> {
    let (id, query) = tail.split_once('?').unwrap_or((tail, ""));
    ensure!(valid_id(id), "Invalid key identity");
    key_query(query)?;
    Ok(id)
}

pub(crate) fn media_tail(tail: &str) -> Result<(&str, &str)> {
    let (id, object) = tail.split_once('/').context("Missing media object")?;
    ensure!(valid_id(id) && valid_object(object), "Invalid media object");
    Ok((id, object))
}

pub(crate) fn peer_request<'a>(
    npub: Option<&'a str>,
    peer: &'a str,
    path: &'a str,
) -> Result<crate::fips::dial::PeerRequest<'a>> {
    validate_peer(peer)?;
    if let Some(id) = path.strip_prefix(POSTER) {
        poster_id(id)?;
    } else if let Some(tail) = path.strip_prefix(MEDIA) {
        media_tail(tail)?;
    } else if let Some(tail) = path.strip_prefix(KEY) {
        key_tail(tail)?;
    } else {
        let id = path
            .strip_prefix(STREAM)
            .context("Not a peer media route")?;
        ensure!(valid_id(id), "Invalid media identity");
    }
    Ok(crate::fips::dial::PeerRequest::new(npub, peer, path)
        .service(crate::settings::transport::PeerService::PeerFiles)
        .require_fips()
        .timeout(Duration::from_secs(30))
        .fips_timeout(Duration::from_secs(15)))
}

pub(crate) fn stream_response(value: &Value, peer: &str) -> Result<Value> {
    validate_peer(peer)?;
    let tail = value
        .get("file")
        .and_then(Value::as_str)
        .and_then(|file| file.strip_prefix(MEDIA))
        .context("Peer did not return a broker media path")?;
    let (id, object) = media_tail(tail)?;
    ensure!(
        object.ends_with(".m3u8"),
        "Peer stream is not an HLS manifest"
    );
    // In particular, never forward the alternative `url` or other URL-bearing
    // producer fields consumed by browser clients.
    Ok(json!({"id": id, "file": format!("/api/peer-indeehub-media/{peer}/{tail}")}))
}

pub(crate) fn public_stream_response(value: &Value, requested_id: &str) -> Result<Value> {
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or(requested_id);
    ensure!(valid_id(id), "Invalid local content identity");
    let object = value
        .get("file")
        .and_then(Value::as_str)
        .and_then(|file| file.strip_prefix("/storage/"))
        .context("Local stream did not return a storage manifest")?;
    ensure!(
        valid_object(object) && object.ends_with(".m3u8"),
        "Invalid local storage manifest"
    );
    Ok(json!({"id": id, "file": format!("{MEDIA}{id}/{object}")}))
}

fn rebind_uri(uri: &str, peer: Option<&str>, content: &str) -> Result<String> {
    if let Some(tail) = uri.strip_prefix(KEY) {
        ensure!(key_tail(tail)? == content, "Cross-content media key");
        return Ok(match peer {
            Some(peer) => format!("/api/peer-indeehub-key/{peer}/{tail}"),
            None => uri.to_owned(),
        });
    }
    if let Some(tail) = uri.strip_prefix(MEDIA) {
        let (id, _) = media_tail(tail)?;
        ensure!(id == content, "Cross-content media reference");
        return Ok(match peer {
            Some(peer) => format!("/api/peer-indeehub-media/{peer}/{tail}"),
            None => uri.to_owned(),
        });
    }
    // No scheme, authority, root-relative escape, encoded traversal, query,
    // fragment, variable substitution or parent traversal is accepted.
    ensure!(valid_object(uri), "Unsupported media URI");
    Ok(uri.to_owned())
}

pub(crate) fn manifest(text: &str, peer: &str, content: &str) -> Result<String> {
    validate_peer(peer)?;
    manifest_for(text, Some(peer), content)
}

pub(crate) fn public_manifest(text: &str, content: &str) -> Result<String> {
    ensure!(
        text.len() <= MAX_MANIFEST_BYTES,
        "Media manifest exceeds limit"
    );
    ensure!(valid_id(content), "Invalid media identity");
    let text = text
        .replace(
            &format!("/api/contents/{content}/key"),
            &format!("{KEY}{content}"),
        )
        .replace("/storage/", &format!("{MEDIA}{content}/"));
    manifest_for(&text, None, content)
}

fn manifest_for(text: &str, peer: Option<&str>, content: &str) -> Result<String> {
    ensure!(valid_id(content), "Invalid media identity");
    ensure!(
        text.len() <= MAX_MANIFEST_BYTES,
        "Media manifest exceeds limit"
    );
    ensure!(
        text.lines().next() == Some("#EXTM3U"),
        "Invalid HLS manifest"
    );
    let mut output = String::with_capacity(text.len());
    let mut variant_expected = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            output.push('\n');
            continue;
        }
        if !trimmed.starts_with('#') {
            ensure!(
                !variant_expected || trimmed.ends_with(".m3u8"),
                "Unmarked variant playlist"
            );
            variant_expected = false;
            output.push_str(&rebind_uri(trimmed, peer, content)?);
        } else {
            // This also covers SERVER-URI and unknown URI-bearing extensions.
            // Unsupported quoting fails closed rather than passing raw URLs.
            let upper = line.to_ascii_uppercase();
            let tag = upper.trim().split(':').next().unwrap_or("");
            if tag == "#EXT-X-STREAM-INF" {
                variant_expected = true;
            }
            for (at, _) in upper.match_indices("URI") {
                let suffix = &upper[at + 3..];
                ensure!(
                    suffix.starts_with('=') || !suffix.trim_start().starts_with('='),
                    "Noncanonical HLS URI attribute"
                );
            }
            let mut cursor = 0;
            while let Some(relative) = upper[cursor..].find("URI=") {
                let start = cursor + relative + 4;
                ensure!(line[start..].starts_with('"'), "Unquoted HLS URI");
                let value_start = start + 1;
                let end =
                    value_start + line[value_start..].find('"').context("Unclosed HLS URI")?;
                let suffix = line[end + 1..].trim_start();
                ensure!(
                    suffix.is_empty() || suffix.starts_with(','),
                    "Invalid HLS URI suffix"
                );
                let uri = &line[value_start..end];
                match tag {
                    "#EXT-X-MEDIA"
                    | "#EXT-X-I-FRAME-STREAM-INF"
                    | "#EXT-X-IMAGE-STREAM-INF"
                    | "#EXT-X-RENDITION-REPORT" => {
                        ensure!(uri.ends_with(".m3u8"), "Unmarked rendition playlist");
                    }
                    "#EXT-X-KEY" | "#EXT-X-SESSION-KEY" => {
                        ensure!(
                            uri.starts_with(KEY),
                            "Key must use the guarded peer key route"
                        );
                    }
                    "#EXT-X-MAP" | "#EXT-X-PART" | "#EXT-X-PRELOAD-HINT" => {}
                    _ => anyhow::bail!("Unsupported URI-bearing HLS extension"),
                }
                output.push_str(&line[cursor..value_start]);
                output.push_str(&rebind_uri(uri, peer, content)?);
                output.push('"');
                cursor = end + 1;
            }
            output.push_str(&line[cursor..]);
        }
        output.push('\n');
    }
    ensure!(!variant_expected, "Missing variant playlist");
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "11111111-1111-4111-8111-111111111111";
    const OTHER: &str = "22222222-2222-4222-8222-222222222222";

    #[test]
    fn poster_route_binds_to_project_and_rejects_storage_escape() {
        let valid = format!("/storage/projects/{ID}/poster/cover%20one.jpg");
        assert_eq!(
            poster_path(&valid, ID).unwrap(),
            format!("/storage/projects/{ID}/poster/cover%20one%2Ejpg")
        );
        assert!(
            peer_request(None, "peer.onion", &format!("{POSTER}{ID}"))
                .unwrap()
                .require_fips
        );
        for invalid in [
            format!("/storage/projects/{OTHER}/poster/cover.jpg"),
            format!("/storage/projects/{ID}/master/cover.jpg"),
            format!("/storage/projects/{ID}/poster/../master.jpg"),
            format!("/storage/projects/{ID}/poster/%2e%2e"),
            format!("/storage/projects/{ID}/poster/cover%2Fmaster.jpg"),
            format!("/storage/projects/{ID}/poster/cover.jpg?x=y"),
            format!("https://peer.invalid/storage/projects/{ID}/poster/cover.jpg"),
        ] {
            assert!(poster_path(&invalid, ID).is_err(), "{invalid}");
        }
        assert!(peer_request(None, "peer.onion", &format!("{POSTER}bad/id")).is_err());
    }

    #[test]
    fn poster_mime_is_image_only() {
        for mime in ["image/jpeg", "image/png", "image/webp", "image/avif"] {
            assert!(poster_type(mime).is_ok());
        }
        for mime in [
            "image/svg+xml",
            "text/html",
            "application/octet-stream",
            "video/mp4",
        ] {
            assert!(poster_type(mime).is_err());
        }
    }

    #[test]
    fn poster_listing_requires_matching_signed_publication() {
        let poster = format!("/storage/projects/{ID}/poster/cover.jpg");
        let listing = json!({"id": ID, "status": "published", "title": "Film",
            "poster": poster, "offerEvent": null});
        assert!(poster_listing(&listing, ID).is_err());
        let mut invalid = listing.clone();
        invalid["offerEvent"] = json!({"id":"0".repeat(64),"pubkey":"0".repeat(64),
            "created_at": 1, "kind":34235,"tags":[["d", ID],["title","Film"]],
            "content":"","sig":"0".repeat(128)});
        assert!(poster_listing(&invalid, ID).is_err());
        assert!(poster_listing(&invalid, OTHER).is_err());
        let tags = [
            ("d", ID),
            ("title", "Film"),
            ("protocol", "archipelago-rental-v1"),
            ("t", "archipelago-rental-v1"),
        ]
        .into_iter()
        .map(|(key, value)| nostr_sdk::Tag::parse(vec![key.to_owned(), value.to_owned()]).unwrap());
        let signed = nostr_sdk::EventBuilder::new(nostr_sdk::Kind::Custom(34235), "")
            .tags(tags)
            .sign_with_keys(&nostr_sdk::Keys::generate())
            .unwrap();
        invalid["offerEvent"] = serde_json::to_value(signed).unwrap();
        assert!(poster_listing(&invalid, ID).is_ok());
        invalid["title"] = json!("Other title");
        assert!(poster_listing(&invalid, ID).is_err());
    }

    #[tokio::test]
    async fn local_media_client_never_follows_redirects() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 4096];
            stream.read(&mut request).await.unwrap();
            stream.write_all(format!("HTTP/1.1 302 Found\r\nLocation: http://{address}/forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
            drop(stream);
            assert!(
                tokio::time::timeout(Duration::from_millis(100), listener.accept())
                    .await
                    .is_err()
            );
        });
        let response = tokio::time::timeout(
            Duration::from_secs(2),
            local_client()
                .unwrap()
                .get(format!("http://{address}/original"))
                .send(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::FOUND);
        server.await.unwrap();
    }

    #[test]
    fn local_stream_projects_storage_and_preserves_content_identity() {
        let projected = public_stream_response(&json!({"id": ID, "file": "/storage/render/index.m3u8", "url": "https://untrusted.invalid/x"}), OTHER).unwrap();
        assert_eq!(
            projected,
            json!({"id": ID, "file": format!("{MEDIA}{ID}/render/index.m3u8")})
        );
        assert!(stream_response(&projected, "peer.onion").is_ok());
        for file in [
            "https://untrusted.invalid/x",
            "/storage/../x.m3u8",
            "/storage/x.bin",
            "//untrusted.invalid/x",
        ] {
            assert!(public_stream_response(&json!({"file": file}), ID).is_err());
        }
    }

    #[test]
    fn local_to_peer_manifest_preserves_exact_immutable_key_and_storage_paths() {
        let body = format!("#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"/api/contents/{ID}/key?render={OTHER}\"\n/storage/render/segment.ts\n");
        let public = public_manifest(&body, ID).unwrap();
        assert!(public.contains(&format!("{KEY}{ID}?render={OTHER}")));
        assert!(public.contains(&format!("{MEDIA}{ID}/render/segment.ts")));
        let peer = manifest(&public, "peer.onion", ID).unwrap();
        assert!(peer.contains(&format!(
            "/api/peer-indeehub-key/peer.onion/{ID}?render={OTHER}"
        )));
        for uri in [
            format!("/api/contents/{OTHER}/key"),
            format!("https://untrusted.invalid/api/contents/{ID}/key"),
        ] {
            assert!(public_manifest(&format!("#EXTM3U\n#EXT-X-KEY:URI=\"{uri}\"\n"), ID).is_err());
        }
    }

    #[tokio::test]
    async fn buffered_responses_stop_at_the_bound() {
        let response = reqwest::Response::from(
            tokio_tungstenite_026::tungstenite::http::Response::new(vec![1u8; 4]),
        );
        assert_eq!(bounded_body(response, 4).await.unwrap(), vec![1u8; 4]);
        let response = reqwest::Response::from(
            tokio_tungstenite_026::tungstenite::http::Response::new(vec![1u8; 5]),
        );
        assert!(bounded_body(response, 4).await.is_err());
    }

    #[test]
    fn media_types_do_not_reflect_active_documents() {
        assert_eq!(
            media_type("Application/X-MpegURL; charset=utf-8").unwrap(),
            ("application/x-mpegurl".into(), true)
        );
        assert_eq!(
            media_type("video/mp4").unwrap(),
            ("video/mp4".into(), false)
        );
        for mime in [
            "text/html",
            "application/xhtml+xml",
            "image/svg+xml",
            "application/javascript",
        ] {
            assert!(media_type(mime).is_err());
        }
    }

    #[tokio::test]
    async fn bridge_requires_fips_even_without_peer_identity() {
        for prefix in [STREAM, KEY, MEDIA] {
            let path = if prefix == MEDIA {
                format!("{prefix}{ID}/index.m3u8")
            } else {
                format!("{prefix}{ID}")
            };
            let request = peer_request(None, "peer.onion", &path).unwrap();
            assert!(request.require_fips);
            assert!(request.send_get().await.is_err());
        }
    }

    #[test]
    fn request_paths_cannot_become_other_operations() {
        for path in [
            "/rpc",
            "/api/public-indeehub-key/bad",
            "/api/public-indeehub-stream/../rpc",
        ] {
            assert!(peer_request(None, "peer.onion", path).is_err());
        }
        for object in [
            "../x", "a/../x", "%2e%2e/x", "//host/x", "x?q=y", "x#f", "x\\y", "a//b",
        ] {
            assert!(peer_request(None, "peer.onion", &format!("{MEDIA}{ID}/{object}")).is_err());
        }
    }

    #[test]
    fn stream_projects_only_the_validated_broker_file() {
        let value = json!({"file": format!("{MEDIA}{ID}/hls/index.m3u8"), "url": "https://untrusted.invalid/x", "diagnostic": "private"});
        assert_eq!(
            stream_response(&value, "peer.onion").unwrap(),
            json!({"id": ID, "file": format!("/api/peer-indeehub-media/peer.onion/{ID}/hls/index.m3u8")})
        );
        for value in [
            json!({"url": "https://untrusted.invalid/x"}),
            json!({"file": "//untrusted.invalid/x"}),
            json!({"file": format!("{MEDIA}{ID}/../x")}),
        ] {
            assert!(stream_response(&value, "peer.onion").is_err());
        }
    }

    #[test]
    fn variants_segments_keys_maps_and_subtitles_remain_broker_bound() {
        let input = format!("#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"{KEY}{ID}\",IV=0x01\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXT-X-MEDIA:TYPE=SUBTITLES,URI=\"sub/en.m3u8\"\n720p/index.m3u8\n{MEDIA}{ID}/segment.ts\n");
        let output = manifest(&input, "peer.onion", ID).unwrap();
        assert!(output.contains(&format!(
            "URI=\"/api/peer-indeehub-key/peer.onion/{ID}\",IV=0x01"
        )));
        assert!(output.contains("URI=\"init.mp4\""));
        assert!(output.contains("URI=\"sub/en.m3u8\""));
        assert!(output.contains("720p/index.m3u8"));
        assert!(output.contains(&format!(
            "/api/peer-indeehub-media/peer.onion/{ID}/segment.ts"
        )));
    }

    #[test]
    fn immutable_render_query_is_preserved_without_a_latest_key_fallback() {
        let query = format!("render={OTHER}");
        assert_eq!(key_query(&query).unwrap(), format!("?{query}"));
        assert_eq!(key_query("").unwrap(), "");
        let path = format!("{KEY}{ID}?{query}");
        assert!(
            peer_request(None, "peer.onion", &path)
                .unwrap()
                .require_fips
        );
        let body = format!("#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"{path}\"\nsegment.ts\n");
        assert!(manifest(&body, "peer.onion", ID)
            .unwrap()
            .contains(&format!("/api/peer-indeehub-key/peer.onion/{ID}?{query}")));
        for query in [
            "render=bad",
            "render[]=x",
            "other=x",
            "render=",
            "render=x&render=y",
        ] {
            assert!(key_query(query).is_err());
            assert!(peer_request(None, "peer.onion", &format!("{KEY}{ID}?{query}")).is_err());
        }
    }

    #[test]
    fn playlist_roles_cannot_bypass_manifest_validation_by_changing_extension() {
        for body in [
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nvariant.bin\n",
            "#EXTM3U\n#EXT-X-MEDIA:URI=\"subtitle.bin\"\n",
            "#EXTM3U\n#EXT-X-CONTENT-STEERING:SERVER-URI=\"steering.json\"\n",
            "#EXTM3U\n#EXT-X-KEY:URI=\"key.bin\"\n",
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\n",
        ] {
            assert!(manifest(body, "peer.onion", ID).is_err());
        }
        assert!(stream_response(
            &json!({"file": format!("{MEDIA}{ID}/index.bin")}),
            "peer.onion"
        )
        .is_err());
        assert!(manifest(
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\n720p/index.m3u8\n",
            "peer.onion",
            ID
        )
        .is_ok());
    }

    #[test]
    fn manifest_rejects_url_escapes_and_cross_content_references() {
        for uri in [
            "https://untrusted.invalid/a",
            "//untrusted.invalid/a",
            "data:a",
            "/storage/a",
            "../a",
            "%2e%2e/a",
            "{$host}/a",
            "a?x=y",
            "a#fragment",
        ] {
            for body in [
                format!("#EXTM3U\n{uri}\n"),
                format!("#EXTM3U\n#EXT-X-MAP:URI=\"{uri}\"\n"),
            ] {
                assert!(manifest(&body, "peer.onion", ID).is_err(), "{body}");
            }
        }
        for uri in [format!("{KEY}{OTHER}"), format!("{MEDIA}{OTHER}/x.ts")] {
            assert!(manifest(
                &format!("#EXTM3U\n#EXT-X-KEY:URI=\"{uri}\"\n"),
                "peer.onion",
                ID
            )
            .is_err());
        }
        for body in [
            "#EXTM3U\n#EXT-X-MAP:URI=plain\n",
            "#EXTM3U\n#EXT-X-MAP:URI=\"x\"junk\n",
            "#EXTM3U\n#EXT-X-MAP:URI =\"https://untrusted.invalid/x\"\n",
            "not a manifest",
        ] {
            assert!(manifest(body, "peer.onion", ID).is_err());
        }
    }
}
