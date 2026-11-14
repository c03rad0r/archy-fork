//! The host owner may update only the image's recorded interactive account. A password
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
    pub(super) fn input(&self) -> Result<Zeroizing<String>> {
        Ok(Zeroizing::new(format!(
            "{}:{}\n",
            selected_login_account()?,
            self.0
        )))
    }
}

pub(crate) fn selected_login_account() -> Result<String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let path = std::path::Path::new("/etc/archipelago/owner-account");
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok("archipelago".into())
        }
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_file()
            && !metadata.file_type().is_symlink()
            && metadata.uid() == 0
            && metadata.permissions().mode() & 0o022 == 0
            && metadata.len() <= 33,
        "invalid installed owner account record"
    );
    let name = std::fs::read_to_string(path)?;
    let name = name.trim_end_matches('\n');
    ensure!(
        (2..=31).contains(&name.len())
            && name.starts_with(|c: char| c.is_ascii_lowercase())
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
            && name != "root"
            && name != "archipelago"
            && name != "nobody",
        "invalid installed owner account name"
    );
    Ok(name.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_password_hash_cannot_select_an_account_or_inject_records() {
        let hash = format!("$6$randomsalt${}", "a".repeat(86));
        let parsed = PasswordHash::try_from(hash.clone()).unwrap();
        assert_eq!(
            parsed.input().unwrap().as_str(),
            format!("archipelago:{hash}\n")
        );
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
