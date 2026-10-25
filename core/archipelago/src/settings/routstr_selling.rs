//! Whether this node sells inference to FIPS peers through its Routstr app.
//! Off until the operator turns it on: installing Routstr prices the model
//! but never publishes it on the mesh by itself.
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

const FILE_PATH: &str = "settings/routstr-selling.json";

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RoutstrSelling {
    #[serde(default)]
    pub enabled: bool,
}

impl RoutstrSelling {
    /// A missing file is "off". A corrupt one is an error, which every caller
    /// treats as "off" too: selling must never be switched on by accident.
    pub async fn load(data_dir: &Path) -> Result<Self> {
        match tokio::fs::read(data_dir.join(FILE_PATH)).await {
            Ok(bytes) => serde_json::from_slice(&bytes).context("Invalid Routstr selling setting"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    pub async fn enabled(data_dir: &Path) -> bool {
        Self::load(data_dir).await.is_ok_and(|s| s.enabled)
    }

    pub async fn save(&self, data_dir: &Path) -> Result<()> {
        super::model_provider::write_private(&data_dir.join(FILE_PATH), &serde_json::to_vec(self)?)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn selling_is_off_until_saved_on_and_corruption_reads_as_off() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!RoutstrSelling::enabled(dir.path()).await);
        RoutstrSelling { enabled: true }
            .save(dir.path())
            .await
            .unwrap();
        assert!(RoutstrSelling::enabled(dir.path()).await);
        tokio::fs::write(dir.path().join(FILE_PATH), b"{\"enabled\":tru")
            .await
            .unwrap();
        assert!(!RoutstrSelling::enabled(dir.path()).await);
        tokio::fs::write(dir.path().join(FILE_PATH), b"{\"enabled\":true,\"x\":1}")
            .await
            .unwrap();
        assert!(!RoutstrSelling::enabled(dir.path()).await);
    }
}
