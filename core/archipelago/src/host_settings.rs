//! Finite kiosk settings; no manager-provided shell assignment survives rendering.
use super::{now, open_at, protected};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;
use std::time::Duration;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) enum DisplayPreset {
    Auto,
    Large,
    Balanced,
    Native,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) enum GraphicsMode {
    Auto,
    Performance,
    Quality,
}

fn render(
    previous: &str,
    preset: Option<DisplayPreset>,
    graphics: Option<GraphicsMode>,
) -> Result<String> {
    let (mut old_preset, mut old_graphics) = (DisplayPreset::Auto, GraphicsMode::Auto);
    let (mut display_seen, mut graphics_seen) = (false, false);
    for line in previous
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
    {
        match line {
            "ARCHIPELAGO_KIOSK_TARGET_CSS_WIDTH=1280"
            | "ARCHIPELAGO_KIOSK_TARGET_CSS_WIDTH=1920"
            | "ARCHIPELAGO_KIOSK_SCALE=1" => {
                ensure!(!display_seen, "duplicate kiosk display setting");
                display_seen = true;
                old_preset = match line {
                    "ARCHIPELAGO_KIOSK_TARGET_CSS_WIDTH=1280" => DisplayPreset::Large,
                    "ARCHIPELAGO_KIOSK_TARGET_CSS_WIDTH=1920" => DisplayPreset::Balanced,
                    _ => DisplayPreset::Native,
                };
            }
            "KIOSK_GRAPHICS=performance" | "KIOSK_GRAPHICS=quality" => {
                ensure!(!graphics_seen, "duplicate kiosk graphics setting");
                graphics_seen = true;
                old_graphics = if line.ends_with("performance") {
                    GraphicsMode::Performance
                } else {
                    GraphicsMode::Quality
                };
            }
            _ => {
                anyhow::bail!("unrecognized kiosk settings preserved; external migration required")
            }
        }
    }
    let display = match preset.unwrap_or(old_preset) {
        DisplayPreset::Auto => "",
        DisplayPreset::Large => "ARCHIPELAGO_KIOSK_TARGET_CSS_WIDTH=1280\n",
        DisplayPreset::Balanced => "ARCHIPELAGO_KIOSK_TARGET_CSS_WIDTH=1920\n",
        DisplayPreset::Native => "ARCHIPELAGO_KIOSK_SCALE=1\n",
    };
    let graphics = match graphics.unwrap_or(old_graphics) {
        GraphicsMode::Auto => "",
        GraphicsMode::Performance => "KIOSK_GRAPHICS=performance\n",
        GraphicsMode::Quality => "KIOSK_GRAPHICS=quality\n",
    };
    Ok(format!("{display}{graphics}"))
}

pub(super) fn update(
    preset: Option<DisplayPreset>,
    graphics: Option<GraphicsMode>,
    end: Duration,
) -> Result<()> {
    let mut directory = File::open("/")?;
    for component in ["etc", "archipelago"] {
        directory = open_at(&directory, component, true)?;
        ensure!(
            protected(&directory.metadata()?),
            "unprotected kiosk settings ancestry"
        );
    }
    update_at(&directory, preset, graphics, end)
}

fn update_at(
    directory: &File,
    preset: Option<DisplayPreset>,
    graphics: Option<GraphicsMode>,
    end: Duration,
) -> Result<()> {
    ensure!(preset.is_some() || graphics.is_some(), "empty kiosk update");
    ensure!(now()? < end, "kiosk update expired");
    let name = c"kiosk-display.conf";
    let raw = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    let mut previous = String::new();
    if raw >= 0 {
        let file = unsafe { File::from_raw_fd(raw) };
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file()
                && metadata.nlink() == 1
                && metadata.len() <= 4096
                && protected(&metadata),
            "unsafe kiosk settings object"
        );
        file.take(4097).read_to_string(&mut previous)?;
        ensure!(previous.len() <= 4096, "kiosk settings grew beyond bound");
    } else {
        ensure!(
            std::io::Error::last_os_error().kind() == std::io::ErrorKind::NotFound,
            "kiosk settings open refused"
        );
    }
    let contents = render(&previous, preset, graphics)?;
    if contents == previous {
        return Ok(());
    }
    let temporary = std::ffi::CString::new(format!(".kiosk-display-{}", uuid::Uuid::new_v4()))?;
    let raw = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            temporary.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o644,
        )
    };
    ensure!(raw >= 0, "kiosk settings staging failed");
    let mut file = unsafe { File::from_raw_fd(raw) };
    let result = (|| -> Result<()> {
        ensure!(
            unsafe { libc::fchmod(file.as_raw_fd(), 0o644) } == 0,
            "kiosk settings mode failed"
        );
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        ensure!(now()? < end, "kiosk settings expired before replacement");
        ensure!(
            unsafe {
                libc::renameat(
                    directory.as_raw_fd(),
                    temporary.as_ptr(),
                    directory.as_raw_fd(),
                    name.as_ptr(),
                )
            } == 0,
            "kiosk settings replacement failed"
        );
        directory.sync_all()?;
        ensure!(now()? < end, "kiosk settings result expired");
        Ok(())
    })();
    // Only our unpredictable O_EXCL staging entry, never the existing settings.
    unsafe {
        libc::unlinkat(directory.as_raw_fd(), temporary.as_ptr(), 0);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    #[test]
    fn partial_update_preserves_other_setting_and_refuses_shell_text() {
        assert_eq!(
            render(
                "KIOSK_GRAPHICS=quality\n",
                Some(DisplayPreset::Native),
                None
            )
            .unwrap(),
            "ARCHIPELAGO_KIOSK_SCALE=1\nKIOSK_GRAPHICS=quality\n"
        );
        for old in [
            "KIOSK_GRAPHICS=$(id)",
            "OTHER=1",
            "KIOSK_GRAPHICS=quality\nKIOSK_GRAPHICS=performance",
        ] {
            assert!(render(old, Some(DisplayPreset::Auto), Some(GraphicsMode::Auto)).is_err());
        }
    }
    #[test]
    fn retained_settings_directory_preserves_foreign_aliases_and_unknown_content() {
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        let root = tempfile::tempdir().unwrap();
        let directory = File::open(root.path()).unwrap();
        let path = root.path().join("kiosk-display.conf");
        update_at(
            &directory,
            Some(DisplayPreset::Large),
            Some(GraphicsMode::Quality),
            now().unwrap() + Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "ARCHIPELAGO_KIOSK_TARGET_CSS_WIDTH=1280\nKIOSK_GRAPHICS=quality\n"
        );
        let alias = root.path().join("preserved");
        std::fs::hard_link(&path, &alias).unwrap();
        assert!(update_at(
            &directory,
            Some(DisplayPreset::Auto),
            None,
            now().unwrap() + Duration::from_secs(2)
        )
        .is_err());
        std::fs::remove_file(&path).unwrap();
        symlink(&alias, &path).unwrap();
        assert!(update_at(
            &directory,
            Some(DisplayPreset::Auto),
            None,
            now().unwrap() + Duration::from_secs(2)
        )
        .is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "operator-custom-setting=1\n").unwrap();
        assert!(update_at(
            &directory,
            Some(DisplayPreset::Auto),
            None,
            now().unwrap() + Duration::from_secs(2)
        )
        .is_err());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "operator-custom-setting=1\n"
        );
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 2);
    }
}
