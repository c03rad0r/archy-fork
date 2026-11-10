//! Installed-certificate native rental payer. No legacy/insecure LND fallback.
use super::{rental_network, LND_REST_BASE_URL};
use crate::content_lightning::{
    checkout::{native_payee, BuyerSelection},
    NativeInvoiceNode, PreparedPayment,
};
use anyhow::{Context, Result};
use base64::Engine;

pub(crate) struct RentalPayer(pub BuyerSelection);
pub(crate) struct Prepared {
    client: reqwest::Client,
    request: reqwest::Request,
    hash: String,
}
async fn outcome(mut response: reqwest::Response, hash: &str) -> Result<serde_json::Value> {
    anyhow::ensure!(
        response.status().is_success(),
        "Original payment status unavailable"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(
            bytes.len().saturating_add(chunk.len()) <= 64 * 1024,
            "Payment response too large"
        );
        bytes.extend_from_slice(&chunk);
        if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
            let result = value.get("result").unwrap_or(&value);
            anyhow::ensure!(
                result["payment_hash"].as_str() == Some(hash),
                "Original payment hash changed"
            );
            let state = match result["status"].as_str() {
                Some("SUCCEEDED") => "succeeded",
                Some("FAILED") => "failed",
                _ => "unknown",
            };
            return Ok(serde_json::json!({"status":state}));
        }
    }
    anyhow::bail!("Original payment outcome unknown")
}
impl PreparedPayment for Prepared {
    async fn execute(self) -> Result<serde_json::Value> {
        outcome(self.client.execute(self.request).await?, &self.hash).await
    }
}
impl RentalPayer {
    async fn client(&self) -> Result<(reqwest::Client, String)> {
        let (client, macaroon) = rental_network::installed_client().await?;
        let info = rental_network::get_info(
            &client,
            &format!("{LND_REST_BASE_URL}/v1/getinfo"),
            &macaroon,
        )
        .await?;
        anyhow::ensure!(
            crate::content_lightning::native_rental_network(&info)? == self.0.metadata.network
                && native_payee(&info)? == self.0.payer,
            "Original sending wallet changed"
        );
        Ok((client, macaroon))
    }
}
impl NativeInvoiceNode for RentalPayer {
    type Prepared = Prepared;
    async fn prepare(&self, raw: &str, hash: &str, amount: u64) -> Result<Prepared> {
        validate_receive_invoice(
            raw,
            hash,
            amount,
            &self.0.metadata.network,
            &self.0.metadata.payee,
            self.0.metadata.cashu_receive,
        )?;
        let (client, macaroon) = self.client().await?;
        let request = client
            .post(format!("{LND_REST_BASE_URL}/v2/router/send"))
            .header("Grpc-Metadata-macaroon", macaroon)
            .json(
                &serde_json::json!({"payment_request":raw,"no_inflight_updates":true,
                "timeout_seconds":120,"fee_limit_sat":self.0.fee_limit_sats.to_string()}),
            )
            .build()?;
        Ok(Prepared {
            client,
            request,
            hash: hash.into(),
        })
    }
    async fn lookup_payment(&self, hash: &str) -> Result<serde_json::Value> {
        let raw = hex::decode(hash)?;
        anyhow::ensure!(raw.len() == 32, "Invalid original payment hash");
        let (client, macaroon) = self.client().await?;
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
        let response = client
            .get(format!(
                "{LND_REST_BASE_URL}/v2/router/track/{encoded}?no_inflight_updates=false"
            ))
            .header("Grpc-Metadata-macaroon", macaroon)
            .send()
            .await?;
        // Missing payment after a dispatch is unknown, never permission to resend.
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(serde_json::json!({"status":"unknown"}));
        }
        outcome(response, hash)
            .await
            .context("Recover original native payment")
    }
}

/// Used by the actual payer immediately before preparing its bounded send.
/// Cashu receiving is explicit retained metadata, never an error-time fallback.
fn validate_receive_invoice(
    raw: &str,
    hash: &str,
    amount: u64,
    network: &str,
    native_payee: &str,
    cashu_receive: bool,
) -> Result<()> {
    let invoice: lightning_invoice::Bolt11Invoice = raw.parse()?;
    invoice.check_signature()?;
    anyhow::ensure!(
        invoice.payment_hash().to_string() == hash
            && invoice.amount_milli_satoshis() == amount.checked_mul(1000)
            && ((!cashu_receive && invoice.recover_payee_pub_key().to_string() == native_payee)
                || (cashu_receive && network == "mainnet"))
            && crate::content_lightning::rental_network_name(&invoice.currency()) == network
            && !invoice.is_expired(),
        "Original invoice terms or expiry changed"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;
    fn fixture(currency: lightning_invoice::Currency, timestamp: u64) -> String {
        lightning_invoice::InvoiceBuilder::new(currency)
            .description("rental provider fixture".into())
            .payment_hash(bitcoin::hashes::sha256::Hash::from_str(&"ab".repeat(32)).unwrap())
            .payment_secret(lightning_invoice::PaymentSecret([42; 32]))
            .amount_milli_satoshis(2000)
            .duration_since_epoch(std::time::Duration::from_secs(timestamp))
            .expiry_time(std::time::Duration::from_secs(3600))
            .min_final_cltv_expiry_delta(144)
            .build_signed(|m| {
                bitcoin::secp256k1::Secp256k1::new().sign_ecdsa_recoverable(
                    m,
                    &bitcoin::secp256k1::SecretKey::from_slice(&[8; 32]).unwrap(),
                )
            })
            .unwrap()
            .to_string()
    }
    #[test]
    fn actual_rental_payer_accepts_only_explicit_mainnet_receive_provider() {
        let now = chrono::Utc::now().timestamp() as u64;
        let invoice = fixture(lightning_invoice::Currency::Bitcoin, now);
        let native = bitcoin::secp256k1::PublicKey::from_secret_key(
            &bitcoin::secp256k1::Secp256k1::new(),
            &bitcoin::secp256k1::SecretKey::from_slice(&[7; 32]).unwrap(),
        )
        .to_string();
        let hash = "ab".repeat(32);
        validate_receive_invoice(&invoice, &hash, 2, "mainnet", &native, true).unwrap();
        assert!(validate_receive_invoice(&invoice, &hash, 2, "mainnet", &native, false).is_err());
        assert!(
            validate_receive_invoice(&invoice, &"cd".repeat(32), 2, "mainnet", &native, true)
                .is_err()
        );
        assert!(validate_receive_invoice(&invoice, &hash, 3, "mainnet", &native, true).is_err());
        assert!(validate_receive_invoice(
            &fixture(lightning_invoice::Currency::Regtest, now),
            &hash,
            2,
            "regtest",
            &native,
            true
        )
        .is_err());
        assert!(validate_receive_invoice(
            &fixture(lightning_invoice::Currency::Bitcoin, 1000),
            &hash,
            2,
            "mainnet",
            &native,
            true
        )
        .is_err());
        let signed: lightning_invoice::Bolt11Invoice = invoice.parse().unwrap();
        validate_receive_invoice(
            &invoice,
            &hash,
            2,
            "mainnet",
            &signed.recover_payee_pub_key().to_string(),
            false,
        )
        .unwrap();
    }
}
