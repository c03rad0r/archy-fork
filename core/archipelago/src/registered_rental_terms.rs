//! Immutable timed-media expectations; not a payment or playback authority.
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegisteredRentalTerms {
    pub version: u8,
    pub content_sha256: String,
    pub content_size: u64,
    pub terms_sha256: String,
    pub viewing_seconds: u64,
}
impl RegisteredRentalTerms {
    pub(crate) fn validate(&self) -> Result<()> {
        let valid_hash = |value: &str| {
            value.len() == 64
                && value
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        anyhow::ensure!(
            self.version == 1
                && valid_hash(&self.content_sha256)
                && valid_hash(&self.terms_sha256)
                && self.content_size > 0
                && (1..=31_536_000).contains(&self.viewing_seconds),
            "Invalid immutable rental terms"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn terms() -> RegisteredRentalTerms {
        RegisteredRentalTerms {
            version: 1,
            content_sha256: "b".repeat(64),
            content_size: 123,
            terms_sha256: "c".repeat(64),
            viewing_seconds: 172_800,
        }
    }
    #[test]
    fn exact_terms_roundtrip_and_each_field_changes_identity() {
        let original = terms();
        original.validate().unwrap();
        let wire = serde_json::to_value(&original).unwrap();
        assert_eq!(
            serde_json::from_value::<RegisteredRentalTerms>(wire.clone()).unwrap(),
            original
        );
        for (field, value) in [
            ("version", serde_json::json!(2)),
            ("content_sha256", serde_json::json!("d".repeat(64))),
            ("content_size", serde_json::json!(124)),
            ("terms_sha256", serde_json::json!("e".repeat(64))),
            ("viewing_seconds", serde_json::json!(172_801)),
        ] {
            let mut changed = wire.clone();
            changed[field] = value;
            assert_ne!(
                serde_json::from_value::<RegisteredRentalTerms>(changed).unwrap(),
                original
            );
        }
    }
    #[test]
    fn invalid_terms_refused_without_inventing_duration() {
        let original = terms();
        for duration in [0, 31_536_001, u64::MAX] {
            assert!(RegisteredRentalTerms {
                viewing_seconds: duration,
                ..original.clone()
            }
            .validate()
            .is_err());
        }
        for duration in [1, 31_536_000] {
            assert!(RegisteredRentalTerms {
                viewing_seconds: duration,
                ..original.clone()
            }
            .validate()
            .is_ok());
        }
        assert!(RegisteredRentalTerms {
            version: 2,
            ..original.clone()
        }
        .validate()
        .is_err());
        assert!(RegisteredRentalTerms {
            content_size: 0,
            ..original.clone()
        }
        .validate()
        .is_err());
        for hash in ["b".repeat(63), "B".repeat(64), "z".repeat(64)] {
            assert!(RegisteredRentalTerms {
                content_sha256: hash.clone(),
                ..original.clone()
            }
            .validate()
            .is_err());
            assert!(RegisteredRentalTerms {
                terms_sha256: hash,
                ..original.clone()
            }
            .validate()
            .is_err());
        }
    }
    #[test]
    fn missing_or_unknown_fields_cannot_silently_change_contract() {
        let wire = serde_json::to_value(terms()).unwrap();
        for field in wire.as_object().unwrap().keys() {
            let mut missing = wire.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert!(serde_json::from_value::<RegisteredRentalTerms>(missing).is_err());
        }
        let mut extra = wire;
        extra["expires_at"] = serde_json::json!(999);
        assert!(serde_json::from_value::<RegisteredRentalTerms>(extra).is_err());
    }
}
