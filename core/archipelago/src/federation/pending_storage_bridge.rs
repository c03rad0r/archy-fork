//! Linux protected journal bridge, owned by pending_protected_owner in production.
//! Activation remains a separate gate. No legacy writer fallback.
//! Blocking storage work runs on the dedicated serialized owner.
//! No provisioning, plaintext import, signing, invitation minting or network I/O.
use super::*;
use crate::federation::clock_fence::{
    ClockFence, ClockSample, DurableFence, Fault, OriginalHorizon, QualifiedClock, Watermark,
};
use crate::federation::protected_storage as storage;
use std::cell::RefCell;
use std::rc::Rc;

#[path = "pending_bilateral.rs"]
pub(super) mod bilateral;

// The first observation comes from QualifiedClock::recover, NOT OS time or an
// invented watermark/domain. Consume it once when ClockFence installs its anchor.
struct RecoveredClock<C> {
    clock: C,
    initial: Option<ClockSample>,
}
impl<C: QualifiedClock> QualifiedClock for RecoveredClock<C> {
    fn renewal_due(&self) -> std::result::Result<bool, Fault> {
        self.clock.renewal_due()
    }
    fn recover(&mut self, minimum: Watermark) -> std::result::Result<ClockSample, Fault> {
        let sample = self.initial.take().ok_or(Fault::Frozen)?;
        let lower = sample
            .wall
            .checked_sub(self.clock.uncertainty(&sample)?)
            .ok_or(Fault::RecoveryBelowWatermark)?;
        if lower.as_secs() < minimum.seconds() {
            return Err(Fault::RecoveryBelowWatermark);
        }
        Ok(sample)
    }
    fn sample(&mut self) -> std::result::Result<ClockSample, Fault> {
        self.clock.sample()
    }
    fn uncertainty(&self, sample: &ClockSample) -> std::result::Result<std::time::Duration, Fault> {
        self.clock.uncertainty(sample)
    }
}

#[derive(Debug)]
pub(crate) struct DeferredEffect(Fault);
impl std::fmt::Display for DeferredEffect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "C01_CLOCK_DEFERRED: {:?}; no effect attempted; retry the original operation",
            self.0
        )
    }
}
impl std::error::Error for DeferredEffect {}

fn one_shot<C: QualifiedClock, F: DurableFence, T>(
    clock: &mut ClockFence<C, F>,
    fresh: &mut std::collections::HashSet<String>,
    key: &str,
    horizon: OriginalHorizon,
    apply: impl FnOnce() -> Result<T>,
) -> Result<T> {
    anyhow::ensure!(
        fresh.contains(key),
        "C01_ACCEPTANCE_RECOVERY_REQUIRED: reconcile consumed/recovered effects"
    );
    let mut result = None;
    clock
        .at_final_live_effect_refenced(horizon, || {
            // Consumed only at the actual guarded callback boundary. Never restore
            // this flag after invocation, failure, unwind, cancellation or restart.
            if !fresh.remove(key) {
                return Err(Fault::Frozen);
            }
            result = Some(apply().map_err(|_| Fault::EffectUncertain)?);
            Ok(())
        })
        .map_err(|fault| match fault {
            Fault::ClockUncertain | Fault::RefenceRequired => {
                anyhow::Error::new(DeferredEffect(fault))
            }
            _ => anyhow::anyhow!("C01_BRIDGE: one-shot refused: {:?}", fault),
        })?;
    result.context("C01_BRIDGE: missing one-shot result")
}

