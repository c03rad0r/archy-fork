//! Pending peer-discovery requests received over Nostr.
//!
//! When another node discovers us via Nostr presence and sends an encrypted
//! `PeerRequest` (NIP-44 DM), we store the request here instead of acting
//! on it. The user explicitly approves or rejects each request via the
//! Federation UI; only on approval do we generate a federation invite code
//! and ship it back over the same encrypted channel.
//!
//! Nothing in this module ever exposes the local onion address. The onion
//! is only added to the wire later, by the approval handler, and only
//! inside a NIP-44 ciphertext addressed to the requester's nostr pubkey.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use tokio::fs;
use tokio::io::AsyncWriteExt;

static PENDING_STORE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// Serialize acceptance with cancellation/replacement without blocking inbound
// requests while the remote join notification is in flight.
static OUTBOUND_DECISION_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
pub async fn outbound_decision_guard() -> tokio::sync::MutexGuard<'static, ()> {
    OUTBOUND_DECISION_LOCK.lock().await
}

const PENDING_FILE: &str = "federation/pending_requests.json";
const MAX_PENDING_PER_PUBKEY: usize = 5;
const PENDING_EXPIRY_DAYS: i64 = 30;
// Fail closed on replay-ledger saturation, rather than evicting live receipts.
const MAX_REQUEST_RECEIPTS_PER_SENDER: usize = 256;
const MAX_REQUEST_RECEIPTS: usize = 4096;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboundRequestEvent {
    pub id: String,
    pub created_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RequestReceipt {
    event: InboundRequestEvent,
    sender: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PendingState {
    /// Inbound: a remote node sent us a peer request, awaiting local approval.
    Pending,
    /// Outbound: we sent a peer request, awaiting their approval (and the
    /// invite code they will send back via NIP-44 if they accept).
    Sent,
    /// Approved locally — the inbound request has been turned into a federation
    /// invite that has been shipped back to the requester. Kept as history.
    Approved,
    /// Rejected locally. Kept as history so the same npub can't immediately
    /// re-request without the user noticing.
    Rejected,
    /// Auto-expired after `PENDING_EXPIRY_DAYS` with no action.
    Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingPeerRequest {
    /// UUID — stable identifier the FE refers to when approving/rejecting.
    pub id: String,
    /// Sender's Nostr secp256k1 pubkey (hex). Authoritative for routing
    /// the encrypted NIP-44 reply on approval.
    pub from_nostr_pubkey: String,
    /// Sender's Nostr pubkey in bech32 npub format (display only).
    pub from_nostr_npub: String,
    /// Sender's claimed archipelago DID. Verified at *approval* time
    /// (when their onion arrives via federation.peer-joined), not now —
    /// the requester could lie here, but the worst case is a wasted
    /// approval slot.
    pub from_did: String,
    /// Optional friendly name the requester typed.
    pub from_name: Option<String>,
    /// Optional one-line message the requester attached.
    pub message: Option<String>,
    pub received_at: String,
    pub state: PendingState,
    /// True if this row represents an outbound request we sent (`Sent`)
    /// rather than an inbound one we received (`Pending`).
    #[serde(default)]
    pub outbound: bool,
    /// None for legacy rows. This is event identity, not approval authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_event_id: Option<String>,
}

#[path = "correlation.rs"]
pub mod correlation;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PendingRequestsFile {
    #[serde(default, skip_serializing_if = "is_zero_retry_floor")]
    retry_batch_not_before: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    reservations: Vec<correlation::CommandReservation>,
    // Same atomic document as visible rows; no two-file transaction fiction.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    protected: Vec<correlation::Generation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unknown_cancels: Vec<correlation::UnknownCancel>,
    pub requests: Vec<PendingPeerRequest>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    request_receipts: Vec<RequestReceipt>,
}
fn is_zero_retry_floor(value: &i64) -> bool {
    *value == 0
}

pub async fn load_pending(data_dir: &Path) -> Result<Vec<PendingPeerRequest>> {
    Ok(load_pending_file(data_dir).await?.requests)
}

async fn load_pending_file(data_dir: &Path) -> Result<PendingRequestsFile> {
    #[cfg(target_os = "linux")]
    if correlation::protected_owner::installed_for(data_dir) {
        return correlation::protected_owner::snapshot(data_dir).await;
    }
    let path = data_dir.join(PENDING_FILE);
    if !path.exists() {
        return Ok(PendingRequestsFile::default());
    }
    let content = fs::read_to_string(&path)
        .await
        .context("Failed to read pending requests file")?;
    let file: PendingRequestsFile = serde_json::from_str(&content)
        .context("Invalid pending requests file; preserving existing data")?;
    anyhow::ensure!(
        file.protected.is_empty()
            && file.unknown_cancels.is_empty()
            && file.reservations.is_empty(),
        crate::nostr_handshake::MIGRATION_REQUIRED
    );
    Ok(file)
}

async fn save_pending(data_dir: &Path, requests: &[PendingPeerRequest]) -> Result<()> {
    // All writers hold PENDING_STORE_LOCK. Preserve replay receipts even when
    // deleting a row after cancellation or updating an operator decision.
    let mut file = load_pending_file(data_dir).await?;
    file.requests = requests.to_vec();
    save_pending_file(data_dir, &file).await
}

async fn save_pending_file(data_dir: &Path, file: &PendingRequestsFile) -> Result<()> {
    #[cfg(target_os = "linux")]
    anyhow::ensure!(
        !correlation::protected_owner::installed_for(data_dir),
        crate::nostr_handshake::MIGRATION_REQUIRED
    );
    anyhow::ensure!(
        file.protected.is_empty()
            && file.unknown_cancels.is_empty()
            && file.reservations.is_empty(),
        crate::nostr_handshake::MIGRATION_REQUIRED
    );
    let path = data_dir.join(PENDING_FILE);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .await
            .context("Failed to create federation dir")?;
    }
    let content =
        serde_json::to_string_pretty(&file).context("Failed to serialize pending requests")?;
    let parent = path.parent().context("Pending requests parent missing")?;
    let temporary = parent.join(format!(".pending-{}.tmp", uuid::Uuid::new_v4()));
    let result = async {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .await?;
        file.write_all(content.as_bytes()).await?;
        file.sync_all().await?;
        drop(file);
        fs::rename(&temporary, &path).await?;
        fs::File::open(parent).await?.sync_all().await?;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if result.is_err() {
        let _ = fs::remove_file(&temporary).await;
    }
    result.context("Failed to atomically save pending requests")?;
    Ok(())
}

/// Sweep auto-expired entries. Returns the cleaned list, mutated in place.
fn expire_stale(requests: &mut Vec<PendingPeerRequest>) -> bool {
    let mut changed = false;
    let cutoff = chrono::Utc::now() - chrono::Duration::days(PENDING_EXPIRY_DAYS);
    for r in requests.iter_mut() {
        if !matches!(
            r.state,
            PendingState::Pending | PendingState::Sent | PendingState::Approved
        ) {
            continue;
        }
        if let Ok(ts) = chrono::DateTime::parse_from_rfc3339(&r.received_at) {
            if ts.with_timezone(&chrono::Utc) < cutoff {
                r.state = PendingState::Expired;
                changed = true;
            }
        }
    }
    changed
}

/// Insert a new inbound peer request. Returns the stored row (with id),
/// or `None` if the request was deduplicated or rate-limited.
///
/// Dedup rule: if the same (from_nostr_pubkey, from_did) already has a
/// `Pending` OR `Approved` entry, do not insert a second one. Including
/// `Approved` is what stops an already-approved peer from re-spawning a fresh
/// pending row every time their request re-syncs (the reported "approve, Poll
/// Now, see approved + a new pending" loop). `Rejected` is intentionally NOT
/// matched so a previously-rejected peer can still ask again later. Otherwise
/// count `Pending` entries per pubkey and reject beyond `MAX_PENDING_PER_PUBKEY`.
#[cfg(test)]
pub async fn insert_inbound(
    data_dir: &Path,
    from_nostr_pubkey: String,
    from_nostr_npub: String,
    from_did: String,
    from_name: Option<String>,
    message: Option<String>,
) -> Result<Option<PendingPeerRequest>> {
    insert_inbound_impl(
        data_dir,
        from_nostr_pubkey,
        from_nostr_npub,
        from_did,
        from_name,
        message,
        None,
    )
    .await
}

/// Production insertion requires verified event identity. Only legacy fixtures
/// can bypass this boundary; new requests never grant approval or membership.
pub async fn insert_inbound_event(
    data_dir: &Path,
    from_nostr_pubkey: String,
    from_nostr_npub: String,
    from_did: String,
    from_name: Option<String>,
    message: Option<String>,
    event: InboundRequestEvent,
) -> Result<Option<PendingPeerRequest>> {
    insert_inbound_impl(
        data_dir,
        from_nostr_pubkey,
        from_nostr_npub,
        from_did,
        from_name,
        message,
        Some(event),
    )
    .await
}

async fn insert_inbound_impl(
    data_dir: &Path,
    from_nostr_pubkey: String,
    from_nostr_npub: String,
    from_did: String,
    from_name: Option<String>,
    message: Option<String>,
    event: Option<InboundRequestEvent>,
) -> Result<Option<PendingPeerRequest>> {
    let _guard = PENDING_STORE_LOCK.lock().await;
    let mut file = load_pending_file(data_dir).await?;
    let expired = expire_stale(&mut file.requests);
    if let Some(event) = &event {
        anyhow::ensure!(
            event.id.len() == 64 && event.id.bytes().all(|c| c.is_ascii_hexdigit()),
            "Invalid request event identity"
        );
        let now = chrono::Utc::now().timestamp().max(0) as u64;
        let oldest = now.saturating_sub((PENDING_EXPIRY_DAYS * 24 * 60 * 60) as u64);
        // A poll must not give an expired relay event a fresh 30-day lifetime.
        // Future events can be retried once their signed creation time arrives.
        let previous_receipts = file.request_receipts.len();
        file.request_receipts
            .retain(|receipt| receipt.event.created_at >= oldest);
        if event.created_at < oldest
            || event.created_at > now
            || file
                .request_receipts
                .iter()
                .any(|receipt| receipt.event.id == event.id)
        {
            if expired || previous_receipts != file.request_receipts.len() {
                save_pending_file(data_dir, &file).await?;
            }
            return Ok(None);
        }
        // Legacy rows lack event IDs. Conservatively retain their prior
        // handling of messages created no later than the original receipt.
        // New event-aware rows do not use this cutoff (same-second new events
        // remain distinguishable by ID).
        let mut legacy_suppressed = false;
        for row in file.requests.iter().filter(|row| {
            !row.outbound
                && row.source_event_id.is_none()
                && row.from_nostr_pubkey == from_nostr_pubkey
                && row.from_did == from_did
        }) {
            let received = chrono::DateTime::parse_from_rfc3339(&row.received_at)
                .context("Legacy request timestamp is invalid; preserving prior decision")?;
            if event.created_at <= received.timestamp().max(0) as u64 {
                legacy_suppressed = true;
                break;
            }
        }
        anyhow::ensure!(
            file.request_receipts.len() < MAX_REQUEST_RECEIPTS
                && file
                    .request_receipts
                    .iter()
                    .filter(|receipt| receipt.sender == from_nostr_pubkey)
                    .count()
                    < MAX_REQUEST_RECEIPTS_PER_SENDER,
            "rate-limited: peer request replay receipt capacity reached"
        );
        file.request_receipts.push(RequestReceipt {
            event: event.clone(),
            sender: from_nostr_pubkey.clone(),
        });
        // A verified event suppressed by a legacy row is now known. Persist
        // its identity before reporting suppression, so deleting that row
        // cannot reopen the event. Capacity failure above leaves disk intact.
        if legacy_suppressed {
            save_pending_file(data_dir, &file).await?;
            return Ok(None);
        }
    }
    let mut requests = file.requests;
    let already_handled = requests.iter().any(|r| {
        r.from_nostr_pubkey == from_nostr_pubkey
            && r.from_did == from_did
            && matches!(r.state, PendingState::Pending | PendingState::Approved)
            && !r.outbound
    });
    if already_handled {
        file.requests = requests;
        save_pending_file(data_dir, &file).await?;
        return Ok(None);
    }

    let live_count = requests
        .iter()
        .filter(|r| {
            r.from_nostr_pubkey == from_nostr_pubkey
                && matches!(r.state, PendingState::Pending)
                && !r.outbound
        })
        .count();
    if live_count >= MAX_PENDING_PER_PUBKEY {
        anyhow::bail!(
            "rate-limited: {} already has {} pending requests",
            from_nostr_pubkey,
            live_count
        );
    }

    let row = PendingPeerRequest {
        id: uuid::Uuid::new_v4().to_string(),
        from_nostr_pubkey,
        from_nostr_npub,
        from_did,
        from_name,
        message,
        received_at: chrono::Utc::now().to_rfc3339(),
        state: PendingState::Pending,
        outbound: false,
        source_event_id: event.map(|event| event.id),
    };
    requests.push(row.clone());
    file.requests = requests;
    save_pending_file(data_dir, &file).await?;
    Ok(Some(row))
}

/// Record an outbound peer request we just sent, so the user can see it
/// in the "sent" tab and so the eventual NIP-44 invite reply can be
/// matched against it.
pub async fn insert_outbound(
    data_dir: &Path,
    to_nostr_pubkey: String,
    to_nostr_npub: String,
    to_did: String,
    to_name: Option<String>,
    message: Option<String>,
) -> Result<PendingPeerRequest> {
    let _decision = outbound_decision_guard().await;
    let _guard = PENDING_STORE_LOCK.lock().await;
    let mut requests = load_pending(data_dir).await?;
    expire_stale(&mut requests);
    requests.retain(|r| {
        !(r.outbound
            && r.from_nostr_pubkey == to_nostr_pubkey
            && matches!(r.state, PendingState::Sent))
    });
    let row = PendingPeerRequest {
        id: uuid::Uuid::new_v4().to_string(),
        from_nostr_pubkey: to_nostr_pubkey,
        from_nostr_npub: to_nostr_npub,
        from_did: to_did,
        from_name: to_name,
        message,
        received_at: chrono::Utc::now().to_rfc3339(),
        state: PendingState::Sent,
        outbound: true,
        source_event_id: None,
    };
    requests.push(row.clone());
    save_pending(data_dir, &requests).await?;
    Ok(row)
}

pub async fn find_by_id(data_dir: &Path, id: &str) -> Result<Option<PendingPeerRequest>> {
    let requests = load_pending(data_dir).await?;
    Ok(requests.into_iter().find(|r| r.id == id))
}

pub async fn set_state(data_dir: &Path, id: &str, state: PendingState) -> Result<()> {
    let _guard = PENDING_STORE_LOCK.lock().await;
    let mut requests = load_pending(data_dir).await?;
    if let Some(r) = requests.iter_mut().find(|r| r.id == id) {
        r.state = state;
    } else {
        anyhow::bail!("Pending request not found: {}", id);
    }
    save_pending(data_dir, &requests).await?;
    Ok(())
}

/// Persist the authenticated DID learned by an npub-only connection. Callers
/// hold outbound_decision_guard across validation and membership creation.
pub async fn complete_outbound(data_dir: &Path, id: &str, sender: &str, did: &str) -> Result<()> {
    let _guard = PENDING_STORE_LOCK.lock().await;
    let mut requests = load_pending(data_dir).await?;
    let row = requests
        .iter_mut()
        .find(|row| row.id == id)
        .context("Pending request not found")?;
    anyhow::ensure!(
        row.outbound
            && row.state == PendingState::Sent
            && row.from_nostr_pubkey == sender
            && !did.is_empty()
            && (row.from_did.is_empty() || row.from_did == did),
        "Outbound request no longer matches authenticated reply"
    );
    row.from_did = did.to_owned();
    row.state = PendingState::Approved;
    save_pending(data_dir, &requests).await
}

/// Withdraw locally before a slow relay notification. An acceptance already in
/// progress wins; a cancellation that wins prevents later invite application.
pub async fn cancel_outbound(data_dir: &Path, id: &str) -> Result<PendingPeerRequest> {
    let _decision = outbound_decision_guard().await;
    let _guard = PENDING_STORE_LOCK.lock().await;
    let mut requests = load_pending(data_dir).await?;
    let index = requests
        .iter()
        .position(|row| row.id == id)
        .context("Pending request not found")?;
    anyhow::ensure!(
        requests[index].outbound && requests[index].state == PendingState::Sent,
        "Can only cancel outbound requests in Sent state"
    );
    let row = requests.remove(index);
    save_pending(data_dir, &requests).await?;
    Ok(row)
}

/// Decline a legacy inbound request locally without activating the protected
/// handshake protocol. Retain history and replay receipts; never send an invite.
/// Protected records continue through their owner and migration policy.
pub async fn reject_legacy_locally(data_dir: &Path, id: &str) -> Result<bool> {
    #[cfg(target_os = "linux")]
    if correlation::protected_owner::installed_for(data_dir) {
        return Ok(false);
    }
    let _decision = outbound_decision_guard().await;
    let _guard = PENDING_STORE_LOCK.lock().await;
    let mut requests = load_pending(data_dir).await?;
    let row = requests
        .iter_mut()
        .find(|row| row.id == id)
        .context("Pending request not found")?;
    if row.source_event_id.is_some() {
        return Ok(false);
    }
    anyhow::ensure!(!row.outbound, "Only incoming requests can be rejected");
    if row.state == PendingState::Rejected {
        return Ok(true);
    }
    anyhow::ensure!(
        row.state == PendingState::Pending,
        "Request has already been decided"
    );
    row.state = PendingState::Rejected;
    save_pending(data_dir, &requests).await?;
    Ok(true)
}

/// Resolve a pending decision once; concurrent approval/rejection cannot
/// overwrite each other after a slow network request.
pub async fn decide(data_dir: &Path, id: &str, decision: PendingState) -> Result<()> {
    anyhow::ensure!(
        matches!(decision, PendingState::Approved | PendingState::Rejected),
        "Invalid pending decision"
    );
    let _guard = PENDING_STORE_LOCK.lock().await;
    let mut requests = load_pending(data_dir).await?;
    let row = requests
        .iter_mut()
        .find(|row| row.id == id)
        .context("Pending request not found")?;
    anyhow::ensure!(
        !row.outbound && row.state == PendingState::Pending,
        "Request has already been decided"
    );
    row.state = decision;
    save_pending(data_dir, &requests).await
}

/// Remove a pending request entirely. Used when the sender cancels an
/// outbound request they initiated and we want it gone (not just marked
/// Rejected/Cancelled — those states fill up the UI audit trail).
pub async fn delete(data_dir: &Path, id: &str) -> Result<()> {
    let _guard = PENDING_STORE_LOCK.lock().await;
    let mut requests = load_pending(data_dir).await?;
    let before = requests.len();
    requests.retain(|r| r.id != id);
    if requests.len() == before {
        anyhow::bail!("Pending request not found: {}", id);
    }
    save_pending(data_dir, &requests).await?;
    Ok(())
}

#[cfg(test)]
#[path = "pending_replay_tests.rs"]
mod replay_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn outbound_completion_binds_identity_and_serializes_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let row = insert_outbound(
            dir.path(),
            "sender".into(),
            "npub".into(),
            "".into(),
            None,
            None,
        )
        .await
        .unwrap();
        assert!(
            complete_outbound(dir.path(), &row.id, "stranger", "did:key:peer")
                .await
                .is_err()
        );
        let decision = outbound_decision_guard().await;
        let cancellation = cancel_outbound(dir.path(), &row.id);
        tokio::pin!(cancellation);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), &mut cancellation)
                .await
                .is_err()
        );
        complete_outbound(dir.path(), &row.id, "sender", "did:key:peer")
            .await
            .unwrap();
        drop(decision);
        assert!(cancellation.await.is_err());
        let saved = find_by_id(dir.path(), &row.id).await.unwrap().unwrap();
        assert_eq!(saved.from_did, "did:key:peer");
        assert_eq!(saved.state, PendingState::Approved);
        let second = insert_outbound(
            dir.path(),
            "other".into(),
            "npub".into(),
            "".into(),
            None,
            None,
        )
        .await
        .unwrap();
        cancel_outbound(dir.path(), &second.id).await.unwrap();
        assert!(
            complete_outbound(dir.path(), &second.id, "other", "did:key:other")
                .await
                .is_err()
        );
        assert!(find_by_id(dir.path(), &second.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn test_insert_inbound_then_dedupes() {
        let dir = tempfile::tempdir().unwrap();
        let r1 = insert_inbound(
            dir.path(),
            "npk1".into(),
            "npub1".into(),
            "did:key:zABC".into(),
            None,
            None,
        )
        .await
        .unwrap();
        assert!(r1.is_some());

        let r2 = insert_inbound(
            dir.path(),
            "npk1".into(),
            "npub1".into(),
            "did:key:zABC".into(),
            None,
            None,
        )
        .await
        .unwrap();
        assert!(r2.is_none(), "duplicate Pending request should be ignored");
    }

    #[tokio::test]
    async fn test_approved_request_does_not_respawn_pending() {
        // Regression for the "approve → Poll Now → approved + a fresh pending"
        // loop: once a request is Approved, a re-synced inbound for the same
        // peer must NOT create a new Pending row.
        let dir = tempfile::tempdir().unwrap();
        let r1 = insert_inbound(
            dir.path(),
            "npk1".into(),
            "npub1".into(),
            "did:key:zABC".into(),
            None,
            None,
        )
        .await
        .unwrap()
        .expect("first insert stored");

        set_state(dir.path(), &r1.id, PendingState::Approved)
            .await
            .unwrap();

        let r2 = insert_inbound(
            dir.path(),
            "npk1".into(),
            "npub1".into(),
            "did:key:zABC".into(),
            None,
            None,
        )
        .await
        .unwrap();
        assert!(
            r2.is_none(),
            "an already-approved peer must not re-spawn a pending request"
        );

        let pending = load_pending(dir.path()).await.unwrap();
        assert_eq!(
            pending
                .iter()
                .filter(|r| matches!(r.state, PendingState::Pending))
                .count(),
            0,
            "no Pending rows should remain after approval + re-sync"
        );
    }

    #[tokio::test]
    async fn test_rate_limit() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..MAX_PENDING_PER_PUBKEY {
            let res = insert_inbound(
                dir.path(),
                "npk-spammer".into(),
                "npub-spammer".into(),
                format!("did:key:zVar{}", i),
                None,
                None,
            )
            .await
            .unwrap();
            assert!(res.is_some());
        }
        let result = insert_inbound(
            dir.path(),
            "npk-spammer".into(),
            "npub-spammer".into(),
            "did:key:zOverflow".into(),
            None,
            None,
        )
        .await;
        assert!(result.is_err(), "should rate-limit beyond MAX");
    }

    #[tokio::test]
    async fn test_set_state_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let row = insert_inbound(
            dir.path(),
            "npk2".into(),
            "npub2".into(),
            "did:key:zXYZ".into(),
            Some("Bob".into()),
            Some("hi".into()),
        )
        .await
        .unwrap()
        .unwrap();

        set_state(dir.path(), &row.id, PendingState::Approved)
            .await
            .unwrap();
        let reloaded = find_by_id(dir.path(), &row.id).await.unwrap().unwrap();
        assert_eq!(reloaded.state, PendingState::Approved);
    }
}

