//! Service-owned lifetime for the dedicated poll. No transport or cleanup task
//! is owned by an HTTP future. This is not activation or runtime qualification.
#[cfg(test)]
#[path = "handshake_lifecycle_tests.rs"]
mod lifecycle_tests;
use super::*;
use futures_util::FutureExt;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::{oneshot, watch, Notify};
use tokio::task::JoinHandle;

type Reply = Result<Vec<IncomingHandshake>>;

#[derive(Default)]
struct OwnerState {
    closing: bool,
    unresolved: bool,
    slot: Option<Arc<PollSlot>>,
    // One retained outcome, not an unbounded history or waiter queue.
    last_failure: Option<String>,
}

struct SharedOwner {
    state: Mutex<OwnerState>,
    wake: Notify,
    stop: watch::Sender<bool>,
}
impl SharedOwner {
    fn close(&self) {
        // Same lock as admit: after this point no resource may be registered.
        self.state.lock().unwrap_or_else(|e| e.into_inner()).closing = true;
        self.stop.send_replace(true);
        self.wake.notify_one();
    }
    fn unresolved(&self, failure: &str) {
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.unresolved = true;
            state.last_failure.get_or_insert_with(|| failure.to_owned());
        }
        self.close();
    }
    fn failure(&self, failure: &str) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_failure
            .get_or_insert_with(|| failure.to_owned());
    }
}

/// RpcHandler receives admission only. Default constructors are unprovisioned;
/// they cannot start a hidden supervisor or reconstruct the service capability.
#[derive(Clone, Default)]
pub(crate) struct HandshakeAdmission {
    owner: Option<Arc<SharedOwner>>,
}

pub(crate) struct HandshakeLifecycle {
    owner: Arc<SharedOwner>,
    supervisor: tokio::sync::Mutex<Option<JoinHandle<()>>>,
}
impl HandshakeLifecycle {
    pub(crate) fn start() -> Self {
        let (stop, _) = watch::channel(false);
        let owner = Arc::new(SharedOwner {
            state: Mutex::new(OwnerState::default()),
            wake: Notify::new(),
            stop,
        });
        let retained = owner.clone();
        let supervisor = tokio::spawn(async move { supervise(retained).await });
        Self {
            owner,
            supervisor: tokio::sync::Mutex::new(Some(supervisor)),
        }
    }
    pub(crate) fn admission(&self) -> HandshakeAdmission {
        HandshakeAdmission {
            owner: Some(self.owner.clone()),
        }
    }
    pub(crate) fn subscribe_stop(&self) -> watch::Receiver<bool> {
        self.owner.stop.subscribe()
    }
    pub(crate) fn close(&self) {
        self.owner.close();
    }

    pub(crate) async fn join(&self) -> Result<()> {
        self.close();
        // Await by mutable reference. Cancelling the join waiter does not take
        // or detach the stored handle; the next waiter observes the same join.
        let mut handle = self.supervisor.lock().await;
        while let Some(task) = handle.as_mut() {
            let joined = task.await;
            // Store consumption before another suspension. A cancelled waiter
            // must not poll a completed JoinHandle twice or erase its failure.
            *handle = None;
            if let Err(error) = joined {
                self.owner.unresolved(&format!("supervisor join: {error}"));
                tracing::error!("STOPPING/cleanup-unresolved: handshake supervisor failed");
                let owner = self.owner.clone();
                // Publish the replacement driver in service storage before the
                // next await. Waiters only borrow its handle, never own cleanup.
                // The same loop also retains recovery after another JoinError.
                *handle = Some(tokio::spawn(async move {
                    let slot = owner
                        .state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .slot
                        .clone();
                    if let Some(slot) = slot {
                        let _cleanup = AssertUnwindSafe(cleanup_slot(&slot)).catch_unwind().await;
                    }
                    // Cleanup progress cannot repair lost supervisor evidence.
                    // Keep owner/slot/exclusion and sticky STOPPING even when
                    // cleanup returns or panics; never report successful stop.
                    std::future::pending::<()>().await;
                    drop(owner);
                }));
            }
        }
        let unresolved = {
            let state = self.owner.state.lock().unwrap_or_else(|e| e.into_inner());
            state.unresolved || state.slot.is_some()
        };
        if unresolved {
            tracing::error!("STOPPING/cleanup-unresolved: retained handshake lifetime");
            std::future::pending::<()>().await;
        }
        Ok(())
    }
}
impl Drop for HandshakeLifecycle {
    fn drop(&mut self) {
        // A cancellation notification, NEVER a join or successful teardown.
        // The supervisor still owns SharedOwner and the admitted resource slot.
        self.owner.close();
    }
}