// This bridge has no GC authority. Preserve every retained
// receipt and each generation's immutable proof/origin/command binding.
fn preserve_retained(old: &PendingRequestsFile, next: &PendingRequestsFile) -> Result<()> {
    anyhow::ensure!(
        next.retry_batch_not_before >= old.retry_batch_not_before,
        "C01_BRIDGE: automatic retry floor regressed"
    );
    for reservation in &old.reservations {
        if let Some(retained) = next
            .reservations
            .iter()
            .find(|r| r.command.operation_id == reservation.command.operation_id)
        {
            anyhow::ensure!(
                retained.command == reservation.command
                    && retained.row_id == reservation.row_id
                    && retained.received_at == reservation.received_at
                    && (reservation.unsigned.is_none()
                        || retained.unsigned == reservation.unsigned),
                "C01_BRIDGE: command reservation rewritten"
            );
        } else {
            let completed = next
                .protected
                .iter()
                .find(|r| r.command.as_ref() == Some(&reservation.command))
                .context("C01_BRIDGE: command reservation released without completion")?;
            anyhow::ensure!(
                completed.row_id == reservation.row_id
                    && reservation.unsigned.as_ref().and_then(|e| e.id) == Some(completed.proof.id),
                "C01_BRIDGE: prepared command identity changed"
            );
        }
    }
    // The exact ordered receipt-array equality below already forbids every
    // deletion, substitution and insertion. Do not also serialize every pair:
    // that quadratic scan stalls full-capacity journals before their final gate.
    for receipt in &old.unknown_cancels {
        let original = serde_json::to_value(receipt)?;
        anyhow::ensure!(
            next.unknown_cancels
                .iter()
                .any(|item| serde_json::to_value(item).ok().as_ref() == Some(&original)),
            "C01_BRIDGE: unknown receipt release"
        );
    }
    for generation in &old.protected {
        let retained = next
            .protected
            .iter()
            .find(|item| item.proof.id == generation.proof.id)
            .context("C01_BRIDGE: generation release")?;
        anyhow::ensure!(
            serde_json::to_value((
                &generation.proof,
                &generation.command,
                &generation.row_id,
                generation.outbound
            ))? == serde_json::to_value((
                &retained.proof,
                &retained.command,
                &retained.row_id,
                retained.outbound
            ))?,
            "C01_BRIDGE: generation origin changed"
        );
        // Only the existing Accepting -> Accepted recovery transition may alter
        // a terminal marker. Full semantic/role validation remains mandatory.
        if let Some(terminal) = &generation.terminal {
            anyhow::ensure!(
                retained.terminal.as_ref() == Some(terminal)
                    || (*terminal == Terminal::Accepting
                        && retained.terminal == Some(Terminal::Accepted)),
                "C01_BRIDGE: terminal generation reopened"
            );
            anyhow::ensure!(
                retained.decision_id == generation.decision_id,
                "C01_BRIDGE: terminal decision changed"
            );
            anyhow::ensure!(
                retained.outbox == generation.outbox && retained.notify == generation.notify,
                "C01_BRIDGE: terminal outbox changed"
            );
        } else {
            anyhow::ensure!(
                !(generation.outbound && retained.terminal == Some(Terminal::Accepted)),
                "C01_BRIDGE: outbound acceptance must be claimed before application"
            );
        }
        if generation.outbox.is_some() {
            anyhow::ensure!(
                retained.outbox == generation.outbox
                    && retained.notify == generation.notify
                    && retained.attempts >= generation.attempts
                    && retained.next_attempt >= generation.next_attempt,
                "C01_BRIDGE: outbox rewritten or retry floor regressed"
            );
        }
        if let Some(mint) = &generation.mint {
            let retained_mint = retained
                .mint
                .as_ref()
                .context("C01_BRIDGE: mint reservation released")?;
            anyhow::ensure!(
                mint.input == retained_mint.input
                    && (!mint.attempted || retained_mint.attempted)
                    && (mint.code.is_none() || mint.code == retained_mint.code),
                "C01_BRIDGE: mint binding changed"
            );
        }
        if let Some(claim) = &generation.approver_membership {
            let retained = retained
                .approver_membership
                .as_ref()
                .context("C01 membership claim removed")?;
            anyhow::ensure!(
                retained.endpoint == claim.endpoint && (!claim.committed || retained.committed),
                "C01 membership claim changed"
            );
        }
    }
    // A correlation transaction cannot migrate or rewrite unrelated history.
    let unowned = |file: &PendingRequestsFile| -> Result<serde_json::Value> {
        Ok(serde_json::to_value(
            file.requests
                .iter()
                .filter(|row| !file.protected.iter().any(|record| record.row_id == row.id))
                .collect::<Vec<_>>(),
        )?)
    };
    anyhow::ensure!(
        unowned(old)? == unowned(next)?
            && serde_json::to_value(&old.request_receipts)?
                == serde_json::to_value(&next.request_receipts)?,
        "C01_BRIDGE: legacy history mutation"
    );
    Ok(())
}

struct Journal<F> {
    store: storage::ProtectedStore,
    fence: F,
    file: PendingRequestsFile,
    local_pubkey: String,
    frozen: bool,
}
impl<F: storage::Fence> Journal<F> {
    fn authoritative(&mut self) -> Result<Watermark> {
        anyhow::ensure!(!self.frozen, "C01_BRIDGE: frozen");
        self.frozen = true;
        anyhow::ensure!(
            self.fence.load()?.as_ref() == Some(self.store.current()),
            "C01_BRIDGE: independent fence mismatch"
        );
        self.frozen = false;
        Ok(Watermark::from_seconds(self.store.current().watermark))
    }
    fn commit_floor(&mut self, expected: Watermark, next: Watermark) -> Result<Watermark> {
        #[cfg(test)]
        let started = std::time::Instant::now();
        anyhow::ensure!(
            self.authoritative()? == expected && next.seconds() >= expected.seconds(),
            "C01_BRIDGE: stale watermark"
        );
        // Freeze before any mapper/storage/adapter call; a caught unwind cannot
        // leave a usable bridge after uncertain persistence.
        self.frozen = true;
        // The authenticated current DTO is immutable here. Advance only its
        // exact digest-bound floor/control transaction; do not repeat payload
        // mapping/encryption after every new clock observation.
        let anchor = self.store.refence(next.seconds(), &mut self.fence)?;
        anyhow::ensure!(
            anchor.watermark == next.seconds() && self.fence.load()?.as_ref() == Some(&anchor),
            "C01_BRIDGE: commit readback"
        );
        self.frozen = false;
        #[cfg(test)]
        if self.file.request_receipts.len() >= MAX_REQUEST_RECEIPTS - 1 {
            eprintln!(
                "C01 saturated digest-bound refence: durable={:?}",
                started.elapsed()
            );
        }
        Ok(next)
    }
}

