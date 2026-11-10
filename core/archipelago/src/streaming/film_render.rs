//! Rebuild an HLS rendition from the exact verified original, preserving the
//! uploaded file and existing app renders. Only completed immutable outputs are used.
use super::{
    film::{Manifest, Policy, Segment},
    film_source::Preparation,
};
use crate::{
    app_master_admission::{self, Binding},
    identity::NodeIdentity,
    media_registration::{self as io, InstallationPin, Limits},
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{atomic::AtomicBool, Mutex, OnceLock},
    time::{Duration, Instant},
};
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rendition {
    binding: String,
    segments: Vec<Segment>,
}
fn jobs() -> &'static Mutex<HashMap<String, Option<String>>> {
    static JOBS: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
    JOBS.get_or_init(Default::default)
}
fn read(dir: &std::fs::File) -> Result<Option<Rendition>> {
    let mut f = match io::open_at(
        dir,
        "native-render.json",
        libc::O_RDONLY | libc::O_NONBLOCK,
        0,
    ) {
        Ok(f) => f,
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(None)
        }
        Err(e) => return Err(e),
    };
    anyhow::ensure!(
        f.metadata()?.is_file() && f.metadata()?.len() <= 32 * 1024 * 1024,
        "Invalid retained rendition"
    );
    let mut b = Vec::new();
    Read::by_ref(&mut f)
        .take(32 * 1024 * 1024 + 1)
        .read_to_end(&mut b)?;
    Ok(Some(serde_json::from_slice(&b)?))
}
fn render(
    data: PathBuf,
    source: PathBuf,
    target: PathBuf,
    key: String,
    binding: String,
) -> Result<()> {
    let cancelled = AtomicBool::new(false);
    let limits = Limits {
        max_bytes: 256 * 1024 * 1024,
        cancelled: &cancelled,
    };
    let root = io::open_directory(&data)?;
    let cache = io::private_directory(&root, "metered-film-cache")?;
    let dir = io::private_directory(&cache, &key)?;
    io::lock_operation(&dir, &limits, Instant::now() + Duration::from_secs(30))?;
    if read(&dir)?.is_some() {
        return Ok(());
    }
    let estimate = std::fs::metadata(&source)?
        .len()
        .saturating_mul(8)
        .max(1024 * 1024 * 1024)
        .min(16 * 1024 * 1024 * 1024);
    let budget_limits = Limits {
        max_bytes: 16 * 1024 * 1024 * 1024,
        cancelled: &cancelled,
    };
    let reservation = crate::snapshot_budget::reserve(
        &data,
        &format!("film-native:{key}"),
        estimate,
        crate::snapshot_budget::DEFAULT_MAX_TOTAL_BYTES,
        crate::snapshot_budget::DEFAULT_MIN_FREE_BYTES,
        &budget_limits,
    )?;
    let temp = tempfile::Builder::new()
        .prefix(".render-")
        .tempdir_in(&target)?;
    let format = match source.extension().and_then(|v| v.to_str()) {
        Some("webm") => "matroska",
        Some("mp4" | "mov" | "m4v") => "mov",
        _ => anyhow::bail!("Unsupported original format"),
    };
    let mut child = Command::new("/usr/bin/ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-threads",
            "2",
            "-protocol_whitelist",
            "file",
            "-f",
            format,
            "-i",
        ])
        .arg(&source)
        .args([
            "-map",
            "0:v:0",
            "-map",
            "0:a:0?",
            "-c:v",
            "libx264",
            "-threads",
            "2",
            "-filter_threads",
            "1",
            "-preset",
            "veryfast",
            "-crf",
            "22",
            "-pix_fmt",
            "yuv420p",
            "-force_key_frames",
            "expr:gte(t,n_forced*6)",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-f",
            "hls",
            "-hls_time",
            "6",
            "-hls_playlist_type",
            "vod",
            "-hls_segment_filename",
        ])
        .arg(temp.path().join("seg_%03d.ts"))
        .arg(temp.path().join("file.m3u8"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            anyhow::ensure!(status.success(), "Original film rendering failed");
            break;
        }
        let used = std::fs::read_dir(temp.path()).map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .filter_map(|e| e.metadata().ok())
                .map(|m| m.len())
                .fold(0u64, u64::saturating_add)
        });
        if used.is_err()
            || used.unwrap_or(u64::MAX) > estimate
            || started.elapsed() > Duration::from_secs(3600)
        {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("Original film rendering timed out")
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let playlist = std::fs::read_to_string(temp.path().join("file.m3u8"))?;
    anyhow::ensure!(
        playlist.len() <= 4 * 1024 * 1024 && playlist.contains("#EXT-X-ENDLIST"),
        "Incomplete rendition"
    );
    let mut segments = Vec::new();
    let mut duration = None;
    let mut total = 0u64;
    for line in playlist.lines() {
        if let Some(v) = line.strip_prefix("#EXTINF:") {
            let seconds = v.trim_end_matches(',').parse::<f64>()?;
            anyhow::ensure!(
                seconds.is_finite() && seconds > 0.0 && seconds <= 3600.0,
                "Invalid rendered duration"
            );
            duration = Some((seconds * 1e6).round() as u64);
        } else if !line.is_empty() && !line.starts_with('#') {
            let name = format!("seg_{:03}.ts", segments.len());
            anyhow::ensure!(
                line == name && segments.len() < 100_000,
                "Invalid rendered segment"
            );
            let mut file = std::fs::File::open(temp.path().join(&name))?;
            let (hash, size) = io::hash_file(&mut file, None, &limits, &mut |_| Ok(()))?;
            total = total.checked_add(size).context("Rendition too large")?;
            anyhow::ensure!(total <= estimate, "Rendition exceeds reservation");
            let mut existing = io::open_at(&dir, &name, libc::O_RDONLY | libc::O_NONBLOCK, 0).ok();
            if let Some(ref mut prior) = existing {
                anyhow::ensure!(
                    io::hash_file(prior, None, &limits, &mut |_| Ok(()))? == (hash.clone(), size),
                    "Retained segment differs; preserve original"
                )
            } else {
                use std::io::{Seek, SeekFrom};
                file.seek(SeekFrom::Start(0))?;
                let mut pending = super::film_pending::create(&dir)?;
                std::io::copy(&mut file, &mut pending.file)?;
                pending
                    .file
                    .set_permissions(std::fs::Permissions::from_mode(0o400))?;
                pending.file.sync_all()?;
                io::publish_file(&dir, &pending.name, &name)?;
            }
            segments.push(Segment {
                sha256: hash,
                size,
                duration_micros: duration.take().context("Missing segment duration")?,
            });
        }
    }
    anyhow::ensure!(!segments.is_empty(), "Empty rendition");
    let output = Rendition { binding, segments };
    let mut pending = super::film_pending::create(&dir)?;
    pending.file.write_all(&serde_json::to_vec(&output)?)?;
    pending
        .file
        .set_permissions(std::fs::Permissions::from_mode(0o400))?;
    pending.file.sync_all()?;
    io::publish_file(&dir, &pending.name, "native-render.json")?;
    dir.sync_all()?;
    reservation.finish(&budget_limits)?;
    Ok(())
}
pub(crate) async fn prepare(
    data: &Path,
    identity: &NodeIdentity,
    pin: &InstallationPin,
    binding: &Binding,
    policy: Policy,
    limits: &Limits<'_>,
) -> Result<Preparation> {
    binding.validate(pin)?;
    policy.validate()?;
    let binding_hash = binding.hash()?;
    let key = hex::encode(Sha256::digest(format!(
        "archipelago-native-film-render-v1:{binding_hash}"
    )));
    let root = io::open_directory(data)?;
    let cache = io::private_directory(&root, "metered-film-cache")?;
    let dir = io::private_directory(&cache, &key)?;
    let target = data.join("metered-film-cache").join(&key);
    if let Some(r) = read(&dir)? {
        anyhow::ensure!(
            r.binding == binding_hash,
            "Original rendition source changed"
        );
        let manifest = Manifest {
            film_key: super::film::film_key(
                &binding.node_did,
                &binding.app_audience,
                &binding.producer,
                &binding.asset.project_id,
                &binding.sha256,
            )?,
            source_sha256: binding.sha256.clone(),
            policy,
            segments: r.segments,
        };
        manifest.validate()?;
        return Ok(Preparation::Ready {
            manifest,
            directory: target,
        });
    }
    {
        let map = jobs()
            .lock()
            .map_err(|_| anyhow::anyhow!("Renderer unavailable"))?;
        if let Some(error) = map.get(&key) {
            if let Some(error) = error {
                anyhow::bail!("{error}")
            }
            return Ok(Preparation::Preparing {
                completed_segments: 0,
                total_segments: 1,
            });
        }
        anyhow::ensure!(
            map.values().filter(|v| v.is_none()).count() < 2,
            "Renderer busy"
        );
    }
    let source = app_master_admission::cache_source(
        data,
        identity,
        pin,
        binding,
        chrono::Utc::now().timestamp().try_into()?,
        limits,
    )
    .await?;
    {
        let mut map = jobs()
            .lock()
            .map_err(|_| anyhow::anyhow!("Renderer unavailable"))?;
        if map.contains_key(&key) {
            return Ok(Preparation::Preparing {
                completed_segments: 0,
                total_segments: 1,
            });
        }
        map.insert(key.clone(), None);
    }
    let data = data.to_owned();
    std::thread::spawn(move || {
        let result = render(data, source, target, key.clone(), binding_hash);
        if let Ok(mut map) = jobs().lock() {
            match result {
                Ok(()) => {
                    map.remove(&key);
                }
                Err(_) => {
                    map.insert(
                        key,
                        Some("Original film rendering failed; preserve the saved source".into()),
                    );
                }
            }
        }
    });
    Ok(Preparation::Preparing {
        completed_segments: 0,
        total_segments: 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn film_native_rendition_preserves_original_and_reuses_completed_segments() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("original.mp4");
        let status = Command::new("/usr/bin/ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=64x64:r=10",
                "-t",
                "0.4",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(status.success());
        let original = std::fs::read(&source).unwrap();
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o400)).unwrap();
        let data = root.path().to_owned();
        let d = io::open_directory(&data).unwrap();
        let cache = io::private_directory(&d, "metered-film-cache").unwrap();
        let key = "ab".repeat(32);
        let dir = io::private_directory(&cache, &key).unwrap();
        let target = data.join("metered-film-cache").join(&key);
        render(
            data.clone(),
            source.clone(),
            target.clone(),
            key.clone(),
            "bound-source".into(),
        )
        .unwrap();
        let first = read(&dir).unwrap().unwrap();
        assert_eq!(first.binding, "bound-source");
        assert!(!first.segments.is_empty());
        let segment = std::fs::read(target.join("seg_000.ts")).unwrap();
        assert_eq!(
            hex::encode(Sha256::digest(&segment)),
            first.segments[0].sha256
        );
        render(
            data,
            source.clone(),
            target.clone(),
            key,
            "bound-source".into(),
        )
        .unwrap();
        assert_eq!(std::fs::read(&source).unwrap(), original);
        assert_eq!(std::fs::read(target.join("seg_000.ts")).unwrap(), segment);
    }
}
