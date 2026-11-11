//! Resolve a node-local IndeeHub release from a guarded deployment manifest.
//! The marketplace version is a catalog property and is not a deployment receipt.

use std::path::Path;

const SUPPORT_DIR: &str = "/var/lib/archipelago/support";

pub(super) fn for_running_image(image: &str) -> Option<String> {
    from_support_dir(Path::new(SUPPORT_DIR), image)
}

fn from_support_dir(root: &Path, image: &str) -> Option<String> {
    if image.is_empty() || !image.contains("/indeehub:") {
        return None;
    }
    let mut matched = None;
    for entry in std::fs::read_dir(root).ok()?.flatten() {
        let name = entry.file_name();
        let Some(revision) = name
            .to_str()
            .and_then(|n| n.strip_prefix("indeehub-beta212-r"))
        else {
            continue;
        };
        if revision.is_empty() || !revision.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let path = entry.path().join("private/manifest.json");
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        let tag = manifest.pointer("/images/app/tag").and_then(|v| v.as_str());
        let id = manifest.pointer("/images/app/id").and_then(|v| v.as_str());
        let commit = manifest.get("source_commit").and_then(|v| v.as_str());
        if tag != Some(image)
            || !id.is_some_and(|v| {
                v.trim_start_matches("sha256:").len() == 64
                    && v.trim_start_matches("sha256:")
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit())
            })
            || !commit.is_some_and(|v| v.len() == 40 && v.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            continue;
        }
        let candidate = format!("r{revision}");
        if matched.as_ref().is_some_and(|prior| prior != &candidate) {
            // Reused tags across attempts cannot prove which revision is live.
            return None;
        }
        matched = Some(candidate);
    }
    matched
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_image_and_node_manifest_bind_revision() {
        let dir = tempfile::tempdir().unwrap();
        let private = dir.path().join("indeehub-beta212-r38/private");
        std::fs::create_dir_all(&private).unwrap();
        std::fs::write(private.join("manifest.json"), serde_json::json!({
            "source_commit": "a".repeat(40),
            "images": {"app": {"tag": "localhost/indeehub:beta212-aaaaaaa", "id": "b".repeat(64)}}
        }).to_string()).unwrap();
        assert_eq!(
            from_support_dir(dir.path(), "localhost/indeehub:beta212-aaaaaaa"),
            Some("r38".into())
        );
        assert_eq!(
            from_support_dir(dir.path(), "localhost/indeehub:1.0.0"),
            None
        );
        assert_eq!(
            from_support_dir(dir.path(), "localhost/other:beta212-aaaaaaa"),
            None
        );
    }
}
