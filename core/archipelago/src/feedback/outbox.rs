//! A report-specific outbox: no generic issue API and no implicit network actions.
use super::*;
use base64::Engine;
use serde_json::json;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attachment {
    pub sha256: String,
    pub bytes: usize,
    pub width: u32,
    pub height: u32,
    pub uploaded: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Destination {
    pub relays: Vec<String>,
    pub server: Option<String>,
    pub repository_event: String,
    pub repository_proof: nostr_sdk::Event,
    pub server_list_event: Option<String>,
    pub server_list_proof: Option<nostr_sdk::Event>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendAttempt {
    pub id: String,
    pub started_at: i64,
    pub results: Vec<RelayResult>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayResult {
    pub relay: String,
    pub outcome: String,
}

fn public_url(raw: &str, scheme: &str) -> Result<String> {
    let url = reqwest::Url::parse(raw)?;
    let host = url.host_str().context("Missing public destination host")?;
    ensure!(
        raw.len() <= 300
            && url.scheme() == scheme
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "Invalid public destination URL"
    );
    // Browser transport only; do not turn this into a native arbitrary URL proxy.
    ensure!(
        host.contains('.')
            && host.parse::<std::net::IpAddr>().is_err()
            && !host.ends_with(".local")
            && !host.ends_with(".internal")
            && !host.ends_with(".onion")
            && host != "localhost",
        "Choose a public domain destination"
    );
    ensure!(
        url.port().is_none_or(|p| p == 443),
        "Use the standard secure port"
    );
    Ok(url.to_string().trim_end_matches('/').to_owned())
}

fn destination(
    author: &str,
    repository: nostr_sdk::Event,
    server_list: Option<nostr_sdk::Event>,
    selected_server: Option<String>,
) -> Result<Destination> {
    repository.verify()?;
    ensure!(
        repository.kind.as_u16() == 30617
            && repository.pubkey == nostr_sdk::PublicKey::parse(OWNER)?,
        "Repository announcement is not canonical"
    );
    let event = serde_json::to_value(&repository)?;
    let tags = event["tags"]
        .as_array()
        .context("Invalid repository tags")?;
    ensure!(
        tags.iter().filter(|t| t[0] == "d").count() == 1
            && tags.iter().any(|t| t == &json!(["d", "archy"])),
        "Wrong repository identifier"
    );
    let mut relays = Vec::new();
    for tag in tags.iter().filter(|t| t[0] == "relays") {
        for value in tag.as_array().context("Invalid relay tag")?.iter().skip(1) {
            let relay = public_url(value.as_str().context("Invalid relay address")?, "wss")?;
            if !relays.contains(&relay) {
                relays.push(relay);
            }
        }
    }
    ensure!(
        !relays.is_empty() && relays.len() <= 8,
        "Repository must advertise between one and eight secure public relays"
    );
    let mut server_list_event = None;
    let mut server_list_proof = None;
    let server = if let Some(selected) = selected_server {
        let selected = public_url(&selected, "https")?;
        let list =
            server_list.context("Choose a server configured by the selected public author")?;
        list.verify()?;
        ensure!(
            list.kind.as_u16() == 10063 && list.pubkey.to_hex() == author,
            "Blossom server list belongs to a different author"
        );
        let value = serde_json::to_value(&list)?;
        let tags = value["tags"]
            .as_array()
            .context("Invalid Blossom server list")?;
        ensure!(
            tags.iter().take(32).any(|t| t[0] == "server"
                && t[1]
                    .as_str()
                    .and_then(|s| public_url(s, "https").ok())
                    .as_ref()
                    == Some(&selected)),
            "Selected server is not in the author's signed server list"
        );
        server_list_event = Some(list.id.to_hex());
        server_list_proof = Some(list);
        Some(selected)
    } else {
        None
    };
    Ok(Destination {
        relays,
        server,
        repository_event: repository.id.to_hex(),
        repository_proof: repository,
        server_list_event,
        server_list_proof,
    })
}

pub(super) fn validate_retained(draft: &Draft) -> Result<()> {
    ensure!(
        nostr_sdk::PublicKey::from_hex(&draft.author_pubkey)?.to_hex() == draft.author_pubkey,
        "Invalid retained public author"
    );
    ensure!(
        draft.attachments.len() <= 3 && draft.attempts.len() <= 8,
        "Retained report bounds exceeded"
    );
    let mut hashes = std::collections::BTreeSet::new();
    for image in &draft.attachments {
        ensure!(
            image.sha256.len() == 64
                && image
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                && hashes.insert(&image.sha256),
            "Invalid retained screenshot hash"
        );
        ensure!(
            image.bytes > 0
                && image.bytes <= 1024 * 1024
                && image.width > 0
                && image.height > 0
                && image.width <= 1920
                && image.height <= 1080,
            "Invalid retained screenshot dimensions/size"
        );
    }
    if let Some(saved) = &draft.destination {
        let verified = destination(
            &draft.author_pubkey,
            saved.repository_proof.clone(),
            saved.server_list_proof.clone(),
            saved.server.clone(),
        )?;
        ensure!(
            serde_json::to_value(&verified)? == serde_json::to_value(saved)?,
            "Retained destinations differ from signed metadata"
        );
        for attempt in &draft.attempts {
            ensure!(
                uuid::Uuid::parse_str(&attempt.id)?.to_string() == attempt.id
                    && attempt.results.len() <= saved.relays.len(),
                "Invalid retained send attempt"
            );
            let mut seen = std::collections::BTreeSet::new();
            for result in &attempt.results {
                ensure!(
                    saved.relays.contains(&result.relay)
                        && seen.insert(&result.relay)
                        && matches!(result.outcome.as_str(), "accepted" | "rejected" | "timeout"),
                    "Invalid retained relay receipt"
                );
            }
        }
    } else {
        ensure!(
            draft.attachments.is_empty()
                && draft.signed_event.is_none()
                && draft.attempts.is_empty(),
            "Retained public actions lack a destination"
        );
    }
    let mut expected = draft.clone();
    rebuild(&mut expected)?;
    ensure!(
        expected.preview == draft.preview && expected.review_digest == draft.review_digest,
        "Retained attachment metadata or reviewed event changed"
    );
    if let Some(event) = &draft.signed_event {
        event
            .verify()
            .context("Retained feedback signature is invalid")?;
        validate_event_fields(&draft.preview, &serde_json::to_value(event)?)?;
        ensure!(
            draft.attachments.iter().all(|a| a.uploaded),
            "Retained signed report has incomplete attachment uploads"
        );
    } else {
        ensure!(
            draft.attempts.is_empty(),
            "Unsigned report has send attempts"
        );
    }
    Ok(())
}

fn rebuild(draft: &mut Draft) -> Result<()> {
    let selected: serde_json::Map<String, Value> = draft
        .diagnostic_sections
        .iter()
        .filter_map(|key| {
            draft
                .diagnostics
                .get(key)
                .map(|value| (key.clone(), value.clone()))
        })
        .collect();
    let mut event = preview(
        &draft.description,
        &Value::Object(selected),
        draft.created_at,
    )?;
    event["pubkey"] = json!(draft.author_pubkey);
    if !draft.attachments.is_empty() {
        let server = draft
            .destination
            .as_ref()
            .and_then(|d| d.server.as_ref())
            .context("Choose the screenshot storage server before review")?;
        for attachment in &draft.attachments {
            let url = format!("{server}/{}.png", attachment.sha256);
            event["content"].as_str().context("Invalid preview")?;
            let body = format!(
                "{}\n\n![Reviewed screenshot]({url})",
                event["content"].as_str().unwrap_or_default()
            );
            event["content"] = json!(body);
            event["tags"]
                .as_array_mut()
                .context("Invalid preview tags")?
                .push(json!([
                    "imeta",
                    format!("url {url}"),
                    format!("x {}", attachment.sha256),
                    format!("size {}", attachment.bytes),
                    "m image/png",
                    format!("dim {}x{}", attachment.width, attachment.height)
                ]));
        }
    }
    ensure!(
        serde_json::to_vec(&event)?.len() <= 64 * 1024,
        "Public feedback exceeds 64 KiB; shorten the report"
    );
    draft.preview = event;
    draft.review_digest = digest(draft)?;
    Ok(())
}

pub async fn prepare(
    root: &Path,
    id: &str,
    old_digest: &str,
    description: Description,
    diagnostic_sections: Vec<String>,
    repository: nostr_sdk::Event,
    server_list: Option<nostr_sdk::Event>,
    server: Option<String>,
) -> Result<Draft> {
    let _lock = LOCK.lock().await;
    let mut draft = load(root, id).await?;
    ensure!(
        draft.signed_event.is_none() && draft.review_digest == old_digest,
        "Report changed or already signed; reopen its retained original"
    );
    let next = destination(&draft.author_pubkey, repository, server_list, server)?;
    if draft.attachments.iter().any(|a| a.uploaded) {
        ensure!(
            draft.destination.as_ref().and_then(|d| d.server.as_ref()) == next.server.as_ref(),
            "An uploaded screenshot remains bound to its original server"
        );
    }
    ensure!(
        diagnostic_sections.len() <= 40
            && diagnostic_sections
                .iter()
                .all(|key| draft.diagnostics.get(key).is_some()),
        "Unknown diagnostic section"
    );
    draft.diagnostic_sections = diagnostic_sections;
    draft.destination = Some(next);
    draft.description = reviewed_description(description)?;
    rebuild(&mut draft)?;
    save(root, &draft).await?;
    Ok(draft)
}

pub async fn screenshot_store(root: &Path, id: &str, digest: &str, encoded: &str) -> Result<Draft> {
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncWriteExt;
    let _lock = LOCK.lock().await;
    let mut draft = load(root, id).await?;
    ensure!(
        draft.review_digest == digest && draft.signed_event.is_none(),
        "Report changed or already signed"
    );
    ensure!(
        draft.attachments.len() < 3 && encoded.len() <= 1400000,
        "At most three screenshots of 1 MiB each are supported"
    );
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded)?;
    ensure!(
        bytes.len() <= 1024 * 1024
            && bytes.len() >= 33
            && bytes[..8] == [137, 80, 78, 71, 13, 10, 26, 10],
        "Screenshot must be a PNG of at most 1 MiB"
    );
    let width = u32::from_be_bytes(bytes[16..20].try_into()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into()?);
    ensure!(
        width > 0 && height > 0 && width <= 1920 && height <= 1080,
        "Screenshot dimensions exceed the limit"
    );
    // Reject metadata-bearing chunks, including EXIF/text/ICC profiles. Canvas
    // output may contain only these non-personal color/rendering chunks.
    let mut offset = 8usize;
    while offset + 12 <= bytes.len() {
        let length = u32::from_be_bytes(bytes[offset..offset + 4].try_into()?) as usize;
        ensure!(
            length <= bytes.len()
                && offset
                    .checked_add(length + 12)
                    .is_some_and(|end| end <= bytes.len()),
            "Invalid PNG chunk"
        );
        let kind = &bytes[offset + 4..offset + 8];
        ensure!(
            [b"IHDR", b"IDAT", b"IEND", b"sRGB", b"gAMA", b"cHRM", b"pHYs"]
                .iter()
                .any(|k| kind == *k),
            "Remove screenshot metadata before attaching"
        );
        offset += length + 12;
    }
    ensure!(offset == bytes.len(), "Invalid PNG boundary");
    image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
        .context("Invalid screenshot image")?;
    let sha256 = format!("{:x}", Sha256::digest(&bytes));
    ensure!(
        !draft.attachments.iter().any(|a| a.sha256 == sha256),
        "Screenshot already attached"
    );
    let directory = root.join("feedback");
    ensure!(
        draft
            .destination
            .as_ref()
            .and_then(|d| d.server.as_ref())
            .is_some(),
        "Choose a screenshot server before attaching"
    );
    let mut entries = tokio::fs::read_dir(&directory).await?;
    let mut retained_images = 0;
    while let Some(entry) = entries.next_entry().await? {
        if entry.path().extension().and_then(|s| s.to_str()) == Some("png") {
            retained_images += 1;
        }
    }
    ensure!(
        retained_images < MAX_DRAFTS * 3,
        "Private screenshot storage is full"
    );
    let file_path = directory.join(format!("{id}-{sha256}.png"));
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    match options.open(&file_path).await {
        Ok(mut file) => {
            file.write_all(&bytes).await?;
            file.sync_all().await?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => ensure!(
            read_private(&file_path, 1024 * 1024).await? == bytes,
            "Retained screenshot differs"
        ),
        Err(e) => return Err(e.into()),
    }
    draft.attachments.push(Attachment {
        sha256,
        bytes: bytes.len(),
        width,
        height,
        uploaded: false,
    });
    rebuild(&mut draft)?;
    save(root, &draft).await?;
    Ok(draft)
}

pub async fn screenshot_get(root: &Path, id: &str, hash: &str) -> Result<Value> {
    let draft = load(root, id).await?;
    let image = draft
        .attachments
        .iter()
        .find(|a| a.sha256 == hash)
        .context("Screenshot is not attached")?;
    let bytes = read_private(
        &root.join("feedback").join(format!("{id}-{hash}.png")),
        1024 * 1024,
    )
    .await?;
    ensure!(
        bytes.len() == image.bytes && crate::publishing::nsite::hash(&bytes) == hash,
        "Retained screenshot differs"
    );
    Ok(json!({"png_base64":base64::engine::general_purpose::STANDARD.encode(bytes)}))
}

pub async fn screenshot_remove(root: &Path, id: &str, digest: &str, hash: &str) -> Result<Draft> {
    let _lock = LOCK.lock().await;
    let mut draft = load(root, id).await?;
    ensure!(
        draft.review_digest == digest && draft.signed_event.is_none(),
        "Report changed or already signed"
    );
    ensure!(
        draft.attachments.iter().any(|a| a.sha256 == hash),
        "Screenshot is not attached"
    );
    draft.attachments.retain(|a| a.sha256 != hash);
    rebuild(&mut draft)?;
    save(root, &draft).await?;
    // Explicit removal deletes the private attachment. An already uploaded
    // public copy cannot be retracted by deleting the local report reference.
    let _ = tokio::fs::remove_file(root.join("feedback").join(format!("{id}-{hash}.png"))).await;
    Ok(draft)
}

pub async fn upload_receipt(
    root: &Path,
    id: &str,
    digest: &str,
    hash: &str,
    reviewed: bool,
) -> Result<Draft> {
    let _lock = LOCK.lock().await;
    ensure!(
        reviewed,
        "Review screenshot pixels and public storage before uploading"
    );
    let mut draft = load(root, id).await?;
    ensure!(
        draft.review_digest == digest && draft.signed_event.is_none(),
        "Report changed or already signed"
    );
    draft
        .attachments
        .iter_mut()
        .find(|a| a.sha256 == hash)
        .context("Screenshot is not attached")?
        .uploaded = true;
    save(root, &draft).await?;
    Ok(draft)
}

pub async fn begin(root: &Path, id: &str, digest: &str, reviewed: bool) -> Result<Draft> {
    let _lock = LOCK.lock().await;
    ensure!(reviewed, "Review the public report before sending");
    let mut draft = load(root, id).await?;
    ensure!(
        draft.review_digest == digest && draft.signed_event.is_some(),
        "Retain the exact reviewed signed event first"
    );
    ensure!(
        draft.destination.is_some() && draft.attachments.iter().all(|a| a.uploaded),
        "Finish reviewed attachment uploads first"
    );
    if draft
        .attempts
        .iter()
        .any(|a| a.results.iter().any(|r| r.outcome == "accepted"))
    {
        return Ok(draft);
    }
    ensure!(
        draft.attempts.len() < 8,
        "This report reached its retry limit; export its retained event for support"
    );
    let now = chrono::Utc::now().timestamp();
    let mut files = tokio::fs::read_dir(root.join("feedback")).await?;
    while let Some(entry) = files.next_entry().await? {
        let name = entry.file_name();
        let Some(name) = name.to_str().and_then(|n| n.strip_suffix(".json")) else {
            continue;
        };
        let existing = load(root, name).await?;
        ensure!(
            existing
                .attempts
                .iter()
                .all(|a| now.saturating_sub(a.started_at) >= 60),
            "Wait one minute before another feedback submission attempt"
        );
    }
    draft.attempts.push(SendAttempt {
        id: uuid::Uuid::new_v4().to_string(),
        started_at: now,
        results: Vec::new(),
    });
    save(root, &draft).await?;
    Ok(draft)
}

pub async fn finish(
    root: &Path,
    id: &str,
    attempt: &str,
    results: Vec<RelayResult>,
) -> Result<Draft> {
    let _lock = LOCK.lock().await;
    let mut draft = load(root, id).await?;
    let destination = draft.destination.as_ref().context("Missing destination")?;
    ensure!(
        results.len() == destination.relays.len(),
        "Every intended relay needs a result"
    );
    let mut seen = std::collections::BTreeSet::new();
    for result in &results {
        ensure!(
            destination.relays.contains(&result.relay)
                && seen.insert(&result.relay)
                && matches!(result.outcome.as_str(), "accepted" | "rejected" | "timeout"),
            "Invalid relay receipt"
        );
    }
    let record = draft
        .attempts
        .iter_mut()
        .find(|a| a.id == attempt)
        .context("Unknown send attempt")?;
    ensure!(
        record.results.is_empty()
            || serde_json::to_value(&record.results)? == serde_json::to_value(&results)?,
        "Receipt already retained"
    );
    record.results = results;
    save(root, &draft).await?;
    Ok(draft)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn repository() -> nostr_sdk::Event {
        serde_json::from_str(include_str!("fixtures/canonical-repository.json")).unwrap()
    }
    fn signed(draft: &Draft, keys: &nostr_sdk::Keys) -> nostr_sdk::Event {
        let tags: Vec<Vec<String>> = serde_json::from_value(draft.preview["tags"].clone()).unwrap();
        nostr_sdk::EventBuilder::new(
            nostr_sdk::Kind::Custom(1621),
            draft.preview["content"].as_str().unwrap(),
        )
        .tags(tags.into_iter().map(|t| nostr_sdk::Tag::parse(t).unwrap()))
        .custom_created_at(nostr_sdk::Timestamp::from(draft.created_at as u64))
        .sign_with_keys(keys)
        .unwrap()
    }
    async fn fixture(root: &Path) -> (Draft, nostr_sdk::Keys) {
        let keys = nostr_sdk::Keys::generate();
        let mut draft = Draft {
            id: uuid::Uuid::new_v4().to_string(),
            created_at: 123,
            author_pubkey: keys.public_key().to_hex(),
            private_operation: None,
            description: Description {
                subject: "Fixture".into(),
                description: "App fails".into(),
                reproduction: "Open app".into(),
                expected: "Ready".into(),
                actual: "Error".into(),
            },
            diagnostics: json!({"release":"test","uptime":{"status":"unavailable"}}),
            diagnostic_sections: vec!["release".into(), "uptime".into()],
            preview: Value::Null,
            review_digest: String::new(),
            signed_event: None,
            destination: Some(
                destination(&keys.public_key().to_hex(), repository(), None, None).unwrap(),
            ),
            attachments: Vec::new(),
            attempts: Vec::new(),
        };
        rebuild(&mut draft).unwrap();
        save(root, &draft).await.unwrap();
        (draft, keys)
    }
    #[test]
    fn canonical_signed_repository_and_owner_store_are_required() {
        let repo = repository();
        repo.verify().unwrap();
        let keys = nostr_sdk::Keys::generate();
        let author = keys.public_key().to_hex();
        let destinations = destination(&author, repo.clone(), None, None).unwrap();
        assert_eq!(
            destinations.relays,
            vec!["wss://relay.ngit.dev", "wss://gitnostr.com"]
        );
        let list = nostr_sdk::EventBuilder::new(nostr_sdk::Kind::Custom(10063), "")
            .tags([nostr_sdk::Tag::parse(vec!["server", "https://media.example.org"]).unwrap()])
            .sign_with_keys(&keys)
            .unwrap();
        assert!(destination(
            &author,
            repo.clone(),
            Some(list.clone()),
            Some("https://media.example.org".into())
        )
        .is_ok());
        assert!(destination(
            &author,
            repo.clone(),
            Some(list.clone()),
            Some("https://unconfigured.example.org".into())
        )
        .is_err());
        assert!(destination(
            &"01".repeat(32),
            repo,
            Some(list),
            Some("https://media.example.org".into())
        )
        .is_err());
    }
    #[tokio::test]
    async fn exact_signed_event_is_retained_once_and_changed_author_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let (draft, keys) = fixture(dir.path()).await;
        let event = signed(&draft, &keys);
        let retained = retain_reviewed(
            dir.path(),
            &draft.id,
            &draft.review_digest,
            true,
            event.clone(),
        )
        .await
        .unwrap();
        let repeated = retain_reviewed(
            dir.path(),
            &draft.id,
            &draft.review_digest,
            true,
            event.clone(),
        )
        .await
        .unwrap();
        assert_eq!(
            retained.signed_event.unwrap().id,
            repeated.signed_event.unwrap().id
        );
        assert!(retain_reviewed(
            dir.path(),
            &draft.id,
            &draft.review_digest,
            true,
            signed(&draft, &nostr_sdk::Keys::generate())
        )
        .await
        .is_err());
        assert!(
            retain_reviewed(dir.path(), &draft.id, "stale-preview", true, event.clone())
                .await
                .is_err()
        );
        assert!(
            retain_reviewed(dir.path(), &draft.id, &draft.review_digest, false, event)
                .await
                .is_err()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(dir.path().join("feedback"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
            assert_eq!(
                std::fs::metadata(path(dir.path(), &draft.id).unwrap())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }
    #[tokio::test]
    async fn ambiguous_retry_preserves_original_and_accepted_report_does_not_resend() {
        let dir = tempfile::tempdir().unwrap();
        let (draft, keys) = fixture(dir.path()).await;
        let event = signed(&draft, &keys);
        retain_reviewed(
            dir.path(),
            &draft.id,
            &draft.review_digest,
            true,
            event.clone(),
        )
        .await
        .unwrap();
        let started = begin(dir.path(), &draft.id, &draft.review_digest, true)
            .await
            .unwrap();
        assert!(begin(dir.path(), &draft.id, &draft.review_digest, true)
            .await
            .is_err());
        let relays = started.destination.as_ref().unwrap().relays.clone();
        let failed = finish(
            dir.path(),
            &draft.id,
            &started.attempts[0].id,
            relays
                .iter()
                .map(|r| RelayResult {
                    relay: r.clone(),
                    outcome: "timeout".into(),
                })
                .collect(),
        )
        .await
        .unwrap();
        assert_eq!(failed.signed_event.as_ref().unwrap().id, event.id);
        let mut after_wait = failed.clone();
        after_wait.attempts[0].started_at -= 61;
        save(dir.path(), &after_wait).await.unwrap();
        let retry = begin(dir.path(), &draft.id, &draft.review_digest, true)
            .await
            .unwrap();
        assert_eq!(retry.signed_event.as_ref().unwrap().id, event.id);
        assert_eq!(retry.attempts.len(), 2);
        let accepted = finish(
            dir.path(),
            &draft.id,
            &retry.attempts[1].id,
            relays
                .iter()
                .map(|r| RelayResult {
                    relay: r.clone(),
                    outcome: "accepted".into(),
                })
                .collect(),
        )
        .await
        .unwrap();
        let no_send = begin(dir.path(), &draft.id, &draft.review_digest, true)
            .await
            .unwrap();
        assert_eq!(accepted.attempts.len(), no_send.attempts.len());
    }
    #[tokio::test]
    async fn retained_corruption_is_rejected_before_retry() {
        let dir = tempfile::tempdir().unwrap();
        let (draft, keys) = fixture(dir.path()).await;
        let mut retained = draft.clone();
        retained.signed_event = Some(signed(&draft, &keys));
        save(dir.path(), &retained).await.unwrap();
        assert!(load(dir.path(), &draft.id).await.is_ok());
        // Validly signed but different author must never leave the retained outbox.
        retained.signed_event = Some(signed(&draft, &nostr_sdk::Keys::generate()));
        save(dir.path(), &retained).await.unwrap();
        assert!(load(dir.path(), &draft.id).await.is_err());
        assert!(begin(dir.path(), &draft.id, &draft.review_digest, true)
            .await
            .is_err());
        let mut changed = draft.clone();
        changed.destination.as_mut().unwrap().relays = vec!["wss://unreviewed.example.org".into()];
        save(dir.path(), &changed).await.unwrap();
        assert!(load(dir.path(), &draft.id).await.is_err());
    }

    #[tokio::test]
    async fn private_attachment_reader_rejects_oversize_nonregular_and_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("image.png");
        tokio::fs::write(&file, [1u8, 2, 3, 4]).await.unwrap();
        assert_eq!(read_private(&file, 4).await.unwrap(), [1, 2, 3, 4]);
        assert!(read_private(&file, 3).await.is_err());
        assert!(read_private(dir.path(), 4).await.is_err());
        #[cfg(unix)]
        {
            let link = dir.path().join("linked.png");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            assert!(read_private(&link, 4).await.is_err());
        }
    }

    #[tokio::test]
    async fn diagnostic_omission_changes_review_digest_without_destroying_private_capture() {
        let dir = tempfile::tempdir().unwrap();
        let (draft, _keys) = fixture(dir.path()).await;
        let next = prepare(
            dir.path(),
            &draft.id,
            &draft.review_digest,
            draft.description.clone(),
            vec![],
            repository(),
            None,
            None,
        )
        .await
        .unwrap();
        assert_ne!(next.review_digest, draft.review_digest);
        assert!(next.diagnostics.get("uptime").is_some());
        assert!(!next.preview["content"].as_str().unwrap().contains("uptime"));
    }
}

pub async fn list(root: &Path) -> Result<Value> {
    let mut reports = Vec::new();
    let mut unavailable = 0;
    let mut entries = match tokio::fs::read_dir(root.join("feedback")).await {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(json!({"reports":[],"unavailable":0}))
        }
        Err(e) => return Err(e.into()),
    };
    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|s| s.strip_suffix(".json")) else {
            continue;
        };
        if reports.len() + unavailable >= MAX_DRAFTS {
            break;
        }
        match load(root,id).await {
            Ok(draft)=>reports.push(json!({"id":draft.id,"subject":draft.description.subject,"created_at":draft.created_at,"published":draft.attempts.iter().any(|a|a.results.iter().any(|r|r.outcome=="accepted"))})),
            Err(_)=>unavailable+=1,
        }
    }
    reports.sort_by_key(|r| std::cmp::Reverse(r["created_at"].as_i64().unwrap_or_default()));
    Ok(json!({"reports":reports,"unavailable":unavailable}))
}
