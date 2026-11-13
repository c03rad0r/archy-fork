//! Process-local, owner-session and installed-app bound film capabilities.
use super::{film_buyer::Allowance, film_publication::Publication};
use crate::container::registration_pin::InstalledAppContext;
use anyhow::{Context, Result};
use rand::RngCore;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};
#[derive(Clone)]
pub(crate) struct Entry {
    pub allowance: Allowance,
    pub publication: Publication,
    pub onion: String,
    pub context: InstalledAppContext,
    session: blake3::Hash,
    until: Instant,
    pub active: Arc<AtomicBool>,
    pub cancelled: Arc<AtomicBool>,
    pub approved: bool,
}
fn entries() -> &'static Mutex<HashMap<String, Entry>> {
    static ENTRIES: OnceLock<Mutex<HashMap<String, Entry>>> = OnceLock::new();
    ENTRIES.get_or_init(Default::default)
}
pub(crate) fn issue(
    allowance: Allowance,
    publication: Publication,
    onion: String,
    context: InstalledAppContext,
    session: &str,
) -> Result<String> {
    let mut map = entries()
        .lock()
        .map_err(|_| anyhow::anyhow!("Film sessions unavailable"))?;
    map.retain(|_, e| Instant::now() < e.until);
    anyhow::ensure!(map.len() < 256, "Too many film sessions");
    let mut random = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut random);
    let handle = hex::encode(random);
    map.insert(
        handle.clone(),
        Entry {
            allowance,
            publication,
            onion,
            context,
            session: blake3::hash(session.as_bytes()),
            until: Instant::now() + Duration::from_secs(86400),
            active: Arc::new(AtomicBool::new(false)),
            cancelled: Arc::new(AtomicBool::new(true)),
            approved: false,
        },
    );
    Ok(handle)
}
pub(crate) fn lookup(handle: &str, session: &str, context: &InstalledAppContext) -> Result<Entry> {
    let map = entries()
        .lock()
        .map_err(|_| anyhow::anyhow!("Film sessions unavailable"))?;
    let e = map.get(handle).context("Reopen original film allowance")?;
    anyhow::ensure!(
        Instant::now() < e.until
            && e.session == blake3::hash(session.as_bytes())
            && &e.context == context,
        "Film session changed"
    );
    Ok(e.clone())
}
pub(crate) fn activate(handle: &str, session: &str, context: &InstalledAppContext) -> Result<()> {
    lookup(handle, session, context)?;
    let mut map = entries()
        .lock()
        .map_err(|_| anyhow::anyhow!("Film sessions unavailable"))?;
    let e = map.get_mut(handle).context("Film session missing")?;
    e.approved = true;
    e.cancelled.store(false, Ordering::SeqCst);
    e.active.store(true, Ordering::SeqCst);
    Ok(())
}
pub(crate) fn stop(handle: &str, session: &str, context: &InstalledAppContext) -> Result<()> {
    let e = lookup(handle, session, context)?;
    e.active.store(false, Ordering::SeqCst);
    e.cancelled.store(true, Ordering::SeqCst);
    Ok(())
}
pub(crate) fn playlist(e: &Entry) -> Result<String> {
    e.allowance.manifest.validate()?;
    let target = e
        .allowance
        .manifest
        .segments
        .iter()
        .map(|s| s.duration_micros.div_ceil(1_000_000))
        .max()
        .unwrap();
    let mut s=format!("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{target}\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n");
    for (i, seg) in e.allowance.manifest.segments.iter().enumerate() {
        s.push_str(&format!(
            "#EXTINF:{}.{:06},\n{i}.ts\n",
            seg.duration_micros / 1_000_000,
            seg.duration_micros % 1_000_000
        ));
    }
    s.push_str("#EXT-X-ENDLIST\n");
    Ok(s)
}
