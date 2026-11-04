//! Protected pending::correlation snapshot mapping; activation is separate.
//! Exact lane55 DTO -> lane90 Snapshot mapping. No I/O, clock, pruning, effects,
//! signing, migration, or Fence implementation. Caller must authenticate journal
//! provenance and decrypted command/decision bindings before use; a valid signed
//! envelope alone does not prove the meaning of its encrypted content.
//!
//! All Generations retain their resource slots, including Accepting and terminal
//! records without visible rows. retain_until is a minimum, NOT a GC permit.
//! Future byte charges preserve lane55's reservation; they are logical capacity,
//! NOT durable pre-sign admission, disk allocation, or a universal invite bound.
use super::*;
use crate::federation::protected_storage as storage;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

const MAPPING: &str = "pending-journal-snapshot-candidate-v1";
const FUTURE_BYTES: usize = 24576 + RECEIPT_BYTES;

fn retention(created_at: u64) -> Result<u64> {
    created_at
        .checked_add(REQUEST_HORIZON)
        .and_then(|time| time.checked_add(RETENTION_MARGIN))
        .context("C01_MAPPING: retention overflow")
}
fn canonical_hex(value: &str) -> Result<()> {
    anyhow::ensure!(
        value.len() == 64
            && value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "C01_MAPPING: noncanonical identity"
    );
    Ok(())
}
fn unique(set: &mut HashSet<String>, value: &str) -> Result<()> {
    anyhow::ensure!(
        !value.is_empty() && set.insert(value.to_owned()),
        "C01_MAPPING: duplicate or empty identity"
    );
    Ok(())
}
fn count(pool: &mut HashMap<String, usize>, remote: &str, maximum: usize) -> Result<()> {
    let n = pool.entry(remote.to_owned()).or_default();
    *n = n.checked_add(1).context("C01_MAPPING: count overflow")?;
    anyhow::ensure!(*n <= maximum, "C01_MAPPING: remote pool exhausted");
    Ok(())
}
fn strict<T: DeserializeOwned + Serialize>(value: &Value) -> Result<T> {
    let original = value.clone();
    let restored: T = serde_json::from_value(original.clone())?;
    // Lane55 DTOs do not deny unknown fields. Never silently discard them here.
    anyhow::ensure!(
        serde_json::to_value(&restored)? == original,
        "C01_MAPPING: lossy or noncanonical DTO"
    );
    Ok(restored)
}

