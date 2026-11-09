//! Logging in to the dashboard with a linked signer.
//!
//! Linked identities can be enrolled for login (`auth.signer.enrol.start`
//! and `.finish`), up to [`MAX_LOGIN_SIGNERS`] of them, say a signer at home
//! and one on a phone. There is still one owner: any enrolled signer logs
//! them in. A login sends every enrolled signer whose identity is still
//! linked the same kind 22242 event to sign, carrying a random challenge, the
//! node origin the browser used and a 4-digit code the page shows, so the
//! owner can tell their own request from someone else's before pressing. The
//! password always works as well; enrolment never replaces it.
//!
//! The first valid approval logs in, if its signer is still enrolled and
//! linked to the same key both when it arrives and when the current login
//! is committed (removal invalidates an unconsumed approval), and the requests
//! still out are dropped:
//! a later approval is ignored and makes no second session. A denial,
//! timeout or offline signer does not fail the login while another is still
//! being asked. When all have failed, the login reports the most informative
//! failure: denied, then refused (a reply that did not check out), then
//! timed out, then offline, then failed ([`most_informative`]). Nothing
//! before login says how many signers there are or which answered.
//!
//! Without 2FA the signer's approval alone logs in. With 2FA it stands in
//! for the TOTP code: the owner gives the password first (`auth.login`
//! leaves a pending session), and the approval upgrades that session.
//!
//! An attempt is single use and belongs to whoever started it: a binding
//! token (an HttpOnly cookie for a login without 2FA, the session or pending
//! session token otherwise) that `finish` must present. The signer has
//! about a minute to answer (the NIP-46 request timeout); [`ATTEMPT_TTL`]
//! bounds the attempt as a whole, including the wait for `finish`. While an
//! attempt (login or enrolment) waits on a signer, a second start for that
//! signer is refused rather than replacing it, so nobody can keep cancelling
//! the owner's request, and the device never shows both kinds at once. A
//! login holds the slots of every signer it asked until it fails, is
//! finished or expires, even after one of them has said no, and a new login
//! is refused if any of its signers is busy. An enrolment needs only its own
//! signer's slot.
//! Logins also have a node-wide budget with backoff after failures; one
//! start counts once however many signers it asks. On a
//! node without 2FA anyone who can reach the login page can trip it, and by
//! retrying keep signer login paused; the password always works, a password
//! login clears the pause, and the owner can see who tripped it
//! ([`LoginAttempts::status`]).

use anyhow::{Context, Result};
use futures_util::stream::{FuturesUnordered, StreamExt};
use nostr_sdk::{Event, Kind, PublicKey, Tag, Timestamp, UnsignedEvent};
use rand::rngs::OsRng;
use rand::Rng;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

use crate::auth::{AuthManager, LoginSigner, LOGIN_SIGNERS_FULL, MAX_LOGIN_SIGNERS};
use crate::identity_manager::IdentityManager;
use crate::remote_signer::{RemoteSignerError, FINISH_WAIT};

/// NIP-42-style authentication event, as upstream's login research proposes.
pub const LOGIN_KIND: u16 = 22242;
/// How long an attempt lasts in all: the signer's answer (which the NIP-46
/// request timeout limits to about a minute) and then the wait for `finish`.
pub const ATTEMPT_TTL: Duration = Duration::from_secs(120);
/// How far a login event's `created_at` may be from the node's clock.
pub const MAX_CLOCK_SKEW_SECS: u64 = 60;
/// Prefix of the cookie binding a login attempt to its browser; the cookie
/// is named per attempt (see [`binding_cookie_name`]).
pub const BINDING_COOKIE: &str = "signer_login";
/// An enrolment challenge answered faster than this was probably signed
/// without anyone pressing a button.
pub const QUICK_APPROVAL: Duration = Duration::from_secs(1);
/// Node-wide: at most this many login starts per [`START_WINDOW`].
pub const START_BUDGET: usize = 3;
pub const START_WINDOW: Duration = Duration::from_secs(10 * 60);
/// Pause before the next login start after one, two and three or more
/// failed, denied or expired logins in a row.
pub const BACKOFF: [Duration; 3] = [
    Duration::from_secs(30),
    Duration::from_secs(2 * 60),
    Duration::from_secs(10 * 60),
];

/// How many recent login starts [`LoginAttempts::status`] reports.
pub const RECENT_STARTS: usize = 20;

// Texts an unauthenticated caller can see. Fixed: nothing from the signer,
// its relays or the enrolled identity.
pub(crate) const NOT_ENABLED: &str = "linked signer login is not enabled on this node";
pub(crate) const ALREADY_WAITING: &str = "linked signer login is busy: another login is waiting for approval. If your signer is asking right now, that request did not come from this page: deny it";
pub(crate) const PAUSED: &str = "linked signer login is paused after recent attempts; log in with the password or try again in a few minutes";
pub(crate) const EXPIRED: &str = "linked signer did not approve the login in time";
pub(crate) const GONE: &str = "Invalid signer login attempt: it is unknown, used or expired";
pub(crate) const OTHER_BROWSER: &str =
    "Invalid signer login attempt: it was started in another browser";
pub(crate) const PUBLIC_OFFLINE: &str = "linked signer is offline";
pub(crate) const PUBLIC_DENIED: &str = "linked signer denied the login";
pub(crate) const PUBLIC_TIMEOUT: &str = "linked signer did not answer in time";
pub(crate) const PUBLIC_REFUSED: &str =
    "linked signer login was refused: the signed reply did not check out";
pub(crate) const PUBLIC_FAILED: &str = "linked signer login failed";
// Texts for the owner enrolling a signer, who is logged in.
pub(crate) const ENROL_BUSY_LOGIN: &str = "linked signer is busy: a login is waiting for approval on it. If you did not start one, deny it on the signer, then try again";
pub(crate) const ENROL_BUSY: &str =
    "linked signer is already waiting to approve an enrolment; approve or deny it on the signer first";
pub(crate) const ENROL_EXPIRED: &str = "linked signer did not approve the enrolment in time";

/// The cookie name for a login attempt's binding token, or `None` if
/// `attempt_id` is not an id this module issues (so it is safe in a header).
pub fn binding_cookie_name(attempt_id: &str) -> Option<String> {
    let well_formed = attempt_id.len() == 32 && attempt_id.bytes().all(|b| b.is_ascii_hexdigit());
    well_formed.then(|| format!("{BINDING_COOKIE}_{}", &attempt_id[..8]))
}

/// Hex of `len` random bytes, drawn through the KEY-05 entropy guard.
fn random_hex(len: usize) -> Result<String> {
    let mut bytes = vec![0u8; len];
    crate::entropy::draw_key_bytes(&mut OsRng, &mut bytes)
        .map_err(|e| anyhow::anyhow!("refusing a login challenge from degenerate entropy: {e}"))?;
    Ok(hex::encode(bytes))
}

/// What one login (or enrolment) asks the signer to sign.
#[derive(Debug, Clone)]
pub struct LoginChallenge {
    /// 32 random bytes, hex.
    pub challenge: String,
    /// The node origin the browser used.
    pub relay: String,
    /// Four digits the login page shows and the signer should too.
    pub code: String,
    pub content: String,
}

impl LoginChallenge {
    pub fn new(relay: &str, node_name: &str) -> Result<Self> {
        // Unguarded: four digits for a person to compare, not key material.
        let code = format!("{:04}", OsRng.gen_range(0..10_000u16));
        Ok(Self {
            challenge: random_hex(32)?,
            relay: relay.to_string(),
            code,
            content: format!("Log in to {node_name}"),
        })
    }

    pub fn tags(&self) -> Vec<Tag> {
        vec![
            Tag::parse(["challenge", self.challenge.as_str()]).expect("two-element tag"),
            Tag::parse(["relay", self.relay.as_str()]).expect("two-element tag"),
            Tag::parse(["code", self.code.as_str()]).expect("two-element tag"),
        ]
    }

    /// The event for `pubkey` to sign, timestamped now.
    pub fn unsigned(&self, pubkey: PublicKey) -> UnsignedEvent {
        UnsignedEvent::new(
            pubkey,
            Timestamp::now(),
            Kind::from(LOGIN_KIND),
            self.tags(),
            self.content.clone(),
        )
    }
}

/// The value of the one tag named `name`; `None` if it is missing or
/// repeated.
fn single_tag<'a>(event: &'a Event, name: &str) -> Option<&'a str> {
    let mut values = event
        .tags
        .iter()
        .map(|t| t.as_slice())
        .filter(|t| t.first().map(String::as_str) == Some(name));
    let value = values.next()?.get(1)?;
    match values.next() {
        Some(_) => None,
        None => Some(value.as_str()),
    }
}

/// Check a signed login event: kind 22242, signed by `expected` with a valid
/// signature, carrying this attempt's challenge, relay and code, and dated
/// within [`MAX_CLOCK_SKEW_SECS`] of `now`.
pub fn verify_login_event(
    event: &Event,
    expected: &PublicKey,
    challenge: &LoginChallenge,
    now: Timestamp,
) -> Result<()> {
    if event.kind != Kind::from(LOGIN_KIND) {
        anyhow::bail!("Invalid signer login: the event is not a login event");
    }
    if event.pubkey != *expected {
        anyhow::bail!("Invalid signer login: signed by a key that is not enrolled");
    }
    if event.verify().is_err() {
        anyhow::bail!("Invalid signer login: the signature does not verify");
    }
    if single_tag(event, "challenge") != Some(challenge.challenge.as_str()) {
        anyhow::bail!("Invalid signer login: the challenge does not match");
    }
    if single_tag(event, "relay") != Some(challenge.relay.as_str()) {
        anyhow::bail!("Invalid signer login: the node origin does not match");
    }
    if single_tag(event, "code") != Some(challenge.code.as_str()) {
        anyhow::bail!("Invalid signer login: the code does not match");
    }
    let skew = event.created_at.as_secs().abs_diff(now.as_secs());
    if skew > MAX_CLOCK_SKEW_SECS {
        anyhow::bail!("Invalid signer login: the event's time is more than a minute off");
    }
    Ok(())
}

/// What an attempt is for. Both kinds share the per-signer slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Login,
    Enrol,
}

/// What the starter must present to `finish`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bound {
    /// A token minted here, kept in an HttpOnly cookie.
    Cookie,
    /// The caller's session or pending 2FA session token.
    Session,
}

/// An approved attempt: who signed, and how long the signer took.
#[derive(Debug, Clone)]
pub struct Approval {
    pub signer: LoginSigner,
    pub approval: Duration,
    pub(crate) enrolment: Option<EnrollmentAuthorization>,
}

/// Proof of the local account state which authorized an enrolment request.
/// This stays in memory and is checked again before the account is changed.
#[derive(Debug, Clone)]
pub(crate) struct EnrollmentAuthorization {
    auth_state: [u8; 32],
    generation: u64,
}

/// Where an attempt has got to.
#[derive(Debug, Clone)]
enum AttemptState {
    Waiting,
    Approved(Box<Approval>),
    Failed(String),
}

fn settled(state: &AttemptState) -> bool {
    !matches!(state, AttemptState::Waiting)
}

struct Attempt {
    purpose: Purpose,
    enrolment_identity: Option<String>,
    /// The keys (hex) of the signers asked, whose slots it holds.
    signers: Vec<String>,
    bound: Bound,
    binding: [u8; 32],
    expires: Instant,
    state: tokio::sync::watch::Receiver<AttemptState>,
}

