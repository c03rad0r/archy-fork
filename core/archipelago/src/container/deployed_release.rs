//! A node-local, service-readable receipt for the *running* IndeeHub app.
//! Private deploy manifests are root-only and must never be opened by the node
//! service or copied into package-data.

use std::path::Path;

const RECEIPT: &str = "/var/lib/archipelago/support/indeehub-deployed-release.json";

pub(super) fn for_running_image(image: &str, image_id: Option<&str>) -> Option<String> {
    from_receipt(Path::new(RECEIPT), image, image_id)
}

fn normalize_id(id: &str) -> Option<&str> {
    let raw = id.strip_prefix("sha256:").unwrap_or(id);
    (raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit())).then_some(raw)
}

fn from_receipt(path: &Path, image: &str, image_id: Option<&str>) -> Option<String> {
    let actual_id = normalize_id(image_id?)?;
    if !image.contains("/indeehub:") {
        return None;
    }
    let receipt: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let revision = receipt.get("revision")?.as_str()?;
    let digits = revision.strip_prefix('r')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let receipt_tag = receipt.pointer("/image/tag")?.as_str()?;
    let receipt_id = normalize_id(receipt.pointer("/image/id")?.as_str()?)?;
    let commit = receipt.get("source_commit")?.as_str()?;
    if commit.len() != 40
        || !commit.bytes().all(|b| b.is_ascii_hexdigit())
        || image != receipt_tag
        || actual_id != receipt_id
    {
        return None;
    }
    Some(revision.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_running_tag_and_immutable_id_bind_revision() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("receipt.json");
        std::fs::write(
            &path,
            serde_json::json!({
                "revision": "r38", "source_commit": "a".repeat(40),
                "image": {"tag": "localhost/indeehub:beta212-aaaaaaa", "id": "b".repeat(64)}
            })
            .to_string(),
        )
        .unwrap();
        let tag = "localhost/indeehub:beta212-aaaaaaa";
        let id = "b".repeat(64);
        assert_eq!(from_receipt(&path, tag, Some(&id)), Some("r38".into()));
        assert_eq!(from_receipt(&path, tag, None), None);
        assert_eq!(from_receipt(&path, tag, Some(&"c".repeat(64))), None);
        assert_eq!(
            from_receipt(&path, "localhost/indeehub:1.0.0", Some(&id)),
            None
        );
    }
}
