use super::*;
use crate::content_lightning::published_reservation::ReservationOutcome;

async fn setup(
    published: bool,
) -> (
    Fixture,
    Journal,
    AuthenticatedCreation,
    SignedAdmissionRequest,
    String,
) {
    let mut f = Fixture::new().await;
    let preparation = preparation_request(&f);
    let mut journal = Journal::open(f._root.path()).await.unwrap();
    let hash = if published {
        journal
            .prepare_published_seller(&authenticated(&f, &preparation), &info())
            .unwrap()
            .payment_hash
    } else {
        journal
            .prepare_seller_rental_network(preparation.binding(), preparation.network(), &info())
            .unwrap()
            .payment_hash
    };
    f.request.prepared_payment_hash = hash;
    let original = f.authenticated();
    let request = f
        .intent()
        .sign(Action::Admit, 1000, [7; 32], &f.pin, &f.seller)
        .unwrap();
    let service = NodeIdentity::load_or_create(&f._root.path().join("service-key"))
        .await
        .unwrap()
        .pubkey_hex();
    (f, journal, original, request, service)
}
fn reservation_path(f: &Fixture) -> std::path::PathBuf {
    f._root.path().join("content-lightning").join(format!(
        "published-reservation-{}.json",
        f.request.binding.id
    ))
}

#[tokio::test]
async fn reservation_is_durable_once_and_duplicate_nonce_or_reopen_never_mints_another_token() {
    let (f, mut journal, original, request, service) = setup(true).await;
    let outcome = journal
        .reserve_published_admission(&original, &request, &f.pin, &f.seller, &service, 1000)
        .unwrap();
    let ReservationOutcome::Fresh(token) = outcome else {
        panic!("first reservation must be fresh")
    };
    assert_eq!(token.request_bytes(), serde_json::to_vec(&request).unwrap());
    assert_eq!(
        token.request_commitment(),
        request.request_commitment(&f.pin, &f.seller).unwrap()
    );
    let saved = std::fs::read(reservation_path(&f)).unwrap();
    let another = f
        .intent()
        .sign(Action::Admit, 1000, [8; 32], &f.pin, &f.seller)
        .unwrap();
    assert!(matches!(
        journal
            .reserve_published_admission(&original, &another, &f.pin, &f.seller, &service, 1000)
            .unwrap(),
        ReservationOutcome::RecoveryOnly
    ));
    assert_eq!(saved, std::fs::read(reservation_path(&f)).unwrap());
    drop(token);
    drop(journal);
    let mut journal = Journal::open(f._root.path()).await.unwrap();
    // Even a historically old proof can only classify retained history, not
    // regenerate a fresh reservation after the live token was lost.
    assert!(matches!(
        journal
            .reserve_published_admission(&original, &request, &f.pin, &f.seller, &service, 2000)
            .unwrap(),
        ReservationOutcome::RecoveryOnly
    ));
    assert_eq!(saved, std::fs::read(reservation_path(&f)).unwrap());
}

#[tokio::test]
async fn reservation_refuses_legacy_incomplete_stale_and_noncanonical_requests_before_write() {
    let (f, mut journal, original, request, service) = setup(false).await;
    assert!(journal
        .reserve_published_admission(&original, &request, &f.pin, &f.seller, &service, 1000)
        .is_err());
    assert!(!reservation_path(&f).exists());
    let (f, mut journal, original, request, service) = setup(true).await;
    assert!(journal
        .reserve_published_admission(&original, &request, &f.pin, &f.seller, &service, 2000)
        .is_err());
    for (field, value) in [
        ("nonce", serde_json::json!("A".repeat(64))),
        ("signature", serde_json::json!("0".repeat(128))),
        ("version", serde_json::json!(2)),
    ] {
        let mut malformed = serde_json::to_value(&request).unwrap();
        malformed[field] = value;
        let malformed: SignedAdmissionRequest = serde_json::from_value(malformed).unwrap();
        assert!(journal
            .reserve_published_admission(&original, &malformed, &f.pin, &f.seller, &service, 1000)
            .is_err());
    }
    let mut malformed = serde_json::to_value(&request).unwrap();
    malformed["intent"]["version"] = serde_json::json!(2);
    let malformed: SignedAdmissionRequest = serde_json::from_value(malformed).unwrap();
    assert!(malformed.request_commitment(&f.pin, &f.seller).is_err());
    let mut extra = serde_json::to_value(&request).unwrap();
    extra["dispatch"] = serde_json::json!(true);
    assert!(serde_json::from_value::<SignedAdmissionRequest>(extra).is_err());
    let lookup = f
        .intent()
        .sign(Action::Lookup, 1000, [8; 32], &f.pin, &f.seller)
        .unwrap();
    assert!(journal
        .reserve_published_admission(&original, &lookup, &f.pin, &f.seller, &service, 1000)
        .is_err());
    assert!(journal
        .reserve_published_admission(
            &original,
            &request,
            &f.pin,
            &f.seller,
            &f.seller.pubkey_hex(),
            1000
        )
        .is_err());
    rewrite_payload(&marker(&f), |p| {
        p["state"] = serde_json::json!({"phase":"pending"})
    });
    assert!(journal
        .reserve_published_admission(&original, &request, &f.pin, &f.seller, &service, 1000)
        .is_err());
    assert!(!reservation_path(&f).exists());
}

