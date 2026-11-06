//! Single protected journal owner. Adapters never leave this dedicated thread.
//! Installation is explicit trusted-launcher work, not activation/provisioning.
use super::*;
use crate::federation::platform_clock::{
    independent_driver::{self, Binding, IndependentFence, IndependentRecovery, PeerIdentity},
    PlatformClock,
};
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex, OnceLock};

type Bridge =
    storage_bridge::PendingStorageBridge<PlatformClock<IndependentRecovery>, IndependentFence>;
type Job = Box<dyn FnOnce(&mut Bridge) + Send>;
#[path = "pending_effects.rs"]
pub(crate) mod effects;
pub(crate) type SharedDecisionGuard = Arc<tokio::sync::MutexGuard<'static, ()>>;
pub(super) type SharedPendingGuard = Arc<tokio::sync::MutexGuard<'static, ()>>;
struct Owner {
    data_dir: PathBuf,
    jobs: mpsc::SyncSender<Option<Job>>,
    worker: Option<std::thread::JoinHandle<()>>,
    #[cfg(test)]
    fixture_process: Option<fixture::ServiceProcess>,
}
impl Drop for Owner {
    fn drop(&mut self) {
        let _ = self.jobs.send(None);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
static OWNER: OnceLock<Arc<Owner>> = OnceLock::new();
static INSTALL: Mutex<()> = Mutex::new(());

/// New empty-store initialization only; the native provisioner cannot import
/// plaintext or manufacture a recovered clock through this conversion.
pub(crate) fn empty_provisioning_snapshot(
    local: &str,
) -> Result<crate::federation::protected_storage::Snapshot> {
    snapshot_mapping::to_snapshot(&PendingRequestsFile::default(), local)
}

/// Explicit root-appointed legacy import only. Retain unsigned display rows as
/// unsigned rows; never manufacture signed requests, receipts or provenance.
/// Existing protected stores use authenticated recovery, not this conversion.
pub(crate) fn legacy_migration_snapshot(
    raw: &[u8],
    local: &str,
) -> Result<crate::federation::protected_storage::Snapshot> {
    let value: serde_json::Value = serde_json::from_slice(raw)?;
    let object = value.as_object().context("legacy migration document")?;
    anyhow::ensure!(
        object.len() == 1 && object.contains_key("requests"),
        "legacy migration cannot discard counters, protected history or unknown fields"
    );
    // Parse the original bytes into the typed DTO too: a Value-first conversion
    // would silently collapse duplicate known keys before serde can reject them.
    let file: PendingRequestsFile = serde_json::from_slice(raw)?;
    anyhow::ensure!(
        !file.requests.is_empty()
            && file
                .requests
                .iter()
                .all(|row| row.source_event_id.is_none())
            && serde_json::to_value(&file)? == value,
        "legacy migration requires exact nonempty unsigned history"
    );
    let snapshot = snapshot_mapping::to_snapshot(&file, local)?;
    let recovered = snapshot_mapping::from_snapshot(snapshot, local)?;
    anyhow::ensure!(
        serde_json::to_value(&recovered)? == value,
        "legacy migration round-trip differs"
    );
    snapshot_mapping::to_snapshot(&recovered, local)
}

pub(super) fn installed() -> bool {
    #[cfg(test)]
    if fixture::active().is_some() {
        return true;
    }
    OWNER.get().is_some()
}

pub(in crate::federation) fn installed_for(data_dir: &Path) -> bool {
    #[cfg(test)]
    if fixture::lookup(data_dir).is_some() {
        return true;
    }
    OWNER
        .get()
        .is_some_and(|owner| data_dir.canonicalize().ok().as_ref() == Some(&owner.data_dir))
}

/// Call once before serving handshake mutations, on an admitted blocking startup
/// thread. `snapshot_dir` is the ALREADY provisioned protected store; never R2.
/// The binding and key must come from trusted launcher configuration, not RPC,
/// environment discovery, or a restorable app manifest. No daemon is fabricated.
pub(crate) fn install_from_launcher(
    data_dir: PathBuf,
    snapshot_dir: PathBuf,
    key: [u8; 32],
    fd: OwnedFd,
    peer: PeerIdentity,
    binding: Binding,
) -> Result<()> {
    install_with_clock_refresh(data_dir, snapshot_dir, key, fd, peer, binding, None)
}

pub(crate) fn install_with_clock_refresh(
    data_dir: PathBuf,
    snapshot_dir: PathBuf,
    key: [u8; 32],
    fd: OwnedFd,
    peer: PeerIdentity,
    binding: Binding,
    refresh: Option<crate::c01_launcher::clock_refresh::Configuration>,
) -> Result<()> {
    let _install = INSTALL
        .lock()
        .map_err(|_| anyhow::anyhow!("C01 owner installation poisoned"))?;
    anyhow::ensure!(!installed(), "C01 owner already installed");
    migration::validate_binding(&binding)?;
    let data_dir = data_dir.canonicalize()?;
    let identity = data_dir.join("identity");
    let local = hex::encode(binding.local_identity);
    if let Some(config) = &refresh {
        config.validate()?;
    }
    let refresh_binding = binding.clone();
    let (jobs, receive) = mpsc::sync_channel::<Option<Job>>(1);
    let (ready, result) = mpsc::sync_channel(1);
    let worker = std::thread::Builder::new()
        .name("c01-journal".into())
        .spawn(move || {
            let recovered = (|| -> Result<Bridge> {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?;
                let (authority, fence) =
                    independent_driver::from_epoch_launcher(fd, peer, binding)?;
                storage_bridge::PendingStorageBridge::recover(
                    &snapshot_dir,
                    key,
                    local.clone(),
                    Some(PlatformClock::with_recovery(authority)),
                    Some(fence),
                    |file, _| {
                        runtime.block_on(migration::authenticate_journal(&identity, file, &local))
                    },
                )
                .map(|bridge| bridge.into_serial_owner())
            })();
            match recovered {
                Ok(mut bridge) => {
                    if ready.send(Ok(())).is_err() {
                        return;
                    }
                    run_serial_owner(&mut bridge, receive, refresh, peer, refresh_binding);
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            }
        })?;
    result.recv().context("C01 owner startup stopped")??;
    OWNER
        .set(Arc::new(Owner {
            data_dir,
            jobs,
            worker: Some(worker),
            #[cfg(test)]
            fixture_process: None,
        }))
        .map_err(|_| anyhow::anyhow!("C01 owner already installed"))?;
    Ok(())
}

fn run_serial_owner(
    bridge: &mut Bridge,
    receive: mpsc::Receiver<Option<Job>>,
    refresh: Option<crate::c01_launcher::clock_refresh::Configuration>,
    peer: PeerIdentity,
    binding: Binding,
) {
    loop {
        if let Some(config) = &refresh {
            let result = (|| -> Result<()> {
                if !bridge.clock_renewal_due()? {
                    return Ok(());
                }
                // Never block behind a transaction whose queued job owns this
                // lock. Such jobs are refused below without executing their work.
                let Ok(_guard) = PENDING_STORE_LOCK.try_lock() else {
                    return Ok(());
                };
                bridge.retire_clock_epoch()?;
                let mut attempt = crate::c01_launcher::clock_refresh::begin(config, peer)?;
                let (clock, fence) = independent_driver::from_epoch_launcher(
                    attempt.channel()?,
                    peer,
                    binding.clone(),
                )?;
                bridge.install_clock_epoch(PlatformClock::with_recovery(clock), fence)?;
                attempt.complete()?;
                Ok(())
            })();
            if let Err(error) = result {
                tracing::warn!("C01 clock-only handover blocked: {error:#}");
                crate::c01_launcher::clock_refresh::failed();
                break; // No automatic redispatch/regrant after uncertainty.
            }
        }
        match receive.recv_timeout(std::time::Duration::from_millis(25)) {
            Ok(Some(job)) => job(bridge),
            Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

fn owner(data_dir: Option<&Path>) -> Result<Arc<Owner>> {
    #[cfg(test)]
    if let Some(owner) = data_dir.and_then(fixture::lookup).or_else(|| {
        if data_dir.is_none() {
            fixture::active()
        } else {
            None
        }
    }) {
        return Ok(owner);
    }
    let owner = OWNER
        .get()
        .context(nostr_handshake::POLICY_PENDING)?
        .clone();
    if let Some(path) = data_dir {
        anyhow::ensure!(
            path.canonicalize()? == owner.data_dir,
            "C01 owner identity path mismatch"
        );
    }
    Ok(owner)
}

#[cfg(test)]
#[path = "pending_protected_fixture.rs"]
pub(crate) mod fixture;

async fn call<T: Send + 'static>(
    data_dir: &Path,
    work: impl FnOnce(&mut Bridge) -> Result<T> + Send + 'static,
) -> Result<T> {
    let (send, receive) = tokio::sync::oneshot::channel();
    owner(Some(data_dir))?
        .jobs
        .try_send(Some(Box::new(move |bridge| {
            // Revoke work cancelled while queued. After this check, work is allowed
            // to finish, but mutation/effect closures OWN their transaction guards.
            if send.is_closed() {
                return;
            }
            let result = if matches!(bridge.clock_renewal_due(), Ok(true)) {
                Err(anyhow::anyhow!(
                    "C01_CLOCK_REFRESH_PENDING: no work executed; retain original request/horizon"
                ))
            } else {
                work(bridge)
            };
            let _ = send.send(result);
        })))
        .map_err(|_| anyhow::anyhow!("C01 protected owner busy or unavailable"))?;
    receive.await.context("C01 protected owner stopped")?
}

async fn call_held<T: Send + 'static, H: Send + 'static>(
    data_dir: &Path,
    hold: H,
    work: impl FnOnce(&mut Bridge) -> Result<T> + Send + 'static,
) -> Result<T> {
    call(data_dir, move |bridge| {
        let _hold = hold;
        work(bridge)
    })
    .await
}

/// Readiness is identity/path scoped and evaluated by the actual worker against
/// its live clock, independent anchor and protected journal. It is not an effect
/// permit and does not require every retained historical request to remain live.
pub(crate) async fn require_ready(data_dir: &Path, expected_local_pubkey: &str) -> Result<()> {
    let selected = owner(Some(data_dir))?;
    let expected = nostr_sdk::prelude::PublicKey::from_hex(expected_local_pubkey)?.to_hex();
    anyhow::ensure!(
        expected == expected_local_pubkey,
        "C01 readiness identity is not canonical"
    );
    use nostr_sdk::prelude::FromBech32;
    let actual = nostr_handshake::own_npub(&selected.data_dir.join("identity"))
        .await?
        .context("C01 readiness identity unavailable")?;
    anyhow::ensure!(
        nostr_sdk::prelude::PublicKey::from_bech32(&actual)?.to_hex() == expected,
        "C01 readiness identity changed"
    );
    call(&selected.data_dir, move |bridge| {
        bridge.require_ready(&expected)
    })
    .await
}

pub(in crate::federation) async fn snapshot(data_dir: &Path) -> Result<PendingRequestsFile> {
    call(data_dir, |bridge| bridge.snapshot()).await
}

pub(super) async fn inspect_time(data_dir: &Path) -> Result<u64> {
    call(data_dir, |bridge| bridge.inspect_time()).await
}

#[cfg(test)]
pub(crate) async fn fixture_clock_refresh_seed(data_dir: &Path) -> Result<()> {
    call(data_dir, |bridge| {
        bridge.fixture_clock_refresh_seed();
        Ok(())
    })
    .await
}
#[cfg(test)]
pub(crate) async fn fixture_clock_refresh_evidence(data_dir: &Path) -> Result<serde_json::Value> {
    call(data_dir, |bridge| bridge.fixture_clock_refresh_evidence()).await
}
#[cfg(test)]
pub(crate) async fn fixture_clock_refresh_effect(
    data_dir: &Path,
    key: String,
    horizon: crate::federation::clock_fence::OriginalHorizon,
    uncertain: bool,
) -> Result<()> {
    // Same transaction lock/normal queue as real protected caller operations.
    let hold = PENDING_STORE_LOCK.lock().await;
    call_held(data_dir, hold, move |bridge| {
        bridge.fixture_clock_refresh_effect(&key, horizon, uncertain)
    })
    .await
}

pub(super) async fn acceptance_retryable(
    data_dir: &Path,
    request_id: String,
    decision_id: String,
    guard: SharedPendingGuard,
) -> Result<bool> {
    call_held(data_dir, guard, move |bridge| {
        bridge.acceptance_retryable(&request_id, &decision_id)
    })
    .await
}

pub(super) async fn recovery_required(data_dir: &Path) -> Result<Vec<String>> {
    call(data_dir, |bridge| bridge.recovery_required()).await
}

/// Admission only. Existing synchronous callers cannot obtain a transferable
/// final-effect permit. The real effect must use `at_final_publication` below.
pub(super) fn validated_time() -> Result<u64> {
    let (send, receive) = mpsc::sync_channel(1);
    owner(None)?
        .jobs
        .try_send(Some(Box::new(move |bridge| {
            let _ = send.send(bridge.validated_time());
        })))
        .map_err(|_| anyhow::anyhow!("C01 protected owner busy or unavailable"))?;
    receive.recv().context("C01 protected owner stopped")?
}

pub(super) async fn persist(
    data_dir: &Path,
    file: &PendingRequestsFile,
    guard: SharedPendingGuard,
) -> Result<()> {
    // Caller holds the pending transaction mutex through these authentication
    // awaits. Authenticate content before moving it onto the storage thread.
    let local = nostr_handshake::own_npub(&data_dir.join("identity"))
        .await?
        .context("C01 local identity unavailable")?;
    use nostr_sdk::prelude::FromBech32;
    let local = nostr_sdk::prelude::PublicKey::from_bech32(&local)?.to_hex();
    migration::authenticate_journal(&data_dir.join("identity"), file, &local).await?;
    let candidate = file.clone();
    call_held(data_dir, guard, move |bridge| {
        bridge.persist_authenticated(candidate)
    })
    .await
}

/// The caller holds PENDING_STORE_LOCK. Key loading finishes BEFORE the owner
/// performs any final cryptographic boundary. No future is run inside the gate.
pub(super) async fn prepare_command(
    data_dir: &Path,
    command: Command,
    _: u64,
    guard: SharedPendingGuard,
) -> Result<(PendingPeerRequest, Event)> {
    let mut secret = tokio::fs::read_to_string(data_dir.join("identity/nostr_secret")).await?;
    let keys = nostr_sdk::prelude::Keys::parse(secret.trim())?;
    zeroize::Zeroize::zeroize(&mut secret);
    call_held(data_dir, guard, move |bridge| {
        preparation::prepare_command(bridge, keys, command)
    })
    .await
}

/// Caller retains lifecycle/removal and outbound-decision ownership. The code
/// is Observer-only, generated once and retained encrypted in the exact inbound
/// generation before being returned. This replaces an async create_invite call
/// for C01; it does not write the legacy plaintext invitation ledger.
pub(crate) async fn mint_invitation(
    data_dir: &Path,
    row_id: String,
    input: MintInput,
    decision_guard: SharedDecisionGuard,
) -> Result<String> {
    let pending = PENDING_STORE_LOCK.lock().await;
    call_held(data_dir, (pending, decision_guard), move |bridge| {
        preparation::mint(bridge, &row_id, input)
    })
    .await
}

pub(super) async fn prepare_decision(
    data_dir: &Path,
    row_id: String,
    decision: PeerDecision,
    guard: SharedPendingGuard,
) -> Result<Event> {
    let mut secret = tokio::fs::read_to_string(data_dir.join("identity/nostr_secret")).await?;
    let keys = nostr_sdk::prelude::Keys::parse(secret.trim())?;
    zeroize::Zeroize::zeroize(&mut secret);
    call_held(data_dir, guard, move |bridge| {
        preparation::prepare_decision(bridge, keys, &row_id, decision)
    })
    .await
}

/// Integration API for the transport owner's FINAL synchronous send boundary.
/// Retain lifecycle/removal and outbound-decision guards across this await; do
/// not enqueue/spawn an asynchronous send from `publish`. A unit result is not
/// a remote-delivery receipt. Failed/uncertain effects freeze the owner.
pub(crate) async fn at_final_publication(
    data_dir: &Path,
    request_id: String,
    event_id: String,
    publish: impl FnOnce() -> Result<()> + Send + 'static,
) -> Result<()> {
    let pending = PENDING_STORE_LOCK.lock().await;
    call_held(data_dir, pending, move |bridge| {
        bridge.final_effect(&request_id, &event_id, publish)
    })
    .await
}

/// Final synchronous membership application, after the authenticated remote
/// decision was durably recorded as Accepting. A recovered/previously consumed
/// Accepting record can only be reconciled with complete_acceptance, never grant
/// again. Caller keeps lifecycle/removal and outbound-decision ownership.
pub(crate) async fn at_final_membership(
    data_dir: &Path,
    request_id: String,
    decision_id: String,
    apply: impl FnOnce() -> Result<()> + Send + 'static,
) -> Result<()> {
    let pending = PENDING_STORE_LOCK.lock().await;
    call_held(data_dir, pending, move |bridge| {
        bridge.final_membership(&request_id, &decision_id, apply)
    })
    .await
}

#[cfg(test)]
#[path = "pending_owner_cancellation_tests.rs"]
mod cancellation_tests;
