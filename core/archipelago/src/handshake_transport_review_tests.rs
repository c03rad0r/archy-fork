//! exclusive94 regressions. Authored UNRUN: no compile/runtime pass claimed.
use super::tests::{fixture, next, notice};
use super::*;

const RELAY: &str = "wss://relay.invalid";
const OTHER: &str = "wss://other.invalid";
#[test]
fn partial_signed_result_without_eose_is_not_success() {
    let poll = IdentityTransport::default().begin().unwrap();
    expected(&poll);
    let keys =
        nostr_sdk::Keys::parse("0000000000000000000000000000000000000000000000000000000000000001")
            .unwrap();
    let event = nostr_sdk::EventBuilder::text_note("partial result")
        .sign_with_keys(&keys)
        .unwrap();
    let (mut rx, _) = fixture(
        &poll,
        vec![Message::Text(format!(
            "[\"EVENT\",\"sub\",{}]",
            event.as_json()
        ))],
    );
    delivered(&poll, &mut rx, RELAY).unwrap();
    // Event-only SDK consumer can terminate here on its own shorter timeout.
    poll.seal();
    assert!(matches!(next(&mut rx), Poll::Ready(None)));
    assert_eq!(poll.finish(), Err(Failure::SubscriptionIncomplete));
}

#[test]
fn duplicate_eose_and_late_refusal_cannot_complete_another_relay() {
    for text in [
        "[\"EOSE\",\"sub\"]",
        "[\"CLOSED\",\"sub\",\"auth-required: no\"]",
    ] {
        let poll = IdentityTransport::default().begin().unwrap();
        expected(&poll);
        let (mut rx, _) = fixture(
            &poll,
            vec![
                Message::Text("[\"EOSE\",\"sub\"]".into()),
                Message::Text(text.into()),
            ],
        );
        delivered(&poll, &mut rx, RELAY).unwrap();
        if text.contains("CLOSED") {
            assert!(matches!(next(&mut rx), Poll::Ready(Some(Err(_)))));
            assert_eq!(poll.finish(), Err(Failure::ParserRefused));
        } else {
            assert_eq!(
                delivered(&poll, &mut rx, RELAY),
                Err(Failure::UnexpectedSubscription)
            );
        }
    }
}

#[test]
fn expectation_identifier_allocation_is_bounded_before_copy() {
    let poll = IdentityTransport::default().begin().unwrap();
    let oversized = "x".repeat(RAW_LIMIT);
    assert_eq!(
        poll.expect_subscriptions(&[(RELAY, &oversized)]),
        Err(Failure::InvalidExpectations)
    );
    assert!(poll.0.state.lock().unwrap().subscriptions.is_empty());
}
fn expected(poll: &PollTransport) {
    poll.expect_subscriptions(&[(RELAY, "sub"), (OTHER, "sub")])
        .unwrap();
}
fn delivered(poll: &PollTransport, rx: &mut BoundedStream, relay: &str) -> Result<(), Failure> {
    let Poll::Ready(Some(Ok(Message::Text(text)))) = next(rx) else {
        panic!("missing Text")
    };
    poll.acknowledge_sdk_message(relay, &RelayMessage::from_json(text).unwrap())
}

#[test]
fn acked_notice_and_silent_sdk_timeout_cannot_complete_subscription() {
    let poll = IdentityTransport::default().begin().unwrap();
    expected(&poll);
    let (mut rx, _) = fixture(&poll, vec![notice()]);
    delivered(&poll, &mut rx, RELAY).unwrap();
    poll.seal();
    assert!(matches!(next(&mut rx), Poll::Ready(None)));
    assert_eq!(poll.finish(), Err(Failure::SubscriptionIncomplete));
}

#[test]
fn eose_is_required_for_each_exact_relay_and_subscription() {
    let poll = IdentityTransport::default().begin().unwrap();
    expected(&poll);
    let (mut rx, _) = fixture(&poll, vec![Message::Text("[\"EOSE\",\"sub\"]".into()); 2]);
    delivered(&poll, &mut rx, RELAY).unwrap();
    delivered(&poll, &mut rx, OTHER).unwrap();
    poll.seal();
    assert!(matches!(next(&mut rx), Poll::Ready(None)));
    assert!(poll.finish().is_ok());
}

