//! The host owner may update only the fixed interactive account. A password
//! hash is data sent over stdin, never an account name, argument or shell text.
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

#[derive(Clone, Serialize)]
#[serde(transparent)]
pub(crate) struct PasswordHash(String);

impl TryFrom<String> for PasswordHash {
    type Error = anyhow::Error;

    fn try_from(mut value: String) -> Result<Self> {
        let valid = value
            .strip_prefix("$6$")
            .and_then(|s| s.split_once('$'))
            .is_some_and(|(salt, digest)| {
                let crypt = |s: &str| {
                    s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'/')
                };
                (1..=16).contains(&salt.len()) && digest.len() == 86 && crypt(salt) && crypt(digest)
            });
        if !valid {
            value.zeroize();
        }
        ensure!(valid, "invalid login password hash");
        Ok(Self(value))
    }
}

impl<'de> Deserialize<'de> for PasswordHash {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        Self::try_from(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

impl Drop for PasswordHash {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl PasswordHash {
    pub(super) fn input(&self) -> Zeroizing<String> {
        Zeroizing::new(format!("archipelago:{}\n", self.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_password_hash_cannot_select_an_account_or_inject_records() {
        let hash = format!("$6$randomsalt${}", "a".repeat(86));
        let parsed = PasswordHash::try_from(hash.clone()).unwrap();
        assert_eq!(parsed.input().as_str(), format!("archipelago:{hash}\n"));
        for invalid in [
            "".into(),
            "!".into(),
            "$6$$abc".into(),
            format!("{hash}\nroot:{hash}"),
            format!("root:{hash}"),
            format!("$6$rounds=1000$salt${}", "a".repeat(86)),
            format!("$6$abcdefghijklmnopq${}", "a".repeat(86)),
            format!("$6$salt${}", "a".repeat(85)),
        ] {
            assert!(serde_json::from_value::<PasswordHash>(serde_json::json!(invalid)).is_err());
        }
    }
}
