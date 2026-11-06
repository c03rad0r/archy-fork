//! Durable pre-sign and invitation-mint transactions. No asynchronous effect
//! runs between the final clock sample and the synchronous cryptographic call.
use super::*;
use crate::federation::clock_fence::QualifiedClock;
use crate::federation::protected_storage::Fence;
use anyhow::Result;
use nostr_sdk::prelude::*;
use storage_bridge::PendingStorageBridge;

fn plaintext(command: &Command) -> Result<String> {
    let text = serde_json::to_string(&HandshakeMessage::CorrelatedRequest {
        request: command.payload.clone(),
        command: Some(nostr_handshake::RequestCommandBinding {
            operation_id: command.operation_id.clone(),
            new_request: command.new_request,
            created_at: command_created_at(&command.operation_id)?,
            rpc_name: command.rpc_name.clone(),
        }),
    })?;
    anyhow::ensure!(text.len() <= 4096, "C01_CAPACITY: request plaintext");
    Ok(text)
}

pub(super) fn validate_unsigned_reservation(
    reservation: &CommandReservation,
    local: &str,
) -> Result<()> {
    plaintext(&reservation.command)?;
    if let Some(event) = &reservation.unsigned {
        event.verify_id()?;
        let tags: Vec<_> = event.tags.iter().map(|t| t.as_slice().to_vec()).collect();
        anyhow::ensure!(
            event.id.is_some()
                && event.pubkey.to_hex() == local
                && event.kind == Kind::EncryptedDirectMessage
                && event.created_at.as_u64()
                    == command_created_at(&reservation.command.operation_id)?
                && tags == vec![vec!["p".to_owned(), reservation.command.recipient.clone()]],
            "C01 reserved unsigned request binding mismatch"
        );
        // Exact signed JSON framing: signature is ALWAYS 128 ASCII hex bytes.
        let mut projected = serde_json::to_value(event)?;
        projected["sig"] = serde_json::json!("0".repeat(128));
        anyhow::ensure!(
            serde_json::to_vec(&projected)?.len() <= 8192,
            "C01_CAPACITY: signed request"
        );
    }
    Ok(())
}

pub(super) fn authenticate_reservation(
    keys: &Keys,
    reservation: &CommandReservation,
) -> Result<()> {
    validate_unsigned_reservation(reservation, &keys.public_key().to_hex())?;
    if let Some(unsigned) = &reservation.unsigned {
        let decrypted = nip44::decrypt(
            keys.secret_key(),
            &PublicKey::from_hex(&reservation.command.recipient)?,
            &unsigned.content,
        )
        .map_err(|_| anyhow::anyhow!("C01 reserved command decrypt failed"))?;
        anyhow::ensure!(
            decrypted == plaintext(&reservation.command)?,
            "C01 reserved command meaning changed"
        );
    }
    Ok(())
}