/// Pure, immutable candidate conversion. Preserves all fields and array order.
/// The caller supplies its authenticated local pubkey, never one from metadata.
pub(crate) fn to_snapshot(
    file: &PendingRequestsFile,
    local_pubkey: &str,
) -> Result<storage::Snapshot> {
    canonical_hex(local_pubkey)?;
    anyhow::ensure!(
        resource_slots(file) <= storage::PAYLOAD_COUNT
            && resource_slots(file)
                .checked_add(file.request_receipts.len())
                .context("C01_MAPPING: count overflow")?
                <= storage::KNOWN_COUNT
            && file.unknown_cancels.len() <= storage::UNKNOWN_COUNT,
        "C01_MAPPING: global pools exhausted"
    );
    let mut snapshot = storage::Snapshot {
        known: Vec::new(),
        payloads: Vec::new(),
        unknown: Vec::new(),
        metadata: Value::Null,
    };
    let mut identities = HashSet::new();
    let mut row_ids = HashSet::new();
    let mut owners = HashSet::new();
    let mut operations = HashSet::new();
    let mut live = HashMap::<(String, bool), usize>::new();
    let mut known = HashMap::new();
    let mut unknown = HashMap::new();
    for row in &file.requests {
        unique(&mut row_ids, &row.id)?;
    }
    for reservation in &file.reservations {
        let command = &reservation.command;
        canonical_hex(&command.recipient)?;
        anyhow::ensure!(
            command.new_request && command.recipient != local_pubkey,
            "C01_MAPPING: invalid command reservation"
        );
        let origin = command_created_at(&command.operation_id)?;
        unique(&mut operations, &command.operation_id)?;
        unique(&mut owners, &reservation.row_id)?;
        anyhow::ensure!(
            !row_ids.contains(&reservation.row_id),
            "C01_MAPPING: reserved row already visible"
        );
        count(
            &mut known,
            &command.recipient,
            MAX_REQUEST_RECEIPTS_PER_SENDER,
        )?;
        let n = live.entry((command.recipient.clone(), true)).or_default();
        *n += 1;
        anyhow::ensure!(
            *n <= MAX_PENDING_PER_PUBKEY,
            "C01_MAPPING: reserved live pool exhausted"
        );
        preparation::validate_unsigned_reservation(reservation, local_pubkey)?;
        if let Some(unsigned) = &reservation.unsigned {
            unique(
                &mut identities,
                &unsigned
                    .id
                    .context("C01_MAPPING: reserved EventId missing")?
                    .to_hex(),
            )?;
        }
        snapshot.known.push(
            json!({"kind":"command", "operation_id":command.operation_id,
            "recipient":command.recipient, "retain_until":retention(origin)?}),
        );
        // Charge the FULL slot while unsigned, including prospective proof,
        // visible row, command binding, terminal decision and recovery metadata.
        snapshot.payloads.push(json!({"reservation":reservation}));
    }
    for receipt in &file.request_receipts {
        canonical_hex(&receipt.event.id)?;
        canonical_hex(&receipt.sender)?;
        unique(&mut identities, &receipt.event.id)?;
        count(&mut known, &receipt.sender, MAX_REQUEST_RECEIPTS_PER_SENDER)?;
        snapshot
            .known
            .push(json!({"kind": "legacy", "receipt": receipt,
            "retain_until": retention(receipt.event.created_at)?}));
    }
    for record in &file.protected {
        if let Some(claim) = &record.approver_membership {
            storage_bridge::bilateral::validate(record, &file.requests, &claim.endpoint)?;
        }
        anyhow::ensure!(
            serde_json::to_vec(&record.proof)?.len() <= 8192,
            "C01_MAPPING: signed request bound"
        );
        let id = record.proof.id.to_hex();
        unique(&mut identities, &id)?;
        unique(&mut owners, &record.row_id)?;
        let recipient = nostr_handshake::envelope_recipient(&record.proof)?.to_hex();
        let requester = record.proof.pubkey.to_hex();
        anyhow::ensure!(
            requester != recipient
                && if record.outbound {
                    requester == local_pubkey
                } else {
                    recipient == local_pubkey
                },
            "C01_MAPPING: local endpoint/direction mismatch"
        );
        let peer = if record.outbound {
            &recipient
        } else {
            &requester
        };
        count(&mut known, peer, MAX_REQUEST_RECEIPTS_PER_SENDER)?;
        let row = file.requests.iter().find(|row| row.id == record.row_id);
        if let Some(row) = row {
            anyhow::ensure!(
                row.source_event_id.as_deref() == Some(id.as_str())
                    && row.outbound == record.outbound
                    && row.from_nostr_pubkey == *peer,
                "C01_MAPPING: generation row binding mismatch"
            );
            let expected = match record.terminal.as_ref() {
                None => {
                    if record.outbound {
                        PendingState::Sent
                    } else {
                        PendingState::Pending
                    }
                }
                Some(Terminal::Accepting) => PendingState::Sent,
                Some(Terminal::Accepted) => PendingState::Approved,
                Some(Terminal::Rejected) => PendingState::Rejected,
                Some(Terminal::Cancelled) => anyhow::bail!("C01_MAPPING: cancelled row retained"),
            };
            // Legacy expiry can alter display state without releasing resources.
            anyhow::ensure!(
                row.state == expected || row.state == PendingState::Expired,
                "C01_MAPPING: terminal/visible state mismatch"
            );
            if matches!(row.state, PendingState::Pending | PendingState::Sent) {
                let n = live.entry((peer.clone(), record.outbound)).or_default();
                *n += 1;
                anyhow::ensure!(
                    *n <= MAX_PENDING_PER_PUBKEY,
                    "C01_MAPPING: live direction pool exhausted"
                );
            }
        }
        // Lane55 removes only cancelled generation rows. Other missing rows are
        // ambiguous recovery state: never manufacture them or silently compact.
        anyhow::ensure!(
            if record.terminal == Some(Terminal::Cancelled) {
                row.is_none()
            } else {
                row.is_some()
            },
            "C01_MAPPING: missing or unexpected generation row"
        );
        anyhow::ensure!(
            record.terminal.is_some() == record.decision_id.is_some(),
            "C01_MAPPING: terminal decision identity mismatch"
        );
        if let Some(decision) = &record.decision_id {
            canonical_hex(decision)?;
        }
        if let Some(command) = &record.command {
            anyhow::ensure!(
                record.outbound
                    && command.recipient == recipient
                    && command.new_request
                    && command_created_at(&command.operation_id)?
                        == record.proof.created_at.as_u64(),
                "C01_MAPPING: command origin/endpoint mismatch"
            );
            unique(&mut operations, &command.operation_id)?;
        }
        anyhow::ensure!(
            record.outbound == record.command.is_some(),
            "C01_MAPPING: command ownership mismatch"
        );
        if let Some(outbox) = &record.outbox {
            anyhow::ensure!(
                serde_json::to_vec(outbox)?.len() <= 24576,
                "C01_MAPPING: signed decision bound"
            );
            anyhow::ensure!(
                record.terminal.is_some()
                    && record.terminal != Some(Terminal::Accepting)
                    && record.decision_id.as_deref() == Some(outbox.id.to_hex().as_str())
                    && outbox.pubkey.to_hex() == local_pubkey
                    && nostr_handshake::envelope_recipient(outbox)?.to_hex() == *peer,
                "C01_MAPPING: outbox identity/direction mismatch"
            );
            anyhow::ensure!(
                record.next_attempt >= 0 && (record.attempts != 0 || record.next_attempt == 0),
                "C01_MAPPING: invalid retry floor"
            );
        } else {
            anyhow::ensure!(
                !record.notify && record.attempts == 0 && record.next_attempt == 0,
                "C01_MAPPING: retry metadata without outbox"
            );
        }
        anyhow::ensure!(
            record.terminal != Some(Terminal::Accepting) || record.outbound,
            "C01_MAPPING: inbound accepting record"
        );
        let receipt = (
            &record.proof.id,
            peer,
            record.outbound,
            record.proof.created_at.as_u64(),
            &record.row_id,
            &record.terminal,
            &record.decision_id,
            record
                .command
                .as_ref()
                .map(|command| (&command.operation_id, command.new_request)),
        );
        snapshot
            .known
            .push(json!({"kind": "generation", "receipt": receipt,
            "retain_until": retention(record.proof.created_at.as_u64())?}));
        let mint_future = record
            .mint
            .as_ref()
            .map(preparation::mint_future_bytes)
            .transpose()?
            .unwrap_or(0);
        anyhow::ensure!(
            record.mint.is_none() || !record.outbound,
            "C01_MAPPING: outbound mint reservation"
        );
        snapshot.payloads.push(json!({"generation": record, "row": row,
            "future_bytes": (if record.outbox.is_none() { FUTURE_BYTES } else { 0 }) + mint_future}));
    }
    for receipt in &file.unknown_cancels {
        canonical_hex(&receipt.request_id)?;
        canonical_hex(&receipt.decision_id)?;
        canonical_hex(&receipt.requester)?;
        canonical_hex(&receipt.recipient)?;
        unique(&mut identities, &receipt.request_id)?;
        anyhow::ensure!(
            receipt.recipient == local_pubkey && receipt.requester != local_pubkey,
            "C01_MAPPING: unknown cancel endpoint mismatch"
        );
        count(&mut unknown, &receipt.requester, MAX_UNKNOWN_PER_REMOTE)?;
        snapshot.unknown.push(json!({"receipt": receipt,
            "retain_until": retention(receipt.created_at)?}));
    }
    let unowned: Vec<_> = file
        .requests
        .iter()
        .filter(|row| !owners.contains(&row.id))
        .collect();
    for row in &unowned {
        anyhow::ensure!(
            !file
                .protected
                .iter()
                .any(|record| row.source_event_id.as_deref()
                    == Some(record.proof.id.to_hex().as_str())),
            "C01_MAPPING: generation aliased by unowned row"
        );
    }
    snapshot.metadata = json!({"mapping": MAPPING, "local_pubkey": local_pubkey,
        "row_order": file.requests.iter().map(|row| &row.id).collect::<Vec<_>>(),
        "unowned_rows": unowned});
    anyhow::ensure!(
        file.retry_batch_not_before >= 0,
        "C01_MAPPING: invalid automatic retry floor"
    );
    if file.retry_batch_not_before != 0 {
        snapshot.metadata["retry_batch_not_before"] = json!(file.retry_batch_not_before);
    }
    // Maximum-width header reserves the COMPLETE storage envelope, not just
    // pending JSON or metadata. prepare below repeats with the exact header.
    reserved_bytes(&snapshot, [255; 32], u64::MAX, u64::MAX)?;
    Ok(snapshot)
}