#[test]
fn partial_relay_completion_is_not_success() {
    let poll = IdentityTransport::default().begin().unwrap();
    expected(&poll);
    let (mut rx, _) = fixture(&poll, vec![Message::Text("[\"EOSE\",\"sub\"]".into())]);
    delivered(&poll, &mut rx, RELAY).unwrap();
    poll.seal();
    assert!(matches!(next(&mut rx), Poll::Ready(None)));
    assert_eq!(poll.finish(), Err(Failure::SubscriptionIncomplete));
}

#[test]
fn setup_refusal_and_per_relay_deadline_are_sticky() {
    for reason in [Failure::SubscriptionRefused, Failure::Timeout] {
        let poll = IdentityTransport::default().begin().unwrap();
        expected(&poll);
        assert_eq!(poll.subscription_failed(RELAY, "sub", reason), Err(reason));
        poll.seal();
        assert_eq!(poll.finish(), Err(reason));
    }
}

#[test]
fn closed_without_auth_and_negative_ok_are_refused_before_sdk() {
    for text in [
        "[\"CLOSED\",\"sub\",\"auth-required: authenticate\"]".to_owned(),
        "[\"CLOSED\",\"sub\",\"error: refused\"]".to_owned(),
        format!("[\"OK\",\"{}\",false,\"blocked\"]", "00".repeat(32)),
    ] {
        let poll = IdentityTransport::default().begin().unwrap();
        expected(&poll);
        let (mut rx, _) = fixture(&poll, vec![Message::Text(text)]);
        assert!(matches!(next(&mut rx), Poll::Ready(Some(Err(_)))));
        assert_eq!(poll.finish(), Err(Failure::ParserRefused));
    }
}

#[test]
fn wrong_relay_or_subscription_cannot_pay_completion_obligation() {
    for (relay, text) in [
        ("wss://foreign.invalid", "[\"EOSE\",\"sub\"]"),
        (RELAY, "[\"EOSE\",\"wrong\"]"),
    ] {
        let poll = IdentityTransport::default().begin().unwrap();
        expected(&poll);
        let (mut rx, _) = fixture(&poll, vec![Message::Text(text.into())]);
        assert_eq!(
            delivered(&poll, &mut rx, relay),
            Err(Failure::UnexpectedSubscription)
        );
        assert_eq!(poll.finish(), Err(Failure::UnexpectedSubscription));
    }
}

#[test]
fn expectations_are_bounded_nonempty_unique_and_frozen() {
    for entries in [
        vec![],
        vec![(RELAY, "sub"); QUEUED_MESSAGES + 1],
        vec![(RELAY, "sub"); 2],
    ] {
        let poll = IdentityTransport::default().begin().unwrap();
        assert!(poll.expect_subscriptions(&entries).is_err());
    }
    let poll = IdentityTransport::default().begin().unwrap();
    expected(&poll);
    assert!(poll
        .expect_subscriptions(&[(RELAY, "replacement")])
        .is_err());
    let poll = IdentityTransport::default().begin().unwrap();
    let (_rx, _) = fixture(&poll, vec![]);
    assert!(poll.expect_subscriptions(&[(RELAY, "late")]).is_err());
}

#[test]
fn seal_after_raw_read_latches_lost_admission() {
    let poll = IdentityTransport::default().begin().unwrap();
    let (mut rx, _) = fixture(&poll, vec![notice()]);
    let other = poll.clone();
    rx.after_read = Some(Box::new(move || {
        std::thread::spawn(move || other.seal()).join().unwrap();
    }));
    assert!(matches!(next(&mut rx), Poll::Ready(Some(Err(_)))));
    drop(rx);
    assert_eq!(poll.stats().admitted_messages, 1);
    assert_eq!(poll.stats().workers, 0);
    assert_eq!(poll.stats().queued, 0);
    assert_eq!(poll.finish(), Err(Failure::Undrained));
}

#[test]
fn seal_after_validation_latches_lost_admission() {
    let poll = IdentityTransport::default().begin().unwrap();
    let (mut rx, _) = fixture(&poll, vec![notice()]);
    let other = poll.clone();
    rx.after_validation = Some(Box::new(move || {
        std::thread::spawn(move || other.seal()).join().unwrap();
    }));
    assert!(matches!(next(&mut rx), Poll::Ready(Some(Err(_)))));
    drop(rx);
    assert_eq!(poll.stats().admitted_messages, 1);
    assert_eq!(poll.stats().workers, 0);
    assert_eq!(poll.stats().queued, 0);
    assert_eq!(poll.finish(), Err(Failure::Undrained));
}
