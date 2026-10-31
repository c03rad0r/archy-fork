//! Strict response binding, NOT authentication of an app transport or authority
//! to create/pay/start. Only a separately trusted installed-app channel may make
//! these parsed bytes authoritative. A signed public offer alone is insufficient.
use super::{Action, AdmissionIntent, MAX_SAFE_INTEGER};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "lowercase", deny_unknown_fields)]
enum Response {
    Admitted { admission: Admission },
    // Keep this a struct variant: serde's internally tagged unit visitor
    // ignores extra map entries even with enum-level deny_unknown_fields.
    Absent {},
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Admission {
    version: u8,
    node_did: String,
    app_audience: String,
    operation_id: String,
    buyer_did: String,
    binding_sha256: String,
    publication: Publication,
    admitted_at: u64,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Publication {
    id: String,
    pubkey: String,
    created_at: u64,
    kind: u16,
    tags: Vec<Vec<String>>,
    content: String,
    sig: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Terms {
    node_did: String,
    content_id: String,
    sha256: String,
    price_sats: u64,
    viewing_seconds: u64,
    payment_methods: Vec<String>,
}

pub(crate) struct ParsedAdmissionEvidence(Admission);
impl ParsedAdmissionEvidence {
    pub(crate) fn retained_bytes(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&self.0)?)
    }
}
fn unique_tag<'a>(event: &'a Publication, name: &str) -> Result<&'a str> {
    let mut tags = event
        .tags
        .iter()
        .filter(|tag| tag.first().map(String::as_str) == Some(name));
    let tag = tags.next().context("Missing publication tag")?;
    anyhow::ensure!(
        tag.len() == 2 && tags.next().is_none(),
        "Ambiguous publication tag"
    );
    Ok(&tag[1])
}
fn validate_publication(event: &Publication, intent: &AdmissionIntent, at: u64) -> Result<()> {
    let r = &intent.receipt;
    let bytes = serde_json::to_vec(event)?;
    anyhow::ensure!(
        bytes.len() <= 32 * 1024
            && super::hex64(&event.id)
            && super::hex64(&event.pubkey)
            && event.sig.len() == 128
            && event
                .sig
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            && matches!(event.kind, 34235 | 34236)
            && event.created_at <= MAX_SAFE_INTEGER
            && event.created_at <= at.saturating_add(60)
            && event.tags.len() <= 128
            && event.tags.iter().all(|tag| tag.len() <= 16),
        "Invalid signed publication shape"
    );
    let signed: nostr_sdk::Event = serde_json::from_slice(&bytes)?;
    signed.verify()?;
    anyhow::ensure!(
        event.id == intent.publication_event_id
            && event.pubkey == r.producer
            && unique_tag(event, "d")? == r.project_id
            && unique_tag(event, "protocol")? == "archipelago-rental-v1"
            && event
                .tags
                .iter()
                .any(|tag| tag.len() == 2 && tag[0] == "t" && tag[1] == "archipelago-rental-v1"),
        "Selected publication identity changed"
    );
    let title = unique_tag(event, "title")?;
    anyhow::ensure!(
        title.encode_utf16().count() <= 240
            && !title
                .trim_matches(|c: char| matches!(c, '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'))
                .is_empty(),
        "Invalid publication title"
    );
    let terms: Terms = serde_json::from_str(unique_tag(event, "rental")?)?;
    anyhow::ensure!(
        terms.node_did == r.node_did
            && terms.content_id == r.content_id
            && terms.sha256 == r.sha256
            && terms.price_sats == r.price_sats
            && terms.viewing_seconds == r.viewing_seconds
            && terms.payment_methods == r.payment_methods,
        "Selected publication terms changed"
    );
    let legacy: Vec<_> = event
        .tags
        .iter()
        .filter(|tag| tag.first().map(String::as_str) == Some("legacy-discussion"))
        .collect();
    anyhow::ensure!(legacy.len() <= 8, "Too many legacy discussion identifiers");
    let mut seen = std::collections::HashSet::new();
    for tag in legacy {
        anyhow::ensure!(
            tag.len() == 2 && tag[1].encode_utf16().count() <= 512 && seen.insert(&tag[1]),
            "Invalid legacy discussion identifier"
        );
        let url = reqwest::Url::parse(&tag[1])?;
        anyhow::ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.as_str() == tag[1]
                && url
                    .path()
                    .strip_prefix("/content/")
                    .map(super::ascii_id)
                    .unwrap_or(false),
            "Invalid legacy discussion URL"
        );
    }
    Ok(())
}