#[tokio::test]
async fn reservation_refuses_changed_complete_original_request_and_service_key() {
    let (mut f, mut journal, original, request, service) = setup(true).await;
    assert!(matches!(
        journal
            .reserve_published_admission(&original, &request, &f.pin, &f.seller, &service, 1000)
            .unwrap(),
        ReservationOutcome::Fresh(_)
    ));
    let saved = std::fs::read(reservation_path(&f)).unwrap();
    assert!(journal
        .reserve_published_admission(
            &original,
            &request,
            &f.pin,
            &f.seller,
            &"f".repeat(64),
            1000
        )
        .is_err());
    let changed_publication = "f".repeat(64);
    assert_ne!(f.request.publication_event_id, changed_publication);
    f.request.publication_event_id = changed_publication;
    let changed = f.authenticated();
    assert!(journal
        .reserve_published_admission(&changed, &request, &f.pin, &f.seller, &service, 1000)
        .is_err());
    let changed_request = f
        .intent()
        .sign(Action::Admit, 1000, [9; 32], &f.pin, &f.seller)
        .unwrap();
    assert!(journal
        .reserve_published_admission(
            &changed,
            &changed_request,
            &f.pin,
            &f.seller,
            &service,
            1000
        )
        .is_err());
    assert_eq!(saved, std::fs::read(reservation_path(&f)).unwrap());
}

#[tokio::test]
async fn reservation_rejects_tampered_signed_bytes_and_unknown_phase_fields_without_repair() {
    let (f, mut journal, original, request, service) = setup(true).await;
    journal
        .reserve_published_admission(&original, &request, &f.pin, &f.seller, &service, 1000)
        .unwrap();
    let path = reservation_path(&f);
    let saved = std::fs::read(&path).unwrap();
    rewrite_payload(&path, |p| {
        p["state"] = serde_json::json!({"phase":"reserved","dispatch":true})
    });
    assert!(journal
        .reserve_published_admission(&original, &request, &f.pin, &f.seller, &service, 1000)
        .is_err());
    std::fs::write(&path, &saved).unwrap();
    rewrite_payload(&path, |p| {
        let mut wire: serde_json::Value =
            serde_json::from_str(p["signed_request_json"].as_str().unwrap()).unwrap();
        wire["nonce"] = serde_json::json!("8".repeat(64));
        let parsed: SignedAdmissionRequest = serde_json::from_value(wire).unwrap();
        let bytes = serde_json::to_string(&parsed).unwrap();
        p["request_bytes_sha256"] =
            serde_json::json!(hex::encode(Sha256::digest(bytes.as_bytes())));
        p["signed_request_json"] = serde_json::json!(bytes);
    });
    let damaged = std::fs::read(&path).unwrap();
    assert!(journal
        .reserve_published_admission(&original, &request, &f.pin, &f.seller, &service, 1000)
        .is_err());
    assert_eq!(damaged, std::fs::read(&path).unwrap());
}