struct JournalFence<F>(Rc<RefCell<Journal<F>>>);
impl<F: storage::Fence> DurableFence for JournalFence<F> {
    fn recover(&mut self) -> std::result::Result<Watermark, Fault> {
        self.0
            .try_borrow_mut()
            .map_err(|_| Fault::Frozen)?
            .authoritative()
            .map_err(|_| Fault::FenceUnavailable)
    }
    fn compare_and_commit(
        &mut self,
        expected: Watermark,
        next: Watermark,
    ) -> std::result::Result<Watermark, Fault> {
        self.0
            .try_borrow_mut()
            .map_err(|_| Fault::Frozen)?
            .commit_floor(expected, next)
            .map_err(|_| Fault::FenceUnavailable)
    }
}

/// No default adapters and no constructor accepting plaintext legacy state.
/// Rc is deliberate: one synchronous owner; never move this between workers.
/// Recovery holds the real pending mutex until transfer to the serial owner.
/// Correlation transactions and final-effect calls hold it across owner requests.
pub(crate) struct PendingStorageBridge<C, F> {
    clock: ClockFence<RecoveredClock<C>, JournalFence<F>>,
    journal: Rc<RefCell<Journal<F>>>,
    _guard: Option<tokio::sync::MutexGuard<'static, ()>>,
    // Never restored: recovered Accepting means reconcile, not regrant.
    fresh_acceptances: std::collections::HashSet<String>,
    deferred_acceptances: std::collections::HashSet<String>,
    fresh_approver_memberships: std::collections::HashSet<String>,
    fresh_mints: std::collections::HashSet<String>,
    clock_retired: Option<([u8; 16], storage::Anchor)>,
    #[cfg(test)]
    preparation_fault: Option<PreparationFault>,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreparationFault {
    AfterReservation,
    AfterUnsigned,
    AfterMintClaim,
    MembershipBeforeEffect,
    MembershipAfterFloor,
    ApproverBeforeEffect,
    ApproverAfterFloor,
    MintBeforeEffect,
    MintAfterFloor,
    AfterAcceptanceClaim,
}
impl<C: QualifiedClock, F: storage::Fence> PendingStorageBridge<C, F> {
    /// Authenticate decrypted request/command/decision semantics, not just their
    /// signed envelope. The verifier is a required caller integration dependency;
    /// no permissive production verifier is supplied by this module.
    pub(crate) fn recover(
        path: &Path,
        key: [u8; 32],
        local_pubkey: String,
        clock: Option<C>,
        fence: Option<F>,
        authenticate: impl FnOnce(&PendingRequestsFile, &storage::Anchor) -> Result<()>,
    ) -> Result<Self> {
        let mut clock = clock.context("C01_BRIDGE: qualified clock unavailable")?;
        let mut fence = fence.context("C01_BRIDGE: independent fence unavailable")?;
        // Constructors run on admitted blocking owners, never async workers.
        // Wait for an existing transaction rather than making parallel disposable
        // identities spuriously fail recovery while another fixture authenticates.
        let guard = PENDING_STORE_LOCK.blocking_lock();
        // No local storage recovery/write until real clock recovery succeeds.
        // Absent fence means not provisioned: never initialize or import R2.
        let prior = fence
            .load()?
            .context("C01_BRIDGE: independent anchor absent")?;
        let initial = clock
            .recover(Watermark::from_seconds(prior.watermark))
            .map_err(|fault| anyhow::anyhow!("C01_BRIDGE: clock recovery: {:?}", fault))?;
        let lower =
            initial
                .wall
                .checked_sub(clock.uncertainty(&initial).map_err(|fault| {
                    anyhow::anyhow!("C01_BRIDGE: clock uncertainty: {:?}", fault)
                })?)
                .context("C01_BRIDGE: invalid recovered clock interval")?;
        anyhow::ensure!(
            lower.as_secs() >= prior.watermark,
            "C01_BRIDGE: recovered clock below fence"
        );
        let (store, snapshot) = storage::ProtectedStore::recover(path, key, &mut fence)?;
        anyhow::ensure!(
            store.current().incarnation == prior.incarnation
                && store.current().revision >= prior.revision
                && store.current().watermark >= prior.watermark,
            "C01_BRIDGE: recovery anchor regression"
        );
        let file = snapshot_mapping::from_snapshot(snapshot, &local_pubkey)?;
        authenticate(&file, store.current())?;
        let journal = Rc::new(RefCell::new(Journal {
            store,
            fence,
            file,
            local_pubkey,
            frozen: false,
        }));
        let clock = ClockFence::recover(
            RecoveredClock {
                clock,
                initial: Some(initial),
            },
            JournalFence(Rc::clone(&journal)),
        )
        .map_err(|fault| anyhow::anyhow!("C01_BRIDGE: clock/fence binding: {:?}", fault))?;
        Ok(Self {
            clock,
            journal,
            _guard: Some(guard),
            fresh_acceptances: Default::default(),
            deferred_acceptances: Default::default(),
            fresh_approver_memberships: Default::default(),
            fresh_mints: Default::default(),
            clock_retired: None,
            #[cfg(test)]
            preparation_fault: None,
        })
    }

