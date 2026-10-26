//! Announce what this node sells on Nostr, as a Routstr provider listing
//! (NIP-91, kind 38421), and check which relays actually hold it.
//!
//! Routstr's own announcer cannot do this: it drops private addresses, and a
//! FIPS address (fd00::/8) is one. So the node signs the listing itself, with
//! its FIPS key. The endpoint is `http://<npub>.fips:5679/routstr`, and that
//! npub is the author's, so a buyer can tell the listing names the signer's
//! own mesh address and nobody else's. Only FIPS nodes can reach it; the
//! `t=fips` tag says so for clients that filter.
//!
//! Off until the operator turns it on. Turning it off sends a deletion
//! request (NIP-09); relays may or may not honour it, and the check reports
//! which still hold the listing.

use anyhow::{Context, Result};
use nostr_sdk::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

use crate::routstr_seller::{Admin, Selling};

const KIND: u16 = 38421;
/// One listing per node: re-publishing replaces it (addressable event).
const D_TAG: &str = "archipelago-fips";
/// The FIPS peer listener the seller gateway answers on.
const PEER_PORT: u16 = 5679;
/// Routstr's own default relays (routstr/nostr/listing.py), where Routstr
/// clients look for providers.
const ROUTSTR_RELAYS: &[&str] = &[
    "wss://relay.nostr.band",
    "wss://relay.damus.io",
    "wss://relay.routstr.com",
    "wss://nos.lol",
];
const STATE_FILE: &str = "routstr-listing.json";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// Where the listing went and whether each relay gives it back.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct RelayCheck {
    pub url: String,
    /// The relay accepted the event (or the deletion) when sent.
    pub accepted: bool,
    /// Reading back by id afterwards found the listing there.
    pub holds_listing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Listing {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub npub: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Unix seconds of the last publish or deletion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<u64>,
    #[serde(default)]
    pub relays: Vec<RelayCheck>,
}

/// What the node needs to reach relays, from its config.
pub(crate) struct Relays<'a> {
    pub data_dir: &'a Path,
    pub config_relays: &'a [String],
    pub tor_proxy: Option<&'a str>,
}

pub(crate) async fn load(data_dir: &Path) -> Listing {
    match tokio::fs::read(data_dir.join(STATE_FILE)).await {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Err(_) => Listing::default(),
    }
}

async fn save(data_dir: &Path, listing: &Listing) -> Result<()> {
    let path = data_dir.join(STATE_FILE);
    let tmp = path.with_extension("json.tmp");
    tokio::fs::write(&tmp, serde_json::to_vec_pretty(listing)?).await?;
    tokio::fs::rename(&tmp, &path).await?;
    Ok(())
}

pub(crate) fn endpoint(npub: &str) -> String {
    format!("http://{npub}.fips:{PEER_PORT}/routstr")
}

/// Routstr's relays first, then the node's own, without repeats.
fn relays(config_relays: &[String], node_relays: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let candidates = ROUTSTR_RELAYS
        .iter()
        .map(|r| r.to_string())
        .chain(config_relays.iter().cloned())
        .chain(node_relays);
    for relay in candidates {
        let relay = relay.trim().trim_end_matches('/').to_string();
        if relay.starts_with("wss://") && !out.contains(&relay) {
            out.push(relay);
        }
    }
    out
}

/// The listing event's content and tags, from what is on sale now.
fn listing_builder(
    npub: &str,
    selling: &Selling,
    mints: &[String],
    version: Option<&str>,
) -> Result<EventBuilder> {
    let models: Vec<Value> = selling
        .servers
        .iter()
        .flat_map(|s| s.offers.iter())
        .filter(|o| o.enabled)
        .map(|o| {
            json!({
                "id": crate::routstr_seller::public_id(&o.model_id),
                "name": o.name,
                "context_length": o.context_length,
                "max_completion_tokens": o.max_completion_tokens,
                "usd_per_million_tokens": {
                    "prompt": o.prompt_usd_per_million,
                    "completion": o.completion_usd_per_million,
                },
                "sats_up_front": o.quote_sats,
            })
        })
        .collect();
    anyhow::ensure!(
        !models.is_empty(),
        "Nothing is for sale yet; choose a model and a price first"
    );
    let short = &npub[..npub.len().min(16)];
    let content = json!({
        "name": format!("Archipelago {short}"),
        "about": "AI inference sold over the FIPS mesh; reachable only from FIPS nodes. Pay with Cashu ecash.",
        "transport": "fips",
        "models": models,
    });
    let mut builder = EventBuilder::new(Kind::Custom(KIND), content.to_string())
        .tag(Tag::identifier(D_TAG))
        .tag(Tag::custom(TagKind::custom("u"), [endpoint(npub)]))
        .tag(Tag::hashtag("fips"))
        .tag(Tag::hashtag("archipelago"));
    for mint in mints.iter().filter(|m| !m.trim().is_empty()) {
        builder = builder.tag(Tag::custom(TagKind::custom("mint"), [mint.trim()]));
    }
    if let Some(version) = version.filter(|v| !v.is_empty()) {
        builder = builder.tag(Tag::custom(TagKind::custom("version"), [version]));
    }
    Ok(builder)
}