struct PollSlot {
    // Critically outside every collection/cleanup future (including unwinding).
    transport: PollTransport,
    resources: tokio::sync::Mutex<PollResources>,
    reply: tokio::sync::Mutex<Option<oneshot::Sender<Reply>>>,
}

pub(super) struct PollResources {
    pub(super) identity_dir: PathBuf,
    pub(super) relays: Vec<String>,
    pub(super) proxy: Option<String>,
    pub(super) since: Option<Timestamp>,
    pub(super) keys: Option<Keys>,
    pub(super) snapshot: Option<HandshakeSnapshot>,
    pub(super) client: Option<Client>,
    pub(super) notifications: Option<tokio::sync::broadcast::Receiver<RelayPoolNotification>>,
    pub(super) relay_owners: HandshakeRelayOwners,
    pub(super) connect_started: bool,
    pub(super) events: Vec<Event>,
    pub(super) handshakes: Vec<IncomingHandshake>,
    pub(super) collection: Result<(), Failure>,
    pub(super) cleanup_done: bool,
    pub(super) cleanup_result: Result<(), Failure>,
    // Not constructible by the caller and not transferable between polls.
    quiescence: Option<Quiescence>,
}

/// Ownership completion, not protocol success. Only cleanup_slot constructs it;
/// release also requires the same slot's collection and transport finish results.
pub(super) struct Quiescence(());

impl HandshakeAdmission {
    pub(crate) async fn poll(
        &self,
        identity_dir: &Path,
        relays: &[String],
        tor_proxy: Option<&str>,
        since: Option<Timestamp>,
    ) -> Reply {
        require_activation_for(identity_dir.parent().context("C01 identity root missing")?).await?;
        // No await between entering admit and publishing the service-owned slot.
        let reply = self.admit(identity_dir, relays, tor_proxy, since)?;
        reply
            .await
            .map_err(|_| anyhow::anyhow!(Failure::WorkerCancelled))?
    }

    fn admit(
        &self,
        identity_dir: &Path,
        relays: &[String],
        tor_proxy: Option<&str>,
        since: Option<Timestamp>,
    ) -> Result<oneshot::Receiver<Reply>> {
        let owner = self.owner.as_ref().ok_or(Failure::Sealed)?;
        let mut state = owner.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closing {
            return Err(Failure::Sealed.into());
        }
        if state.slot.is_some() {
            return Err(Failure::PollAlreadyActive.into());
        }
        // Validate borrowed relay configuration before copying it. No SDK work,
        // snapshot or transport exists before winning the admission lock.
        let snapshot = HandshakeSnapshot::new(relays)?;
        let transport = HANDSHAKE_TRANSPORT
            .get_or_init(IdentityTransport::default)
            .begin()?;
        snapshot.freeze(&transport)?;
        let (reply, receiver) = oneshot::channel();
        state.slot = Some(Arc::new(PollSlot {
            transport,
            resources: tokio::sync::Mutex::new(PollResources {
                identity_dir: identity_dir.to_owned(),
                relays: relays.to_vec(),
                proxy: tor_proxy.map(str::to_owned),
                since,
                keys: None,
                snapshot: Some(snapshot),
                client: None,
                notifications: None,
                relay_owners: HandshakeRelayOwners::default(),
                connect_started: false,
                events: Vec::new(),
                handshakes: Vec::new(),
                collection: Ok(()),
                cleanup_done: false,
                cleanup_result: Ok(()),
                quiescence: None,
            }),
            reply: tokio::sync::Mutex::new(Some(reply)),
        }));
        drop(state);
        owner.wake.notify_one();
        Ok(receiver)
    }
}