    /// Transfer to the single private owner thread. Correlation transactions
    /// continue holding PENDING_STORE_LOCK across their read/authenticate/write;
    /// the thread serializes every adapter access. No second bridge is opened.
    pub(super) fn into_serial_owner(mut self) -> Self {
        self._guard.take();
        self
    }

    pub(crate) fn clock_renewal_due(&self) -> Result<bool> {
        anyhow::ensure!(
            self.clock_retired.is_none(),
            "clock handover already pending"
        );
        anyhow::ensure!(
            !self.journal.try_borrow().context("journal busy")?.frozen,
            "clock handover cannot clear uncertain storage"
        );
        self.clock
            .renewal_due()
            .map_err(|e| anyhow::anyhow!("clock renewal unavailable: {e:?}"))
    }

    /// Invoked only between jobs while the actual pending transaction lock is
    /// retained. No callback, snapshot rewrite, or fresh-flag reconstruction.
    pub(crate) fn retire_clock_epoch(&mut self) -> Result<()> {
        anyhow::ensure!(self.clock_retired.is_none(), "clock already retired");
        let journal = self.journal.try_borrow().context("journal busy")?;
        anyhow::ensure!(!journal.frozen, "uncertain journal cannot refresh");
        let (domain, watermark) = self
            .clock
            .retire_clock()
            .map_err(|e| anyhow::anyhow!("uncertain clock/effect: {e:?}"))?;
        anyhow::ensure!(
            journal.store.current().watermark == watermark.seconds(),
            "clock/journal floor differs"
        );
        self.clock_retired = Some((domain, journal.store.current().clone()));
        Ok(())
    }

