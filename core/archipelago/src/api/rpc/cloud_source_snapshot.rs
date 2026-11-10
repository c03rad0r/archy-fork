//! Bind each explicit shared snapshot to one account, item, and revision.
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};

pub(super) fn validate_filename(
    filename: &str,
    connection_id: &str,
    upstream_id: &str,
    revision: &str,
) -> Result<()> {
    ensure!(
        uuid::Uuid::parse_str(connection_id).is_ok(),
        "Invalid Cloud connection"
    );
    let key = hex::encode(Sha256::digest(
        format!("{upstream_id}\0{revision}").as_bytes(),
    ));
    let prefix = format!("Connected/{connection_id}/{key}/");
    let basename = filename
        .strip_prefix(&prefix)
        .context("Invalid shared filename")?;
    ensure!(
        !basename.is_empty()
            && !basename.contains('/')
            && !basename.starts_with('.')
            && filename.len() <= 512
            && !filename.contains("..")
            && !filename.contains('\\')
            && !filename.chars().any(char::is_control),
        "Invalid shared filename"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const ACCOUNT: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    fn path() -> String {
        format!(
            "Connected/{ACCOUNT}/{}/photo.jpg",
            hex::encode(Sha256::digest(b"file-id\0revision"))
        )
    }
    #[test]
    fn accepts_exact_revision_snapshot() {
        assert!(validate_filename(&path(), ACCOUNT, "file-id", "revision").is_ok());
    }
    #[test]
    fn isolates_account_item_and_revision() {
        assert!(validate_filename(
            &path(),
            "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
            "file-id",
            "revision"
        )
        .is_err());
        assert!(validate_filename(&path(), ACCOUNT, "other-id", "revision").is_err());
        assert!(validate_filename(&path(), ACCOUNT, "file-id", "changed").is_err());
    }
    #[test]
    fn rejects_unsafe_names() {
        let path = path();
        let prefix = path.strip_suffix("photo.jpg").unwrap();
        for name in [
            "../secret",
            ".hidden",
            "folder/file",
            "bad\\path",
            "bad\nname",
            "",
        ] {
            assert!(
                validate_filename(&format!("{prefix}{name}"), ACCOUNT, "file-id", "revision")
                    .is_err()
            );
        }
    }
}