/// Recovery checks at the retained admission time, not a new clock. `Absent`
/// can only answer lookup; it never becomes permission to create or re-admit.
pub(crate) fn parse_bound_response(
    bytes: &[u8],
    action: Action,
    expected: &AdmissionIntent,
) -> Result<Option<ParsedAdmissionEvidence>> {
    anyhow::ensure!(bytes.len() <= 64 * 1024, "Admission response too large");
    match serde_json::from_slice::<Response>(bytes)? {
        Response::Absent {} => {
            anyhow::ensure!(
                matches!(action, Action::Lookup),
                "Admission unexpectedly absent"
            );
            Ok(None)
        }
        Response::Admitted { admission } => {
            anyhow::ensure!(
                admission.version == 1
                    && admission.node_did == expected.receipt.node_did
                    && admission.app_audience == expected.receipt.app_audience
                    && admission.operation_id == expected.operation_id
                    && admission.buyer_did
                        == crate::identity::did_key_from_pubkey_hex(&expected.buyer_public_key)?
                    && admission.binding_sha256 == expected.binding_sha256
                    && admission.admitted_at <= MAX_SAFE_INTEGER,
                "Original admission binding changed"
            );
            validate_publication(&admission.publication, expected, admission.admitted_at)?;
            Ok(Some(ParsedAdmissionEvidence(admission)))
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SignedResponse {
    version: u8,
    issued_at: u64,
    request_sha256: String,
    result: Response,
    signature: String,
}
fn result_canonical(result: &Response) -> Result<String> {
    Ok(match result {
        Response::Absent {} => serde_json::to_string(&["absent"])?,
        Response::Admitted { admission: a } => {
            let e = &a.publication;
            serde_json::to_string(&serde_json::json!([
                "admitted",
                a.version,
                a.node_did,
                a.app_audience,
                a.operation_id,
                a.buyer_did,
                a.binding_sha256,
                [
                    e.id,
                    e.pubkey,
                    e.created_at,
                    e.kind,
                    e.tags,
                    e.content,
                    e.sig
                ],
                a.admitted_at
            ]))?
        }
    })
}

/// Authenticated to the caller's independently trusted installation service key,
/// not a current-publication/dispatch/payment/Start capability. Constructor stays
/// private so an unsigned parsed result cannot be upgraded by a route caller.
pub(crate) struct VerifiedAdmissionEvidence {
    admission: ParsedAdmissionEvidence,
    signed_reply: Vec<u8>,
    request_sha256: String,
    service_public_key: String,
}
impl VerifiedAdmissionEvidence {
    pub(crate) fn admission_bytes(&self) -> Result<Vec<u8>> {
        self.admission.retained_bytes()
    }
    /// Preserve the authentication evidence alongside the original request and
    /// journal phase; a payload-only copy is not a retained signed response.
    pub(crate) fn signed_reply_bytes(&self) -> &[u8] {
        &self.signed_reply
    }
    /// A future journal must associate this sealed result with its own original,
    /// exact request proof and independently resolved service key. Retaining a
    /// valid response for another request/key is not sufficient. This comparison
    /// creates no dispatch token and supplies no key lifecycle/restore policy.
    pub(crate) fn check_retention_binding(
        &self,
        creation_sha256: &str,
        request_sha256: &str,
        service_public_key: &str,
    ) -> Result<()> {
        anyhow::ensure!(
            self.admission.0.binding_sha256 == creation_sha256
                && self.request_sha256 == request_sha256
                && self.service_public_key == service_public_key,
            "Retained admission evidence association changed"
        );
        Ok(())
    }
}

/// The key must come from trusted installation provenance, NEVER a response,
/// request body, catalog port classification or TOFU. No installer/key provision
/// or production transport is implemented by this verifier.
pub(crate) fn verify_signed_response(
    bytes: &[u8],
    request: &super::SignedAdmissionRequest,
    pin: &super::InstallationPin,
    identity: &super::NodeIdentity,
    app_public_key: &str,
    now: u64,
) -> Result<Option<VerifiedAdmissionEvidence>> {
    anyhow::ensure!(
        bytes.len() <= 64 * 1024
            && super::hex64(app_public_key)
            && app_public_key != identity.pubkey_hex()
            && app_public_key != request.intent.buyer_public_key,
        "Invalid installed-app response pin"
    );
    let response: SignedResponse = serde_json::from_slice(bytes)?;
    anyhow::ensure!(
        response.version == 1
            && now <= MAX_SAFE_INTEGER
            && response.issued_at <= MAX_SAFE_INTEGER
            && response.issued_at <= now.saturating_add(30)
            && now <= response.issued_at.saturating_add(60)
            && request.issued_at <= now.saturating_add(30)
            && now <= request.issued_at.saturating_add(60)
            && response.request_sha256 == request.request_commitment(pin, identity)?,
        "Stale or changed installed-app response"
    );
    anyhow::ensure!(
        response.signature.len() == 128
            && response
                .signature
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
        "Invalid installed-app response signature"
    );
    let preimage = serde_json::to_vec(&serde_json::json!([
        "archipelago.indeehub.native-lightning-admission.response.v1",
        response.issued_at,
        response.request_sha256,
        result_canonical(&response.result)?
    ]))?;
    anyhow::ensure!(
        super::NodeIdentity::verify(app_public_key, &preimage, &response.signature)?,
        "Installed-app response signature changed"
    );
    if let Response::Admitted { admission } = &response.result {
        anyhow::ensure!(
            admission.admitted_at <= response.issued_at,
            "Retained admission is later than its response proof"
        );
    }
    Ok(parse_bound_response(
        &serde_json::to_vec(&response.result)?,
        request.action,
        &request.intent,
    )?
    .map(|admission| VerifiedAdmissionEvidence {
        admission,
        signed_reply: bytes.to_vec(),
        request_sha256: response.request_sha256,
        service_public_key: app_public_key.to_owned(),
    }))
}
