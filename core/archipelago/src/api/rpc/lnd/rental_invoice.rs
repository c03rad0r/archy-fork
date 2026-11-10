//! Private registered-rental provider adapter. Not wired to a public RPC/route.
//! Construction requires committed original seller provenance; the legacy
//! permanent-file provider and its client are deliberately not reused.
use super::{rental_network, LND_REST_BASE_URL};
use crate::content_lightning::{self, Binding, Invoice, InvoiceNode, Journal};
use anyhow::{Context, Result};
use base64::Engine;
use lightning_invoice::{Bolt11Invoice, Currency};
use sha2::Digest;

pub(super) struct RentalInvoiceNode {
    client: reqwest::Client,
    macaroon: String,
    binding: Binding,
    hash: String,
    currency: Currency,
    payee: Option<String>,
}

impl RentalInvoiceNode {
    pub(super) async fn installed(journal: &Journal, binding: &Binding) -> Result<Self> {
        crate::lightning_rental_protocol::recovery_path(binding)?;
        let currency = journal
            .seller_rental_currency(binding)?
            .context("Original seller network unavailable")?;
        let original = journal
            .seller(binding)?
            .context("Original seller missing")?;
        binding
            .price_sats
            .checked_mul(1000)
            .context("Rental amount overflow")?;
        // Credentials are loaded only after original committed provenance and
        // installation certificate validation; no fallback to insecure clients.
        let (client, macaroon) = rental_network::installed_client().await?;
        Ok(Self {
            client,
            macaroon,
            binding: binding.clone(),
            hash: original.payment_hash,
            currency,
            payee: journal.checkout_seller_payee(binding)?,
        })
    }

    async fn ensure_network(&self) -> Result<()> {
        let info = rental_network::get_info(
            &self.client,
            &format!("{LND_REST_BASE_URL}/v1/getinfo"),
            &self.macaroon,
        )
        .await?;
        anyhow::ensure!(
            content_lightning::native_rental_network(&info)?
                == content_lightning::rental_network_name(&self.currency),
            "Original seller network changed"
        );
        if let Some(payee) = &self.payee {
            anyhow::ensure!(
                &content_lightning::checkout::native_payee(&info)? == payee,
                "Original installed LND identity changed"
            );
        }
        Ok(())
    }

    fn require_hash(&self, hash: &str) -> Result<()> {
        anyhow::ensure!(hash == self.hash, "Different original invoice hash");
        Ok(())
    }
}

impl InvoiceNode for RentalInvoiceNode {
    async fn prepare_creation(&self) -> Result<()> {
        self.ensure_network().await
    }

    async fn lookup(&self, hash: &str) -> Result<Option<Invoice>> {
        self.require_hash(hash)?;
        self.ensure_network().await?;
        let mut response = self
            .client
            .get(format!("{LND_REST_BASE_URL}/v1/invoice/{hash}"))
            .header("Grpc-Metadata-macaroon", &self.macaroon)
            .send()
            .await?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        anyhow::ensure!(
            response.status() == reqwest::StatusCode::OK,
            "Original invoice lookup unavailable"
        );
        const MAX: usize = 16384;
        anyhow::ensure!(
            response
                .content_length()
                .is_none_or(|size| size <= MAX as u64),
            "Invoice response too large"
        );
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            anyhow::ensure!(
                bytes.len().saturating_add(chunk.len()) <= MAX,
                "Invoice response too large"
            );
            bytes.extend_from_slice(&chunk);
        }
        let body = serde_json::from_slice(&bytes)?;
        let invoice = parse_invoice(&body, hash, self.binding.price_sats, &self.currency)?;
        if let Some(payee) = &self.payee {
            let signed: Bolt11Invoice = invoice.bolt11.parse()?;
            anyhow::ensure!(
                signed.recover_payee_pub_key().to_string() == *payee,
                "Original invoice payee changed"
            );
        }
        Ok(Some(invoice))
    }

    async fn add(&self, binding: &Binding, preimage_hex: &str) -> Result<()> {
        anyhow::ensure!(binding == &self.binding, "Original rental terms changed");
        let preimage = hex::decode(preimage_hex)?;
        anyhow::ensure!(
            preimage.len() == 32 && hex::encode(sha2::Sha256::digest(&preimage)) == self.hash,
            "Original rental preimage changed"
        );
        // The driver persists dispatch first and never repeats an ambiguous add.
        // A restart/network change is detected by the authenticated lookup AND
        // the returned BOLT11 network/hash/amount before journal observation.
        let response = self.client.post(format!("{LND_REST_BASE_URL}/v1/invoices"))
            .header("Grpc-Metadata-macaroon", &self.macaroon)
            .json(&serde_json::json!({"memo": "Archipelago registered rental", "value": binding.price_sats.to_string(),
                "r_preimage": base64::engine::general_purpose::STANDARD.encode(preimage), "private": true, "expiry": "3600"}))
            .send().await?;
        anyhow::ensure!(
            response.status() == reqwest::StatusCode::OK,
            "Original invoice creation unavailable"
        );
        Ok(())
    }

    async fn cancel(&self, hash: &str) -> Result<()> {
        self.require_hash(hash)?;
        self.ensure_network().await?;
        let response = self.client.post(format!("{LND_REST_BASE_URL}/v2/invoices/cancel"))
            .header("Grpc-Metadata-macaroon", &self.macaroon)
            .json(&serde_json::json!({"payment_hash": base64::engine::general_purpose::STANDARD.encode(hex::decode(hash)?)}))
            .send().await?;
        anyhow::ensure!(
            response.status() == reqwest::StatusCode::OK,
            "Original invoice cancellation unavailable"
        );
        Ok(())
    }
}

