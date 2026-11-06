//! Separate durable approver-side one-shot. Recovered claims only reconcile.
use super::*;
use crate::federation::correlated_membership::{ApproverMembership, Endpoint};

pub(in crate::federation::pending::correlation) fn validate(
    record: &Generation,
    rows: &[PendingPeerRequest],
    endpoint: &Endpoint,
) -> Result<()> {
    endpoint.verify()?;
    let row = rows
        .iter()
        .find(|r| r.id == record.row_id)
        .context("C01 membership row missing")?;
    let mint = record.mint.as_ref().context("C01 protected mint missing")?;
    let code = mint
        .code
        .as_ref()
        .context("C01 protected mint incomplete")?;
    let invite = crate::federation::parse_invite(code)?;
    anyhow::ensure!(
        !record.outbound
            && record.terminal == Some(Terminal::Accepted)
            && record.proof.id.to_hex() == endpoint.request_id
            && row.from_did == endpoint.did
            && record.decision_id.as_deref() == Some(endpoint.decision_id.as_str())
            && record.outbox.as_ref().map(|event| event.id.to_hex())
                == Some(endpoint.decision_id.clone())
            && mint.attempted
            && invite.token == endpoint.token
            && invite.trust_level == crate::federation::TrustLevel::Observer,
        "C01 protected request/decision/mint/endpoint mismatch"
    );
    Ok(())
}

impl<C: QualifiedClock, F: storage::Fence> PendingStorageBridge<C, F> {
    pub(in crate::federation::pending::correlation) fn final_approver_membership(
        &mut self,
        endpoint: Endpoint,
        apply: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let mut candidate = self.snapshot()?;
        let index = candidate
            .protected
            .iter()
            .position(|r| r.proof.id.to_hex() == endpoint.request_id)
            .context("C01 membership generation missing")?;
        validate(&candidate.protected[index], &candidate.requests, &endpoint)?;
        let horizon = OriginalHorizon::from_signed_origin(
            candidate.protected[index].proof.created_at.as_u64(),
        )
        .map_err(|e| anyhow::anyhow!("C01 membership horizon: {e:?}"))?;
        if let Some(claim) = &candidate.protected[index].approver_membership {
            anyhow::ensure!(
                claim.endpoint == endpoint
                    && !claim.committed
                    && self
                        .fresh_approver_memberships
                        .contains(&endpoint.request_id),
                "C01_ACCEPTANCE_RECOVERY_REQUIRED: approver claim already consumed; reconcile only"
            );
        } else {
            candidate.protected[index].approver_membership = Some(ApproverMembership {
                endpoint: endpoint.clone(),
                committed: false,
            });
            // The marker is durably committed before the callback. No fresh flag is
            // reconstructed on restart or on a retry after a lost reply.
            self.persist_candidate(candidate, horizon, |_, _, _| Ok(()))?;
            self.fresh_approver_memberships
                .insert(endpoint.request_id.clone());
        }
        #[cfg(test)]
        self.fixture_effect_deferral(
            PreparationFault::ApproverBeforeEffect,
            PreparationFault::ApproverAfterFloor,
        );
        one_shot(
            &mut self.clock,
            &mut self.fresh_approver_memberships,
            &endpoint.request_id,
            horizon,
            apply,
        )?;
        self.reconcile_approver_membership(&endpoint)
    }

    pub(in crate::federation::pending::correlation) fn reconcile_approver_membership(
        &mut self,
        endpoint: &Endpoint,
    ) -> Result<()> {
        let mut candidate = self.snapshot()?;
        let record = candidate
            .protected
            .iter_mut()
            .find(|r| r.proof.id.to_hex() == endpoint.request_id)
            .context("C01 membership generation missing")?;
        validate(record, &candidate.requests, endpoint)?;
        let claim = record
            .approver_membership
            .as_mut()
            .context("C01 membership was never claimed")?;
        anyhow::ensure!(
            &claim.endpoint == endpoint,
            "C01 membership recovery endpoint mismatch"
        );
        if claim.committed {
            return Ok(());
        }
        claim.committed = true;
        // Exact truth reconciliation only: no new effect and no renewed horizon.
        self.commit_reconciliation(candidate)
    }
}