async fn stopping(stop: &mut watch::Receiver<bool>) {
    loop {
        if *stop.borrow_and_update() {
            return;
        }
        if stop.changed().await.is_err() {
            return;
        }
    }
}

async fn supervise(owner: Arc<SharedOwner>) {
    loop {
        // Notify stores a permit: close/admit between this snapshot and wait
        // cannot be lost. There is exactly one supervisor, no waiter mailbox.
        let slot = {
            let state = owner.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.slot.is_none() && state.closing {
                return;
            }
            state.slot.clone()
        };
        let Some(slot) = slot else {
            owner.wake.notified().await;
            continue;
        };
        let outcome = AssertUnwindSafe(run_slot(&owner, &slot))
            .catch_unwind()
            .await;
        match outcome {
            Ok(Ok(())) => {
                // run_slot proved ownership terminal (not protocol success).
                let mut state = owner.state.lock().unwrap_or_else(|e| e.into_inner());
                state.slot = None;
            }
            Ok(Err(error)) => {
                owner.unresolved(&error.to_string());
                tracing::error!(
                    "STOPPING/cleanup-unresolved: handshake cleanup could not prove ownership"
                );
                // All returned-error joins were attempted. Sticky native join
                // failure has no retry-to-success path; retain resources and
                // exclusion. Pending joins never reach this branch at all.
                std::future::pending::<()>().await;
            }
            Err(_) => {
                owner.unresolved("handshake worker panic");
                tracing::error!("STOPPING/cleanup-unresolved: handshake worker panic");
                // Resource storage survives unwind. Even failure recording may
                // encounter a poisoned transport lock; keep that unwind inside
                // the supervisor boundary too. No cancellation races cleanup.
                let _cleanup = AssertUnwindSafe(async {
                    slot.transport.fail(Failure::WorkerCancelled);
                    cleanup_slot(&slot).await
                })
                .catch_unwind()
                .await;
                std::future::pending::<()>().await;
            }
        }
    }
}

async fn run_slot(owner: &SharedOwner, slot: &PollSlot) -> Result<(), Failure> {
    let mut reply = slot.reply.lock().await;
    let sender = reply.as_mut().ok_or(Failure::WorkerCancelled)?;
    let mut stop = owner.stop.subscribe();
    {
        let mut resources = slot.resources.lock().await;
        // Cancellation wins even before the first collection poll. Only this
        // subfuture is discarded; every resource it mutates stays in the slot.
        let collection = tokio::select! {
            biased;
            _ = sender.closed() => Err(Failure::WorkerCancelled),
            _ = stopping(&mut stop) => Err(Failure::WorkerCancelled),
            result = collect_handshake_snapshot(&mut resources, &slot.transport) => result,
        };
        resources.collection = collection;
        if let Err(error) = collection {
            slot.transport.fail(error);
            resources.handshakes.clear();
            let first = slot.transport.finish().err().unwrap_or(error);
            owner.failure(&first.to_string());
        }
    }
    // No cancellation select, timeout, abort, spawn or detached join here.
    cleanup_slot(slot).await?;
    let mut resources = slot.resources.lock().await;
    // Late request loss / stop cannot publish a batch or trigger caller effects.
    // Serialize this last decision with close(). send is synchronous.
    let mut state = owner.state.lock().unwrap_or_else(|e| e.into_inner());
    if state.closing || sender.is_closed() {
        slot.transport.fail(Failure::WorkerCancelled);
        resources.handshakes.clear();
        state
            .last_failure
            .get_or_insert_with(|| Failure::WorkerCancelled.to_string());
        return Ok(()); // ownership terminal, cancellation is not protocol success
    }
    let batch = std::mem::take(&mut resources.handshakes);
    let result = release_handshake_batch(
        resources.collection,
        resources.cleanup_result,
        require_sdk_task_join(resources.quiescence.as_ref()),
        batch,
    )
    .map_err(anyhow::Error::from);
    if let Err(error) = &result {
        state.last_failure.get_or_insert_with(|| error.to_string());
    }
    if let Some(sender) = reply.take() {
        // Receiver may disappear between is_closed and send. send returns the
        // undelivered value; no caller effects can follow a dropped receiver.
        if sender.send(result).is_err() {
            slot.transport.fail(Failure::WorkerCancelled);
            state
                .last_failure
                .get_or_insert_with(|| Failure::WorkerCancelled.to_string());
        }
    }
    Ok(())
}