/// Maximum compact representation for every already-defined terminal state.
/// Reserve in the KNOWN pool as well as the full envelope, not in payload only.
/// No stored schema/limit change: prospective values exist only for accounting.
fn known_reserved_bytes(known: &Value) -> Result<usize> {
    let mut maximum = serde_json::to_vec(known)?.len();
    match known["kind"].as_str() {
        Some("legacy") => {}
        Some("command") => maximum = storage::COMPACT_BYTES - 1,
        Some("generation") => {
            for terminal in [
                Terminal::Accepting,
                Terminal::Accepted,
                Terminal::Rejected,
                Terminal::Cancelled,
            ] {
                let mut projected = known.clone();
                let receipt = projected["receipt"]
                    .as_array_mut()
                    .context("C01_MAPPING: invalid compact generation tuple")?;
                anyhow::ensure!(
                    receipt.len() == 8,
                    "C01_MAPPING: invalid compact tuple length"
                );
                receipt[5] = serde_json::to_value(terminal)?;
                receipt[6] = json!("f".repeat(64));
                maximum = maximum.max(serde_json::to_vec(&projected)?.len());
            }
        }
        _ => anyhow::bail!("C01_MAPPING: foreign compact record"),
    }
    anyhow::ensure!(
        maximum < storage::COMPACT_BYTES,
        "C01_MAPPING: prospective compact receipt exhausted"
    );
    Ok(maximum)
}

