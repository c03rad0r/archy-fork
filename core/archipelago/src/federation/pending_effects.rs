//! Effect-specific jobs retain the pending and caller decision guards themselves.
use super::*;
use crate::federation::correlated_membership::Endpoint;
pub(crate) type DecisionGuard = Arc<tokio::sync::MutexGuard<'static, ()>>;

pub(crate) async fn mint(
    data_dir: &Path,
    row_id: String,
    input: MintInput,
    decision: DecisionGuard,
) -> Result<String> {
    let pending = PENDING_STORE_LOCK.lock().await;
    call(data_dir, move |bridge| {
        let (_pending, _decision) = (pending, decision);
        preparation::mint(bridge, &row_id, input)
    })
    .await
}

pub(crate) async fn approver_membership(
    data_dir: &Path,
    endpoint: Endpoint,
    apply: impl FnOnce() -> Result<()> + Send + 'static,
) -> Result<()> {
    let pending = PENDING_STORE_LOCK.lock().await;
    call(data_dir, move |bridge| {
        let _pending = pending;
        bridge.final_approver_membership(endpoint, apply)
    })
    .await
}

pub(crate) async fn reconcile_approver(
    data_dir: &Path,
    endpoint: Endpoint,
    guards: impl Send + 'static,
) -> Result<()> {
    let pending = PENDING_STORE_LOCK.lock().await;
    call(data_dir, move |bridge| {
        let (_pending, _guards) = (pending, guards);
        bridge.reconcile_approver_membership(&endpoint)
    })
    .await
}
