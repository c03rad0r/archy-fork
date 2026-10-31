//! Read-only local-engine image evidence. Image names/labels alone are not proof.
use anyhow::{ensure, Result};
use serde_json::Value;

pub(crate) fn image_id(raw: &str) -> Result<String> {
    let digest = raw.strip_prefix("sha256:").unwrap_or(raw);
    ensure!(
        digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid immutable image identity"
    );
    Ok(format!("sha256:{}", digest.to_ascii_lowercase()))
}

pub(crate) fn escaped_reference(reference: &str) -> Result<String> {
    ensure!(
        !reference.is_empty()
            && reference.len() <= 1024
            && reference.is_ascii()
            && !reference
                .bytes()
                .any(|b| b.is_ascii_control() || b.is_ascii_whitespace()),
        "Invalid installed image reference"
    );
    Ok(reference
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect())
}

pub(crate) fn verify(
    container_id: &str,
    name: &str,
    expected_image: &Value,
    live: &Value,
) -> Result<String> {
    ensure!(
        container_id.len() == 64 && container_id.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid runtime identity"
    );
    ensure!(
        live["Id"].as_str() == Some(container_id),
        "Runtime identity changed"
    );
    ensure!(
        live["Name"]
            .as_str()
            .is_some_and(|n| n.trim_start_matches('/') == name.trim_start_matches('/')),
        "Runtime name changed"
    );
    ensure!(
        live["State"]["Running"].as_bool() == Some(true),
        "Runtime is not running"
    );
    let expected = image_id(expected_image["Id"].as_str().unwrap_or(""))?;
    let actual = image_id(live["Image"].as_str().unwrap_or(""))?;
    ensure!(
        actual == expected,
        "Runtime does not use the accepted installed image"
    );
    Ok(actual)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn exact_image_bytes_not_a_matching_name_authorize_runtime() {
        let id = "a".repeat(64);
        let image = "b".repeat(64);
        let expected = json!({"Id":format!("sha256:{image}")});
        let mut live = json!({"Id":id,"Name":"/nextcloud","Image":image,
            "ImageName":"a-tag-alias","State":{"Running":true}});
        assert_eq!(
            verify(&id, "nextcloud", &expected, &live).unwrap(),
            format!("sha256:{image}")
        );
        live["Image"] = json!("c".repeat(64));
        assert!(verify(&id, "nextcloud", &expected, &live).is_err());
    }
    #[test]
    fn changed_identity_name_state_or_missing_image_fails_closed() {
        let id = "a".repeat(64);
        let expected = json!({"Id":"b".repeat(64)});
        let live =
            json!({"Id":id,"Name":"nextcloud","Image":"b".repeat(64),"State":{"Running":true}});
        for (field, value) in [
            ("Id", json!("c".repeat(64))),
            ("Name", json!("other")),
            ("Image", json!(null)),
            ("State", json!({"Running":false})),
        ] {
            let mut changed = live.clone();
            changed[field] = value;
            assert!(verify(&id, "nextcloud", &expected, &changed).is_err());
        }
        assert!(verify(&id, "nextcloud", &json!({}), &live).is_err());
    }
    #[test]
    fn references_cannot_change_inspection_path_or_query() {
        assert_eq!(
            escaped_reference("registry.example/team/app@sha256:abc").unwrap(),
            "registry.example%2Fteam%2Fapp%40sha256%3Aabc"
        );
        assert_eq!(
            escaped_reference("app?x=y#fragment").unwrap(),
            "app%3Fx%3Dy%23fragment"
        );
        for invalid in ["", "app\nsecret", "app tag"] {
            assert!(escaped_reference(invalid).is_err());
        }
        for invalid in ["", "sha256:ab", "not-an-image"] {
            assert!(image_id(invalid).is_err());
        }
    }
}