async fn cleanup_slot(slot: &PollSlot) -> Result<(), Failure> {
    let mut resources = slot.resources.lock().await;
    if resources.cleanup_done {
        return Ok(());
    }
    slot.transport.seal();
    let PollResources {
        client,
        notifications,
        relay_owners,
        connect_started,
        snapshot,
        events,
        cleanup_result,
        cleanup_done,
        ..
    } = &mut *resources;
    if let Some(client) = client.as_ref() {
        if !*connect_started {
            // A cancelled add/prepare can leave a partial pool, but no connect
            // was started. Adopt EVERY actual handle before any next await.
            // Frozen expected pairs are not reduced to this partial set.
            relay_owners.relays = client.pool().all_relays().await.into_values().collect();
            relay_owners.relays.sort_by(|a, b| a.url().cmp(b.url()));
            relay_owners.attempted = true;
            let mut all_owned = true;
            #[cfg(not(target_arch = "wasm32"))]
            for relay in &relay_owners.relays {
                if !relay.enable_connection_task_ownership() {
                    all_owned = false;
                }
            }
            #[cfg(target_arch = "wasm32")]
            {
                all_owned = false;
            }
            relay_owners.complete = all_owned;
        }
        client.disconnect().await; // signal, not join
        let joins = relay_owners.shutdown().await;
        if let Err(error) = joins {
            slot.transport.fail(error);
            return Err(error); // retain client/reader/handles; no false final drain
        }
    }
    // Only after real successful producer joins is this a semantic final drain.
    if let (Some(reader), Some(snapshot)) = (notifications.as_mut(), snapshot.as_mut()) {
        loop {
            match reader.try_recv() {
                Ok(message) => {
                    if let Err(error) = snapshot.notification(&slot.transport, message, events) {
                        slot.transport.fail(error);
                    }
                }
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {
                    slot.transport.fail(Failure::BroadcastLag)
                }
                Err(tokio::sync::broadcast::error::TryRecvError::Closed) => {
                    slot.transport.fail(Failure::Disconnected);
                    break;
                }
                Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
            }
        }
    }
    if !events.is_empty() {
        slot.transport.fail(Failure::Undrained);
    }
    // finish's first protocol failure precedes its counter checks. Establish
    // ownership separately, after actual producer joins and semantic drain;
    // zero counters alone are NEVER used as an SDK/supervisor join receipt.
    // On uncertainty retain even the joined native handles, client and reader.
    let stats = slot.transport.stats();
    if stats.queued != 0 || stats.workers != 0 || stats.connecting != 0 {
        return Err(Failure::NotQuiescent);
    }
    // Producers are joined and the semantic drain is complete. Await the pool's
    // structural shutdown too: its ordinary destructor spawns a cleanup task
    // retaining SharedState/transport, which is not a quiescent completion.
    if let Some(client) = client.as_ref() {
        client.pool().shutdown().await;
    }
    notifications.take();
    relay_owners.relays.clear();
    client.take();
    *cleanup_result = slot.transport.finish().map(|_| ());
    *cleanup_done = true;
    resources.quiescence = Some(Quiescence(()));
    Ok(())
}