/// Internal recovery composition only; caller supplies authenticated principals.
/// Prepared/terminal originals do not even load local wallet credentials.
pub(super) async fn recover_registered_original(
    journal: &Journal,
    binding: &Binding,
    authenticated_buyer: &str,
    local_seller: &str,
) -> Result<crate::lightning_rental_protocol::Response> {
    crate::lightning_rental_protocol::recovery_path(binding)?;
    let original = crate::lightning_rental_protocol::producer_response(
        journal,
        binding,
        authenticated_buyer,
        local_seller,
    )?;
    let record = journal
        .seller(binding)?
        .context("Original seller missing")?;
    let phase = record.phase.clone();
    if record.cashu_receive.is_some() && phase != content_lightning::Phase::Prepared {
        // The private pin can only become payable after published admission.
        // A crash after the dispatch marker recovers the same pinned invoice.
        let data = journal.data_directory();
        super::cashu_receive::recover(&data, journal, binding, false).await?;
        return crate::lightning_rental_protocol::producer_response(
            journal,
            binding,
            authenticated_buyer,
            local_seller,
        );
    }
    if matches!(
        phase,
        content_lightning::Phase::Prepared
            | content_lightning::Phase::Settled
            | content_lightning::Phase::CanceledUnpaid
    ) {
        return Ok(original);
    }
    tokio::time::timeout(std::time::Duration::from_secs(35), async {
        let node = RentalInvoiceNode::installed(journal, binding).await?;
        content_lightning::recover_invoice(journal, binding, &node).await?;
        crate::lightning_rental_protocol::producer_response(
            journal,
            binding,
            authenticated_buyer,
            local_seller,
        )
    })
    .await
    .context("Original rental provider recovery timed out")?
}

impl crate::api::rpc::RpcHandler {
    /// Not exposed as a public RPC. The peer route must authenticate its signed
    /// envelope before invoking this internal original-only status operation.
    pub(crate) async fn refresh_registered_rental_invoice(
        &self,
        binding: &Binding,
        authenticated_buyer: &str,
    ) -> Result<crate::lightning_rental_protocol::Response> {
        crate::lightning_rental_protocol::recovery_path(binding)?;
        let identity =
            crate::identity::NodeIdentity::load_existing(&self.config.data_dir.join("identity"))
                .await?;
        let seller = identity.did_key()?;
        anyhow::ensure!(
            binding.buyer_did == authenticated_buyer && binding.seller_did == seller,
            "Original rental principals changed"
        );
        let journal = Journal::open(&self.config.data_dir).await?;
        recover_registered_original(&journal, binding, authenticated_buyer, &seller).await
    }
}