#[cfg(test)]
mod persistence_regressions {
    use super::*;

    #[tokio::test]
    async fn concurrent_requests_are_not_lost() {
        let dir = tempfile::tempdir().unwrap();
        let mut tasks = Vec::new();
        for i in 0..24 {
            let path = dir.path().to_path_buf();
            tasks.push(tokio::spawn(async move {
                insert_inbound(
                    &path,
                    format!("key-{i}"),
                    format!("npub-{i}"),
                    format!("did:key:{i}"),
                    None,
                    None,
                )
                .await
                .unwrap()
            }));
        }
        for task in tasks {
            assert!(task.await.unwrap().is_some());
        }
        let rows = load_pending(dir.path()).await.unwrap();
        assert_eq!(rows.len(), 24);
        assert_eq!(
            rows.iter()
                .map(|r| &r.id)
                .collect::<std::collections::HashSet<_>>()
                .len(),
            24
        );
    }

    #[tokio::test]
    async fn malformed_store_is_preserved_instead_of_replaced_with_one_request() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PENDING_FILE);
        fs::create_dir_all(path.parent().unwrap()).await.unwrap();
        let damaged = b"{incomplete existing requests";
        fs::write(&path, damaged).await.unwrap();
        assert!(insert_inbound(
            dir.path(),
            "key".into(),
            "npub".into(),
            "did:key:test".into(),
            None,
            None
        )
        .await
        .is_err());
        assert_eq!(fs::read(path).await.unwrap(), damaged);
    }
}