pub(super) fn prepare_command<C: QualifiedClock, F: Fence>(
    bridge: &mut PendingStorageBridge<C, F>,
    keys: Keys,
    mut command: Command,
) -> Result<(PendingPeerRequest, Event)> {
    let local = bridge.local_pubkey();
    anyhow::ensure!(
        keys.public_key().to_hex() == local,
        "C01 signing identity changed"
    );
    let mut file = bridge.snapshot()?;
    // Read-only refusal under the caller's retained pending lock and this serial
    // owner. Existing reservations resume their own slot; new commands cannot
    // force a watermark transaction merely to learn that no slot is available.
    if !file
        .reservations
        .iter()
        .any(|r| r.command.operation_id == command.operation_id)
    {
        reserve(&file, &command.recipient)?;
        visible_capacity(&file, &command.recipient, true)?;
    }
    let origin = command_valid_at(&command, bridge.validated_time()?)?;
    let index = if let Some(index) = file
        .reservations
        .iter()
        .position(|r| r.command.operation_id == command.operation_id)
    {
        let saved = &file.reservations[index].command;
        if let Some(input) = &command.rpc_name {
            anyhow::ensure!(
                saved.rpc_name.as_ref() == Some(input),
                "Command identity conflict"
            );
            command.payload.version = saved.payload.version.clone();
            if input.name.is_none() {
                command.payload.name = saved.payload.name.clone();
            }
        }
        anyhow::ensure!(saved == &command, "Command identity conflict");
        index
    } else {
        plaintext(&command)?; // Whole encrypted command, not just RequestPayload.
        reserve(&file, &command.recipient)?;
        visible_capacity(&file, &command.recipient, true)?;
        let received_at =
            chrono::DateTime::from_timestamp(i64::try_from(bridge.validated_time()?)?, 0)
                .context("C01 display timestamp overflow")?
                .to_rfc3339();
        file.reservations.push(CommandReservation {
            command: command.clone(),
            row_id: uuid::Uuid::new_v4().to_string(),
            received_at,
            unsigned: None,
        });
        check_accounting(&file)?;
        bridge.persist_authenticated(file.clone())?; // Durable full slot BEFORE encryption/signing.
        #[cfg(test)]
        bridge.fixture_preparation_fault(storage_bridge::PreparationFault::AfterReservation)?;
        file.reservations.len() - 1
    };
    plaintext(&command)?; // On resume, validate the retained server-owned metadata.
    if file.reservations[index].unsigned.is_none() {
        let recipient = PublicKey::from_hex(&command.recipient)?;
        let text = plaintext(&command)?;
        let unsigned = bridge.with_prepared_effect(origin, || {
            let content = nip44::encrypt(keys.secret_key(), &recipient, text, nip44::Version::V2)
                .map_err(|_| anyhow::anyhow!("C01 request encryption failed"))?;
            Ok(EventBuilder::new(Kind::EncryptedDirectMessage, content)
                .tag(Tag::public_key(recipient))
                .custom_created_at(Timestamp::from(origin))
                .build(keys.public_key()))
        })?;
        file.reservations[index].unsigned = Some(unsigned);
        validate_unsigned_reservation(&file.reservations[index], &local)?;
        bridge.persist_authenticated(file.clone())?; // Exact EventId/ciphertext BEFORE signature.
        #[cfg(test)]
        bridge.fixture_preparation_fault(storage_bridge::PreparationFault::AfterUnsigned)?;
    }
    let reserved = file.reservations[index].clone();
    let unsigned = reserved
        .unsigned
        .clone()
        .context("C01 unsigned reservation missing")?;
    // Account the exact future DTO before signing (fixed-width signature only).
    let mut projected_event = serde_json::to_value(&unsigned)?;
    projected_event["sig"] = serde_json::json!("0".repeat(128));
    let projected_row = serde_json::json!({"id":reserved.row_id, "from_nostr_pubkey":command.recipient,
        "from_nostr_npub":PublicKey::from_hex(&command.recipient)?.to_bech32()?, "from_did":"",
        "from_name":null, "message":command.payload.message, "received_at":reserved.received_at,
        "state":"sent", "outbound":true, "source_event_id":unsigned.id.context("C01 missing reserved id")?.to_hex()});
    let projected = serde_json::json!({"generation":{"proof":projected_event,"row_id":reserved.row_id,
        "outbound":true,"command":command,"terminal":null,"decision_id":null,"outbox":null,
        "notify":false,"attempts":0,"next_attempt":0},"row":projected_row,"future_bytes":24576+RECEIPT_BYTES});
    anyhow::ensure!(
        serde_json::to_vec(&projected)?.len() + 24576 + RECEIPT_BYTES < RESOURCE_BYTES,
        "C01_CAPACITY: complete pre-sign generation slot"
    );
    // Independently reauthenticate encrypted command on resumed reservations.
    authenticate_reservation(&keys, &reserved)?;
    let event = bridge.with_prepared_effect(origin, || Ok(unsigned.sign_with_keys(&keys)?))?;
    let row = PendingPeerRequest {
        id: reserved.row_id.clone(),
        from_nostr_pubkey: command.recipient.clone(),
        from_nostr_npub: PublicKey::from_hex(&command.recipient)?.to_bech32()?,
        from_did: String::new(),
        from_name: None,
        message: command.payload.message.clone(),
        received_at: reserved.received_at,
        state: PendingState::Sent,
        outbound: true,
        source_event_id: Some(event.id.to_hex()),
    };
    file.reservations.remove(index);
    file.protected.push(generation(
        event.clone(),
        row.id.clone(),
        true,
        Some(command),
    ));
    file.requests.push(row.clone());
    check_accounting(&file)?;
    bridge.persist_authenticated(file)?;
    Ok((row, event))
}

fn invite_code(input: &MintInput, token: &str) -> Result<String> {
    use ::base64::Engine;
    anyhow::ensure!(
        crate::identity::did_key_from_pubkey_hex(&input.pubkey)? == input.did,
        "C01 mint identity mismatch"
    );
    let mut value = serde_json::json!({"did":input.did, "onion":input.onion,
        "pubkey":input.pubkey, "token":token, "trust":"observer"});
    if let Some(npub) = &input.fips_npub {
        value["fips_npub"] = serde_json::json!(npub);
    }
    Ok(format!(
        "fed1:{}",
        ::base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&value)?)
    ))
}

pub(super) fn mint_future_bytes(mint: &MintReservation) -> Result<usize> {
    let projected = invite_code(&mint.input, &"0".repeat(32))?;
    if let Some(code) = &mint.code {
        anyhow::ensure!(
            mint.attempted && code.len() == projected.len(),
            "C01 mint result size/binding mismatch"
        );
        let parsed = crate::federation::parse_invite(code)?;
        anyhow::ensure!(
            parsed.token.len() == 32
                && parsed.token.bytes().all(|b| b.is_ascii_hexdigit())
                && invite_code(&mint.input, &parsed.token)? == *code,
            "C01 mint result meaning mismatch"
        );
        Ok(0)
    } else {
        Ok(serde_json::to_vec(&projected)?.len() + 128)
    }
}

