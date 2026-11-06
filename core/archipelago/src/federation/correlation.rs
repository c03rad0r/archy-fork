//! EventId-correlated invitation journal. Private source candidate, NOT activated.
//! Protected owner supplies independent validated time and encrypted persistence.
//! Never prune. Known terminal transitions use the
//! slot reserved when the generation was admitted, never evict another request.
use super::*;
use crate::nostr_handshake::{self, HandshakeMessage, PeerDecision, RequestPayload};
use nostr_sdk::prelude::{Event, ToBech32};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    pub operation_id: String,
    pub recipient: String,
    pub new_request: bool,
    pub payload: RequestPayload,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rpc_name: Option<nostr_handshake::RpcNameInput>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CommandReservation {
    command: Command,
    row_id: String,
    received_at: String,
    // Exact ciphertext/unsigned EventId retained BEFORE signing. A crash cannot
    // generate a different request identity for the same operation.
    unsigned: Option<nostr_sdk::prelude::UnsignedEvent>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum Terminal {
    Accepting,
    Accepted,
    Rejected,
    Cancelled,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Generation {
    pub(super) proof: Event,
    row_id: String,
    outbound: bool,
    command: Option<Command>,
    pub(super) terminal: Option<Terminal>,
    decision_id: Option<String>,
    // Encrypted signed bytes, not plaintext invite codes. Exact replay on retry.
    outbox: Option<Event>,
    notify: bool,
    attempts: u32,
    next_attempt: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mint: Option<MintReservation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    approver_membership: Option<crate::federation::correlated_membership::ApproverMembership>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MintInput {
    pub did: String,
    pub onion: String,
    pub pubkey: String,
    pub fips_npub: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct MintReservation {
    input: MintInput,
    attempted: bool,
    code: Option<String>,
}
#[derive(Debug)]
pub enum DecisionEffect {
    Recorded,
    Apply {
        row: PendingPeerRequest,
        invite_code: String,
    },
}

const REQUEST_HORIZON: u64 = 2_592_000;
const RETENTION_MARGIN: u64 = 300;
const MAX_RESOURCE_SLOTS: usize = 1024;
const RESOURCE_BYTES: usize = 49152;
const RECEIPT_BYTES: usize = 2048;
const MAX_UNKNOWN: usize = 512;
const MAX_UNKNOWN_PER_REMOTE: usize = 16;
const MAX_LOGICAL_BYTES: usize = 67_108_864;

/// Compact authenticated terminal tuple. Original proof is transient and is
/// discarded only after authentication and successful durable tuple commit.
/// No visible row, command, outbox or membership authority is created here.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct UnknownCancel {
    request_id: String,
    requester: String,
    recipient: String,
    created_at: u64,
    decision_id: String,
}

fn request_valid_at(created_at: u64, now: u64) -> Result<()> {
    let horizon = created_at
        .checked_add(REQUEST_HORIZON)
        .context("Request horizon overflow")?;
    horizon
        .checked_add(RETENTION_MARGIN)
        .context("Request retention overflow")?;
    anyhow::ensure!(
        created_at <= now && now <= horizon,
        "C01_EXPIRED: original request horizon"
    );
    Ok(())
}

/// UUIDv7 embeds an immutable 48-bit Unix-millisecond origin. Reusing the SAME
/// operation key can never renew that origin, even when its binding is absent.
/// Canonical spelling prevents aliases. The signed request below binds the key,
/// explicit-new intent (encrypted), recipient, payload and exactly this origin in seconds.
fn command_created_at(operation_id: &str) -> Result<u64> {
    let id = uuid::Uuid::parse_str(operation_id)
        .context("C01 requires a canonical UUIDv7 operation_id")?;
    let b = id.as_bytes();
    anyhow::ensure!(
        id.to_string() == operation_id && b[6] >> 4 == 7 && b[8] & 0xc0 == 0x80,
        "C01 requires a canonical UUIDv7 operation_id"
    );
    let millis = b[..6]
        .iter()
        .fold(0_u64, |n, byte| (n << 8) | u64::from(*byte));
    Ok(millis / 1000)
}
fn command_valid_at(command: &Command, now: u64) -> Result<u64> {
    let origin = command_created_at(&command.operation_id)?;
    request_valid_at(origin, now)?;
    Ok(origin)
}
fn admit_time(proof: &Event) -> Result<()> {
    request_valid_at(proof.created_at.as_u64(), validated_time()?)
}
fn validated_time() -> Result<u64> {
    #[cfg(target_os = "linux")]
    {
        protected_owner::validated_time()
    }
    #[cfg(not(target_os = "linux"))]
    {
        anyhow::bail!(nostr_handshake::POLICY_PENDING)
    }
}
pub fn require_action_time(proof: &Event) -> Result<()> {
    admit_time(proof)
}

/// One eligibility predicate for initial, explicit retry and background approval.
/// Callers refresh membership/removal under the same decision/removal guard.
pub fn approval_eligible(
    row: &PendingPeerRequest,
    proof: &Event,
    removed: bool,
    member: bool,
    retry: bool,
) -> Result<()> {
    admit_time(proof)?;
    anyhow::ensure!(
        !row.outbound
            && !row.from_did.is_empty()
            && !removed
            && !member
            && row.from_nostr_pubkey == proof.pubkey.to_hex()
            && row.source_event_id.as_deref() == Some(proof.id.to_hex().as_str())
            && row.state
                == if retry {
                    PendingState::Approved
                } else {
                    PendingState::Pending
                },
        "C01_APPROVAL_INELIGIBLE: generation, membership or removal changed"
    );
    Ok(())
}
fn remote(record: &Generation) -> Result<String> {
    Ok(if record.outbound {
        nostr_handshake::envelope_recipient(&record.proof)?.to_hex()
    } else {
        record.proof.pubkey.to_hex()
    })
}
fn resource_slots(file: &PendingRequestsFile) -> usize {
    // Deliberately conservative: every current Generation retains its full proof
    // and possibly command/outbox/recovery. Terminal UI state NEVER releases it.
    // No compaction/GC/release until effects and protected storage are integrated.
    file.protected.len() + file.reservations.len()
}
fn reserve(file: &PendingRequestsFile, peer: &str) -> Result<()> {
    let mut count = file
        .request_receipts
        .iter()
        .filter(|r| r.sender == peer)
        .count();
    count += file
        .reservations
        .iter()
        .filter(|r| r.command.recipient == peer)
        .count();
    for record in &file.protected {
        if remote(record)? == peer {
            count += 1;
        }
    }
    anyhow::ensure!(
        file.request_receipts.len() + file.protected.len() + file.reservations.len()
            < MAX_REQUEST_RECEIPTS
            && count < MAX_REQUEST_RECEIPTS_PER_SENDER
            && resource_slots(file) < MAX_RESOURCE_SLOTS,
        "C01_CAPACITY: no replay state or resource-holding terminal may be evicted"
    );
    Ok(())
}

/// Check the actual compact stored representation, not a count times an average.
/// Proof/outbox Events remain raw objects, never JSON-escaped event strings.
/// This is logical accounting, NOT encrypted-storage qualification or a claim
/// that the legacy pretty-JSON R2 writer implements the protected snapshot store.
fn check_accounting(file: &PendingRequestsFile) -> Result<()> {
    anyhow::ensure!(
        file.request_receipts.len() + file.protected.len() + file.reservations.len()
            <= MAX_REQUEST_RECEIPTS
            && resource_slots(file) <= MAX_RESOURCE_SLOTS
            && file.unknown_cancels.len() <= MAX_UNKNOWN,
        "C01_CAPACITY: global journal pools"
    );
    let mut reserved_remaining = 0_usize;
    let mut known = std::collections::HashMap::<String, usize>::new();
    for reservation in &file.reservations {
        *known
            .entry(reservation.command.recipient.clone())
            .or_default() += 1;
        let used = serde_json::to_vec(reservation)?.len();
        anyhow::ensure!(used < RESOURCE_BYTES, "C01_CAPACITY: command reservation");
        reserved_remaining += RESOURCE_BYTES - used;
    }
    for receipt in &file.request_receipts {
        *known.entry(receipt.sender.clone()).or_default() += 1;
        anyhow::ensure!(
            serde_json::to_vec(receipt)?.len() <= RECEIPT_BYTES,
            "C01_CAPACITY: legacy receipt"
        );
    }
    for record in &file.protected {
        let peer = remote(record)?;
        *known.entry(peer.clone()).or_default() += 1;
        let receipt = (
            &record.proof.id,
            &peer,
            record.outbound,
            record.proof.created_at.as_u64(),
            &record.row_id,
            &record.terminal,
            &record.decision_id,
            record
                .command
                .as_ref()
                .map(|c| (&c.operation_id, c.new_request)),
        );
        anyhow::ensure!(
            serde_json::to_vec(&receipt)?.len() <= RECEIPT_BYTES,
            "C01_CAPACITY: known receipt"
        );
        let rows: Vec<_> = file
            .requests
            .iter()
            .filter(|r| r.id == record.row_id)
            .collect();
        anyhow::ensure!(rows.len() <= 1, "C01_CAPACITY: duplicate generation rows");
        let used = serde_json::to_vec(&(record, rows))?.len();
        // Reserve the maximum signed decision while pending. Once present the
        // actual outbox is already included; keep the same slot until reconciled.
        let remaining = if record.outbox.is_none() {
            24576 + RECEIPT_BYTES
        } else {
            0
        };
        reserved_remaining = reserved_remaining
            .checked_add(remaining)
            .context("Reservation overflow")?;
        anyhow::ensure!(
            used.checked_add(remaining)
                .context("Reservation overflow")?
                <= RESOURCE_BYTES,
            "C01_CAPACITY: complete generation reservation"
        );
    }
    anyhow::ensure!(
        known
            .values()
            .all(|n| *n <= MAX_REQUEST_RECEIPTS_PER_SENDER),
        "C01_CAPACITY: remote known pool"
    );
    let mut unknown = std::collections::HashMap::<&str, usize>::new();
    for receipt in &file.unknown_cancels {
        *unknown.entry(&receipt.requester).or_default() += 1;
        anyhow::ensure!(
            serde_json::to_vec(receipt)?.len() <= RECEIPT_BYTES,
            "C01_CAPACITY: unknown receipt"
        );
    }
    anyhow::ensure!(
        unknown.values().all(|n| *n <= MAX_UNKNOWN_PER_REMOTE),
        "C01_CAPACITY: remote unknown pool"
    );
    let unowned_rows: Vec<_> = file
        .requests
        .iter()
        .filter(|row| !file.protected.iter().any(|record| record.row_id == row.id))
        .collect();
    // Explicit envelope/index pool, including every visible legacy/history row
    // not already charged to a protected resource slot. 4096 leaves conservative
    // root/array overhead; exact encrypted-store transition cost remains separate.
    anyhow::ensure!(
        serde_json::to_vec(&unowned_rows)?
            .len()
            .checked_add(4096)
            .context("Index overflow")?
            <= 7_340_032,
        "C01_CAPACITY: envelope/index pool"
    );
    anyhow::ensure!(
        serde_json::to_vec(file)?
            .len()
            .checked_add(reserved_remaining)
            .context("Snapshot reservation overflow")?
            <= MAX_LOGICAL_BYTES,
        "C01_CAPACITY: logical snapshot including future outboxes"
    );
    Ok(())
}
async fn save_checked(
    data_dir: &Path,
    file: &PendingRequestsFile,
    guard: std::sync::Arc<tokio::sync::MutexGuard<'static, ()>>,
) -> Result<()> {
    check_accounting(file)?;
    #[cfg(target_os = "linux")]
    {
        protected_owner::persist(data_dir, file, guard).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        anyhow::bail!(nostr_handshake::POLICY_PENDING)
    }
}
fn new_row(proof: &Event, payload: &RequestPayload, outbound: bool) -> Result<PendingPeerRequest> {
    let peer = if outbound {
        nostr_handshake::envelope_recipient(proof)?
    } else {
        proof.pubkey
    };
    Ok(PendingPeerRequest {
        id: uuid::Uuid::new_v4().to_string(),
        from_nostr_pubkey: peer.to_hex(),
        from_nostr_npub: peer.to_bech32()?,
        from_did: if outbound {
            String::new()
        } else {
            payload.from_did.clone()
        },
        from_name: if outbound { None } else { payload.name.clone() },
        message: payload.message.clone(),
        received_at: chrono::DateTime::from_timestamp(i64::try_from(validated_time()?)?, 0)
            .context("C01 display timestamp overflow")?
            .to_rfc3339(),
        state: if outbound {
            PendingState::Sent
        } else {
            PendingState::Pending
        },
        outbound,
        source_event_id: Some(proof.id.to_hex()),
    })
}
fn generation(
    proof: Event,
    row_id: String,
    outbound: bool,
    command: Option<Command>,
) -> Generation {
    Generation {
        proof,
        row_id,
        outbound,
        command,
        terminal: None,
        decision_id: None,
        outbox: None,
        notify: false,
        attempts: 0,
        next_attempt: 0,
        mint: None,
        approver_membership: None,
    }
}
fn visible_capacity(file: &PendingRequestsFile, peer: &str, outbound: bool) -> Result<()> {
    let reserved = if outbound {
        file.reservations
            .iter()
            .filter(|r| r.command.recipient == peer)
            .count()
    } else {
        0
    };
    anyhow::ensure!(
        file.requests
            .iter()
            .filter(|r| r.from_nostr_pubkey == peer
                && r.outbound == outbound
                && matches!(r.state, PendingState::Pending | PendingState::Sent))
            .count()
            + reserved
            < MAX_PENDING_PER_PUBKEY,
        "C01_CAPACITY: pending request limit"
    );
    Ok(())
}

/// Caller holds outbound_decision_guard through publish. Same command always
/// yields the original signed event, even if a previous save returned after an
/// uncertain directory fsync: rewrite+fsync before allowing publication again.
pub async fn prepare_outbound(
    data_dir: &Path,
    mut command: Command,
) -> Result<(PendingPeerRequest, Event)> {
    #[cfg(all(test, target_os = "linux"))]
    let _ = protected_owner::fixture::select(data_dir);
    #[cfg(target_os = "linux")]
    let inspected_now = protected_owner::inspect_time(data_dir).await?;
    #[cfg(not(target_os = "linux"))]
    let inspected_now = validated_time()?;
    let created_at = command_valid_at(&command, inspected_now)?;
    let recipient = nostr_sdk::prelude::PublicKey::from_hex(&command.recipient)?;
    anyhow::ensure!(
        recipient.to_hex() == command.recipient,
        "Canonical remote key required"
    );
    if let Some(input) = &command.rpc_name {
        anyhow::ensure!(
            input.name.is_none() || input.name == command.payload.name,
            "Command name input mismatch"
        );
    }
    let _guard = std::sync::Arc::new(PENDING_STORE_LOCK.lock().await);
    let mut file = load_pending_file(data_dir).await?;
    if let Some(existing) = file
        .protected
        .iter()
        .find(|r| r.command.as_ref().map(|c| &c.operation_id) == Some(&command.operation_id))
    {
        let retained = existing
            .command
            .as_ref()
            .context("Prepared command missing")?;
        // Resolve ONLY server-owned metadata from the prepared command. This is
        // not a partial-payload comparison: the complete command and signed
        // payload must still match below, including the original RPC name input.
        // Legacy commands never gain provenance by guessing from current state.
        if let Some(input) = &command.rpc_name {
            anyhow::ensure!(
                retained.rpc_name.as_ref() == Some(input),
                "Command identity conflict"
            );
            command.payload.version = retained.payload.version.clone();
            if input.name.is_none() {
                command.payload.name = retained.payload.name.clone();
            }
        }
        anyhow::ensure!(
            existing.command.as_ref() == Some(&command),
            "Command identity conflict"
        );
        anyhow::ensure!(
            existing.terminal.is_none(),
            "Request already terminal; use a new operation_id for a new request"
        );
        let row = file
            .requests
            .iter()
            .find(|r| r.id == existing.row_id)
            .context("Prepared row missing; recovery required")?
            .clone();
        let event = existing.proof.clone();
        let payload =
            nostr_handshake::authenticate_request(&data_dir.join("identity"), &event).await?;
        anyhow::ensure!(
            payload == command.payload
                && nostr_handshake::envelope_recipient(&event)?.to_hex() == command.recipient
                && row.source_event_id.as_deref() == Some(event.id.to_hex().as_str())
                && row.outbound
                && row.from_nostr_pubkey == command.recipient,
            "Prepared command/proof/row mismatch"
        );
        nostr_handshake::verify_command_binding(
            &data_dir.join("identity"),
            &event,
            &command.operation_id,
            command.new_request,
            created_at,
            command.rpc_name.as_ref(),
        )
        .await?;
        admit_time(&event)?;
        save_checked(data_dir, &file, _guard.clone()).await?;
        return Ok((row, event));
    }
    anyhow::ensure!(
        !file.requests.iter().any(|r| r.outbound
            && r.from_nostr_pubkey == command.recipient
            && r.source_event_id.is_none()
            && r.state == PendingState::Sent),
        nostr_handshake::MIGRATION_REQUIRED
    );
    anyhow::ensure!(
        command.new_request,
        "C01_NEW_INTENT_REQUIRED: absent operation cannot be retried as new"
    );
    #[cfg(target_os = "linux")]
    {
        protected_owner::prepare_command(data_dir, command, created_at, _guard.clone()).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        anyhow::bail!(nostr_handshake::POLICY_PENDING)
    }
}

/// Internal read-only snapshot, NOT publication permission or a durability receipt.
/// Unconnected until outer authorization is qualified; current_did must come from
/// trusted node state, never RPC parameters. No per-account ownership is invented.
/// Returns only fields actually retained by Command (not original npub spelling).
/// This helper owns the store lock across proof authentication; it never creates,
/// repairs, recommits, signs or publishes. A later effect must revalidate under
/// decision ownership; these cloned values cannot authorize publication later.
/// Activation remains the caller boundary and is deliberately still closed.
/// Parent-only visibility prevents direct RPC use before that boundary is reviewed.
pub(super) async fn resolve_retained_outbound(
    data_dir: &Path,
    operation_id: &str,
    current_did: &str,
) -> Result<(Command, PendingPeerRequest, Event)> {
    let origin = command_created_at(operation_id)?;
    anyhow::ensure!(
        !current_did.is_empty(),
        "Retained lookup requires current node identity"
    );
    let _guard = std::sync::Arc::new(PENDING_STORE_LOCK.lock().await);
    let file = load_pending_file(data_dir).await?;
    let mut matches = file
        .protected
        .iter()
        .filter(|r| r.command.as_ref().map(|c| c.operation_id.as_str()) == Some(operation_id));
    let record = matches
        .next()
        .context("Retained command missing; recovery required")?;
    anyhow::ensure!(
        matches.next().is_none(),
        "Ambiguous retained command; recovery required"
    );
    let command = record
        .command
        .as_ref()
        .context("Retained command missing")?;
    anyhow::ensure!(
        record.outbound
            && record.terminal.is_none()
            && record.decision_id.is_none()
            && record.outbox.is_none()
            && !record.notify
            && record.attempts == 0
            && record.next_attempt == 0,
        "Retained generation is not actionable"
    );
    anyhow::ensure!(
        command.new_request && command.payload.from_did == current_did,
        "Retained command identity changed"
    );
    let input = command
        .rpc_name
        .as_ref()
        .context(nostr_handshake::MIGRATION_REQUIRED)?;
    anyhow::ensure!(
        input.name.is_none() || input.name == command.payload.name,
        "Retained name provenance mismatch"
    );
    let recipient = nostr_sdk::prelude::PublicKey::from_hex(&command.recipient)?;
    anyhow::ensure!(
        recipient.to_hex() == command.recipient,
        "Canonical remote key required"
    );
    anyhow::ensure!(
        file.protected
            .iter()
            .filter(|r| r.row_id == record.row_id || r.proof.id == record.proof.id)
            .count()
            == 1,
        "Ambiguous retained proof or row; recovery required"
    );
    let mut rows = file.requests.iter().filter(|r| r.id == record.row_id);
    let row = rows
        .next()
        .context("Retained row missing; recovery required")?;
    anyhow::ensure!(
        rows.next().is_none()
            && file
                .requests
                .iter()
                .filter(|r| r.source_event_id.as_deref() == Some(record.proof.id.to_hex().as_str()))
                .count()
                == 1,
        "Ambiguous retained row; recovery required"
    );
    anyhow::ensure!(
        row.outbound
            && row.state == PendingState::Sent
            && row.source_event_id.as_deref() == Some(record.proof.id.to_hex().as_str())
            && row.from_nostr_pubkey == command.recipient
            && row.from_nostr_npub == recipient.to_bech32()?
            && row.from_did.is_empty()
            && row.from_name.is_none()
            && row.message == command.payload.message,
        "Retained command/proof/row mismatch"
    );
    check_accounting(&file)?;
    let identity_dir = data_dir.join("identity");
    let payload = nostr_handshake::authenticate_request(&identity_dir, &record.proof).await?;
    anyhow::ensure!(
        payload == command.payload
            && nostr_handshake::envelope_recipient(&record.proof)? == recipient,
        "Retained command/proof mismatch"
    );
    nostr_handshake::verify_command_binding(
        &identity_dir,
        &record.proof,
        operation_id,
        command.new_request,
        origin,
        Some(input),
    )
    .await?;
    // This read-only resolver is not an effect permit. Validate the independent
    // trajectory without rewriting the journal; the later effect fences again.
    #[cfg(target_os = "linux")]
    let now = protected_owner::inspect_time(data_dir).await?;
    #[cfg(not(target_os = "linux"))]
    let now = validated_time()?;
    command_valid_at(command, now)?;
    request_valid_at(record.proof.created_at.as_u64(), now)?;
    Ok((command.clone(), row.clone(), record.proof.clone()))
}

pub async fn receive_request(data_dir: &Path, proof: &Event) -> Result<Option<PendingPeerRequest>> {
    let payload =
        nostr_handshake::authenticate_incoming_request(&data_dir.join("identity"), proof).await?;
    let _guard = std::sync::Arc::new(PENDING_STORE_LOCK.lock().await);
    let mut file = load_pending_file(data_dir).await?;
    if file
        .protected
        .iter()
        .any(|record| record.proof.id == proof.id)
        || file
            .unknown_cancels
            .iter()
            .any(|r| r.request_id == proof.id.to_hex())
    {
        // Includes early cancel and terminal requests after restart. Never alias B.
        save_checked(data_dir, &file, _guard.clone()).await?;
        return Ok(None);
    }
    admit_time(proof)?;
    let sender = proof.pubkey.to_hex();
    anyhow::ensure!(
        !file.requests.iter().any(|r| !r.outbound
            && r.from_nostr_pubkey == sender
            && r.source_event_id.is_none()
            && matches!(r.state, PendingState::Pending | PendingState::Approved)),
        nostr_handshake::MIGRATION_REQUIRED
    );
    reserve(&file, &sender)?;
    visible_capacity(&file, &sender, false)?;
    let row = new_row(proof, &payload, false)?;
    // C1 retains every generation, even if a display groups the same peer.
    file.protected
        .push(generation(proof.clone(), row.id.clone(), false, None));
    file.requests.push(row.clone());
    save_checked(data_dir, &file, _guard.clone()).await?;
    Ok(Some(row))
}

/// Validate the original signed proof and direction BEFORE any visible state
/// or membership effect. Unknown accept/reject cannot authorize an outbound row.
pub async fn receive_decision(data_dir: &Path, envelope: &Event) -> Result<DecisionEffect> {
    let (proof, _, decision) =
        nostr_handshake::authenticate_decision(&data_dir.join("identity"), envelope, true).await?;
    let _guard = std::sync::Arc::new(PENDING_STORE_LOCK.lock().await);
    let mut file = load_pending_file(data_dir).await?;
    let index = match file
        .protected
        .iter()
        .position(|record| record.proof.id == proof.id)
    {
        Some(i) => i,
        None => {
            anyhow::ensure!(
                matches!(&decision, PeerDecision::Cancel { .. }),
                "No prepared outbound generation for decision"
            );
            admit_time(&proof)?;
            let id = proof.id.to_hex();
            if let Some(prior) = file.unknown_cancels.iter().find(|r| r.request_id == id) {
                anyhow::ensure!(
                    prior.decision_id == envelope.id.to_hex(),
                    "Conflicting terminal decision; first durable decision wins"
                );
            } else {
                let requester = proof.pubkey.to_hex();
                anyhow::ensure!(
                    file.unknown_cancels.len() < MAX_UNKNOWN
                        && file
                            .unknown_cancels
                            .iter()
                            .filter(|r| r.requester == requester)
                            .count()
                            < MAX_UNKNOWN_PER_REMOTE,
                    "C01_CAPACITY: unknown cancel was NOT remembered"
                );
                file.unknown_cancels.push(UnknownCancel {
                    request_id: id,
                    requester,
                    recipient: nostr_handshake::envelope_recipient(&proof)?.to_hex(),
                    created_at: proof.created_at.as_u64(),
                    decision_id: envelope.id.to_hex(),
                });
            }
            save_checked(data_dir, &file, _guard.clone()).await?;
            return Ok(DecisionEffect::Recorded);
        }
    };
    let record = &file.protected[index];
    if let Some(terminal) = &record.terminal {
        anyhow::ensure!(
            record.decision_id.as_deref() == Some(envelope.id.to_hex().as_str()),
            "Conflicting terminal decision; first durable decision wins"
        );
        if *terminal == Terminal::Accepting {
            #[cfg(target_os = "linux")]
            if protected_owner::acceptance_retryable(
                data_dir,
                proof.id.to_hex(),
                envelope.id.to_hex(),
                _guard.clone(),
            )
            .await?
            {
                admit_time(&record.proof)?;
                let PeerDecision::Accept { invite_code } = decision else {
                    anyhow::bail!("C01 acceptance decision mismatch");
                };
                let row = file
                    .requests
                    .iter()
                    .find(|row| row.id == record.row_id)
                    .context("C01 acceptance row missing")?;
                return Ok(DecisionEffect::Apply {
                    row: row.clone(),
                    invite_code,
                });
            }
            anyhow::bail!("C01_ACCEPTANCE_RECOVERY_REQUIRED: membership effect may have occurred; reconcile before retry");
        }
        // The exact actor/proof/envelope was authenticated before lookup and
        // this terminal receipt was read against the independent anchor under
        // the pending lock. A completed replay has no new effect to fence or
        // persist. Only the same live owner's definitely-uninvoked acceptance
        // may resume above; recovered/consumed Accepting remains reconciliation-only.
        return Ok(DecisionEffect::Recorded);
    }
    admit_time(&record.proof)?;
    let id = record.row_id.clone();
    let outbound = record.outbound;
    let mut effect = DecisionEffect::Recorded;
    let terminal = match decision {
        PeerDecision::Cancel { .. } => {
            anyhow::ensure!(!outbound, "Cancellation direction mismatch");
            file.requests.retain(|r| r.id != id);
            Terminal::Cancelled
        }
        PeerDecision::Reject { .. } | PeerDecision::Accept { .. } => {
            anyhow::ensure!(outbound, "Reply direction mismatch");
            let row = file
                .requests
                .iter_mut()
                .find(|r| r.id == id)
                .context("Prepared outbound row missing")?;
            anyhow::ensure!(
                row.state == PendingState::Sent
                    && row.source_event_id.as_deref() == Some(proof.id.to_hex().as_str()),
                "Outbound generation no longer actionable"
            );
            match decision {
                PeerDecision::Accept { invite_code } => {
                    effect = DecisionEffect::Apply {
                        row: row.clone(),
                        invite_code,
                    };
                    Terminal::Accepting
                }
                _ => {
                    row.state = PendingState::Rejected;
                    Terminal::Rejected
                }
            }
        }
    };
    file.protected[index].terminal = Some(terminal);
    file.protected[index].decision_id = Some(envelope.id.to_hex());
    save_checked(data_dir, &file, _guard.clone()).await?;
    Ok(effect)
}

pub async fn complete_acceptance(
    data_dir: &Path,
    row_id: &str,
    decision_id: &str,
    did: &str,
) -> Result<()> {
    let _guard = std::sync::Arc::new(PENDING_STORE_LOCK.lock().await);
    let mut file = load_pending_file(data_dir).await?;
    let record = file
        .protected
        .iter_mut()
        .find(|r| r.row_id == row_id)
        .context("Generation missing")?;
    anyhow::ensure!(
        record.outbound
            && record.terminal == Some(Terminal::Accepting)
            && record.decision_id.as_deref() == Some(decision_id),
        "Acceptance completion mismatch"
    );
    let row = file
        .requests
        .iter_mut()
        .find(|r| r.id == row_id)
        .context("Outbound row missing")?;
    anyhow::ensure!(
        !did.is_empty() && (row.from_did.is_empty() || row.from_did == did),
        "Authenticated DID mismatch"
    );
    row.from_did = did.to_owned();
    row.state = PendingState::Approved;
    record.terminal = Some(Terminal::Accepted);
    save_checked(data_dir, &file, _guard.clone()).await
}

/// Atomically commit local decision AND exact encrypted reply. Caller holds
/// outbound_decision_guard, also used by inbound terminal dispatch.
pub async fn local_decision(
    data_dir: &Path,
    row_id: &str,
    decision: PeerDecision,
) -> Result<Event> {
    local_decision_with_notification(data_dir, row_id, decision, true).await
}

pub async fn local_decision_with_notification(
    data_dir: &Path,
    row_id: &str,
    decision: PeerDecision,
    notify: bool,
) -> Result<Event> {
    let _guard = std::sync::Arc::new(PENDING_STORE_LOCK.lock().await);
    let mut file = load_pending_file(data_dir).await?;
    let index = file
        .protected
        .iter()
        .position(|r| r.row_id == row_id)
        .context(nostr_handshake::MIGRATION_REQUIRED)?;
    let record = &file.protected[index];
    admit_time(&record.proof)?;
    if let Some(event) = &record.outbox {
        let (_, _, existing) =
            nostr_handshake::authenticate_decision(&data_dir.join("identity"), event, false)
                .await?;
        anyhow::ensure!(
            existing == decision && record.notify == notify,
            "Decision command conflict"
        );
        let event = event.clone();
        save_checked(data_dir, &file, _guard.clone()).await?;
        return Ok(event);
    }
    anyhow::ensure!(record.terminal.is_none(), "Request already terminal");
    let row = file
        .requests
        .iter()
        .find(|r| r.id == row_id)
        .context("Request row missing")?;
    let terminal = match &decision {
        PeerDecision::Cancel { .. } => {
            anyhow::ensure!(
                record.outbound && row.state == PendingState::Sent,
                "Not a cancellable generation"
            );
            Terminal::Cancelled
        }
        PeerDecision::Accept { .. } => {
            anyhow::ensure!(
                !record.outbound && row.state == PendingState::Pending,
                "Not an approvable generation"
            );
            Terminal::Accepted
        }
        PeerDecision::Reject { .. } => {
            anyhow::ensure!(
                !record.outbound && row.state == PendingState::Pending,
                "Not a rejectable generation"
            );
            Terminal::Rejected
        }
    };
    #[cfg(target_os = "linux")]
    let event =
        protected_owner::prepare_decision(data_dir, row_id.to_owned(), decision, _guard.clone())
            .await?;
    #[cfg(not(target_os = "linux"))]
    let event: Event = { anyhow::bail!(nostr_handshake::POLICY_PENDING) };
    let record = &mut file.protected[index];
    record.terminal = Some(terminal.clone());
    record.decision_id = Some(event.id.to_hex());
    record.outbox = Some(event.clone());
    record.notify = notify;
    if terminal == Terminal::Cancelled {
        file.requests.retain(|r| r.id != row_id);
    } else if let Some(row) = file.requests.iter_mut().find(|r| r.id == row_id) {
        row.state = if terminal == Terminal::Accepted {
            PendingState::Approved
        } else {
            PendingState::Rejected
        };
    }
    save_checked(data_dir, &file, _guard.clone()).await?;
    Ok(event)
}

pub async fn recovery_required(data_dir: &Path) -> Result<Vec<String>> {
    #[cfg(target_os = "linux")]
    if protected_owner::installed_for(data_dir) {
        return protected_owner::recovery_required(data_dir).await;
    }
    // Unactivated nodes still expose strictly read-only legacy/migration status.
    // load_pending_file refuses plaintext protected state; installed-owner errors
    // above must propagate rather than silently falling back to this path.
    let file = load_pending_file(data_dir).await?;
    Ok(file
        .protected
        .iter()
        .filter(|r| r.terminal == Some(Terminal::Accepting))
        .map(|r| r.row_id.clone())
        .collect())
}

pub async fn proof_for(data_dir: &Path, row_id: &str) -> Result<Event> {
    let _guard = std::sync::Arc::new(PENDING_STORE_LOCK.lock().await);
    let file = load_pending_file(data_dir).await?;
    let record = file
        .protected
        .iter()
        .find(|r| r.row_id == row_id)
        .context(nostr_handshake::MIGRATION_REQUIRED)?;
    nostr_handshake::authenticate_request(&data_dir.join("identity"), &record.proof).await?;
    admit_time(&record.proof)?;
    Ok(record.proof.clone())
}

pub async fn prepared_reply(data_dir: &Path, row_id: &str) -> Result<Option<Event>> {
    let _guard = std::sync::Arc::new(PENDING_STORE_LOCK.lock().await);
    let file = load_pending_file(data_dir).await?;
    let record = file.protected.iter().find(|r| r.row_id == row_id);
    if let Some(record) = record {
        admit_time(&record.proof)?;
    }
    let event = record.and_then(|r| r.outbox.clone());
    // Visibility after a failed prior fsync is insufficient: recommit before use.
    save_checked(data_dir, &file, _guard.clone()).await?;
    Ok(event)
}

/// Persist the direct approval's publication attempt before touching the relay.
/// Caller holds outbound_decision_guard and rechecks approval eligibility before
/// sending. This is not a due-time claim: explicit manual retry remains allowed.
/// A failed/uncertain send retains the exact outbox for the normal due retry.
/// Do not claim the batch here: unrelated prepared replies must remain due.
pub async fn record_approval_attempt(data_dir: &Path, row_id: &str, event_id: &str) -> Result<()> {
    let _guard = std::sync::Arc::new(PENDING_STORE_LOCK.lock().await);
    let mut file = load_pending_file(data_dir).await?;
    let record = file
        .protected
        .iter_mut()
        .find(|r| r.row_id == row_id)
        .context("Generation missing")?;
    admit_time(&record.proof)?;
    anyhow::ensure!(
        !record.outbound
            && record.terminal == Some(Terminal::Accepted)
            && record.notify
            && record
                .outbox
                .as_ref()
                .map(|event| event.id.to_hex())
                .as_deref()
                == Some(event_id),
        "Approval publication mismatch"
    );
    record.attempts = record.attempts.saturating_add(1);
    let delay = 30_i64
        .saturating_mul(1_i64 << record.attempts.min(7))
        .min(3600);
    record.next_attempt = i64::try_from(validated_time()?)?
        .checked_add(delay)
        .context("Retry time overflow")?;
    save_checked(data_dir, &file, _guard.clone()).await
}

/// Original-horizon retries only. Terminal resources remain held indefinitely
/// until protected cleanup and external-effect reconciliation are integrated.
pub async fn claim_replies(data_dir: &Path) -> Result<Vec<Event>> {
    let _guard = std::sync::Arc::new(PENDING_STORE_LOCK.lock().await);
    let mut file = load_pending_file(data_dir).await?;
    let now = i64::try_from(validated_time()?)?;
    let mut events = Vec::new();
    let eligible = due_replies(&file, now)?;
    for index in eligible {
        let record = &mut file.protected[index];
        if events.len() >= 4 {
            break;
        }
        // A clock fault is not an expired individual item: propagate it rather
        // than silently continuing the batch on a frozen authority.
        admit_time(&record.proof)?;
        if let Some(event) = &record.outbox {
            record.attempts = record.attempts.saturating_add(1);
            let delay = 30_i64
                .saturating_mul(1_i64 << record.attempts.min(7))
                .min(3600);
            record.next_attempt = now.checked_add(delay).context("Retry time overflow")?;
            events.push(event.clone());
        }
    }
    if !events.is_empty() {
        file.retry_batch_not_before = now.checked_add(30).context("Retry batch overflow")?;
    }
    save_checked(data_dir, &file, _guard.clone()).await?;
    Ok(events)
}

fn due_replies(file: &PendingRequestsFile, now: i64) -> Result<Vec<usize>> {
    // Manual attempts do not claim or postpone unrelated automatic batches.
    if now < file.retry_batch_not_before {
        return Ok(Vec::new());
    }
    let now_u64 = u64::try_from(now)?;
    let mut due: Vec<_> = file
        .protected
        .iter()
        .enumerate()
        .filter(|(_, record)| {
            record.notify
                && record.outbox.is_some()
                && record.next_attempt <= now
                && request_valid_at(record.proof.created_at.as_u64(), now_u64).is_ok()
        })
        .map(|(index, _)| index)
        .collect();
    // Oldest due first. A constantly failing first four cannot starve later
    // entries; equal due times have a stable authenticated EventId tie-breaker.
    due.sort_by_key(|&index| {
        (
            file.protected[index].next_attempt,
            file.protected[index].proof.id.to_hex(),
        )
    });
    due.truncate(4);
    Ok(due)
}

#[cfg(target_os = "linux")]
#[path = "pending_snapshot.rs"]
pub(crate) mod snapshot_mapping;
#[cfg(target_os = "linux")]
#[path = "pending_storage_bridge.rs"]
pub(crate) mod storage_bridge;

#[cfg(target_os = "linux")]
#[path = "pending_migration.rs"]
mod migration;
#[cfg(target_os = "linux")]
#[path = "pending_protected_owner.rs"]
pub(crate) mod protected_owner;

#[cfg(target_os = "linux")]
#[path = "pending_preparation.rs"]
mod preparation;

#[cfg(test)]
#[path = "correlation_d4_tests.rs"]
mod d4_tests;

#[cfg(test)]
#[path = "correlation_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "correlation_retry_content_tests.rs"]
mod retry_content_tests;

#[cfg(test)]
#[path = "correlation_retained_tests.rs"]
mod retained_tests;

#[cfg(test)]
#[path = "correlation_owner_tests.rs"]
mod owner_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "pending_preparation_tests.rs"]
mod preparation_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "pending_one_shot_tests.rs"]
mod one_shot_tests;