    pub(crate) fn install_clock_epoch(&mut self, mut clock: C, mut fence: F) -> Result<()> {
        let (old_domain, anchor) = self
            .clock_retired
            .as_ref()
            .context("clock was not retired")?
            .clone();
        let mut journal = self.journal.try_borrow_mut().context("journal busy")?;
        anyhow::ensure!(
            !journal.frozen && journal.store.current() == &anchor,
            "journal changed during clock handover"
        );
        // Failure after this point remains fenced. Do not restore the old adapter.
        journal.frozen = true;
        anyhow::ensure!(
            fence.load()?.as_ref() == Some(&anchor),
            "new authority changed retained anchor/W"
        );
        let initial = clock
            .recover(Watermark::from_seconds(anchor.watermark))
            .map_err(|e| anyhow::anyhow!("fresh clock recovery refused: {e:?}"))?;
        anyhow::ensure!(
            initial.domain != old_domain,
            "clock epoch/domain was reused"
        );
        let lower = initial
            .wall
            .checked_sub(
                clock
                    .uncertainty(&initial)
                    .map_err(|e| anyhow::anyhow!("fresh error unavailable: {e:?}"))?,
            )
            .context("fresh clock interval underflow")?;
        anyhow::ensure!(
            lower.as_secs() >= anchor.watermark,
            "fresh clock below retained W"
        );
        journal.fence = fence;
        journal.frozen = false;
        drop(journal);
        let fresh = match ClockFence::recover(
            RecoveredClock {
                clock,
                initial: Some(initial),
            },
            JournalFence(Rc::clone(&self.journal)),
        ) {
            Ok(clock) => clock,
            Err(error) => {
                self.journal.borrow_mut().frozen = true;
                return Err(anyhow::anyhow!("fresh clock/fence refused: {error:?}"));
            }
        };
        self.clock = fresh;
        self.clock_retired = None;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn fixture_clock_refresh_seed(&mut self) {
        self.fresh_acceptances.extend(
            ["refresh-op-1", "refresh-op-2", "refresh-op-3"]
                .into_iter()
                .map(str::to_owned),
        );
        self.deferred_acceptances.insert("deferred-sentinel".into());
        self.fresh_mints.insert("mint-sentinel".into());
        self.fresh_approver_memberships
            .insert("approver-sentinel".into());
    }
    #[cfg(test)]
    pub(crate) fn fixture_clock_refresh_evidence(&self) -> Result<serde_json::Value> {
        use sha2::{Digest, Sha256};
        let journal = self.journal.try_borrow().context("journal busy")?;
        let sorted = |values: &std::collections::HashSet<String>| {
            let mut values: Vec<_> = values.iter().cloned().collect();
            values.sort();
            values
        };
        Ok(
            serde_json::json!({"domain":self.clock.fixture_domain(),"anchor":journal.store.current(),
            "file_sha256":hex::encode(Sha256::digest(serde_json::to_vec(&journal.file)?)),
            "fresh":sorted(&self.fresh_acceptances),"deferred":sorted(&self.deferred_acceptances),
            "mints":sorted(&self.fresh_mints),"approvers":sorted(&self.fresh_approver_memberships)}),
        )
    }
    #[cfg(test)]
    pub(crate) fn fixture_clock_refresh_effect(
        &mut self,
        key: &str,
        horizon: OriginalHorizon,
        uncertain: bool,
    ) -> Result<()> {
        one_shot(
            &mut self.clock,
            &mut self.fresh_acceptances,
            key,
            horizon,
            || {
                if uncertain {
                    anyhow::bail!("fixture uncertain external effect");
                }
                Ok(())
            },
        )
    }

    pub(super) fn snapshot(&mut self) -> Result<PendingRequestsFile> {
        let mut journal = self
            .journal
            .try_borrow_mut()
            .context("C01_BRIDGE: owner busy")?;
        journal.authoritative()?;
        Ok(journal.file.clone())
    }

    pub(super) fn local_pubkey(&self) -> String {
        self.journal.borrow().local_pubkey.clone()
    }

    pub(super) fn require_ready(&mut self, expected_local_pubkey: &str) -> Result<()> {
        anyhow::ensure!(
            !self.clock.is_frozen(),
            "C01_BRIDGE: readiness clock frozen"
        );
        {
            let mut journal = self
                .journal
                .try_borrow_mut()
                .context("C01_BRIDGE: owner busy")?;
            anyhow::ensure!(
                journal.local_pubkey == expected_local_pubkey,
                "C01_BRIDGE: readiness identity mismatch"
            );
            journal.authoritative()?;
            snapshot_mapping::to_snapshot(&journal.file, &journal.local_pubkey)?;
        }
        self.validated_time()?;
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn fixture_stop_after(&mut self, point: PreparationFault) {
        self.preparation_fault = Some(point);
    }

    #[cfg(test)]
    pub(super) fn fixture_preparation_fault(&mut self, point: PreparationFault) -> Result<()> {
        if self.preparation_fault == Some(point) {
            self.preparation_fault = None;
            anyhow::bail!("C01 fixture interrupted after {:?}", point);
        }
        Ok(())
    }

    #[cfg(test)]
    fn fixture_effect_deferral(&mut self, before: PreparationFault, after: PreparationFault) {
        let count = if self.preparation_fault == Some(before) {
            Some(0)
        } else if self.preparation_fault == Some(after) {
            Some(1)
        } else {
            None
        };
        if let Some(count) = count {
            self.preparation_fault = None;
            self.clock.fixture_defer_sample_after(count);
        }
    }

    #[cfg(test)]
    pub(super) fn fixture_revision(&mut self) -> Result<u64> {
        let mut journal = self.journal.borrow_mut();
        journal.authoritative()?;
        Ok(journal.store.current().revision)
    }

    /// Explicit adversarial/setup injection, never called by production or by
    /// positive authority setup. Even invalid DTOs are sealed and committed via
    /// the real protected store and independent service CAS. Invalid mappings
    /// intentionally cannot recover as a production journal.
    #[cfg(test)]
    pub(super) fn fixture_seed(&mut self, file: PendingRequestsFile) -> Result<()> {
        let mut journal = self.journal.borrow_mut();
        let watermark = journal.authoritative()?;
        let snapshot =
            snapshot_mapping::to_snapshot(&file, &journal.local_pubkey).unwrap_or_else(|_| {
                storage::Snapshot {
                    known: vec![],
                    payloads: vec![],
                    unknown: vec![],
                    metadata: serde_json::json!({"test_corrupt_dto":file}),
                }
            });
        journal.frozen = true;
        let prepared = journal.store.prepare(snapshot, watermark.seconds())?;
        let Journal { store, fence, .. } = &mut *journal;
        let anchor = store.commit(prepared, fence)?;
        anyhow::ensure!(
            fence.load()?.as_ref() == Some(&anchor),
            "fixture seed readback"
        );
        journal.file = file;
        journal.frozen = false;
        Ok(())
    }

    pub(super) fn validated_time(&mut self) -> Result<u64> {
        let mut result = self.clock.validated_time();
        if result == Err(Fault::RefenceRequired) {
            result = self.clock.validated_time();
        }
        result.map_err(|fault| anyhow::anyhow!("C01_BRIDGE: time refused: {:?}", fault))
    }

    pub(super) fn inspect_time(&mut self) -> Result<u64> {
        self.clock
            .inspect_time()
            .map_err(|f| anyhow::anyhow!("C01_BRIDGE: inspection refused: {:?}", f))
    }

    /// The closure executes synchronously on the owner, never as a returned
    /// permit. The caller retains lifecycle/removal ownership until completion.
    pub(super) fn final_effect(
        &mut self,
        request_id: &str,
        event_id: &str,
        effect: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let horizon = {
            let journal = self
                .journal
                .try_borrow()
                .context("C01_BRIDGE: owner busy")?;
            let record = journal
                .file
                .protected
                .iter()
                .find(|r| r.proof.id.to_hex() == request_id)
                .context("C01_BRIDGE: effect generation missing")?;
            let request = record.outbound
                && record.terminal.is_none()
                && record.proof.id.to_hex() == event_id;
            let reply = record.notify
                && record.outbox.as_ref().map(|e| e.id.to_hex()).as_deref() == Some(event_id);
            anyhow::ensure!(request || reply, "C01_BRIDGE: effect not durably prepared");
            OriginalHorizon::from_signed_origin(record.proof.created_at.as_u64())
                .map_err(|f| anyhow::anyhow!("C01_BRIDGE: horizon: {:?}", f))?
        };
        self.clock
            .at_final_live_effect_refenced(horizon, || effect().map_err(|_| Fault::EffectUncertain))
            .map_err(|f| anyhow::anyhow!("C01_BRIDGE: effect refused: {:?}", f))
    }

    /// Commit only changes whose original horizons are still live. Unchanged
    /// expired history must not prevent an unrelated live generation's commit.
    pub(super) fn persist_authenticated(&mut self, candidate: PendingRequestsFile) -> Result<()> {
        let old = self.snapshot()?;
        for record in &candidate.protected {
            anyhow::ensure!(
                record.approver_membership.as_ref()
                    == old
                        .protected
                        .iter()
                        .find(|r| r.proof.id == record.proof.id)
                        .and_then(|r| r.approver_membership.as_ref()),
                "C01 membership claims belong to the effect owner"
            );
        }
        preserve_retained(&old, &candidate)?;
        if acceptance_reconciliation(&old, &candidate)? {
            // Truth reconciliation only: exact existing Accepting -> Accepted,
            // no outbox, new generation or membership effect is authorized.
            return self.commit_reconciliation(candidate);
        }
        let mut origins = Vec::new();
        for reservation in &candidate.reservations {
            if !old.reservations.iter().any(|r| r == reservation) {
                origins.push(command_created_at(&reservation.command.operation_id)?);
            }
        }
        for record in &candidate.protected {
            let prior = old.protected.iter().find(|r| r.proof.id == record.proof.id);
            anyhow::ensure!(
                prior.is_some() || (record.terminal.is_none() && record.outbox.is_none()),
                "C01_BRIDGE: new generation cannot start terminal"
            );
            let old_row = prior.and_then(|r| old.requests.iter().find(|row| row.id == r.row_id));
            let row = candidate
                .requests
                .iter()
                .find(|row| row.id == record.row_id);
            if serde_json::to_value((prior, old_row))? != serde_json::to_value((Some(record), row))?
            {
                origins.push(record.proof.created_at.as_u64());
            }
        }
        for receipt in &candidate.unknown_cancels {
            if !old
                .unknown_cancels
                .iter()
                .any(|r| r.request_id == receipt.request_id)
            {
                origins.push(receipt.created_at);
            }
        }
        // No-op retries still fence time. There is no plaintext rewrite fallback.
        let now = self.validated_time()?;
        for origin in &origins {
            request_valid_at(*origin, now)?;
        }
        let origin = origins.into_iter().min();
        if let Some(origin) = origin {
            let horizon = OriginalHorizon::from_signed_origin(origin)
                .map_err(|f| anyhow::anyhow!("C01_BRIDGE: horizon: {:?}", f))?;
            self.persist_candidate(candidate, horizon, |_, _, _| Ok(()))
        } else {
            anyhow::ensure!(
                serde_json::to_value(&old)? == serde_json::to_value(&candidate)?,
                "C01_BRIDGE: unowned mutation"
            );
            Ok(())
        }
    }

    pub(super) fn with_prepared_effect<T>(
        &mut self,
        origin: u64,
        effect: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let horizon = OriginalHorizon::from_signed_origin(origin)
            .map_err(|f| anyhow::anyhow!("C01_BRIDGE: horizon: {:?}", f))?;
        let mut result = None;
        self.clock
            .at_final_live_effect_refenced(horizon, || {
                result = Some(effect().map_err(|_| Fault::EffectUncertain)?);
                Ok(())
            })
            .map_err(|f| anyhow::anyhow!("C01_BRIDGE: preparation refused: {:?}", f))?;
        result.context("C01_BRIDGE: preparation missing result")
    }

    fn commit_reconciliation(&mut self, candidate: PendingRequestsFile) -> Result<()> {
        let mut journal = self
            .journal
            .try_borrow_mut()
            .context("C01_BRIDGE: owner busy")?;
        let floor = journal.authoritative()?;
        journal.frozen = true;
        let snapshot = snapshot_mapping::to_snapshot(&candidate, &journal.local_pubkey)?;
        let prepared = journal.store.prepare(snapshot, floor.seconds())?;
        let Journal { store, fence, .. } = &mut *journal;
        let anchor = store.commit(prepared, fence)?;
        anyhow::ensure!(
            fence.load()?.as_ref() == Some(&anchor),
            "C01_BRIDGE: reconciliation readback"
        );
        journal.file = candidate;
        journal.frozen = false;
        Ok(())
    }

    pub(super) fn final_membership(
        &mut self,
        request_id: &str,
        decision_id: &str,
        apply: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let horizon = {
            let journal = self
                .journal
                .try_borrow()
                .context("C01_BRIDGE: owner busy")?;
            let record = journal
                .file
                .protected
                .iter()
                .find(|r| r.proof.id.to_hex() == request_id)
                .context("C01_BRIDGE: membership generation missing")?;
            anyhow::ensure!(
                record.outbound
                    && record.terminal == Some(Terminal::Accepting)
                    && record.decision_id.as_deref() == Some(decision_id),
                "C01_BRIDGE: membership binding mismatch"
            );
            OriginalHorizon::from_signed_origin(record.proof.created_at.as_u64())
                .map_err(|f| anyhow::anyhow!("C01_BRIDGE: horizon: {:?}", f))?
        };
        #[cfg(test)]
        self.fixture_effect_deferral(
            PreparationFault::MembershipBeforeEffect,
            PreparationFault::MembershipAfterFloor,
        );
        let result = one_shot(
            &mut self.clock,
            &mut self.fresh_acceptances,
            request_id,
            horizon,
            apply,
        );
        if result
            .as_ref()
            .err()
            .is_some_and(|error| error.is::<DeferredEffect>())
        {
            self.deferred_acceptances.insert(request_id.to_owned());
        } else {
            self.deferred_acceptances.remove(request_id);
        }
        result
    }

    pub(super) fn acceptance_retryable(
        &mut self,
        request_id: &str,
        decision_id: &str,
    ) -> Result<bool> {
        let file = self.snapshot()?;
        Ok(!self.clock.is_frozen()
            && self.fresh_acceptances.contains(request_id)
            && self.deferred_acceptances.contains(request_id)
            && file.protected.iter().any(|record| {
                record.proof.id.to_hex() == request_id
                    && record.outbound
                    && record.terminal == Some(Terminal::Accepting)
                    && record.decision_id.as_deref() == Some(decision_id)
            }))
    }

    pub(super) fn recovery_required(&mut self) -> Result<Vec<String>> {
        let file = self.snapshot()?;
        Ok(file
            .protected
            .iter()
            .filter(|record| {
                record.terminal == Some(Terminal::Accepting)
                    && (self.clock.is_frozen()
                        || !self.fresh_acceptances.contains(&record.proof.id.to_hex())
                        || !self
                            .deferred_acceptances
                            .contains(&record.proof.id.to_hex()))
            })
            .map(|record| record.row_id.clone())
            .collect())
    }

    pub(super) fn mint_retryable(&self, row_id: &str) -> bool {
        !self.clock.is_frozen() && self.fresh_mints.contains(row_id)
    }
    pub(super) fn mark_fresh_mint(&mut self, row_id: &str) {
        self.fresh_mints.insert(row_id.to_owned());
    }
    pub(super) fn mint_effect<T>(
        &mut self,
        row_id: &str,
        origin: u64,
        apply: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let horizon = OriginalHorizon::from_signed_origin(origin)
            .map_err(|f| anyhow::anyhow!("C01_BRIDGE: mint horizon: {:?}", f))?;
        #[cfg(test)]
        self.fixture_effect_deferral(
            PreparationFault::MintBeforeEffect,
            PreparationFault::MintAfterFloor,
        );
        one_shot(
            &mut self.clock,
            &mut self.fresh_mints,
            row_id,
            horizon,
            apply,
        )
    }

    /// Persist one already-authenticated prospective DTO. Does not prepare/sign,
    /// publish, mint, mutate legacy JSON or release terminal reservations.
    /// Caller verifier MUST authenticate the original horizon, generation owner,
    /// allowed transition and decrypted meaning against both DTOs under this lock.
    /// This is not a pre-sign durable reservation or an external-effect permit.
    pub(crate) fn persist_candidate(
        &mut self,
        candidate: PendingRequestsFile,
        horizon: OriginalHorizon,
        authenticate: impl FnOnce(
            &PendingRequestsFile,
            &PendingRequestsFile,
            OriginalHorizon,
        ) -> Result<()>,
    ) -> Result<()> {
        anyhow::ensure!(!self.clock.is_frozen(), "C01_BRIDGE: clock frozen");
        let snapshot = {
            let journal = self
                .journal
                .try_borrow()
                .context("C01_BRIDGE: owner busy")?;
            preserve_retained(&journal.file, &candidate)?;
            authenticate(&journal.file, &candidate, horizon)?;
            snapshot_mapping::to_snapshot(&candidate, &journal.local_pubkey)?
        };
        let shared = Rc::clone(&self.journal);
        let fresh: Vec<_> = {
            let journal = self.journal.borrow();
            candidate
                .protected
                .iter()
                .filter(|r| {
                    r.terminal == Some(Terminal::Accepting)
                        && journal
                            .file
                            .protected
                            .iter()
                            .any(|old| old.proof.id == r.proof.id && old.terminal.is_none())
                })
                .map(|r| r.proof.id.to_hex())
                .collect()
        };
        // ClockFence durably binds W to the OLD exact snapshot digest through
        // JournalFence, then resamples before this synchronous snapshot commit.
        // A new-second boundary returns RefenceRequired; no stale permit escapes.
        self.clock
            .at_final_live_effect_refenced(horizon, move || {
                let mut journal = shared.try_borrow_mut().map_err(|_| Fault::Frozen)?;
                let watermark = journal
                    .authoritative()
                    .map_err(|_| Fault::FenceUnavailable)?;
                journal.frozen = true;
                let result = (|| -> Result<()> {
                    let prepared = journal.store.prepare(snapshot, watermark.seconds())?;
                    let Journal { store, fence, .. } = &mut *journal;
                    let anchor = store.commit(prepared, fence)?;
                    anyhow::ensure!(
                        fence.load()?.as_ref() == Some(&anchor),
                        "C01_BRIDGE: candidate readback"
                    );
                    Ok(())
                })();
                result.map_err(|_| Fault::EffectUncertain)?;
                // Never publish the in-memory candidate before durable success.
                journal.file = candidate;
                journal.frozen = false;
                Ok(())
            })
            .map_err(|fault| anyhow::anyhow!("C01_BRIDGE: persistence refused: {:?}", fault))?;
        #[cfg(test)]
        let claimed_acceptance = !fresh.is_empty();
        self.fresh_acceptances.extend(fresh);
        #[cfg(test)]
        if claimed_acceptance
            && self.preparation_fault == Some(PreparationFault::AfterAcceptanceClaim)
        {
            self.preparation_fault = None;
            // Next actual caller time observation refuses, whether it occurs in
            // the final owner gate or an accidentally reintroduced outer check.
            self.clock.fixture_defer_sample_after(0);
        }
        Ok(())
    }
}

fn acceptance_reconciliation(
    old: &PendingRequestsFile,
    next: &PendingRequestsFile,
) -> Result<bool> {
    let mut expected = old.clone();
    let mut changed = false;
    for record in &mut expected.protected {
        if record.terminal != Some(Terminal::Accepting) {
            continue;
        }
        let Some(after) = next
            .protected
            .iter()
            .find(|r| r.proof.id == record.proof.id)
        else {
            continue;
        };
        if after.terminal != Some(Terminal::Accepted) {
            continue;
        }
        let row = expected
            .requests
            .iter_mut()
            .find(|r| r.id == record.row_id)
            .context("C01_BRIDGE: reconciliation row missing")?;
        let after_row = next
            .requests
            .iter()
            .find(|r| r.id == record.row_id)
            .context("C01_BRIDGE: reconciliation row missing")?;
        anyhow::ensure!(
            record.outbound
                && !after_row.from_did.is_empty()
                && (row.from_did.is_empty() || row.from_did == after_row.from_did),
            "C01_BRIDGE: reconciliation identity mismatch"
        );
        row.from_did = after_row.from_did.clone();
        row.state = PendingState::Approved;
        record.terminal = Some(Terminal::Accepted);
        changed = true;
    }
    if changed {
        anyhow::ensure!(
            serde_json::to_value(expected)? == serde_json::to_value(next)?,
            "C01_BRIDGE: reconciliation includes new effects"
        );
    }
    Ok(changed)
}

#[cfg(test)]
#[path = "pending_storage_bridge_tests.rs"]
mod tests;