/// A started attempt: the id for `finish`, and the binding token to put in
/// the starter's cookie when it is [`Bound::Cookie`].
#[derive(Debug)]
pub struct Started {
    pub attempt_id: String,
    pub binding: Option<String>,
}

/// A finished, approved attempt. `bound` says whether a login was tied to a
/// pending 2FA session, which the caller then upgrades.
#[derive(Debug)]
pub struct Finished {
    pub approval: Approval,
    pub bound: Bound,
}

fn hash_binding(binding: &str) -> [u8; 32] {
    Sha256::digest(binding.as_bytes()).into()
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The node-wide login start budget: [`START_BUDGET`] per [`START_WINDOW`],
/// and a growing pause after each failed login in a row. A successful login
/// clears both.
struct Budget {
    limited: bool,
    starts: VecDeque<Instant>,
    failures: usize,
    paused_until: Option<Instant>,
}

impl Budget {
    fn new(limited: bool) -> Self {
        Self {
            limited,
            starts: VecDeque::new(),
            failures: 0,
            paused_until: None,
        }
    }

    fn allows(&mut self, now: Instant) -> bool {
        if !self.limited {
            return true;
        }
        while self
            .starts
            .front()
            .is_some_and(|at| now.duration_since(*at) >= START_WINDOW)
        {
            self.starts.pop_front();
        }
        self.paused_until.is_none_or(|until| now >= until) && self.starts.len() < START_BUDGET
    }

    fn started(&mut self, now: Instant) {
        self.starts.push_back(now);
    }

    fn failed(&mut self, now: Instant) {
        self.failures += 1;
        let pause = BACKOFF[(self.failures - 1).min(BACKOFF.len() - 1)];
        self.paused_until = Some(now + pause);
    }

    fn succeeded(&mut self) {
        self.starts.clear();
        self.failures = 0;
        self.paused_until = None;
    }

    /// When the next login start will be allowed, if not now.
    fn paused_until(&self, now: Instant) -> Option<Instant> {
        if !self.limited {
            return None;
        }
        let backoff = self.paused_until.filter(|until| *until > now);
        let window = (self.starts.len() >= START_BUDGET)
            .then(|| self.starts.front().map(|at| *at + START_WINDOW))
            .flatten()
            .filter(|until| *until > now);
        backoff.max(window)
    }
}

/// A login start and what became of it, for the owner.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RecentStart {
    /// Unix seconds.
    pub at: i64,
    pub ip: Option<IpAddr>,
    /// `pending`, `approved`, `denied`, `expired`, `offline`, `refused`,
    /// `failed`, `refused-busy` or `refused-budget`.
    pub outcome: &'static str,
    /// The identity whose signer approved, once `approved`.
    pub identity_id: Option<String>,
    #[serde(skip)]
    attempt_id: Option<String>,
}

/// The owner's view of signer login: when it is paused until (Unix
/// seconds), and the recent starts.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SignerLoginStatus {
    pub paused_until: Option<i64>,
    pub recent: Vec<RecentStart>,
}

/// What a failed login's public text says happened.
fn failure_outcome(message: &str) -> &'static str {
    match message {
        PUBLIC_DENIED => "denied",
        PUBLIC_OFFLINE => "offline",
        EXPIRED | PUBLIC_TIMEOUT => "expired",
        PUBLIC_REFUSED => "refused",
        _ => "failed",
    }
}

