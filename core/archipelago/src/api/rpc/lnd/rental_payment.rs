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
        let invoice: lightning_invoice::Bolt11Invoice = raw.parse()?;
        invoice.check_signature()?;
        anyhow::ensure!(
            invoice.payment_hash().to_string() == hash
                && invoice.amount_milli_satoshis() == amount.checked_mul(1000)
                && invoice.recover_payee_pub_key().to_string() == self.0.metadata.payee
                && crate::content_lightning::rental_network_name(&invoice.currency())
                    == self.0.metadata.network
                && !invoice.is_expired(),
            "Original invoice terms or expiry changed"
        );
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
