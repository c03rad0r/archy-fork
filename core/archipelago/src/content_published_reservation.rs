//! Durable metadata-attempt reservation, deliberately not an invoice driver.
use super::Journal;
use crate::identity::NodeIdentity;
use crate::media_registration::InstallationPin;
use crate::native_publication_admission::{
    AuthenticatedCreation, PublishedCreationRequest, SignedAdmissionRequest,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const ROLE: &str = "published-reservation";
const MAX_REQUEST: usize = 16 * 1024;
#[derive(Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
enum ReservationPhase {
    Reserved {},
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReservationRecord {
    version: u8,
    original: PublishedCreationRequest,
    original_sha256: String,
    signed_request_json: String,
    request_sha256: String,
    request_bytes_sha256: String,
    node_did: String,
    app_audience: String,
    service_public_key: String,
    state: ReservationPhase,
}

/// Minted only after the first durable reservation. Neither Clone nor
/// Deserialize; dropping it (including a lost exchange/process) is irreversible.
/// This does NOT authorize AddInvoice, payment, disclosure or Start.
pub(crate) struct LiveAdmissionReservation {
    _directory: std::path::PathBuf,
    record: ReservationRecord,
}
impl LiveAdmissionReservation {
    /// These are the exact bytes reserved for the prospective metadata RPC.
    /// Copying bytes does not duplicate the process-local reservation.
    pub(crate) fn request_bytes(&self) -> &[u8] {
        self.record.signed_request_json.as_bytes()
    }
    pub(crate) fn request_commitment(&self) -> &str {
        &self.record.request_sha256
    }
}
pub(crate) enum ReservationOutcome {
    Fresh(LiveAdmissionReservation),
    RecoveryOnly,
}
fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
fn hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
impl Journal {
    /// The only new-v2 invoice driver. Consumes a first-reservation token and a
    /// freshly verified app response; neither can be reconstructed from history.
    pub(crate) async fn dispatch_published_invoice<
        N: super::InvoiceNode,
        F: FnOnce() -> Result<()>,
    >(
        &self,
        original: &AuthenticatedCreation,
        live: LiveAdmissionReservation,
        evidence: &crate::native_publication_admission::response::VerifiedAdmissionEvidence,
        node: &N,
        check_ready: F,
        now: u64,
    ) -> Result<super::Status> {
        let request = original.request();
        anyhow::ensure!(
            live._directory == self.directory
                && live.record.original_sha256 == request.commitment()?,
            "Live admission belongs to another original"
        );
        let proof: SignedAdmissionRequest = serde_json::from_str(&live.record.signed_request_json)?;
        proof.check_fresh_time(now)?;
        self.check_published_prepared_original(request)?;
        let reference = self.retain_admission_evidence(
            evidence,
            &live.record.original_sha256,
            &live.record.request_sha256,
            &live.record.service_public_key,
        )?;
        let prepared = self
            .seller(request.binding())?
            .ok_or_else(|| anyhow::anyhow!("Original seller missing"))?;
        if let Some(pin) = &prepared.cashu_receive {
            let invoice: lightning_invoice::Bolt11Invoice = pin.invoice().parse()?;
            pin.validate(request.binding(), &prepared.payment_hash)?;
            anyhow::ensure!(
                !invoice.is_expired(),
                "Original Cashu invoice expired before admission"
            );
        } else {
            node.prepare_creation().await?;
        }
        check_ready()?;
        let mut seller = self
            .seller(request.binding())?
            .ok_or_else(|| anyhow::anyhow!("Original seller missing"))?;
        anyhow::ensure!(
            seller.phase == super::Phase::Prepared,
            "Original invoice already dispatched"
        );
        // If either durable write loses its acknowledgement, reservation replay
        // remains recovery-only. A missing invoice never permits a second Add.
        self.write("published-dispatch", &request.binding().id, &reference)?;
        seller.phase = super::Phase::Dispatched;
        self.save_seller(&seller)?;
        if let Some(pin) = &seller.cashu_receive {
            // Exposure, not another invoice creation: the original provider
            // hash was already committed before this admission request.
            seller.bolt11 = Some(pin.invoice().to_owned());
            seller.phase = super::Phase::Issued;
            self.save_seller(&seller)?;
            return Ok(seller.status());
        }
        let _ = node.add(request.binding(), &seller.preimage).await;
        super::recover_invoice(self, request.binding(), node).await
    }

    /// Caller must supply independently trusted installation context and hold
    /// readiness admission for a new attempt. This synchronous critical section
    /// makes NO RPC; the caller may drop the journal before transport. There is
    /// no resume-to-live-token API and no financial driver consuming this token.
    // The exclusive borrow serializes safe same-instance callers; the flock
    // serializes independently opened journals. Both are needed for once-only.
    pub(crate) fn reserve_published_admission(
        &mut self,
        original: &AuthenticatedCreation,
        request: &SignedAdmissionRequest,
        pin: &InstallationPin,
        identity: &NodeIdentity,
        service_public_key: &str,
        now: u64,
    ) -> Result<ReservationOutcome> {
        let creation = original.request();
        let original_sha256 = creation.commitment()?;
        let buyer_key = hex::encode(crate::identity::pubkey_bytes_from_did_key(
            &creation.binding().buyer_did,
        )?);
        anyhow::ensure!(
            hex64(service_public_key)
                && service_public_key != identity.pubkey_hex()
                && service_public_key != buyer_key,
            "Invalid independent reservation response key"
        );
        let request_sha256 = request.check_creation_binding(original, pin, identity)?;
        let id = &creation.binding().id;
        if let Some(saved) = self.read::<ReservationRecord>(ROLE, id)? {
            anyhow::ensure!(
                saved.version == 2
                    && saved.original_sha256 == original_sha256
                    && saved.original.commitment()? == original_sha256
                    && saved.node_did == pin.node_did
                    && saved.app_audience == pin.app_audience
                    && saved.service_public_key == service_public_key
                    && saved.signed_request_json.len() <= MAX_REQUEST
                    && sha(saved.signed_request_json.as_bytes()) == saved.request_bytes_sha256,
                "Original admission reservation association changed"
            );
            let retained: SignedAdmissionRequest =
                serde_json::from_str(&saved.signed_request_json)?;
            anyhow::ensure!(
                serde_json::to_string(&retained)? == saved.signed_request_json
                    && retained.check_creation_binding(original, pin, identity)?
                        == saved.request_sha256,
                "Retained signed admission request changed"
            );
            // Historical proof checking is NOT fresh authorization. In particular
            // a new nonce cannot overwrite this request or mint another token.
            return Ok(ReservationOutcome::RecoveryOnly);
        }
        request.check_fresh_time(now)?;
        self.check_published_prepared_original(creation)?;
        let signed_request_json = serde_json::to_string(request)?;
        anyhow::ensure!(
            signed_request_json.len() <= MAX_REQUEST,
            "Admission reservation request too large"
        );
        let record = ReservationRecord {
            version: 2,
            original: creation.clone(),
            original_sha256,
            request_bytes_sha256: sha(signed_request_json.as_bytes()),
            signed_request_json,
            request_sha256,
            node_did: pin.node_did.clone(),
            app_audience: pin.app_audience.clone(),
            service_public_key: service_public_key.into(),
            state: ReservationPhase::Reserved {},
        };
        // The global flock remains held; any write/fsync error returns no token.
        // If a write became visible despite an error, later calls are recovery-only.
        self.write(ROLE, id, &record)?;
        Ok(ReservationOutcome::Fresh(LiveAdmissionReservation {
            _directory: self.directory.clone(),
            record,
        }))
    }
}