async fn fips_keys(data_dir: &Path) -> Result<Keys> {
    crate::identity::load_fips_keys(&data_dir.join("identity"))
        .await?
        .context("This node has no FIPS identity; set up the mesh first")
}

async fn connect(ctx: &Relays<'_>, keys: Keys) -> Result<(Client, Vec<String>)> {
    let node_relays = crate::nostr_relays::merged_relay_list(ctx.data_dir, &[]).await;
    let relays = relays(ctx.config_relays, node_relays);
    let client = crate::nostr_discovery::build_nostr_client(keys, ctx.tor_proxy)?;
    for relay in &relays {
        let _ = client.add_relay(relay.as_str()).await;
    }
    let _ = tokio::time::timeout(CONNECT_TIMEOUT, client.connect()).await;
    Ok((client, relays))
}

/// Send to every relay, then ask each one, separately, for the event back.
async fn send_and_check(
    client: &Client,
    relays: &[String],
    event: &Event,
    check: Filter,
) -> Vec<RelayCheck> {
    let sent = client
        .send_event_to(relays.iter().map(String::as_str), event)
        .await;
    // Each relay is asked on its own, all at once, so one slow relay costs
    // CHECK_TIMEOUT once rather than per relay.
    let checks = relays.iter().map(|relay| {
        let url = RelayUrl::parse(relay).ok();
        let (accepted, error) = match (&sent, &url) {
            (Ok(out), Some(url)) => match out.failed.get(url) {
                Some(e) => (false, Some(e.clone())),
                None => (out.success.contains(url), None),
            },
            (Err(e), _) => (false, Some(e.to_string())),
            (_, None) => (false, Some("invalid relay address".into())),
        };
        let check = check.clone();
        async move {
            let holds_listing = client
                .fetch_events_from([relay.as_str()], check, CHECK_TIMEOUT)
                .await
                .map(|events| !events.is_empty())
                .unwrap_or(false);
            RelayCheck {
                url: relay.clone(),
                accepted,
                holds_listing,
                error,
            }
        }
    });
    futures_util::future::join_all(checks).await
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// Sign and publish the listing for what is on sale now, and check each relay.
pub(crate) async fn publish(ctx: &Relays<'_>, admin: &Admin) -> Result<Listing> {
    let keys = fips_keys(ctx.data_dir).await?;
    let npub = keys.public_key().to_bech32()?;
    let selling = crate::routstr_seller::selling(admin).await?;
    let info = admin.info().await.unwrap_or(Value::Null);
    let mints: Vec<String> = info
        .get("mints")
        .and_then(Value::as_array)
        .map(|m| {
            m.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let event = listing_builder(
        &npub,
        &selling,
        &mints,
        info.get("version").and_then(Value::as_str),
    )?
    .sign_with_keys(&keys)?;

    let (client, relays) = connect(ctx, keys).await?;
    let checks = send_and_check(&client, &relays, &event, Filter::new().id(event.id)).await;
    client.disconnect().await;

    let listing = Listing {
        enabled: true,
        event_id: Some(event.id.to_hex()),
        npub: Some(npub.clone()),
        endpoint: Some(endpoint(&npub)),
        checked_at: Some(now()),
        relays: checks,
    };
    save(ctx.data_dir, &listing).await?;
    anyhow::ensure!(
        listing.relays.iter().any(|r| r.holds_listing),
        "No relay accepted the listing; check this node's internet or Tor connection"
    );
    Ok(listing)
}

/// Ask relays to delete the listing, then report which still hold one.
pub(crate) async fn withdraw(ctx: &Relays<'_>) -> Result<Listing> {
    let previous = load(ctx.data_dir).await;
    let keys = fips_keys(ctx.data_dir).await?;
    let author = keys.public_key();
    let mut request = EventDeletionRequest::new()
        .coordinate(Coordinate::new(Kind::Custom(KIND), author).identifier(D_TAG))
        .reason("No longer selling over the mesh");
    if let Some(id) = previous
        .event_id
        .as_deref()
        .and_then(|id| EventId::from_hex(id).ok())
    {
        request = request.id(id);
    }
    let event = EventBuilder::delete(request).sign_with_keys(&keys)?;

    let (client, relays) = connect(ctx, keys).await?;
    let still_listed = Filter::new()
        .kind(Kind::Custom(KIND))
        .author(author)
        .identifier(D_TAG);
    let checks = send_and_check(&client, &relays, &event, still_listed).await;
    client.disconnect().await;

    let listing = Listing {
        enabled: false,
        event_id: None,
        npub: previous.npub,
        endpoint: None,
        checked_at: Some(now()),
        relays: checks,
    };
    save(ctx.data_dir, &listing).await?;
    Ok(listing)
}

/// After a change to what is on sale, re-publish if the operator turned
/// the listing on. Failure leaves the old listing up and is only logged.
pub(crate) async fn refresh(ctx: &Relays<'_>, admin: &Admin) {
    if !load(ctx.data_dir).await.enabled {
        return;
    }
    if let Err(e) = publish(ctx, admin).await {
        tracing::warn!("Routstr Nostr listing not refreshed: {e:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routstr_seller::{Offer, Server};

    fn offer(id: &str, enabled: bool) -> Offer {
        Offer {
            model_id: id.into(),
            name: format!("{id} name"),
            context_length: 4096,
            max_completion_tokens: 512,
            prompt_usd_per_million: 0.5,
            completion_usd_per_million: 1.0,
            enabled,
            quote_sats: enabled.then_some(4),
        }
    }

    fn selling(offers: Vec<Offer>) -> Selling {
        Selling {
            servers: vec![Server {
                id: "custom-2".into(),
                url: "http://192.168.88.198:8080/v1".into(),
                local: false,
                has_key: true,
                offers,
            }],
            sats_per_usd: Some(1250.0),
        }
    }

    fn npub(keys: &Keys) -> String {
        keys.public_key().to_bech32().unwrap()
    }

    fn tag_values(event: &Event, name: &str) -> Vec<String> {
        event
            .tags
            .iter()
            .filter(|t| t.kind() == TagKind::custom(name) || t.as_slice()[0] == name)
            .filter_map(|t| t.content().map(str::to_string))
            .collect()
    }

    #[test]
    fn listing_names_the_signers_own_fips_endpoint() {
        let keys = Keys::generate();
        let npub = npub(&keys);
        let event = listing_builder(
            &npub,
            &selling(vec![offer("qwen2.5-0.5b-instruct", true)]),
            &["https://mint.minibits.cash/Bitcoin".into()],
            Some("0.5.0+g8ce9ef6"),
        )
        .unwrap()
        .sign_with_keys(&keys)
        .unwrap();
        assert_eq!(event.kind, Kind::Custom(38421));
        assert!(event.verify().is_ok());
        assert_eq!(tag_values(&event, "d"), vec![D_TAG]);
        assert_eq!(
            tag_values(&event, "u"),
            vec![format!("http://{npub}.fips:5679/routstr")]
        );
        assert!(tag_values(&event, "u")[0].contains(&event.pubkey.to_bech32().unwrap()));
        assert_eq!(
            tag_values(&event, "mint"),
            vec!["https://mint.minibits.cash/Bitcoin"]
        );
        assert_eq!(tag_values(&event, "version"), vec!["0.5.0+g8ce9ef6"]);
        assert_eq!(tag_values(&event, "t"), vec!["fips", "archipelago"]);
    }

    #[test]
    fn listing_lists_only_models_on_sale_with_prices() {
        let keys = Keys::generate();
        let event = listing_builder(
            &npub(&keys),
            &selling(vec![offer("test-org/qwen-lan", true), offer("off", false)]),
            &[],
            None,
        )
        .unwrap()
        .sign_with_keys(&keys)
        .unwrap();
        let content: Value = serde_json::from_str(&event.content).unwrap();
        assert_eq!(content["transport"], "fips");
        let models = content["models"].as_array().unwrap();
        assert_eq!(models.len(), 1);
        // Buyers see the id Routstr exposes, without the org prefix.
        assert_eq!(models[0]["id"], "qwen-lan");
        assert_eq!(models[0]["usd_per_million_tokens"]["completion"], 1.0);
        assert_eq!(models[0]["sats_up_front"], 4);
        assert!(tag_values(&event, "version").is_empty());
    }

    #[test]
    fn nothing_on_sale_is_not_announced() {
        let keys = Keys::generate();
        let err = listing_builder(&npub(&keys), &selling(vec![offer("off", false)]), &[], None)
            .err()
            .unwrap();
        assert!(err.to_string().contains("Nothing is for sale"));
    }

    #[test]
    fn relays_put_routstrs_first_and_drop_repeats_and_plain_ws() {
        let out = relays(
            &[
                "wss://relay.damus.io/".into(),
                "ws://insecure.example".into(),
            ],
            vec!["wss://relay.primal.net".into(), "wss://nos.lol".into()],
        );
        assert_eq!(
            out,
            vec![
                "wss://relay.nostr.band",
                "wss://relay.damus.io",
                "wss://relay.routstr.com",
                "wss://nos.lol",
                "wss://relay.primal.net",
            ]
        );
    }

    #[tokio::test]
    async fn listing_state_round_trips_and_defaults_off() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()).await, Listing::default());
        let listing = Listing {
            enabled: true,
            event_id: Some("ab".repeat(32)),
            npub: Some("npub1x".into()),
            endpoint: Some(endpoint("npub1x")),
            checked_at: Some(1),
            relays: vec![RelayCheck {
                url: "wss://nos.lol".into(),
                accepted: true,
                holds_listing: true,
                error: None,
            }],
        };
        save(dir.path(), &listing).await.unwrap();
        assert_eq!(load(dir.path()).await, listing);
    }
}
