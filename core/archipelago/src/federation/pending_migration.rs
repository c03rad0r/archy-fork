//! Coordinated reader/writer and exact-generation validation. No downgrade,
//! plaintext import, inferred command provenance, or remote capability guessing.
use super::*;
use crate::federation::platform_clock::independent_driver::{Binding, PROTECTED_SCHEMA};

pub(super) fn validate_binding(binding: &Binding) -> Result<()> {
    // Schema 2 understands digest-bound floor-only control transactions. The
    // launcher must exclude old readers/writers despite unchanged DTO encoding.
    anyhow::ensure!(
        binding.reader_schema == PROTECTED_SCHEMA
            && binding.writer_schema == PROTECTED_SCHEMA
            && binding.local_identity != [0; 32]
            && binding.incarnation != [0; 32],
        nostr_handshake::MIGRATION_REQUIRED
    );
    Ok(())
}

pub(super) async fn authenticate_journal(
    identity: &Path,
    file: &PendingRequestsFile,
    local: &str,
) -> Result<()> {
    use nostr_sdk::prelude::FromBech32;
    let actual = nostr_handshake::own_npub(identity)
        .await?
        .context("C01 local identity unavailable")?;
    anyhow::ensure!(
        nostr_sdk::prelude::PublicKey::from_bech32(&actual)?.to_hex() == local,
        "C01 protected identity mismatch"
    );
    snapshot_mapping::to_snapshot(file, local)?;
    check_accounting(file)?;
    if !file.reservations.is_empty() {
        let secret = zeroize::Zeroizing::new(
            tokio::fs::read_to_string(identity.join("nostr_secret")).await?,
        );
        let keys = nostr_sdk::prelude::Keys::parse(secret.trim())?;
        for reservation in &file.reservations {
            preparation::authenticate_reservation(&keys, reservation)?;
        }
    }
    for record in &file.protected {
        let payload = nostr_handshake::authenticate_request(identity, &record.proof).await?;
        if let Some(command) = &record.command {
            anyhow::ensure!(
                command.payload == payload,
                "C01 protected command payload mismatch"
            );
            // Authenticate the exact optional input; never reconstruct it from
            // current node metadata. Retained RPC resolution separately requires
            // Some provenance; internal commands may have signed None originally.
            if let Some(input) = &command.rpc_name {
                anyhow::ensure!(
                    input.name.is_none() || input.name == payload.name,
                    "C01 protected name provenance mismatch"
                );
            }
            nostr_handshake::verify_command_binding(
                identity,
                &record.proof,
                &command.operation_id,
                command.new_request,
                command_created_at(&command.operation_id)?,
                command.rpc_name.as_ref(),
            )
            .await?;
        }
        if let Some(row) = file.requests.iter().find(|row| row.id == record.row_id) {
            anyhow::ensure!(
                row.message == payload.message,
                "C01 protected row message mismatch"
            );
            if !record.outbound {
                anyhow::ensure!(
                    row.from_did == payload.from_did && row.from_name == payload.name,
                    "C01 protected row identity mismatch"
                );
            }
        }
        if let Some(outbox) = &record.outbox {
            let (proof, _, decision) =
                nostr_handshake::authenticate_decision(identity, outbox, false).await?;
            anyhow::ensure!(
                proof == record.proof
                    && match (&record.terminal, decision) {
                        (Some(Terminal::Accepted), PeerDecision::Accept { .. }) => !record.outbound,
                        (Some(Terminal::Rejected), PeerDecision::Reject { .. }) => !record.outbound,
                        (Some(Terminal::Cancelled), PeerDecision::Cancel { .. }) => record.outbound,
                        _ => false,
                    },
                "C01 protected decision meaning mismatch"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn coordinated_schema_requires_exact_reader_writer_and_identity() {
        let valid = Binding {
            local_identity: [1; 32],
            incarnation: [2; 32],
            reader_schema: PROTECTED_SCHEMA,
            writer_schema: PROTECTED_SCHEMA,
        };
        assert!(validate_binding(&valid).is_ok());
        for (reader, writer) in [(0, 2), (2, 0), (1, 1), (2, 1), (1, 2), (3, 3)] {
            let mut mixed = valid.clone();
            mixed.reader_schema = reader;
            mixed.writer_schema = writer;
            assert!(validate_binding(&mixed).is_err());
        }
        let mut foreign = valid.clone();
        foreign.local_identity = [0; 32];
        assert!(validate_binding(&foreign).is_err());
        foreign = valid;
        foreign.incarnation = [0; 32];
        assert!(validate_binding(&foreign).is_err());
    }

    #[tokio::test]
    async fn encrypted_command_recovery_checks_payload_provenance_and_foreign_identity() {
        let (dir, local, peer) = super::super::tests::fixture().await;
        let command = super::super::tests::command("migration", &peer);
        let proof = nostr_handshake::prepare_command_request(
            &dir.path().join("identity"),
            &command.recipient,
            &command.payload,
            &command.operation_id,
            command_created_at(&command.operation_id).unwrap(),
            command.rpc_name.as_ref(),
        )
        .await
        .unwrap();
        let mut file = PendingRequestsFile::default();
        file.requests.push(PendingPeerRequest {
            id: "migration-row".into(),
            from_nostr_pubkey: command.recipient.clone(),
            from_nostr_npub: peer.public_key().to_bech32().unwrap(),
            from_did: String::new(),
            from_name: None,
            message: command.payload.message.clone(),
            received_at: "fixture".into(),
            state: PendingState::Sent,
            outbound: true,
            source_event_id: Some(proof.id.to_hex()),
        });
        file.protected.push(generation(
            proof,
            "migration-row".into(),
            true,
            Some(command),
        ));
        let identity = dir.path().join("identity");
        let local_key = local.public_key().to_hex();
        authenticate_journal(&identity, &file, &local_key)
            .await
            .unwrap();
        assert!(
            authenticate_journal(&identity, &file, &peer.public_key().to_hex())
                .await
                .is_err()
        );
        for mutation in 0..4 {
            let mut bad = file.clone();
            match mutation {
                0 => bad.protected[0].command.as_mut().unwrap().payload.version = "forged".into(),
                1 => bad.requests[0].message = Some("forged".into()),
                2 => bad.protected[0].command.as_mut().unwrap().new_request = false,
                _ => bad.requests[0].source_event_id = None,
            }
            assert!(authenticate_journal(&identity, &bad, &local_key)
                .await
                .is_err());
        }
    }
}