#[tokio::test]
async fn separate_open_contention_preserves_exactly_one_reservation_and_winner_on_reopen() {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::{oneshot, Barrier};
    use tokio::time::timeout;
    // Compile-time API regression checks: these exact function-pointer types
    // require mutable receivers rather than an accidentally restored &Journal.
    let _: fn(
        &mut Journal,
        &preparation::AuthenticatedPreparation,
        &serde_json::Value,
    ) -> anyhow::Result<crate::content_lightning::Status> = Journal::prepare_published_seller;
    let _: fn(
        &mut Journal,
        &AuthenticatedCreation,
        &SignedAdmissionRequest,
        &InstallationPin,
        &NodeIdentity,
        &str,
        u64,
    ) -> anyhow::Result<ReservationOutcome> = Journal::reserve_published_admission;
    let bound = Duration::from_secs(5);
    let (f, mut first, original, request, service) = setup(true).await;
    let f = Arc::new(f);

    // Deterministic kernel oracle: a separately opened descriptor cannot lock
    // while the first actual Journal holds its lock. No scheduling sleep is
    // used as the sole evidence that the first handle excludes another open.
    let probe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(f._root.path().join("content-lightning/.lock"))
        .unwrap();
    assert_eq!(
        unsafe { libc::flock(probe.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        -1
    );
    let error = std::io::Error::last_os_error().raw_os_error();
    assert!(matches!(error, Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN));
    drop(probe);

    let start = Arc::new(Barrier::new(2));
    let other_start = start.clone();
    let other_f = f.clone();
    let other_service = service.clone();
    let (attempting_tx, attempting_rx) = oneshot::channel();
    let (acquired_tx, mut acquired_rx) = oneshot::channel();
    let other = tokio::spawn(async move {
        other_start.wait().await;
        attempting_tx.send(()).unwrap();
        let mut second = Journal::open(other_f._root.path()).await.unwrap();
        acquired_tx.send(()).unwrap();
        let other_original = other_f.authenticated();
        let other_request = other_f
            .intent()
            .sign(Action::Admit, 1000, [8; 32], &other_f.pin, &other_f.seller)
            .unwrap();
        let other_commitment = other_request
            .request_commitment(&other_f.pin, &other_f.seller)
            .unwrap();
        let result = second
            .reserve_published_admission(
                &other_original,
                &other_request,
                &other_f.pin,
                &other_f.seller,
                &other_service,
                1000,
            )
            .unwrap();
        (
            matches!(result, ReservationOutcome::RecoveryOnly),
            other_commitment,
            std::fs::read(reservation_path(&other_f)).unwrap(),
        )
    });
    timeout(bound, start.wait())
        .await
        .expect("second actor did not reach barrier");
    timeout(bound, attempting_rx)
        .await
        .expect("second actor did not attempt open")
        .unwrap();
    assert!(
        timeout(Duration::from_millis(50), &mut acquired_rx)
            .await
            .is_err(),
        "separate Journal acquired before first released its lock"
    );

    let ReservationOutcome::Fresh(winner) = first
        .reserve_published_admission(&original, &request, &f.pin, &f.seller, &service, 1000)
        .unwrap()
    else {
        panic!("first locked actor must be the sole fresh reservation")
    };
    let winner_commitment = winner.request_commitment().to_owned();
    let saved = std::fs::read(reservation_path(&f)).unwrap();
    assert_eq!(
        winner.request_bytes(),
        serde_json::to_vec(&request).unwrap()
    );
    drop(first); // permits the blocked independent Journal to proceed
    timeout(bound, &mut acquired_rx)
        .await
        .expect("second open did not finish")
        .unwrap();
    let (recovery_only, loser_commitment, observed) = timeout(bound, other)
        .await
        .expect("second actor did not finish")
        .unwrap();
    assert!(
        recovery_only,
        "contending actor must never get a second live reservation"
    );
    assert_ne!(winner_commitment, loser_commitment);
    assert_eq!(
        saved, observed,
        "loser overwrote the winner's exact request/association"
    );
    drop(winner);
    let mut reopened = timeout(bound, Journal::open(f._root.path()))
        .await
        .expect("reopen did not finish")
        .unwrap();
    assert!(matches!(
        reopened
            .reserve_published_admission(&original, &request, &f.pin, &f.seller, &service, 2000)
            .unwrap(),
        ReservationOutcome::RecoveryOnly
    ));
    assert_eq!(saved, std::fs::read(reservation_path(&f)).unwrap());
}