fn number(value: &serde_json::Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn parse_invoice(
    body: &serde_json::Value,
    hash: &str,
    price: u64,
    currency: &Currency,
) -> Result<Invoice> {
    let raw_hash = body["r_hash"].as_str().context("Invoice hash omitted")?;
    let payment_hash = hex::encode(base64::engine::general_purpose::STANDARD.decode(raw_hash)?);
    let bolt11 = body["payment_request"]
        .as_str()
        .context("Invoice request omitted")?;
    let signed: Bolt11Invoice = bolt11.parse().context("Invalid original invoice")?;
    signed.check_signature()?;
    let amount = price.checked_mul(1000).context("Invoice amount overflow")?;
    anyhow::ensure!(
        price > 0
            && payment_hash == hash
            && signed.payment_hash().to_string() == hash
            && &signed.currency() == currency
            && signed.amount_milli_satoshis() == Some(amount)
            && number(&body["value"]) == Some(price),
        "Original invoice network/hash/amount changed"
    );
    // Expiry is NOT used to erase a historical settlement. The unchanged driver
    // additionally verifies original BOLT equality and paid amounts before grant.
    let state = body["state"].as_str().context("Invoice state omitted")?;
    anyhow::ensure!(
        matches!(state, "OPEN" | "ACCEPTED" | "SETTLED" | "CANCELED"),
        "Unknown invoice state"
    );
    let optional_number = |field: &str| -> Result<Option<u64>> {
        body.get(field)
            .map(|value| number(value).context("Malformed paid amount"))
            .transpose()
    };
    Ok(Invoice {
        payment_hash,
        bolt11: bolt11.into(),
        price_sats: price,
        state: state.into(),
        paid_sats: optional_number("amt_paid_sat")?,
        paid_msats: optional_number("amt_paid_msat")?,
        settle_date: number(&body["settle_date"]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn response(currency: Currency) -> serde_json::Value {
        let hash = "02".repeat(32);
        let key = bitcoin::secp256k1::SecretKey::from_slice(&[7; 32]).unwrap();
        let invoice = lightning_invoice::InvoiceBuilder::new(currency)
            .description("isolated rental fixture".into())
            .payment_hash(bitcoin::hashes::sha256::Hash::from_str(&hash).unwrap())
            .payment_secret(lightning_invoice::PaymentSecret([42; 32]))
            .amount_milli_satoshis(8000)
            .duration_since_epoch(std::time::Duration::from_secs(1000))
            .min_final_cltv_expiry_delta(144)
            .build_signed(|message| {
                bitcoin::secp256k1::Secp256k1::new().sign_ecdsa_recoverable(message, &key)
            })
            .unwrap()
            .to_string();
        serde_json::json!({"r_hash": base64::engine::general_purpose::STANDARD.encode([2; 32]),
            "payment_request": invoice, "value": "8", "state": "SETTLED", "amt_paid_sat": "8", "amt_paid_msat": "8000", "settle_date":"1234"})
    }

    #[test]
    fn historical_invoice_preserves_original_settlement_after_invoice_expiry() {
        let original = response(Currency::Bitcoin);
        let parsed = parse_invoice(&original, &"02".repeat(32), 8, &Currency::Bitcoin).unwrap();
        assert_eq!(parsed.state, "SETTLED");
        assert_eq!(parsed.paid_sats, Some(8));
        assert_eq!(parsed.paid_msats, Some(8000));
        assert_eq!(parsed.settle_date, Some(1234));
        assert_eq!(parsed.bolt11, original["payment_request"].as_str().unwrap());
    }

    #[test]
    fn rejects_wrong_signed_network_hash_amount_and_malformed_invoice() {
        let hash = "02".repeat(32);
        let original = response(Currency::Bitcoin);
        assert!(parse_invoice(&response(Currency::Regtest), &hash, 8, &Currency::Bitcoin).is_err());
        assert!(parse_invoice(&original, &"03".repeat(32), 8, &Currency::Bitcoin).is_err());
        assert!(parse_invoice(&original, &hash, 9, &Currency::Bitcoin).is_err());
        let mut forged_amount = original.clone();
        forged_amount["value"] = "9".into();
        assert!(parse_invoice(&forged_amount, &hash, 9, &Currency::Bitcoin).is_err());
        let mut forged_hash = original.clone();
        forged_hash["r_hash"] = base64::engine::general_purpose::STANDARD
            .encode([3; 32])
            .into();
        assert!(parse_invoice(&forged_hash, &"03".repeat(32), 8, &Currency::Bitcoin).is_err());
        assert!(parse_invoice(&original, &hash, u64::MAX, &Currency::Bitcoin).is_err());
        for (field, value) in [
            ("value", serde_json::json!(9)),
            ("r_hash", serde_json::json!("bad")),
            ("payment_request", serde_json::json!("invalid")),
            ("state", serde_json::json!("unknown")),
            ("amt_paid_msat", serde_json::json!("bad")),
            ("amt_paid_sat", serde_json::json!(-1)),
        ] {
            let mut changed = original.clone();
            changed[field] = value;
            assert!(
                parse_invoice(&changed, &hash, 8, &Currency::Bitcoin).is_err(),
                "{field}"
            );
        }
    }
}