#[cfg(test)]
mod decision_regressions {
    use super::*;
    #[tokio::test]
    async fn only_one_concurrent_operator_decision_wins() {
        let dir = tempfile::tempdir().unwrap();
        let row = insert_inbound(
            dir.path(),
            "key".into(),
            "npub".into(),
            "did:key:peer".into(),
            None,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        let (approve, reject) = tokio::join!(
            decide(dir.path(), &row.id, PendingState::Approved),
            decide(dir.path(), &row.id, PendingState::Rejected)
        );
        assert_eq!(
            usize::from(approve.is_ok()) + usize::from(reject.is_ok()),
            1
        );
        let saved = find_by_id(dir.path(), &row.id).await.unwrap().unwrap();
        assert_eq!(
            saved.state,
            if approve.is_ok() {
                PendingState::Approved
            } else {
                PendingState::Rejected
            }
        );
    }
    #[tokio::test]
    async fn an_expired_approval_does_not_block_a_new_request_forever() {
        let dir = tempfile::tempdir().unwrap();
        let mut row = insert_inbound(
            dir.path(),
            "key".into(),
            "npub".into(),
            "did:key:peer".into(),
            None,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        row.state = PendingState::Approved;
        row.received_at = (chrono::Utc::now() - chrono::Duration::days(31)).to_rfc3339();
        save_pending(dir.path(), &[row]).await.unwrap();
        let renewed = insert_inbound(
            dir.path(),
            "key".into(),
            "npub".into(),
            "did:key:peer".into(),
            None,
            None,
        )
        .await
        .unwrap();
        assert!(renewed.is_some());
        let rows = load_pending(dir.path()).await.unwrap();
        assert_eq!(
            rows.iter()
                .filter(|r| r.state == PendingState::Expired)
                .count(),
            1
        );
        assert_eq!(
            rows.iter()
                .filter(|r| r.state == PendingState::Pending)
                .count(),
            1
        );
    }
}