/// Count exact compact pool framing and the complete lane90 storage envelope.
/// Each row reserves its delimiter (strict <); arrays reserve brackets too.
fn reserved_bytes(
    snapshot: &storage::Snapshot,
    incarnation: [u8; 32],
    revision: u64,
    watermark: u64,
) -> Result<usize> {
    let accounting = snapshot.account()?;
    let mut known_future = 0usize;
    for known in &snapshot.known {
        let current = serde_json::to_vec(known)?.len();
        let additional = known_reserved_bytes(known)?
            .checked_sub(current)
            .context("C01_MAPPING: compact reservation underflow")?;
        known_future = known_future
            .checked_add(additional)
            .context("C01_MAPPING: compact reservation overflow")?;
    }
    anyhow::ensure!(
        accounting
            .known
            .checked_add(known_future)
            .context("C01_MAPPING: known pool overflow")?
            <= storage::KNOWN_COUNT * storage::COMPACT_BYTES,
        "C01_MAPPING: prospective known array framing exhausted"
    );
    let mut future = 0usize;
    for payload in &snapshot.payloads {
        if payload.get("reservation").is_some() {
            let used = serde_json::to_vec(payload)?.len();
            anyhow::ensure!(
                used < storage::PAYLOAD_BYTES,
                "C01_MAPPING: command resource slot exhausted"
            );
            future = future
                .checked_add(storage::PAYLOAD_BYTES - 1 - used)
                .context("C01_MAPPING: reservation overflow")?;
            continue;
        }
        let remaining = usize::try_from(
            payload["future_bytes"]
                .as_u64()
                .context("C01_MAPPING: missing future reservation")?,
        )?;
        // This helper is also the raw serialized-accounting primitive. Full
        // generation semantics are enforced by to_snapshot/from_snapshot, not
        // inferred from accounting-only synthetic payload values.
        let mint: Option<MintReservation> = payload
            .get("generation")
            .and_then(|g| g.get("mint"))
            .map(strict)
            .transpose()?;
        let mint_future = mint
            .as_ref()
            .map(preparation::mint_future_bytes)
            .transpose()?
            .unwrap_or(0);
        anyhow::ensure!(
            remaining == mint_future || remaining == FUTURE_BYTES + mint_future,
            "C01_MAPPING: invalid future reservation"
        );
        let bytes = serde_json::to_vec(payload)?
            .len()
            .checked_add(remaining)
            .context("C01_MAPPING: payload reservation overflow")?;
        anyhow::ensure!(
            bytes < storage::PAYLOAD_BYTES,
            "C01_MAPPING: payload reservation exhausted"
        );
        future = future
            .checked_add(remaining)
            .context("C01_MAPPING: aggregate reservation overflow")?;
    }
    anyhow::ensure!(
        accounting
            .payloads
            .checked_add(future)
            .context("C01_MAPPING: payload pool overflow")?
            <= storage::PAYLOAD_COUNT * storage::PAYLOAD_BYTES,
        "C01_MAPPING: payload array framing exhausted"
    );
    // Exact field names/types from lane90's private Envelope. The authored test
    // compares this size to Prepared ciphertext minus its 28-byte crypto framing.
    let envelope = json!({"format": 1_u32, "incarnation": incarnation,
        "revision": revision, "watermark": watermark, "snapshot": snapshot});
    let plain = serde_json::to_vec(&envelope)?.len();
    let pools = accounting
        .known
        .checked_add(accounting.payloads)
        .and_then(|n| n.checked_add(accounting.unknown))
        .context("C01_MAPPING: pool overflow")?;
    anyhow::ensure!(
        plain
            .checked_sub(pools)
            .context("C01_MAPPING: envelope accounting")?
            <= storage::ENVELOPE_BYTES,
        "C01_MAPPING: full envelope/index exhausted"
    );
    // A reserved command will add a row-order UUID after signing. Keep its exact
    // quoted UUID+separator width reserved in the envelope/index pool too.
    let mut row_growth = 0usize;
    for payload in &snapshot.payloads {
        if let Some(reservation) = payload.get("reservation") {
            row_growth = row_growth
                .checked_add(serde_json::to_vec(&reservation["row_id"])?.len() + 1)
                .context("C01_MAPPING: reserved index overflow")?;
        }
    }
    anyhow::ensure!(
        plain
            .checked_sub(pools)
            .context("C01_MAPPING: envelope accounting")?
            + row_growth
            <= storage::ENVELOPE_BYTES,
        "C01_MAPPING: reserved row index exhausted"
    );
    let reserved = plain
        .checked_add(future)
        .and_then(|n| n.checked_add(row_growth))
        .and_then(|n| n.checked_add(known_future))
        .context("C01_MAPPING: full reservation overflow")?;
    anyhow::ensure!(
        reserved <= storage::PLAINTEXT_BYTES,
        "C01_MAPPING: full snapshot reservation exhausted"
    );
    Ok(reserved)
}

