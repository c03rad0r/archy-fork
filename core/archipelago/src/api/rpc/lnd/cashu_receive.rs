//! Lightning invoices delivered to the node's existing Minibits Cashu wallet.
//! Exact-invoice preimage proof or an explicit pinned custodial-provider
//! attestation authorizes delivery. Wallet balance is never payment proof.
use crate::content_lightning::{Binding, CashuReceivePin, Journal, Phase, Status};
use anyhow::{Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{path::Path, time::Duration};

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(25))
        .build()?)
}
async fn json(client: &reqwest::Client, url: reqwest::Url) -> Result<Value> {
    CashuReceivePin::provider_url(url.as_str())?;
    let mut response = client.get(url).send().await?.error_for_status()?;
    anyhow::ensure!(
        response.content_length().is_none_or(|n| n <= 65536),
        "Cashu receive response too large"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(
            bytes.len() + chunk.len() <= 65536,
            "Cashu receive response too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&bytes)?)
}
pub(super) async fn configured(data_dir: &Path) -> bool {
    tokio::fs::metadata(data_dir.join("wallet/minibits.json"))
        .await
        .is_ok()
}
pub(super) async fn create(
    data_dir: &Path,
    journal: &Journal,
    binding: &Binding,
) -> Result<Status> {
    let original = journal
        .seller(binding)?
        .context("Original invoice preparation missing")?;
    anyhow::ensure!(
        original.phase == Phase::Prepared
            && original.cashu_receive.is_none()
            && original.bolt11.is_none()
            && binding.rental.is_none()
            && !journal.has_published_preparation(binding)?,
        "Existing invoice cannot change provider"
    );
    let pin = prepare_pin(data_dir, binding).await?;
    let saved = journal.pin_cashu_receive(binding, pin)?;
    Ok(saved.status())
}
/// Returns a private unpaid invoice. The caller must durably bind its hash and
/// complete rental admission before exposing the invoice to a buyer.
pub(super) async fn prepare_pin(data_dir: &Path, binding: &Binding) -> Result<CashuReceivePin> {
    anyhow::ensure!(
        configured(data_dir).await,
        "Configure the Cashu Lightning receive address first"
    );
    anyhow::ensure!(
        crate::wallet::ecash::load_network(data_dir).await?
            == crate::wallet::ecash::EcashNetwork::Mainnet,
        "Cashu Lightning receiving requires mainnet"
    );
    // Existing address routine verifies that the cached profile belongs to the
    // current wallet seed. Never read a stale profile and credit a former seed.
    let profile = crate::wallet::minibits::lnaddress(data_dir).await?;
    let address = profile["address"]
        .as_str()
        .context("Cashu receive address unavailable")?;
    let (name, domain) = address
        .rsplit_once('@')
        .context("Invalid Cashu receive address")?;
    anyhow::ensure!(
        domain == "minibits.cash"
            && !name.is_empty()
            && name.len() <= 128
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "Invalid Cashu receive address"
    );
    let client = client()?;
    let metadata = json(
        &client,
        CashuReceivePin::provider_url(&format!("https://minibits.cash/.well-known/lnurlp/{name}"))?,
    )
    .await?;
    let amount = binding
        .price_sats
        .checked_mul(1000)
        .context("Invoice amount overflow")?;
    anyhow::ensure!(
        metadata["tag"] == "payRequest"
            && metadata["minSendable"]
                .as_u64()
                .is_some_and(|min| amount >= min)
            && metadata["maxSendable"]
                .as_u64()
                .is_some_and(|max| amount <= max),
        "Cashu receive amount unsupported"
    );
    let description = metadata["metadata"]
        .as_str()
        .context("Cashu receive metadata missing")?;
    let mut callback = CashuReceivePin::provider_url(
        metadata["callback"]
            .as_str()
            .context("Cashu receive callback missing")?,
    )?;
    anyhow::ensure!(
        !callback.query_pairs().any(|(key, _)| key == "amount"),
        "Invalid Cashu receive callback amount"
    );
    callback
        .query_pairs_mut()
        .append_pair("amount", &amount.to_string());
    // The callback creates only an unpaid, unexposed invoice. If its reply is
    // lost, no invoice can reach a buyer: only the following atomic pin exposes
    // it. Once pinned, every subsequent call goes exclusively to recovery.
    let reply = json(&client, callback).await?;
    let mut pin = CashuReceivePin::Minibits {
        address_sha256: hex::encode(Sha256::digest(address.as_bytes())),
        metadata_sha256: hex::encode(Sha256::digest(description.as_bytes())),
        description_binding: crate::content_lightning::CashuDescriptionBinding::MetadataHash,
        bolt11: reply["pr"]
            .as_str()
            .context("Cashu receive invoice missing")?
            .to_owned(),
        verification_url: reply["verify"]
            .as_str()
            .context("Cashu receive verification unsupported")?
            .to_owned(),
    };
    if pin.has_empty_direct_description()? {
        let proof = json(
            &client,
            CashuReceivePin::provider_url(pin.verification_url())?,
        )
        .await?;
        pin.bind_verified_empty_description(binding, &proof)?;
    }
    pin.validate(
        binding,
        &pin.invoice()
            .parse::<lightning_invoice::Bolt11Invoice>()?
            .payment_hash()
            .to_string(),
    )?;
    Ok(pin)
}

pub(super) async fn rental_receiver(data_dir: &Path, info: &Value) -> Result<bool> {
    let channels = info["num_active_channels"]
        .as_u64()
        .or_else(|| info["num_active_channels"].as_str()?.parse().ok())
        .context("LND channel readiness unavailable")?;
    Ok(channels == 0
        && crate::content_lightning::native_rental_network(info)? == "mainnet"
        && configured(data_dir).await)
}

pub(super) async fn recover(
    data_dir: &Path,
    journal: &Journal,
    binding: &Binding,
    cancel: bool,
) -> Result<Status> {
    let record = journal
        .seller(binding)?
        .context("Original Cashu receive invoice missing")?;
    if record.phase == Phase::Settled {
        queue_claim(data_dir);
        return Ok(record.status());
    }
    let pin = record
        .cashu_receive
        .as_ref()
        .context("Original invoice is not Cashu receive")?;
    let response = json(
        &client()?,
        CashuReceivePin::provider_url(pin.verification_url())?,
    )
    .await?;
    let saved = journal.observe_cashu_receive(binding, &response, cancel)?;
    if saved.phase == Phase::Settled {
        queue_claim(data_dir);
    }
    Ok(saved.status())
}

fn queue_claim(data_dir: &Path) {
    let data_dir = data_dir.to_owned();
    // The wallet receiver serializes claims and durably queues tokens before
    // redemption. Retry even an already-settled receipt after a process crash.
    // A temporary redemption outage cannot revoke the settled file receipt.
    tokio::spawn(async move {
        let _ = crate::wallet::minibits::claim_and_redeem(&data_dir).await;
    });
}
