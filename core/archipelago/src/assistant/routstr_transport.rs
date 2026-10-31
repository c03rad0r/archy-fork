//! Mesh-only request policy for Routstr over FIPS.
//!
//! `RoutstrOperation` is the exact route set the seller gateway
//! (`api/handler/routstr_gateway.rs`) serves. `RoutstrFipsTarget` is the buyer
//! side; it does not mint tokens, retry inference or select a public provider.
//! A buyer must journal the exact paid request before sending it. The provider
//! npub must come from an authenticated peer binding; syntactic validation here
//! does not establish that binding or authorize the peer.

use anyhow::{ensure, Context, Result};
use nostr_sdk::prelude::{FromBech32, PublicKey, ToBech32};
use std::time::Duration;

use crate::fips::dial::PeerRequest;

/// Exact gateway routes, not arbitrary app/admin paths or upstream URLs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RoutstrOperation {
    Models,
    Completion,
    /// Change Routstr saved for a paid request whose reply never carried it,
    /// claimed with the original token (upstream `POST /v1/balance/refund`).
    Refund,
}

impl RoutstrOperation {
    pub(crate) fn path(self) -> &'static str {
        match self {
            Self::Models => "/routstr/v1/models",
            Self::Completion => "/routstr/v1/chat/completions",
            Self::Refund => "/routstr/v1/balance/refund",
        }
    }

    pub(crate) fn method(self) -> hyper::Method {
        match self {
            Self::Models => hyper::Method::GET,
            Self::Completion | Self::Refund => hyper::Method::POST,
        }
    }

    /// Exact match only: queries, encoded slashes, admin endpoints and trailing
    /// path components must never expand the peer-facing proxy surface.
    pub(crate) fn from_request(method: &hyper::Method, path: &str) -> Option<Self> {
        [Self::Models, Self::Completion, Self::Refund]
            .into_iter()
            .find(|operation| operation.method() == *method && operation.path() == path)
    }
}

/// Validated mesh address, with no public URL or fallback host. Not serialized:
/// settings/discovery must pass through validation instead of constructing it.
#[derive(Clone, Debug)]
pub(crate) struct RoutstrFipsTarget {
    npub: String,
}

impl RoutstrFipsTarget {
    pub(crate) fn new(npub: &str) -> Result<Self> {
        // Require the canonical lowercase spelling. Reject hex keys, URLs,
        // suffixes, whitespace and bech32 encodings with the wrong HRP.
        ensure!(
            npub.starts_with("npub1") && npub.len() == 63,
            "Invalid Routstr mesh identity"
        );
        let key = PublicKey::from_bech32(npub).context("Invalid Routstr mesh identity")?;
        ensure!(
            key.to_bech32()? == npub,
            "Noncanonical Routstr mesh identity"
        );
        Ok(Self { npub: npub.into() })
    }

    pub(crate) fn npub(&self) -> &str {
        &self.npub
    }

    /// Request policy only. No credentials are attached and no I/O occurs here.
    /// A gateway caller must authenticate and journal the exact paid request
    /// before sending it. FIPS is required even if global settings prefer Tor.
    pub(crate) fn request(&self, operation: RoutstrOperation) -> PeerRequest<'_> {
        let request = PeerRequest::new(Some(&self.npub), "", operation.path())
            .require_fips()
            .timeout(match operation {
                RoutstrOperation::Models => Duration::from_secs(20),
                // Inside nginx's 300s for /aiui/api/routstr/, outside the
                // seller gateway's 260s, which is outside Routstr's 240s.
                RoutstrOperation::Completion => Duration::from_secs(280),
                // A lookup, retried later while the seller answers "pending".
                RoutstrOperation::Refund => Duration::from_secs(10),
            });
        match operation {
            // Repeating either is harmless: a refund claim returns the same
            // saved change every time.
            RoutstrOperation::Models | RoutstrOperation::Refund => request,
            RoutstrOperation::Completion => request.single_delivery(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_npub() -> String {
        PublicKey::from_hex("79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798")
            .unwrap()
            .to_bech32()
            .unwrap()
    }

    #[test]
    fn routstr_mesh_target_requires_a_canonical_npub() {
        let npub = valid_npub();
        assert!(RoutstrFipsTarget::new(&npub).is_ok());
        for invalid in [
            String::new(),
            npub.to_uppercase(),
            format!("{npub}.fips"),
            format!("http://{npub}.fips"),
            format!(" {npub}"),
            "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798".into(),
            format!("{}!", &npub[..62]),
        ] {
            assert!(
                RoutstrFipsTarget::new(&invalid).is_err(),
                "accepted {invalid}"
            );
        }
    }

    #[test]
    fn routstr_paid_request_is_mesh_only_and_single_delivery() {
        let npub = valid_npub();
        let target = RoutstrFipsTarget::new(&npub).unwrap();
        let request = target.request(RoutstrOperation::Completion);
        assert!(request.require_fips);
        assert!(request.single_delivery);
        assert!(request.onion_host.is_empty());
        assert_eq!(request.fips_npub, Some(npub.as_str()));
        assert_eq!(request.path, "/routstr/v1/chat/completions");
        assert_eq!(request.timeout, Duration::from_secs(280));
        assert!(request.fips_timeout.is_none());
        assert!(request.headers.is_empty());
    }

    #[test]
    fn routstr_catalog_is_mesh_only_without_payment_headers() {
        let target = RoutstrFipsTarget::new(&valid_npub()).unwrap();
        let request = target.request(RoutstrOperation::Models);
        assert!(request.require_fips);
        assert!(!request.single_delivery);
        assert!(request.onion_host.is_empty());
        assert_eq!(request.path, "/routstr/v1/models");
        assert_eq!(request.timeout, Duration::from_secs(20));
        assert!(request.headers.is_empty());
    }

    #[test]
    fn routstr_refund_claim_is_mesh_only_and_short() {
        let target = RoutstrFipsTarget::new(&valid_npub()).unwrap();
        let request = target.request(RoutstrOperation::Refund);
        assert!(request.require_fips);
        assert!(!request.single_delivery);
        assert!(request.onion_host.is_empty());
        assert_eq!(request.path, "/routstr/v1/balance/refund");
        assert_eq!(request.timeout, Duration::from_secs(10));
        assert!(request.headers.is_empty());
    }

    #[test]
    fn routstr_route_policy_does_not_expose_arbitrary_proxy_paths() {
        for operation in [
            RoutstrOperation::Models,
            RoutstrOperation::Completion,
            RoutstrOperation::Refund,
        ] {
            assert_eq!(
                RoutstrOperation::from_request(&operation.method(), operation.path()),
                Some(operation)
            );
        }
        for (method, path) in [
            (hyper::Method::POST, "/routstr/v1/models"),
            (hyper::Method::GET, "/routstr/v1/chat/completions"),
            (hyper::Method::POST, "/routstr/v1/chat/completions/"),
            (
                hyper::Method::GET,
                "/routstr/v1/models?upstream=https://example.com",
            ),
            (hyper::Method::GET, "/routstr/admin"),
            (hyper::Method::POST, "/routstr/v1/wallet/refund"),
            (hyper::Method::GET, "/routstr/v1/balance/refund"),
            (hyper::Method::POST, "/routstr/v1/balance/refund/"),
            (hyper::Method::POST, "/routstr/v1/balance/info"),
            (hyper::Method::GET, "/routstr/v1/%2e%2e/admin"),
            (hyper::Method::GET, "/routstr/v1/models/../../admin"),
            (hyper::Method::GET, "/v1/models"),
        ] {
            assert!(RoutstrOperation::from_request(&method, path).is_none());
        }
    }
}
