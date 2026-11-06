//! Startup readiness is not a transferable final-effect authorization.
use anyhow::{ensure, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Clone, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Status {
    Unprovisioned,
    Recovering,
    Ready,
    Blocked,
}
static STATE: Mutex<(Status, Option<PathBuf>)> = Mutex::new((Status::Unprovisioned, None));

pub(crate) fn status() -> Status {
    STATE.lock().map(|s| s.0.clone()).unwrap_or(Status::Blocked)
}
pub(super) fn recovering(path: PathBuf) -> Result<()> {
    let mut state = STATE
        .lock()
        .map_err(|_| anyhow::anyhow!("C01 migration state unavailable"))?;
    ensure!(
        matches!(state.0, Status::Unprovisioned),
        "C01 startup already attempted"
    );
    *state = (Status::Recovering, Some(path));
    Ok(())
}
pub(super) fn finished(success: bool) {
    if let Ok(mut state) = STATE.lock() {
        state.0 = if success {
            Status::Ready
        } else {
            Status::Blocked
        };
    }
}
/// Effect/RPC owners must call this before new C01 work. Keep their existing
/// owner final-effect guards: Ready alone grants neither time nor membership.
pub(crate) fn require_ready(data_dir: &Path) -> Result<()> {
    let path = data_dir.canonicalize()?;
    let state = STATE
        .lock()
        .map_err(|_| anyhow::anyhow!("C01 migration state unavailable"))?;
    ensure!(
        matches!(state.0, Status::Ready) && state.1.as_ref() == Some(&path),
        crate::nostr_handshake::MIGRATION_REQUIRED
    );
    Ok(())
}