/// The failure a login reports when every signer it asked has failed: a
/// denial (the owner's own answer), then a reply that did not check out,
/// then a timeout, then an offline signer, then anything else.
fn most_informative(failures: &[&'static str]) -> &'static str {
    [
        PUBLIC_DENIED,
        PUBLIC_REFUSED,
        PUBLIC_TIMEOUT,
        PUBLIC_OFFLINE,
    ]
    .into_iter()
    .find(|text| failures.contains(text))
    .unwrap_or(PUBLIC_FAILED)
}

/// Login and enrolment attempts waiting on a signer or on `finish`.
/// One per node: `RpcHandler` holds it.
pub struct LoginAttempts {
    pending: Mutex<HashMap<String, Attempt>>,
    budget: Mutex<Budget>,
    recent: Mutex<VecDeque<RecentStart>>,
    enrolment_generations: Mutex<HashMap<String, u64>>,
}

impl Default for LoginAttempts {
    fn default() -> Self {
        Self::with_budget(true)
    }
}

impl LoginAttempts {
    fn with_budget(limited: bool) -> Self {
        Self {
            pending: Mutex::default(),
            budget: Mutex::new(Budget::new(limited)),
            recent: Mutex::default(),
            enrolment_generations: Mutex::default(),
        }
    }

    /// Attempts with no login budget, for tests of everything else.
    #[cfg(test)]
    pub fn unbudgeted() -> Self {
        Self::with_budget(false)
    }

    fn record(&self, ip: Option<IpAddr>, outcome: &'static str, attempt_id: Option<String>) {
        let mut recent = lock(&self.recent);
        if recent.len() >= RECENT_STARTS {
            recent.pop_front();
        }
        recent.push_back(RecentStart {
            at: chrono::Utc::now().timestamp(),
            ip,
            outcome,
            identity_id: None,
            attempt_id,
        });
    }

    fn settle_record(&self, attempt_id: &str, outcome: &'static str, identity_id: Option<String>) {
        let mut recent = lock(&self.recent);
        if let Some(entry) = recent
            .iter_mut()
            .find(|r| r.attempt_id.as_deref() == Some(attempt_id))
        {
            entry.outcome = outcome;
            entry.identity_id = identity_id;
        }
    }

    fn enrolment_generation(&self, identity: &str) -> u64 {
        lock(&self.enrolment_generations)
            .get(identity)
            .copied()
            .unwrap_or(0)
    }

    /// Removal also cancels a not-yet-saved enrolment. A proof already removed
    /// by `finish` still fails its generation check before account mutation.
    pub(crate) fn cancel_enrolment(&self, identity: &str) {
        let mut generations = lock(&self.enrolment_generations);
        let generation = generations.entry(identity.to_owned()).or_default();
        *generation = generation.wrapping_add(1);
        drop(generations);
        lock(&self.pending)
            .retain(|_, attempt| attempt.enrolment_identity.as_deref() != Some(identity));
    }

    /// A password login succeeded: the owner is here, so clear the login
    /// budget and backoff that others may have tripped.
    pub fn password_login(&self) {
        lock(&self.budget).succeeded();
    }

    /// When signer login is paused until, and the last [`RECENT_STARTS`]
    /// login starts with their outcomes, newest last.
    pub fn status(&self) -> SignerLoginStatus {
        let now = Instant::now();
        let paused_until = lock(&self.budget).paused_until(now).map(|until| {
            chrono::Utc::now().timestamp() + until.duration_since(now).as_secs_f64().ceil() as i64
        });
        SignerLoginStatus {
            paused_until,
            recent: lock(&self.recent).iter().cloned().collect(),
        }
    }

    /// [`Self::start_from`] with no client address.
    pub fn start<F>(
        self: &Arc<Self>,
        purpose: Purpose,
        signer: &str,
        session: Option<&str>,
        work: F,
    ) -> Result<Started>
    where
        F: Future<Output = Result<Approval>> + Send + 'static,
    {
        self.start_from(purpose, &[signer], session, None, work)
    }

    /// Start an attempt asking `signers` (their keys, hex) that runs `work`,
    /// the signing and verification, for at most [`ATTEMPT_TTL`]. `session`
    /// is the token to bind to; with none, a cookie token is minted. Refused
    /// while another attempt holding any of the signers is unexpired and has
    /// not failed, and, for a login, when the node-wide budget is spent. A
    /// login start from `ip` is recorded for [`Self::status`], refused or
    /// not.
    pub fn start_from<F>(
        self: &Arc<Self>,
        purpose: Purpose,
        signers: &[&str],
        session: Option<&str>,
        ip: Option<IpAddr>,
        work: F,
    ) -> Result<Started>
    where
        F: Future<Output = Result<Approval>> + Send + 'static,
    {
        let mut pending = lock(&self.pending);
        let now = Instant::now();
        pending.retain(|_, a| a.expires > now);
        let busy = pending
            .values()
            .find(|a| {
                a.signers.iter().any(|s| signers.contains(&s.as_str()))
                    && !matches!(*a.state.borrow(), AttemptState::Failed(_))
            })
            .map(|a| a.purpose);
        match (purpose, busy) {
            (_, None) => {}
            (Purpose::Login, Some(_)) => {
                self.record(ip, "refused-busy", None);
                anyhow::bail!(ALREADY_WAITING);
            }
            (Purpose::Enrol, Some(Purpose::Login)) => anyhow::bail!(ENROL_BUSY_LOGIN),
            (Purpose::Enrol, Some(Purpose::Enrol)) => anyhow::bail!(ENROL_BUSY),
        }
        if purpose == Purpose::Login {
            let mut budget = lock(&self.budget);
            if !budget.allows(now) {
                drop(budget);
                self.record(ip, "refused-budget", None);
                anyhow::bail!(PAUSED);
            }
            budget.started(now);
        }
        let attempt_id = random_hex(16)?;
        let (bound, binding, cookie) = match session {
            Some(token) => (Bound::Session, hash_binding(token), None),
            None => {
                let token = random_hex(32)?;
                (Bound::Cookie, hash_binding(&token), Some(token))
            }
        };
        if purpose == Purpose::Login {
            self.record(ip, "pending", Some(attempt_id.clone()));
        }
        let expires = now + ATTEMPT_TTL;
        let (state_tx, state_rx) = tokio::sync::watch::channel(AttemptState::Waiting);
        let attempts = Arc::clone(self);
        let task_id = attempt_id.clone();
        tokio::spawn(async move {
            let state = match tokio::time::timeout_at(expires, work).await {
                Ok(Ok(approval)) => AttemptState::Approved(Box::new(approval)),
                Ok(Err(e)) => AttemptState::Failed(e.to_string()),
                Err(_) => AttemptState::Failed(
                    match purpose {
                        Purpose::Login => EXPIRED,
                        Purpose::Enrol => ENROL_EXPIRED,
                    }
                    .to_string(),
                ),
            };
            if purpose == Purpose::Login {
                match &state {
                    AttemptState::Approved(approval) => attempts.settle_record(
                        &task_id,
                        "approved",
                        Some(approval.signer.identity_id.clone()),
                    ),
                    AttemptState::Failed(message) => {
                        lock(&attempts.budget).failed(Instant::now());
                        attempts.settle_record(&task_id, failure_outcome(message), None);
                    }
                    AttemptState::Waiting => {}
                }
            }
            let _ = state_tx.send(state);
            tokio::time::sleep_until(expires).await;
            lock(&attempts.pending).remove(&task_id);
        });
        pending.insert(
            attempt_id.clone(),
            Attempt {
                purpose,
                enrolment_identity: None,
                signers: signers.iter().map(|s| s.to_string()).collect(),
                bound,
                binding,
                expires,
                state: state_rx,
            },
        );
        Ok(Started {
            attempt_id,
            binding: cookie,
        })
    }

    /// Wait up to [`FINISH_WAIT`] for the attempt to settle: `Ok(None)`
    /// while the signer has not answered, the approval once it has, and an
    /// error if it failed or expired. The attempt must be for `purpose`, and
    /// the caller must present its binding: `cookie` for one bound to a
    /// cookie, `session` for one bound to a session. A settled attempt is
    /// used up by the first `finish` that sees it; a refused `finish` leaves
    /// it alone.
    pub async fn finish(
        &self,
        attempt_id: &str,
        purpose: Purpose,
        cookie: Option<&str>,
        session: Option<&str>,
    ) -> Result<Option<Finished>> {
        let (mut state, expires, bound) = {
            let mut pending = lock(&self.pending);
            let attempt = pending
                .get(attempt_id)
                .filter(|a| a.purpose == purpose)
                .ok_or_else(|| anyhow::anyhow!(GONE))?;
            if attempt.expires <= Instant::now() {
                pending.remove(attempt_id);
                anyhow::bail!(GONE);
            }
            let presented = match attempt.bound {
                Bound::Cookie => cookie,
                Bound::Session => session,
            };
            if presented.map(hash_binding) != Some(attempt.binding) {
                anyhow::bail!(OTHER_BROWSER);
            }
            (attempt.state.clone(), attempt.expires, attempt.bound)
        };
        let until = expires.min(Instant::now() + FINISH_WAIT);
        let outcome = match tokio::time::timeout_at(until, state.wait_for(settled)).await {
            Ok(Ok(outcome)) => outcome.clone(),
            Err(_) if Instant::now() < expires => return Ok(None),
            // Expired, or the attempt's task ended without an outcome.
            _ => {
                lock(&self.pending).remove(attempt_id);
                anyhow::bail!(GONE);
            }
        };
        // Single use: only the `finish` that removes the attempt reports it.
        if lock(&self.pending).remove(attempt_id).is_none() {
            anyhow::bail!(GONE);
        }
        match outcome {
            AttemptState::Approved(approval) => {
                if purpose == Purpose::Login {
                    lock(&self.budget).succeeded();
                }
                Ok(Some(Finished {
                    approval: *approval,
                    bound,
                }))
            }
            AttemptState::Failed(message) => Err(anyhow::anyhow!(message)),
            AttemptState::Waiting => Err(anyhow::anyhow!(GONE)),
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        lock(&self.pending).len()
    }
}

/// The fixed text an unauthenticated caller sees for a failed login. The
/// detail (relays, the signer's own words) is logged for the owner instead.
fn public_login_error(error: &anyhow::Error) -> &'static str {
    match error.downcast_ref::<RemoteSignerError>() {
        Some(RemoteSignerError::Offline(_)) => PUBLIC_OFFLINE,
        Some(RemoteSignerError::Denied | RemoteSignerError::Unauthorised) => PUBLIC_DENIED,
        Some(RemoteSignerError::Timeout) => PUBLIC_TIMEOUT,
        Some(RemoteSignerError::BadResponse(_)) => PUBLIC_REFUSED,
        Some(_) | None => PUBLIC_FAILED,
    }
}

/// Whether the login page should offer the signer before the password:
/// a signer is enrolled and the node has no 2FA. On a 2FA node the signer is
/// offered at the TOTP step instead, after the password.
pub async fn available(auth: &AuthManager) -> Result<bool> {
    Ok(!auth.login_signers().await?.is_empty() && !auth.is_totp_enabled().await?)
}

/// Whether `signer` is still enrolled for login and its identity still
/// linked to the enrolled key.
pub(crate) async fn still_enrolled(
    auth: &AuthManager,
    manager: &IdentityManager,
    signer: &LoginSigner,
) -> bool {
    let enrolled = auth
        .login_signers()
        .await
        .is_ok_and(|all| all.contains(signer));
    enrolled
        && manager
            .linked_signer(&signer.identity_id)
            .await
            .ok()
            .flatten()
            .is_some_and(|linked| linked.user_pubkey == signer.pubkey)
}

/// Ask one enrolled signer to sign a login. Fails with the fixed public
/// text; the detail is logged for the owner.
async fn ask_signer(
    auth: AuthManager,
    manager: Arc<IdentityManager>,
    enrolled: LoginSigner,
    pubkey: PublicKey,
    challenge: Arc<LoginChallenge>,
) -> Result<Approval, &'static str> {
    let asked = Instant::now();
    let event = match manager
        .sign_linked_event(&enrolled.identity_id, challenge.unsigned(pubkey))
        .await
    {
        Ok(event) => event,
        Err(e) => {
            tracing::warn!(identity = %enrolled.identity_id, "[login] signer login failed: {e:#}");
            return Err(public_login_error(&e));
        }
    };
    let approval = asked.elapsed();
    // Checked when the reply arrives, not when the browser next polls.
    if let Err(e) = verify_login_event(&event, &pubkey, &challenge, Timestamp::now()) {
        tracing::warn!(identity = %enrolled.identity_id, "[login] signer login reply refused: {e:#}");
        return Err(PUBLIC_REFUSED);
    }
    // The signer may have been removed, or its identity re-linked or
    // deleted, during the press: then its approval does not count.
    if !still_enrolled(&auth, &manager, &enrolled).await {
        tracing::warn!(
            identity = %enrolled.identity_id,
            "[login] signer login reply refused: the signer is no longer enrolled or linked"
        );
        return Err(PUBLIC_REFUSED);
    }
    Ok(Approval {
        signer: enrolled,
        approval,
        enrolment: None,
    })
}

/// Start a login through every enrolled signer whose identity is still
/// linked to the enrolled key; the first to approve logs in. On a 2FA node
/// `pending_session` must be the caller's valid pending 2FA session, which
/// the login is bound to; otherwise it is ignored and the login is bound to
/// a fresh cookie. Returns the attempt and the code for the page. The caller
/// may be unauthenticated, so every refusal is a fixed text that names
/// nothing, not even how many signers there are.
pub async fn start(
    attempts: &Arc<LoginAttempts>,
    auth: &AuthManager,
    manager: Arc<IdentityManager>,
    relay: &str,
    node_name: &str,
    pending_session: Option<&str>,
    ip: Option<IpAddr>,
) -> Result<(Started, String)> {
    let enrolled = auth.login_signers().await?;
    if enrolled.is_empty() {
        anyhow::bail!(NOT_ENABLED);
    }
    let session = if auth.is_totp_enabled().await? {
        // The same answer as no enrolment: before the password, nobody
        // learns whether 2FA is on.
        Some(pending_session.ok_or_else(|| anyhow::anyhow!(NOT_ENABLED))?)
    } else {
        None
    };
    // Each identity must still be linked to its enrolled key.
    let mut asked = Vec::new();
    for signer in enrolled {
        let still_linked = manager
            .linked_signer(&signer.identity_id)
            .await
            .ok()
            .flatten()
            .is_some_and(|linked| linked.user_pubkey == signer.pubkey);
        let pubkey = PublicKey::from_hex(&signer.pubkey).ok();
        match pubkey {
            Some(pubkey) if still_linked => asked.push((signer, pubkey)),
            _ => tracing::warn!(
                identity = %signer.identity_id,
                "[login] not asking a login signer: the enrolled identity is no longer linked"
            ),
        }
    }
    if asked.is_empty() {
        tracing::warn!("[login] signer login refused: no enrolled identity is still linked");
        anyhow::bail!(NOT_ENABLED);
    }
    let challenge = Arc::new(LoginChallenge::new(relay, node_name)?);
    let code = challenge.code.clone();
    let keys: Vec<String> = asked
        .iter()
        .map(|(signer, _)| signer.pubkey.clone())
        .collect();
    let slots: Vec<&str> = keys.iter().map(String::as_str).collect();
    let mut asks: FuturesUnordered<_> = asked
        .into_iter()
        .map(|(signer, pubkey)| {
            ask_signer(
                auth.clone(),
                Arc::clone(&manager),
                signer,
                pubkey,
                Arc::clone(&challenge),
            )
        })
        .collect();
    let started = attempts.start_from(Purpose::Login, &slots, session, ip, async move {
        let mut failures = Vec::new();
        while let Some(answer) = asks.next().await {
            match answer {
                // Returning drops the requests still out.
                Ok(approval) => return Ok(approval),
                Err(text) => failures.push(text),
            }
        }
        anyhow::bail!(most_informative(&failures))
    })?;
    Ok((started, code))
}

/// Poll a login. `cookie` is the attempt's binding cookie, `session` the
/// caller's session cookie (a pending 2FA session for a 2FA login).
pub async fn finish(
    attempts: &LoginAttempts,
    attempt_id: &str,
    cookie: Option<&str>,
    session: Option<&str>,
) -> Result<Option<Finished>> {
    attempts
        .finish(attempt_id, Purpose::Login, cookie, session)
        .await
}

/// Start enrolling a linked identity for login: check the password again,
/// then have its signer sign a login challenge, bound to the owner's
/// session. Returns the attempt id and the code for the dashboard to show.
/// Remote approval has no account side effect. The current authenticated
/// caller must explicitly finish and commit it under the credential transition.
#[allow(clippy::too_many_arguments)]
pub async fn enrol_start(
    attempts: &Arc<LoginAttempts>,
    auth: &AuthManager,
    manager: Arc<IdentityManager>,
    identity_id: &str,
    password: &str,
    session: &str,
    relay: &str,
    node_name: &str,
) -> Result<(String, String)> {
    if !auth.verify_password(password).await? {
        anyhow::bail!("Password Incorrect");
    }
    let enrolled = auth.login_signers().await?;
    if enrolled.iter().any(|s| s.identity_id == identity_id) {
        anyhow::bail!("Already exists: this identity is already enrolled for login");
    }
    // Checked again when saving; refused here before the signer is asked.
    if enrolled.len() >= MAX_LOGIN_SIGNERS {
        anyhow::bail!(LOGIN_SIGNERS_FULL);
    }
    let linked = manager.linked_signer(identity_id).await?.ok_or_else(|| {
        anyhow::anyhow!("Invalid identity: only an identity linked to a signer can log in")
    })?;
    let pubkey =
        PublicKey::from_hex(&linked.user_pubkey).context("Invalid linked signer user key")?;
    let challenge = LoginChallenge::new(relay, node_name)?;
    let code = challenge.code.clone();
    let authorization = EnrollmentAuthorization {
        auth_state: enrolment_auth_state(auth).await?,
        generation: attempts.enrolment_generation(identity_id),
    };
    let identity = identity_id.to_string();
    let user_pubkey = linked.user_pubkey;
    let slot = user_pubkey.clone();
    let started = attempts.start(Purpose::Enrol, &slot, Some(session), async move {
        let asked = Instant::now();
        let event = manager
            .sign_linked_event(&identity, challenge.unsigned(pubkey))
            .await?;
        let approval = asked.elapsed();
        verify_login_event(&event, &pubkey, &challenge, Timestamp::now())?;
        // The identity may have been re-linked or deleted during the press.
        let still_linked = manager
            .linked_signer(&identity)
            .await
            .ok()
            .flatten()
            .is_some_and(|linked| linked.user_pubkey == user_pubkey);
        if !still_linked {
            anyhow::bail!("Invalid identity: it is no longer linked to this signer");
        }
        let signer = LoginSigner {
            identity_id: identity.clone(),
            pubkey: user_pubkey,
            added_at: chrono::Utc::now().to_rfc3339(),
        };
        Ok(Approval {
            signer,
            approval,
            enrolment: Some(authorization),
        })
    })?;
    if let Some(attempt) = lock(&attempts.pending).get_mut(&started.attempt_id) {
        attempt.enrolment_identity = Some(identity_id.to_owned());
    }
    Ok((started.attempt_id, code))
}

/// Poll an enrolment started from `session`: remote proof only, with no account
/// mutation. The RPC boundary validates the current session before committing.
pub async fn enrol_finish(
    attempts: &LoginAttempts,
    attempt_id: &str,
    session: &str,
) -> Result<Option<Approval>> {
    Ok(attempts
        .finish(attempt_id, Purpose::Enrol, None, Some(session))
        .await?
        .map(|finished| finished.approval))
}

async fn enrolment_auth_state(auth: &AuthManager) -> Result<[u8; 32]> {
    let user = auth
        .get_user()
        .await?
        .context("Unauthorized: user unavailable")?;
    let totp = user.totp.map(|mut data| {
        data.used_steps.clear();
        data.backup_codes.clear();
        data
    });
    Ok(*blake3::hash(&serde_json::to_vec(&(user.password_hash, totp, user.role))?).as_bytes())
}

/// The caller must hold the shared credential transition and validate the
/// initiating full session. Never hold that transition during remote signing.
pub(crate) async fn commit_enrolment(
    attempts: &LoginAttempts,
    auth: &AuthManager,
    manager: &IdentityManager,
    approval: &Approval,
) -> Result<()> {
    let authorization = approval
        .enrolment
        .as_ref()
        .context("Invalid enrolment authorization")?;
    anyhow::ensure!(
        authorization.generation == attempts.enrolment_generation(&approval.signer.identity_id)
            && authorization.auth_state == enrolment_auth_state(auth).await?,
        "Session security configuration changed; start enrolment again"
    );
    let linked = manager.linked_signer(&approval.signer.identity_id).await?;
    anyhow::ensure!(
        linked.is_some_and(|linked| linked.user_pubkey == approval.signer.pubkey),
        "Invalid identity: it is no longer linked to this signer"
    );
    auth.add_login_signer(approval.signer.clone()).await?;
    tracing::info!(identity = %approval.signer.identity_id, "Enrolled a linked signer for login");
    Ok(())
}

/// Remove an identity's login enrolment after re-checking the password. The
/// password itself always keeps working.
pub async fn remove(auth: &AuthManager, identity_id: &str, password: &str) -> Result<bool> {
    if !auth.verify_password(password).await? {
        anyhow::bail!("Password Incorrect");
    }
    let removed = auth.remove_login_signer(identity_id).await?;
    if removed {
        tracing::info!(identity = %identity_id, "Removed a login signer");
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity_manager::{IdentityPurpose, IdentityRecord, LinkedSigner};
    use crate::remote_signer::tests::{FakeMode, FakeSigner, FakeSource};
    use crate::remote_signer::{RemoteRequests, RemoteSigner, RemoteSignerSource};
    use nostr_sdk::Keys;

    const RELAY: &str = "https://node.local";
    const PASSWORD: &str = "password123";

    fn challenge() -> LoginChallenge {
        LoginChallenge::new(RELAY, "my node").unwrap()
    }

    fn signed(keys: &Keys, kind: u16, tags: Vec<Tag>, created_at: Timestamp) -> Event {
        UnsignedEvent::new(
            keys.public_key(),
            created_at,
            Kind::from(kind),
            tags,
            "Log in to my node",
        )
        .sign_with_keys(keys)
        .unwrap()
    }

    fn rejection(event: &Event, keys: &Keys, ch: &LoginChallenge) -> String {
        verify_login_event(event, &keys.public_key(), ch, Timestamp::now())
            .unwrap_err()
            .to_string()
    }

    #[test]
    fn challenges_are_fresh_and_shaped_as_specified() {
        let a = challenge();
        let b = challenge();
        assert_eq!(a.challenge.len(), 64);
        assert!(a.challenge.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a.challenge, b.challenge);
        assert_eq!(a.code.len(), 4);
        assert!(a.code.chars().all(|c| c.is_ascii_digit()));
        assert_eq!(a.content, "Log in to my node");
        let keys = Keys::generate();
        let unsigned = a.unsigned(keys.public_key());
        assert_eq!(unsigned.kind, Kind::from(22242));
        let tags: Vec<Vec<String>> = unsigned
            .tags
            .iter()
            .map(|t| t.as_slice().to_vec())
            .collect();
        assert_eq!(
            tags,
            vec![
                vec!["challenge".to_string(), a.challenge.clone()],
                vec!["relay".to_string(), RELAY.to_string()],
                vec!["code".to_string(), a.code.clone()],
            ]
        );
    }

    #[test]
    fn a_correct_login_event_verifies() {
        let keys = Keys::generate();
        let ch = challenge();
        let event = ch
            .unsigned(keys.public_key())
            .sign_with_keys(&keys)
            .unwrap();
        verify_login_event(&event, &keys.public_key(), &ch, Timestamp::now()).unwrap();
    }

    #[test]
    fn every_kind_of_wrong_login_event_is_refused() {
        let keys = Keys::generate();
        let ch = challenge();
        let now = Timestamp::now();

        let wrong_kind = signed(&keys, 1, ch.tags(), now);
        assert!(rejection(&wrong_kind, &keys, &ch).contains("not a login event"));

        let other = Keys::generate();
        let wrong_key = ch
            .unsigned(other.public_key())
            .sign_with_keys(&other)
            .unwrap();
        assert!(rejection(&wrong_key, &keys, &ch).contains("not enrolled"));

        let mut other_challenge = ch.clone();
        other_challenge.challenge = "00".repeat(32);
        let wrong_challenge = signed(&keys, LOGIN_KIND, other_challenge.tags(), now);
        assert!(rejection(&wrong_challenge, &keys, &ch).contains("challenge"));

        let mut other_code = ch.clone();
        other_code.code = if ch.code == "0000" { "0001" } else { "0000" }.to_string();
        let wrong_code = signed(&keys, LOGIN_KIND, other_code.tags(), now);
        assert!(rejection(&wrong_code, &keys, &ch).contains("code"));

        let mut other_relay = ch.clone();
        other_relay.relay = "https://elsewhere.example".to_string();
        let wrong_relay = signed(&keys, LOGIN_KIND, other_relay.tags(), now);
        assert!(rejection(&wrong_relay, &keys, &ch).contains("origin"));

        let mut doubled = ch.tags();
        doubled.push(Tag::parse(["code", "9999"]).unwrap());
        let repeated_code = signed(&keys, LOGIN_KIND, doubled, now);
        assert!(rejection(&repeated_code, &keys, &ch).contains("code"));

        let stale = signed(&keys, LOGIN_KIND, ch.tags(), now - 61);
        assert!(rejection(&stale, &keys, &ch).contains("time"));
        let future = signed(&keys, LOGIN_KIND, ch.tags(), now + 61);
        assert!(rejection(&future, &keys, &ch).contains("time"));
        let edge = signed(&keys, LOGIN_KIND, ch.tags(), now - 60);
        verify_login_event(&edge, &keys.public_key(), &ch, now).unwrap();

        // A real signature by the right key, but over another event.
        let mut bad_sig = ch
            .unsigned(keys.public_key())
            .sign_with_keys(&keys)
            .unwrap();
        bad_sig.sig = wrong_kind.sig;
        assert!(rejection(&bad_sig, &keys, &ch).contains("signature"));
    }

    #[test]
    fn binding_cookies_are_named_per_attempt_and_only_for_our_ids() {
        let id = "0123456789abcdef0123456789abcdef";
        assert_eq!(
            binding_cookie_name(id).as_deref(),
            Some("signer_login_01234567")
        );
        for bad in [
            "",
            "short",
            "0123456789abcdef0123456789abcdeg",
            "a; Path=/x\r\n",
        ] {
            assert!(binding_cookie_name(bad).is_none(), "{bad:?}");
        }
    }

    // ── Attempt lifecycle ───────────────────────────────────────────────

    fn approval() -> Approval {
        Approval {
            signer: LoginSigner {
                identity_id: "id".to_string(),
                pubkey: "ab".repeat(32),
                added_at: "now".to_string(),
            },
            approval: Duration::ZERO,
            enrolment: None,
        }
    }

    async fn approve() -> Result<Approval> {
        Ok(approval())
    }

    async fn never() -> Result<Approval> {
        std::future::pending().await
    }

    fn attempts() -> Arc<LoginAttempts> {
        Arc::new(LoginAttempts::unbudgeted())
    }

    async fn finish_cookie(
        attempts: &LoginAttempts,
        started: &Started,
    ) -> Result<Option<Finished>> {
        attempts
            .finish(
                &started.attempt_id,
                Purpose::Login,
                started.binding.as_deref(),
                None,
            )
            .await
    }

    #[tokio::test(start_paused = true)]
    async fn an_approved_attempt_logs_in_once() {
        let attempts = attempts();
        let started = attempts
            .start(Purpose::Login, "signer", None, approve())
            .unwrap();
        assert_eq!(started.attempt_id.len(), 32);
        assert_eq!(started.binding.as_ref().unwrap().len(), 64);
        let finished = finish_cookie(&attempts, &started).await.unwrap().unwrap();
        assert_eq!(finished.bound, Bound::Cookie);
        // Single use.
        let again = finish_cookie(&attempts, &started).await.unwrap_err();
        assert_eq!(again.to_string(), GONE);
        assert_eq!(attempts.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn finish_waits_ten_seconds_then_reports_pending() {
        let attempts = attempts();
        let started = attempts
            .start(Purpose::Login, "signer", None, never())
            .unwrap();
        let asked = Instant::now();
        assert!(finish_cookie(&attempts, &started).await.unwrap().is_none());
        assert_eq!(asked.elapsed(), FINISH_WAIT);
        // Still there for the next poll.
        assert_eq!(attempts.len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn an_attempt_expires_after_two_minutes() {
        let attempts = attempts();
        let started = attempts
            .start(Purpose::Login, "signer", None, never())
            .unwrap();
        let mut polls = 0;
        let error = loop {
            match finish_cookie(&attempts, &started).await {
                Ok(None) => polls += 1,
                Ok(Some(_)) => panic!("approved without a signer"),
                Err(e) => break e,
            }
        };
        // The poll that reaches the deadline reports the expiry (or, if its
        // own timer fires first, that the attempt is gone).
        assert!(
            [EXPIRED, GONE].contains(&error.to_string().as_str()),
            "{error}"
        );
        assert_eq!(polls, 11);
        let gone = finish_cookie(&attempts, &started).await.unwrap_err();
        assert_eq!(gone.to_string(), GONE);
    }

    #[tokio::test(start_paused = true)]
    async fn an_expired_attempt_frees_the_signer_and_is_removed() {
        let attempts = attempts();
        let first = attempts
            .start(Purpose::Login, "signer", None, never())
            .unwrap();
        tokio::time::sleep(ATTEMPT_TTL + Duration::from_secs(1)).await;
        assert_eq!(attempts.len(), 0);
        let gone = finish_cookie(&attempts, &first).await.unwrap_err();
        assert_eq!(gone.to_string(), GONE);
        attempts
            .start(Purpose::Login, "signer", None, approve())
            .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_second_start_is_refused_while_one_is_pending() {
        let attempts = attempts();
        let first = attempts
            .start(Purpose::Login, "signer", None, never())
            .unwrap();
        let refused = attempts
            .start(Purpose::Login, "signer", None, approve())
            .unwrap_err();
        assert_eq!(refused.to_string(), ALREADY_WAITING);
        // The refusal tells the owner to deny, not to wait and approve.
        assert!(ALREADY_WAITING.contains("deny it"));
        // The first attempt is untouched.
        assert!(finish_cookie(&attempts, &first).await.unwrap().is_none());
        // An approved but unfinished attempt still holds the slot.
        let other = attempts
            .start(Purpose::Login, "other signer", None, approve())
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert!(attempts
            .start(Purpose::Login, "other signer", None, approve())
            .is_err());
        assert!(finish_cookie(&attempts, &other).await.unwrap().is_some());
        attempts
            .start(Purpose::Login, "other signer", None, approve())
            .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn logins_and_enrolments_share_the_slot() {
        let attempts = attempts();
        attempts
            .start(Purpose::Login, "signer", None, never())
            .unwrap();
        let refused = attempts
            .start(Purpose::Enrol, "signer", Some("session"), approve())
            .unwrap_err();
        assert_eq!(refused.to_string(), ENROL_BUSY_LOGIN);

        let attempts = self::attempts();
        attempts
            .start(Purpose::Enrol, "signer", Some("session"), never())
            .unwrap();
        let refused = attempts
            .start(Purpose::Login, "signer", None, approve())
            .unwrap_err();
        assert_eq!(refused.to_string(), ALREADY_WAITING);
        let refused = attempts
            .start(Purpose::Enrol, "signer", Some("session"), approve())
            .unwrap_err();
        assert_eq!(refused.to_string(), ENROL_BUSY);
    }

    #[tokio::test(start_paused = true)]
    async fn a_login_holds_the_slot_of_every_signer_it_asked() {
        let attempts = attempts();
        let first = attempts
            .start_from(Purpose::Login, &["a", "b"], None, None, never())
            .unwrap();
        // Any overlap makes a new login busy.
        for signers in [&["a"][..], &["b"], &["b", "c"]] {
            let refused = attempts
                .start_from(Purpose::Login, signers, None, None, approve())
                .unwrap_err();
            assert_eq!(refused.to_string(), ALREADY_WAITING, "{signers:?}");
        }
        // Enrolling another signer is not blocked; enrolling one it asked is.
        let refused = attempts
            .start(Purpose::Enrol, "b", Some("session"), approve())
            .unwrap_err();
        assert_eq!(refused.to_string(), ENROL_BUSY_LOGIN);
        attempts
            .start(Purpose::Enrol, "c", Some("session"), never())
            .unwrap();
        // ...and that enrolment, in turn, makes only its own signer busy.
        assert_eq!(
            attempts
                .start_from(Purpose::Login, &["c", "d"], None, None, approve())
                .unwrap_err()
                .to_string(),
            ALREADY_WAITING
        );
        attempts
            .start_from(Purpose::Login, &["d", "e"], None, None, never())
            .unwrap();
        assert!(finish_cookie(&attempts, &first).await.unwrap().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_login_to_several_signers_spends_one_start() {
        let attempts = Arc::new(LoginAttempts::default());
        attempts
            .start_from(Purpose::Login, &["a", "b", "c"], None, None, never())
            .unwrap();
        assert_eq!(lock(&attempts.budget).starts.len(), 1);
        for i in 1..START_BUDGET {
            attempts
                .start(Purpose::Login, &format!("other {i}"), None, never())
                .unwrap();
        }
        assert_eq!(
            attempts
                .start(Purpose::Login, "one more", None, never())
                .unwrap_err()
                .to_string(),
            PAUSED
        );
    }

    #[test]
    fn when_every_signer_fails_the_most_informative_failure_is_reported() {
        let cases: [(&[&str], &str); 7] = [
            (
                &[
                    PUBLIC_OFFLINE,
                    PUBLIC_TIMEOUT,
                    PUBLIC_REFUSED,
                    PUBLIC_DENIED,
                ],
                PUBLIC_DENIED,
            ),
            (
                &[PUBLIC_FAILED, PUBLIC_OFFLINE, PUBLIC_REFUSED],
                PUBLIC_REFUSED,
            ),
            (&[PUBLIC_OFFLINE, PUBLIC_TIMEOUT], PUBLIC_TIMEOUT),
            (&[PUBLIC_FAILED, PUBLIC_OFFLINE], PUBLIC_OFFLINE),
            (&[PUBLIC_FAILED], PUBLIC_FAILED),
            (&[PUBLIC_OFFLINE], PUBLIC_OFFLINE),
            (&[], PUBLIC_FAILED),
        ];
        for (failures, expected) in cases {
            assert_eq!(most_informative(failures), expected, "{failures:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_login_finish_cannot_take_an_enrolment() {
        let attempts = attempts();
        let started = attempts
            .start(Purpose::Enrol, "signer", Some("session"), approve())
            .unwrap();
        assert!(started.binding.is_none());
        let refused = attempts
            .finish(&started.attempt_id, Purpose::Login, None, Some("session"))
            .await
            .unwrap_err();
        assert_eq!(refused.to_string(), GONE);
        // Still there for the enrolment's own finish.
        let finished = attempts
            .finish(&started.attempt_id, Purpose::Enrol, None, Some("session"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(finished.bound, Bound::Session);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_attempt_frees_the_slot_and_reports_once() {
        let attempts = attempts();
        let first = attempts
            .start(Purpose::Login, "signer", None, async {
                Err(anyhow::anyhow!(PUBLIC_DENIED))
            })
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
        let second = attempts
            .start(Purpose::Login, "signer", None, approve())
            .unwrap();
        let denied = finish_cookie(&attempts, &first).await.unwrap_err();
        assert_eq!(denied.to_string(), PUBLIC_DENIED);
        assert!(finish_cookie(&attempts, &first).await.is_err());
        assert!(finish_cookie(&attempts, &second).await.unwrap().is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn finish_needs_the_starters_binding() {
        let attempts = attempts();
        let started = attempts
            .start(Purpose::Login, "signer", None, approve())
            .unwrap();
        for binding in [None, Some("00".repeat(32))] {
            let refused = attempts
                .finish(
                    &started.attempt_id,
                    Purpose::Login,
                    binding.as_deref(),
                    // A session token is no substitute for the cookie.
                    started.binding.as_deref(),
                )
                .await
                .unwrap_err();
            assert_eq!(refused.to_string(), OTHER_BROWSER);
        }
        // A refused finish does not use the attempt up.
        assert!(finish_cookie(&attempts, &started).await.unwrap().is_some());

        // An attempt bound to a session needs that session, not a cookie.
        let started = attempts
            .start(Purpose::Login, "signer", Some("pending"), approve())
            .unwrap();
        assert!(started.binding.is_none());
        for (cookie, session) in [(Some("pending"), None), (None, Some("other"))] {
            let refused = attempts
                .finish(&started.attempt_id, Purpose::Login, cookie, session)
                .await
                .unwrap_err();
            assert_eq!(refused.to_string(), OTHER_BROWSER);
        }
        let finished = attempts
            .finish(&started.attempt_id, Purpose::Login, None, Some("pending"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(finished.bound, Bound::Session);
    }

    // ── Node-wide budget ────────────────────────────────────────────────

    async fn deny() -> Result<Approval> {
        Err(anyhow::anyhow!(PUBLIC_DENIED))
    }

    #[tokio::test(start_paused = true)]
    async fn login_starts_have_a_node_wide_budget() {
        let attempts = Arc::new(LoginAttempts::default());
        // Different signers, so the one-pending rule is not what refuses.
        for i in 0..START_BUDGET {
            attempts
                .start(Purpose::Login, &format!("signer {i}"), None, never())
                .unwrap();
        }
        let refused = attempts
            .start(Purpose::Login, "another", None, never())
            .unwrap_err();
        assert_eq!(refused.to_string(), PAUSED);
        // Enrolments, which need the owner's session, are not budgeted.
        attempts
            .start(Purpose::Enrol, "enrolling", Some("session"), never())
            .unwrap();
        tokio::time::sleep(START_WINDOW).await;
        // The window has passed, but the three unanswered logins expired at
        // two minutes, and each counts as a failure: still backing off.
        assert_eq!(
            attempts
                .start(Purpose::Login, "another", None, never())
                .unwrap_err()
                .to_string(),
            PAUSED
        );
        tokio::time::sleep(ATTEMPT_TTL).await;
        attempts
            .start(Purpose::Login, "another", None, never())
            .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn failed_logins_back_off_and_a_success_resets() {
        let attempts = Arc::new(LoginAttempts::default());
        let started = attempts
            .start(Purpose::Login, "signer", None, deny())
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(
            attempts
                .start(Purpose::Login, "signer", None, deny())
                .unwrap_err()
                .to_string(),
            PAUSED
        );
        assert!(finish_cookie(&attempts, &started).await.is_err());
        tokio::time::sleep(BACKOFF[0]).await;
        // The second failure in a row pauses for longer.
        attempts
            .start(Purpose::Login, "signer", None, deny())
            .unwrap();
        tokio::time::sleep(BACKOFF[0] + Duration::from_millis(1)).await;
        assert!(attempts
            .start(Purpose::Login, "signer", None, approve())
            .is_err());
        tokio::time::sleep(BACKOFF[1]).await;
        // A success clears the backoff and the window.
        let ok = attempts
            .start(Purpose::Login, "signer", None, approve())
            .unwrap();
        assert!(finish_cookie(&attempts, &ok).await.unwrap().is_some());
        for i in 0..START_BUDGET {
            attempts
                .start(Purpose::Login, &format!("fresh {i}"), None, never())
                .unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_password_login_clears_the_pause() {
        let attempts = Arc::new(LoginAttempts::default());
        attempts
            .start(Purpose::Login, "signer", None, deny())
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert!(attempts.status().paused_until.is_some());
        assert!(attempts
            .start(Purpose::Login, "signer", None, approve())
            .is_err());
        attempts.password_login();
        assert!(attempts.status().paused_until.is_none());
        attempts
            .start(Purpose::Login, "signer", None, approve())
            .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn the_owner_can_see_who_started_logins_and_what_became_of_them() {
        let attempts = Arc::new(LoginAttempts::default());
        let lan: IpAddr = "192.0.2.7".parse().unwrap();
        let approved = attempts
            .start_from(Purpose::Login, &["a"], None, Some(lan), approve())
            .unwrap();
        attempts
            .start_from(Purpose::Login, &["b"], None, Some(lan), deny())
            .unwrap();
        attempts
            .start_from(Purpose::Login, &["c"], None, Some(lan), never())
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
        // Busy, then out of budget (and backing off after the denial).
        assert!(attempts
            .start_from(Purpose::Login, &["c"], None, Some(lan), never())
            .is_err());
        assert!(attempts
            .start_from(Purpose::Login, &["d"], None, Some(lan), never())
            .is_err());
        // Enrolments are not login starts.
        attempts
            .start(Purpose::Enrol, "e", Some("session"), never())
            .unwrap();
        let status = attempts.status();
        let outcomes: Vec<&str> = status.recent.iter().map(|r| r.outcome).collect();
        assert_eq!(
            outcomes,
            [
                "approved",
                "denied",
                "pending",
                "refused-busy",
                "refused-budget"
            ]
        );
        assert!(status.recent.iter().all(|r| r.ip == Some(lan)));
        assert!(status.paused_until.is_some());
        // The unanswered one expires.
        tokio::time::sleep(ATTEMPT_TTL).await;
        assert_eq!(attempts.status().recent[2].outcome, "expired");
        // The approved one was never finished in time, so it is gone and
        // cleared nothing; a password login clears the pause.
        assert!(finish_cookie(&attempts, &approved).await.is_err());
        assert!(attempts.status().paused_until.is_some());
        attempts.password_login();
        assert!(attempts.status().paused_until.is_none());
        // Serialised for the dashboard, without the attempt ids.
        let json = serde_json::to_value(attempts.status()).unwrap();
        assert_eq!(json["recent"][0]["ip"], "192.0.2.7");
        assert!(json["recent"][0].get("attempt_id").is_none());
        // Only an approval says which signer it was.
        assert_eq!(json["recent"][0]["identity_id"], "id");
        for i in 1..5 {
            assert!(json["recent"][i]["identity_id"].is_null(), "{i}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_record_is_bounded() {
        let attempts = attempts();
        for i in 0..(RECENT_STARTS + 5) {
            attempts
                .start(Purpose::Login, &format!("s{i}"), None, approve())
                .unwrap();
        }
        assert_eq!(attempts.status().recent.len(), RECENT_STARTS);
    }

    // ── Through a linked identity ───────────────────────────────────────

    struct Node {
        _dir: tempfile::TempDir,
        auth: AuthManager,
        manager: Arc<IdentityManager>,
        signer: Arc<FakeSigner>,
        record: IdentityRecord,
    }

    /// A node with a password and one identity linked to `signer`.
    async fn node_with(signer: FakeSigner) -> Node {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthManager::new(dir.path().to_path_buf());
        auth.setup_user(PASSWORD).await.unwrap();
        let signer = Arc::new(signer);
        let manager = IdentityManager::with_remote_signers(
            dir.path(),
            Arc::new(FakeSource(signer.clone())),
            Arc::new(RemoteRequests::default()),
        )
        .await
        .unwrap();
        let uri = crate::remote_signer::parse_bunker_uri(&format!(
            "bunker://{}?relay=wss://relay.example.com",
            Keys::generate().public_key().to_hex()
        ))
        .unwrap();
        // A gated signer lets the linking proof through.
        signer.release();
        let record = manager
            .create_linked(
                "Signer".to_string(),
                IdentityPurpose::Personal,
                &uri,
                &Keys::generate(),
                signer.as_ref(),
                None,
            )
            .await
            .unwrap();
        signer.calls.store(0, std::sync::atomic::Ordering::SeqCst);
        Node {
            _dir: dir,
            auth,
            manager: Arc::new(manager),
            signer,
            record,
        }
    }

    async fn node() -> Node {
        node_with(FakeSigner::new(Keys::generate(), FakeMode::Honest)).await
    }

    async fn enrol_through(
        node: &Node,
        attempts: &Arc<LoginAttempts>,
        password: &str,
    ) -> Result<Approval> {
        let (attempt_id, code) = enrol_start(
            attempts,
            &node.auth,
            node.manager.clone(),
            &node.record.id,
            password,
            "owner-session",
            RELAY,
            "my node",
        )
        .await?;
        assert_eq!(code.len(), 4);
        loop {
            if let Some(approval) = enrol_finish(attempts, &attempt_id, "owner-session").await? {
                commit_enrolment(attempts, &node.auth, &node.manager, &approval).await?;
                return Ok(approval);
            }
        }
    }

    async fn enrolled() -> Node {
        let node = node().await;
        enrol_through(&node, &attempts(), PASSWORD).await.unwrap();
        node.signer
            .calls
            .store(0, std::sync::atomic::Ordering::SeqCst);
        node
    }

    async fn login_through(node: &Node, pending: Option<&str>) -> Result<Option<Finished>> {
        let attempts = attempts();
        let (started, code) = start(
            &attempts,
            &node.auth,
            node.manager.clone(),
            RELAY,
            "my node",
            pending,
            None,
        )
        .await?;
        assert_eq!(code.len(), 4);
        finish(
            &attempts,
            &started.attempt_id,
            started.binding.as_deref(),
            pending,
        )
        .await
    }

    #[tokio::test]
    async fn enrolment_runs_a_live_challenge_and_is_saved() {
        let node = node().await;
        assert!(!available(&node.auth).await.unwrap());
        let approval = enrol_through(&node, &attempts(), PASSWORD).await.unwrap();
        assert_eq!(node.signer.calls(), 1);
        assert_eq!(approval.signer.identity_id, node.record.id);
        assert_eq!(
            approval.signer.pubkey,
            node.signer.keys.public_key().to_hex()
        );
        // The fake answers at once: just what the warning is for.
        assert!(approval.approval < QUICK_APPROVAL);
        assert_eq!(
            node.auth.login_signers().await.unwrap(),
            vec![approval.signer]
        );
        assert!(available(&node.auth).await.unwrap());
    }

    #[tokio::test]
    async fn an_enrolment_is_saved_only_when_a_current_session_commits_the_approval() {
        let node = node_with(FakeSigner::gated(Keys::generate(), FakeMode::Honest)).await;
        let attempts = attempts();
        let (attempt_id, _) = enrol_start(
            &attempts,
            &node.auth,
            node.manager.clone(),
            &node.record.id,
            PASSWORD,
            "owner-session",
            RELAY,
            "my node",
        )
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(node.auth.login_signers().await.unwrap().is_empty());
        // Another session cannot finish it.
        let refused = enrol_finish(&attempts, &attempt_id, "someone-else")
            .await
            .unwrap_err();
        assert_eq!(refused.to_string(), OTHER_BROWSER);
        node.signer.release();
        let approval = loop {
            if let Some(a) = enrol_finish(&attempts, &attempt_id, "owner-session")
                .await
                .unwrap()
            {
                break a;
            }
        };
        assert!(node.auth.login_signers().await.unwrap().is_empty());
        commit_enrolment(&attempts, &node.auth, &node.manager, &approval)
            .await
            .unwrap();
        assert_eq!(
            node.auth.login_signers().await.unwrap(),
            vec![approval.signer]
        );
    }

    #[tokio::test]
    async fn enrolment_needs_the_password() {
        let node = node().await;
        let error = enrol_through(&node, &attempts(), "wrong")
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "Password Incorrect");
        assert_eq!(node.signer.calls(), 0);
        assert!(!available(&node.auth).await.unwrap());
    }

    async fn approved_enrolment(node: &Node, attempts: &Arc<LoginAttempts>) -> Approval {
        let (id, _) = enrol_start(
            attempts,
            &node.auth,
            node.manager.clone(),
            &node.record.id,
            PASSWORD,
            "owner-session",
            RELAY,
            "my node",
        )
        .await
        .unwrap();
        loop {
            if let Some(approval) = enrol_finish(attempts, &id, "owner-session").await.unwrap() {
                return approval;
            }
        }
    }

    #[tokio::test]
    async fn approved_enrolment_cannot_survive_password_or_totp_configuration_change() {
        for change in ["password", "totp"] {
            let node = node().await;
            let attempts = attempts();
            let approval = approved_enrolment(&node, &attempts).await;
            assert!(node.auth.login_signers().await.unwrap().is_empty());
            if change == "password" {
                node.auth
                    .change_password(PASSWORD, "Changed-Password123!", false)
                    .await
                    .unwrap();
            } else {
                node.auth
                    .save_totp(crate::totp::setup(PASSWORD).unwrap().totp_data)
                    .await
                    .unwrap();
            }
            assert!(
                commit_enrolment(&attempts, &node.auth, &node.manager, &approval)
                    .await
                    .is_err()
            );
            assert!(node.auth.login_signers().await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn cancellation_invalidates_an_enrolment_already_taken_by_finish() {
        let node = node().await;
        let attempts = attempts();
        let approval = approved_enrolment(&node, &attempts).await;
        attempts.cancel_enrolment(&node.record.id);
        assert!(
            commit_enrolment(&attempts, &node.auth, &node.manager, &approval)
                .await
                .is_err()
        );
        assert!(node.auth.login_signers().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn cancelled_enrolment_has_no_account_side_effect_after_late_remote_approval() {
        let node = node_with(FakeSigner::gated(Keys::generate(), FakeMode::Honest)).await;
        let attempts = attempts();
        let (id, _) = enrol_start(
            &attempts,
            &node.auth,
            node.manager.clone(),
            &node.record.id,
            PASSWORD,
            "owner-session",
            RELAY,
            "my node",
        )
        .await
        .unwrap();
        attempts.cancel_enrolment(&node.record.id);
        node.signer.release();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(enrol_finish(&attempts, &id, "owner-session").await.is_err());
        assert!(node.auth.login_signers().await.unwrap().is_empty());
        assert_eq!(attempts.len(), 0);
    }

    #[tokio::test]
    async fn approval_does_not_keep_a_removed_or_replaced_signer_current() {
        let node = enrolled().await;
        let approval = login_through(&node, None).await.unwrap().unwrap().approval;
        assert!(still_enrolled(&node.auth, &node.manager, &approval.signer).await);
        node.auth
            .remove_login_signer(&node.record.id)
            .await
            .unwrap();
        assert!(!still_enrolled(&node.auth, &node.manager, &approval.signer).await);
        let mut replacement = approval.signer.clone();
        replacement.added_at = "replacement-enrolment".into();
        node.auth
            .add_login_signer(replacement.clone())
            .await
            .unwrap();
        assert!(!still_enrolled(&node.auth, &node.manager, &approval.signer).await);
        assert!(still_enrolled(&node.auth, &node.manager, &replacement).await);
        node.manager.delete(&node.record.id).await.unwrap();
        assert!(!still_enrolled(&node.auth, &node.manager, &replacement).await);
    }

    #[tokio::test]
    async fn enrolment_needs_a_signer_that_answers() {
        for (mode, expected) in [
            (FakeMode::Offline, "linked signer is offline"),
            (FakeMode::Deny, "linked signer denied the request"),
            (FakeMode::Tamper, "linked signer sent a bad response"),
        ] {
            let node = node().await;
            node.signer.set_mode(mode);
            let error = enrol_through(&node, &attempts(), PASSWORD)
                .await
                .unwrap_err();
            assert!(error.to_string().starts_with(expected), "{mode:?}: {error}");
            assert!(!available(&node.auth).await.unwrap(), "{mode:?}");
        }
    }

    #[tokio::test]
    async fn only_linked_identities_can_be_enrolled() {
        let node = node().await;
        let local = node
            .manager
            .create("Local".to_string(), IdentityPurpose::Personal)
            .await
            .unwrap();
        for identity_id in [local.id.as_str(), "missing"] {
            let error = enrol_start(
                &attempts(),
                &node.auth,
                node.manager.clone(),
                identity_id,
                PASSWORD,
                "owner-session",
                RELAY,
                "my node",
            )
            .await
            .unwrap_err();
            if identity_id == local.id {
                assert!(
                    error.to_string().contains("only an identity linked"),
                    "{error}"
                );
            }
        }
        assert!(!available(&node.auth).await.unwrap());
    }

    #[tokio::test]
    async fn the_same_identity_cannot_be_enrolled_twice() {
        let node = enrolled().await;
        let error = enrol_through(&node, &attempts(), PASSWORD)
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Already exists: this identity is already enrolled for login"
        );
        assert_eq!(node.signer.calls(), 0);
        assert_eq!(node.auth.login_signers().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn removing_needs_the_password_and_never_locks_out() {
        let node = enrolled().await;
        let error = remove(&node.auth, &node.record.id, "wrong")
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "Password Incorrect");
        assert!(available(&node.auth).await.unwrap());

        assert!(remove(&node.auth, &node.record.id, PASSWORD).await.unwrap());
        assert!(!available(&node.auth).await.unwrap());
        assert!(node.auth.verify_password(PASSWORD).await.unwrap());
        assert!(!remove(&node.auth, &node.record.id, PASSWORD).await.unwrap());
    }

    #[tokio::test]
    async fn a_login_is_signed_by_the_enrolled_signer() {
        let node = enrolled().await;
        let finished = login_through(&node, None).await.unwrap().unwrap();
        assert_eq!(finished.bound, Bound::Cookie);
        assert_eq!(finished.approval.signer.identity_id, node.record.id);
        assert_eq!(node.signer.calls(), 1);
    }

    #[tokio::test]
    async fn a_refused_or_unreachable_signer_fails_the_login_with_a_fixed_text() {
        for (mode, expected) in [
            (FakeMode::Deny, PUBLIC_DENIED),
            (FakeMode::Offline, PUBLIC_OFFLINE),
            (FakeMode::WrongKey, PUBLIC_REFUSED),
            (FakeMode::Unsupported, PUBLIC_FAILED),
        ] {
            let node = enrolled().await;
            node.signer.set_mode(mode);
            let error = login_through(&node, None).await.unwrap_err();
            assert_eq!(error.to_string(), expected, "{mode:?}");
        }
    }

    #[test]
    fn login_failures_never_carry_relays_or_signer_text() {
        let offline: anyhow::Error =
            RemoteSignerError::Offline("wss://private.example".to_string()).into();
        assert_eq!(public_login_error(&offline), PUBLIC_OFFLINE);
        let bad: anyhow::Error =
            RemoteSignerError::BadResponse("sign_event failed: secret detail".to_string()).into();
        assert_eq!(public_login_error(&bad), PUBLIC_REFUSED);
        assert_eq!(
            public_login_error(&anyhow::anyhow!("anything else")),
            PUBLIC_FAILED
        );
    }

    #[tokio::test]
    async fn start_needs_an_enrolment() {
        let node = node().await;
        let error = login_through(&node, None).await.unwrap_err();
        assert_eq!(error.to_string(), NOT_ENABLED);
        assert_eq!(node.signer.calls(), 0);
    }

    #[tokio::test]
    async fn start_refuses_an_enrolment_whose_identity_is_gone() {
        let node = enrolled().await;
        node.manager.delete(&node.record.id).await.unwrap();
        let error = login_through(&node, None).await.unwrap_err();
        // The same text as no enrolment: nothing about the identity.
        assert_eq!(error.to_string(), NOT_ENABLED);
        assert_eq!(node.signer.calls(), 0);
    }

    async fn enable_totp(auth: &AuthManager) {
        let setup = crate::totp::setup(PASSWORD).unwrap();
        auth.save_totp(setup.totp_data).await.unwrap();
    }

    #[tokio::test]
    async fn on_a_2fa_node_the_signer_stands_in_for_the_totp_code() {
        let node = enrolled().await;
        enable_totp(&node.auth).await;
        // Not offered before the password.
        assert!(!available(&node.auth).await.unwrap());
        // Without a pending session (no password given), refused with the
        // same text as no enrolment, and the signer is not asked.
        let error = login_through(&node, None).await.unwrap_err();
        assert_eq!(error.to_string(), NOT_ENABLED);
        assert_eq!(node.signer.calls(), 0);
        // After the password, bound to the pending session.
        let finished = login_through(&node, Some("pending-session"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(finished.bound, Bound::Session);
        assert_eq!(node.signer.calls(), 1);
    }

    #[tokio::test]
    async fn without_2fa_a_pending_session_is_not_needed_or_used() {
        let node = enrolled().await;
        let finished = login_through(&node, Some("stale-pending"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(finished.bound, Bound::Cookie);
    }

    #[tokio::test]
    async fn start_leaks_no_identity_or_signer_name() {
        let node = enrolled().await;
        let attempts = attempts();
        let (started, code) = start(
            &attempts,
            &node.auth,
            node.manager.clone(),
            RELAY,
            "my node",
            None,
            None,
        )
        .await
        .unwrap();
        let visible = format!(
            "{} {} {}",
            started.attempt_id,
            started.binding.unwrap_or_default(),
            code
        );
        for secret in [
            node.record.id.as_str(),
            node.record.name.as_str(),
            &node.signer.keys.public_key().to_hex(),
        ] {
            assert!(!visible.contains(secret), "{secret}");
        }
        for message in [
            NOT_ENABLED,
            ALREADY_WAITING,
            PAUSED,
            EXPIRED,
            GONE,
            OTHER_BROWSER,
            PUBLIC_OFFLINE,
            PUBLIC_DENIED,
            PUBLIC_TIMEOUT,
            PUBLIC_REFUSED,
            PUBLIC_FAILED,
        ] {
            assert!(!message.contains(&node.record.name));
            assert!(!message.contains("wss://"));
        }
    }

    // ── Several signers ─────────────────────────────────────────────────

    /// Hands each linked identity the fake holding its key.
    #[derive(Default)]
    struct ByKey(Mutex<Vec<Arc<FakeSigner>>>);

    impl RemoteSignerSource for ByKey {
        fn open(&self, _identity_id: &str, linked: &LinkedSigner) -> Result<Arc<dyn RemoteSigner>> {
            let fake = lock(&self.0)
                .iter()
                .find(|f| f.keys.public_key().to_hex() == linked.user_pubkey)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("no fake signer for this key"))?;
            Ok(fake)
        }
    }

    struct Linked {
        signer: Arc<FakeSigner>,
        record: IdentityRecord,
    }

    struct Several {
        _dir: tempfile::TempDir,
        auth: AuthManager,
        manager: Arc<IdentityManager>,
        linked: Vec<Linked>,
    }

    /// A node with a password and one linked identity per fake, none of
    /// them enrolled yet.
    async fn node_with_several(fakes: Vec<FakeSigner>) -> Several {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthManager::new(dir.path().to_path_buf());
        auth.setup_user(PASSWORD).await.unwrap();
        let source = Arc::new(ByKey::default());
        let manager = IdentityManager::with_remote_signers(
            dir.path(),
            source.clone(),
            Arc::new(RemoteRequests::default()),
        )
        .await
        .unwrap();
        let mut linked = Vec::new();
        for (i, fake) in fakes.into_iter().enumerate() {
            let signer = Arc::new(fake);
            lock(&source.0).push(signer.clone());
            let uri = crate::remote_signer::parse_bunker_uri(&format!(
                "bunker://{}?relay=wss://relay.example.com",
                Keys::generate().public_key().to_hex()
            ))
            .unwrap();
            signer.release();
            let record = manager
                .create_linked(
                    format!("Signer {i}"),
                    IdentityPurpose::Personal,
                    &uri,
                    &Keys::generate(),
                    signer.as_ref(),
                    None,
                )
                .await
                .unwrap();
            signer.calls.store(0, std::sync::atomic::Ordering::SeqCst);
            linked.push(Linked { signer, record });
        }
        Several {
            _dir: dir,
            auth,
            manager: Arc::new(manager),
            linked,
        }
    }

    fn honest() -> FakeSigner {
        FakeSigner::new(Keys::generate(), FakeMode::Honest)
    }

    fn gated() -> FakeSigner {
        FakeSigner::gated(Keys::generate(), FakeMode::Honest)
    }

    impl Several {
        /// Enrol the `i`th identity the way the owner does.
        async fn enrol(&self, i: usize) -> Result<Approval> {
            let attempts = attempts();
            let (attempt_id, _) = enrol_start(
                &attempts,
                &self.auth,
                self.manager.clone(),
                &self.linked[i].record.id,
                PASSWORD,
                "owner-session",
                RELAY,
                "my node",
            )
            .await?;
            loop {
                if let Some(approval) =
                    enrol_finish(&attempts, &attempt_id, "owner-session").await?
                {
                    commit_enrolment(&attempts, &self.auth, &self.manager, &approval).await?;
                    return Ok(approval);
                }
            }
        }

        /// Enrol every identity without asking its signer.
        async fn enrol_all(&self) {
            for l in &self.linked {
                self.auth
                    .add_login_signer(LoginSigner {
                        identity_id: l.record.id.clone(),
                        pubkey: l.signer.keys.public_key().to_hex(),
                        added_at: "now".to_string(),
                    })
                    .await
                    .unwrap();
            }
        }

        async fn start(&self, attempts: &Arc<LoginAttempts>) -> Result<Started> {
            let (started, _) = start(
                attempts,
                &self.auth,
                self.manager.clone(),
                RELAY,
                "my node",
                None,
                None,
            )
            .await?;
            Ok(started)
        }

        /// Set each signer's answer, after the linking proof.
        fn set_modes(&self, modes: &[FakeMode]) {
            for (l, mode) in self.linked.iter().zip(modes) {
                l.signer.set_mode(*mode);
            }
        }

        fn calls(&self) -> Vec<usize> {
            self.linked.iter().map(|l| l.signer.calls()).collect()
        }
    }

    async fn finish_now(attempts: &LoginAttempts, started: &Started) -> Result<Finished> {
        loop {
            if let Some(finished) = finish_cookie(attempts, started).await? {
                return Ok(finished);
            }
        }
    }

    #[tokio::test]
    async fn up_to_five_signers_can_be_enrolled() {
        let node = node_with_several((0..6).map(|_| honest()).collect()).await;
        for i in 0..MAX_LOGIN_SIGNERS {
            let approval = node.enrol(i).await.unwrap();
            assert_eq!(approval.signer.identity_id, node.linked[i].record.id);
        }
        assert_eq!(node.calls(), [1, 1, 1, 1, 1, 0]);
        let enrolled: Vec<String> = node
            .auth
            .login_signers()
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.identity_id)
            .collect();
        let expected: Vec<String> = node.linked[..5]
            .iter()
            .map(|l| l.record.id.clone())
            .collect();
        assert_eq!(enrolled, expected);
        // A sixth is refused before its signer is asked.
        let error = node.enrol(5).await.unwrap_err();
        assert_eq!(error.to_string(), LOGIN_SIGNERS_FULL);
        assert!(LOGIN_SIGNERS_FULL.contains(&MAX_LOGIN_SIGNERS.to_string()));
        // So is one already enrolled.
        let error = node.enrol(1).await.unwrap_err();
        assert!(error.to_string().contains("this identity"), "{error}");
        assert_eq!(node.calls(), [1, 1, 1, 1, 1, 0]);
        // Removing one makes room.
        assert!(remove(&node.auth, &node.linked[2].record.id, PASSWORD)
            .await
            .unwrap());
        node.enrol(5).await.unwrap();
        assert_eq!(node.auth.login_signers().await.unwrap().len(), 5);
    }

    #[tokio::test]
    async fn a_second_signer_enrols_and_either_logs_in() {
        let node = node_with_several(vec![honest(), honest()]).await;
        node.enrol(0).await.unwrap();
        node.enrol(1).await.unwrap();
        assert!(available(&node.auth).await.unwrap());
        // Each alone is enough.
        for (denies, approves) in [(0, 1), (1, 0)] {
            node.linked[denies].signer.set_mode(FakeMode::Deny);
            node.linked[approves].signer.set_mode(FakeMode::Honest);
            let attempts = attempts();
            let started = node.start(&attempts).await.unwrap();
            let finished = finish_now(&attempts, &started).await.unwrap();
            assert_eq!(
                finished.approval.signer.identity_id,
                node.linked[approves].record.id
            );
        }
    }

    #[tokio::test]
    async fn a_login_asks_every_signer_and_the_first_approval_wins() {
        let node = node_with_several(vec![gated(), gated(), gated()]).await;
        node.enrol_all().await;
        let attempts = Arc::new(LoginAttempts::default());
        let started = node.start(&attempts).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        // Every signer is asked at once, with the same challenge and code.
        assert_eq!(node.calls(), [1, 1, 1]);
        assert_eq!(attempts.status().recent[0].outcome, "pending");
        node.linked[1].signer.release();
        let finished = finish_now(&attempts, &started).await.unwrap();
        assert_eq!(
            finished.approval.signer.identity_id,
            node.linked[1].record.id
        );
        let status = attempts.status();
        assert_eq!(status.recent.len(), 1);
        assert_eq!(status.recent[0].outcome, "approved");
        assert_eq!(
            status.recent[0].identity_id.as_deref(),
            Some(node.linked[1].record.id.as_str())
        );
        // The others approve late: their answers arrive, and nothing comes
        // of them.
        node.linked[0].signer.release();
        node.linked[2].signer.release();
        tokio::time::sleep(Duration::from_millis(50)).await;
        for late in [0, 2] {
            let gate = node.linked[late].signer.gate.as_ref().unwrap();
            assert_eq!(gate.available_permits(), 0, "signer {late} answered");
        }
        assert_eq!(attempts.len(), 0);
        let again = finish_cookie(&attempts, &started).await.unwrap_err();
        assert_eq!(again.to_string(), GONE);
        let status = attempts.status();
        assert_eq!(status.recent.len(), 1);
        assert_eq!(
            status.recent[0].identity_id.as_deref(),
            Some(node.linked[1].record.id.as_str())
        );
        assert_eq!(node.auth.login_signers().await.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn a_denial_does_not_fail_the_login_while_another_signer_is_asked() {
        let node = node_with_several(vec![honest(), gated()]).await;
        node.set_modes(&[FakeMode::Deny]);
        node.enrol_all().await;
        let attempts = Arc::new(LoginAttempts::default());
        let started = node.start(&attempts).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        // The first has said no; the attempt still waits on the second.
        assert_eq!(node.calls(), [1, 1]);
        assert_eq!(attempts.status().recent[0].outcome, "pending");
        assert!(attempts.status().paused_until.is_none());
        node.linked[1].signer.release();
        let finished = finish_now(&attempts, &started).await.unwrap();
        assert_eq!(
            finished.approval.signer.identity_id,
            node.linked[1].record.id
        );
        assert_eq!(attempts.status().recent[0].outcome, "approved");
    }

    #[tokio::test]
    async fn when_every_signer_fails_the_login_fails_with_the_most_informative_text() {
        for (modes, expected, outcome) in [
            (
                vec![FakeMode::Offline, FakeMode::Deny, FakeMode::WrongKey],
                PUBLIC_DENIED,
                "denied",
            ),
            (
                vec![FakeMode::Unsupported, FakeMode::WrongKey, FakeMode::Offline],
                PUBLIC_REFUSED,
                "refused",
            ),
            (
                vec![FakeMode::Unsupported, FakeMode::Offline],
                PUBLIC_OFFLINE,
                "offline",
            ),
            (
                vec![FakeMode::Offline, FakeMode::Timeout, FakeMode::Unsupported],
                PUBLIC_TIMEOUT,
                "expired",
            ),
            (vec![FakeMode::Unsupported], PUBLIC_FAILED, "failed"),
        ] {
            let node = node_with_several(modes.iter().map(|_| honest()).collect()).await;
            node.set_modes(&modes);
            node.enrol_all().await;
            let attempts = Arc::new(LoginAttempts::default());
            let started = node.start(&attempts).await.unwrap();
            let error = finish_now(&attempts, &started).await.unwrap_err();
            assert_eq!(error.to_string(), expected, "{modes:?}");
            assert!(node.calls().iter().all(|c| *c == 1), "{modes:?}");
            let status = attempts.status();
            assert_eq!(status.recent[0].outcome, outcome, "{modes:?}");
            assert!(status.recent[0].identity_id.is_none());
            // One failed login, one step of backoff.
            assert_eq!(lock(&attempts.budget).failures, 1, "{modes:?}");
        }
    }

    #[tokio::test]
    async fn a_signer_whose_identity_is_gone_is_skipped() {
        let node = node_with_several(vec![honest(), honest()]).await;
        node.enrol_all().await;
        node.manager
            .delete(&node.linked[0].record.id)
            .await
            .unwrap();
        let attempts = attempts();
        let started = node.start(&attempts).await.unwrap();
        let finished = finish_now(&attempts, &started).await.unwrap();
        assert_eq!(
            finished.approval.signer.identity_id,
            node.linked[1].record.id
        );
        assert_eq!(node.calls(), [0, 1]);
        // With none left, the same answer as no enrolment.
        node.manager
            .delete(&node.linked[1].record.id)
            .await
            .unwrap();
        let error = node.start(&attempts).await.unwrap_err();
        assert_eq!(error.to_string(), NOT_ENABLED);
        assert_eq!(node.calls(), [0, 1]);
        assert!(attempts.status().recent.len() == 1);
    }

    #[tokio::test]
    async fn a_signer_whose_identity_is_linked_to_another_key_is_skipped() {
        let node = node_with_several(vec![honest(), honest()]).await;
        // The first identity's enrolment names a key it is not (or no
        // longer) linked to, as after a re-link to a different signer.
        node.auth
            .add_login_signer(LoginSigner {
                identity_id: node.linked[0].record.id.clone(),
                pubkey: Keys::generate().public_key().to_hex(),
                added_at: "now".to_string(),
            })
            .await
            .unwrap();
        let attempts = attempts();
        let error = node.start(&attempts).await.unwrap_err();
        assert_eq!(error.to_string(), NOT_ENABLED);
        node.auth
            .add_login_signer(LoginSigner {
                identity_id: node.linked[1].record.id.clone(),
                pubkey: node.linked[1].signer.keys.public_key().to_hex(),
                added_at: "now".to_string(),
            })
            .await
            .unwrap();
        let started = node.start(&attempts).await.unwrap();
        let finished = finish_now(&attempts, &started).await.unwrap();
        assert_eq!(
            finished.approval.signer.identity_id,
            node.linked[1].record.id
        );
        assert_eq!(node.calls(), [0, 1]);
    }

    /// Wait, in real time, until every fake has been asked once.
    async fn until_asked(node: &Several) {
        while node.calls().contains(&0) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn a_signer_removed_while_the_login_waits_cannot_approve_it() {
        // Alone: its approval logs nobody in.
        let node = node_with_several(vec![gated()]).await;
        node.enrol_all().await;
        let attempts = Arc::new(LoginAttempts::default());
        let started = node.start(&attempts).await.unwrap();
        until_asked(&node).await;
        assert!(remove(&node.auth, &node.linked[0].record.id, PASSWORD)
            .await
            .unwrap());
        node.linked[0].signer.release();
        let error = finish_now(&attempts, &started).await.unwrap_err();
        assert_eq!(error.to_string(), PUBLIC_REFUSED);
        assert_eq!(attempts.status().recent[0].outcome, "refused");

        // Beside another: the login waits for the one still enrolled.
        let node = node_with_several(vec![gated(), gated()]).await;
        node.enrol_all().await;
        let attempts = Arc::new(LoginAttempts::default());
        let started = node.start(&attempts).await.unwrap();
        until_asked(&node).await;
        assert!(remove(&node.auth, &node.linked[0].record.id, PASSWORD)
            .await
            .unwrap());
        node.linked[0].signer.release();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(attempts.status().recent[0].outcome, "pending");
        node.linked[1].signer.release();
        let finished = finish_now(&attempts, &started).await.unwrap();
        assert_eq!(
            finished.approval.signer.identity_id,
            node.linked[1].record.id
        );
    }

    #[tokio::test]
    async fn a_login_still_waiting_on_a_signer_at_its_deadline_expires() {
        let node = node_with_several(vec![honest(), gated()]).await;
        node.set_modes(&[FakeMode::Deny]);
        node.enrol_all().await;
        let attempts = Arc::new(LoginAttempts::default());
        let started = node.start(&attempts).await.unwrap();
        until_asked(&node).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        // The denial is in; the second signer never answers.
        assert_eq!(attempts.status().recent[0].outcome, "pending");
        tokio::time::pause();
        let error = loop {
            match finish_cookie(&attempts, &started).await {
                Ok(None) => {}
                Ok(Some(_)) => panic!("approved without a signer"),
                Err(e) => break e,
            }
        };
        // As for one signer: the expiry, or that the attempt is gone if the
        // poll's own timer fires first.
        assert!(
            [EXPIRED, GONE].contains(&error.to_string().as_str()),
            "{error}"
        );
        // Let the attempt's own task, due at the same instant, settle.
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(attempts.status().recent[0].outcome, "expired");
        assert_eq!(lock(&attempts.budget).failures, 1);
    }

    #[tokio::test]
    async fn a_login_waiting_on_several_signers_blocks_them_all_and_nothing_else() {
        let node = node_with_several(vec![gated(), gated(), honest()]).await;
        // The third is linked but not enrolled.
        node.enrol_all().await;
        node.auth
            .remove_login_signer(&node.linked[2].record.id)
            .await
            .unwrap();
        let attempts = Arc::new(LoginAttempts::default());
        node.start(&attempts).await.unwrap();
        let refused = node.start(&attempts).await.unwrap_err();
        assert_eq!(refused.to_string(), ALREADY_WAITING);
        // A refused start asked nobody and spent no budget.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(node.calls(), [1, 1, 0]);
        assert_eq!(lock(&attempts.budget).starts.len(), 1);
        let outcomes: Vec<&str> = attempts.status().recent.iter().map(|r| r.outcome).collect();
        assert_eq!(outcomes, ["pending", "refused-busy"]);
        // Enrolling the third signer is not held up by the login.
        let (attempt_id, _) = enrol_start(
            &attempts,
            &node.auth,
            node.manager.clone(),
            &node.linked[2].record.id,
            PASSWORD,
            "owner-session",
            RELAY,
            "my node",
        )
        .await
        .unwrap();
        let approval = loop {
            if let Some(a) = enrol_finish(&attempts, &attempt_id, "owner-session")
                .await
                .unwrap()
            {
                break a;
            }
        };
        assert_eq!(approval.signer.identity_id, node.linked[2].record.id);
    }
}