pub(super) fn mint<C: QualifiedClock, F: Fence>(
    bridge: &mut PendingStorageBridge<C, F>,
    row_id: &str,
    input: MintInput,
) -> Result<String> {
    let mut file = bridge.snapshot()?;
    let index = file
        .protected
        .iter()
        .position(|r| r.row_id == row_id)
        .context(nostr_handshake::MIGRATION_REQUIRED)?;
    let record = &file.protected[index];
    anyhow::ensure!(
        !record.outbound && record.terminal.is_none(),
        "C01 mint generation not eligible"
    );
    let origin = record.proof.created_at.as_u64();
    let projected = invite_code(&input, &"0".repeat(32))?;
    anyhow::ensure!(
        serde_json::to_vec(&HandshakeMessage::CorrelatedDecision {
            original_request: record.proof.clone(),
            decision: PeerDecision::Accept {
                invite_code: projected
            }
        })?
        .len()
            <= 12288,
        "C01_CAPACITY: prospective minted decision plaintext"
    );
    request_valid_at(origin, bridge.validated_time()?)?;
    if let Some(mint) = &record.mint {
        anyhow::ensure!(mint.input == input, "C01 mint input conflict");
        if let Some(code) = &mint.code {
            return Ok(code.clone());
        }
        anyhow::ensure!(!mint.attempted || bridge.mint_retryable(row_id),
            "Not supported: C01_MINT_RECOVERY_REQUIRED. Interrupted invitation requires reconciliation; it cannot be minted again.");
    } else {
        file.protected[index].mint = Some(MintReservation {
            input: input.clone(),
            attempted: false,
            code: None,
        });
        snapshot_mapping::to_snapshot(&file, &bridge.local_pubkey())?;
        bridge.persist_authenticated(file.clone())?;
    }
    if !file.protected[index].mint.as_ref().unwrap().attempted {
        file.protected[index].mint.as_mut().unwrap().attempted = true;
        bridge.persist_authenticated(file.clone())?; // One-shot claim, survives crash before/after entropy draw.
        #[cfg(test)]
        bridge.fixture_preparation_fault(storage_bridge::PreparationFault::AfterMintClaim)?;
        bridge.mark_fresh_mint(row_id);
    }
    let code = bridge.mint_effect(row_id, origin, || {
        let mut token = [0; 16];
        crate::entropy::draw_key_bytes(&mut rand::rngs::OsRng, &mut token)
            .map_err(|_| anyhow::anyhow!("C01 mint entropy unavailable"))?;
        invite_code(&input, &hex::encode(token))
    })?;
    file.protected[index].mint.as_mut().unwrap().code = Some(code.clone());
    bridge.persist_authenticated(file)?; // No token escapes before encrypted durable commit.
    Ok(code)
}

pub(super) fn prepare_decision<C: QualifiedClock, F: Fence>(
    bridge: &mut PendingStorageBridge<C, F>,
    keys: Keys,
    row_id: &str,
    decision: PeerDecision,
) -> Result<Event> {
    let file = bridge.snapshot()?;
    let record = file
        .protected
        .iter()
        .find(|r| r.row_id == row_id)
        .context(nostr_handshake::MIGRATION_REQUIRED)?;
    anyhow::ensure!(
        record.terminal.is_none() && keys.public_key().to_hex() == bridge.local_pubkey(),
        "C01 decision preparation identity/state changed"
    );
    if let PeerDecision::Accept { invite_code } = &decision {
        if let Some(mint) = &record.mint {
            anyhow::ensure!(
                mint.code.as_ref() == Some(invite_code),
                "C01 decision must use exact durable mint"
            );
        }
    }
    snapshot_mapping::to_snapshot(&file, &bridge.local_pubkey())?; // Includes pre-reserved terminal bytes.
    let recipient = PublicKey::from_hex(&remote(record)?)?;
    let plaintext = serde_json::to_string(&HandshakeMessage::CorrelatedDecision {
        original_request: record.proof.clone(),
        decision,
    })?;
    anyhow::ensure!(plaintext.len() <= 12288, "C01_CAPACITY: decision plaintext");
    let origin = record.proof.created_at.as_u64();
    let created_at = bridge.validated_time()?;
    let unsigned = bridge.with_prepared_effect(origin, || {
        let encrypted =
            nip44::encrypt(keys.secret_key(), &recipient, plaintext, nip44::Version::V2)
                .map_err(|_| anyhow::anyhow!("C01 decision encryption failed"))?;
        Ok(EventBuilder::new(Kind::EncryptedDirectMessage, encrypted)
            .tag(Tag::public_key(recipient))
            .custom_created_at(Timestamp::from(created_at))
            .build(keys.public_key()))
    })?;
    let mut projected = serde_json::to_value(&unsigned)?;
    projected["sig"] = serde_json::json!("0".repeat(128));
    anyhow::ensure!(
        serde_json::to_vec(&projected)?.len() <= 24576,
        "C01_CAPACITY: signed decision"
    );
    bridge.with_prepared_effect(origin, || Ok(unsigned.sign_with_keys(&keys)?))
}