/// Inverse only for this exact candidate layout. Rebuild then re-map to verify
/// the entire redundant index, resource ownership, retention and reservations.
/// This cannot authorize recovery from unauthenticated plaintext or a stale fence.
pub(crate) fn from_snapshot(
    snapshot: storage::Snapshot,
    local_pubkey: &str,
) -> Result<PendingRequestsFile> {
    reserved_bytes(&snapshot, [255; 32], u64::MAX, u64::MAX)?;
    let original = serde_json::to_value(&snapshot)?;
    anyhow::ensure!(
        snapshot.metadata["mapping"].as_str() == Some(MAPPING)
            && snapshot.metadata["local_pubkey"].as_str() == Some(local_pubkey),
        "C01_MAPPING: foreign mapping/local identity"
    );
    let mut file = PendingRequestsFile::default();
    if let Some(floor) = snapshot.metadata.get("retry_batch_not_before") {
        file.retry_batch_not_before = floor
            .as_i64()
            .context("C01_MAPPING: invalid retry batch floor")?;
    }
    for known in &snapshot.known {
        match known["kind"].as_str() {
            Some("legacy") => file.request_receipts.push(strict(&known["receipt"])?),
            Some("generation") | Some("command") => {} // Rebuilt exactly from resources below.
            _ => anyhow::bail!("C01_MAPPING: foreign known record"),
        }
    }
    let mut rows = HashMap::new();
    let unowned: Vec<PendingPeerRequest> = strict(&snapshot.metadata["unowned_rows"])?;
    for row in unowned {
        anyhow::ensure!(
            rows.insert(row.id.clone(), row).is_none(),
            "C01_MAPPING: duplicate unowned row"
        );
    }
    for payload in &snapshot.payloads {
        if let Some(reservation) = payload.get("reservation") {
            file.reservations.push(strict(reservation)?);
            continue;
        }
        let generation: Generation = strict(&payload["generation"])?;
        if !payload["row"].is_null() {
            let row: PendingPeerRequest = strict(&payload["row"])?;
            anyhow::ensure!(
                row.id == generation.row_id && rows.insert(row.id.clone(), row).is_none(),
                "C01_MAPPING: duplicate or foreign payload row"
            );
        }
        file.protected.push(generation);
    }
    let order: Vec<String> = strict(&snapshot.metadata["row_order"])?;
    for id in order {
        file.requests.push(
            rows.remove(&id)
                .context("C01_MAPPING: missing or duplicate row order")?,
        );
    }
    anyhow::ensure!(rows.is_empty(), "C01_MAPPING: omitted row order");
    for unknown in &snapshot.unknown {
        file.unknown_cancels.push(strict(&unknown["receipt"])?);
    }
    anyhow::ensure!(
        serde_json::to_value(to_snapshot(&file, local_pubkey)?)? == original,
        "C01_MAPPING: inconsistent or lossy snapshot"
    );
    Ok(file)
}

/// Produces the real immutable encrypted Prepared bytes only AFTER mapping and
/// complete prospective logical accounting. Not a durable pre-sign reservation:
/// caller transaction/Fence/preflight ordering remains a separate blocked seam.
pub(crate) fn prepare(
    file: &PendingRequestsFile,
    local_pubkey: &str,
    incarnation: [u8; 32],
    revision: u64,
    watermark: u64,
    key: &[u8; 32],
) -> Result<storage::Prepared> {
    let snapshot = to_snapshot(file, local_pubkey)?;
    reserved_bytes(&snapshot, incarnation, revision, watermark)?;
    storage::Prepared::new(snapshot, incarnation, revision, watermark, key)
}

#[cfg(test)]
#[path = "pending_snapshot_tests.rs"]
mod tests;
