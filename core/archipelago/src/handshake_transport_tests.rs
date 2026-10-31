//! Executable Rust regression source. UNRUN under current execution gate.
use super::*;
use futures_util::task::noop_waker_ref;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture {
    input: std::collections::VecDeque<Result<Message, async_wsocket::Error>>,
    reads: Arc<AtomicUsize>,
}
impl Stream for Fixture {
    type Item = Result<Message, async_wsocket::Error>;
    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        match self.input.pop_front() {
            Some(item) => Poll::Ready(Some(item)),
            None => Poll::Pending,
        }
    }
}
impl Sink<Message> for Fixture {
    type Error = async_wsocket::Error;
    fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
    fn start_send(self: Pin<&mut Self>, _: Message) -> Result<(), Self::Error> {
        Ok(())
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
}
pub(super) fn notice() -> Message {
    Message::Text("[\"NOTICE\",\"ok\"]".into())
}
pub(super) fn fixture(
    poll: &PollTransport,
    messages: Vec<Message>,
) -> (BoundedStream, Arc<AtomicUsize>) {
    let reads = Arc::new(AtomicUsize::new(0));
    let raw = Fixture {
        input: messages.into_iter().map(Ok).collect(),
        reads: reads.clone(),
    };
    let (assembly, ready, guard) = poll.begin_connect().unwrap();
    let (_, rx) = poll.attach(Box::new(raw), assembly, ready, guard).unwrap();
    (rx, reads)
}
pub(super) fn next(rx: &mut BoundedStream) -> Poll<Option<Result<Message, TransportError>>> {
    Pin::new(rx).poll_next(&mut Context::from_waker(noop_waker_ref()))
}

#[test]
fn reservations_precede_underlying_poll_and_survive_pending() {
    let poll = IdentityTransport::default().begin().unwrap();
    let (mut rx, reads) = fixture(&poll, vec![]);
    assert_eq!(poll.stats().queued, 2); // assembly plus next delivery
    assert!(next(&mut rx).is_pending());
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(poll.stats().queued_bytes, 2 * RAW_LIMIT);
    poll.fail(Failure::Timeout);
    assert!(matches!(next(&mut rx), Poll::Ready(Some(Err(_)))));
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    drop(rx);
    assert_eq!(poll.stats().queued, 0);
    assert_eq!(poll.finish(), Err(Failure::Timeout));
}

#[test]
fn aggregate_workers_span_sdk_yield_until_next_poll() {
    let poll = IdentityTransport::default().begin().unwrap();
    poll.expect_subscriptions(&[("wss://relay.invalid", "sub")])
        .unwrap();
    let (mut a, _) = fixture(&poll, vec![notice()]);
    let (mut b, _) = fixture(&poll, vec![notice()]);
    let (mut c, _) = fixture(&poll, vec![notice()]);
    assert!(matches!(next(&mut a), Poll::Ready(Some(Ok(_)))));
    assert!(matches!(next(&mut b), Poll::Ready(Some(Ok(_)))));
    assert!(next(&mut c).is_pending());
    assert_eq!(poll.stats().workers, 2);
    assert_eq!(poll.stats().queued, 4); // three assembly slots and C's raw message
    assert!(next(&mut a).is_pending());
    assert!(matches!(next(&mut c), Poll::Ready(Some(Ok(_)))));
    assert_eq!(poll.stats().workers, 2);
    let notice = RelayMessage::from_json("[\"NOTICE\",\"ok\"]").unwrap();
    poll.acknowledge_sdk_message("wss://relay.invalid", &notice)
        .unwrap();
    poll.acknowledge_sdk_message("wss://relay.invalid", &notice)
        .unwrap();
    poll.acknowledge_sdk_message("wss://relay.invalid", &notice)
        .unwrap();
    poll.seal();
    assert!(matches!(next(&mut b), Poll::Ready(None)));
    assert!(matches!(next(&mut c), Poll::Ready(None)));
    assert!(matches!(next(&mut a), Poll::Ready(None)));
    assert_eq!(poll.stats().admitted_messages, 3);
    assert_eq!(poll.finish(), Err(Failure::SubscriptionIncomplete));
}

#[test]
fn exhaustion_refuses_before_allocating_or_reading() {
    let poll = IdentityTransport::default().begin().unwrap();
    let mut connections = Vec::new();
    for _ in 0..25 {
        connections.push(fixture(&poll, vec![]));
    }
    assert_eq!(poll.stats().queued_bytes, QUEUED_BYTES);
    assert!(matches!(poll.begin_connect(), Err(Failure::QueueOverflow)));
    assert!(connections
        .iter()
        .all(|(_, reads)| reads.load(Ordering::SeqCst) == 0));
    drop(connections);
    assert_eq!(poll.finish(), Err(Failure::QueueOverflow));
}

#[test]
fn overflow_is_sticky_and_no_success_receipt_exists() {
    let identity = IdentityTransport::default();
    let poll = identity.begin().unwrap();
    let (mut rx, _) = fixture(&poll, vec![Message::Text(" ".repeat(RAW_LIMIT + 1))]);
    assert!(matches!(next(&mut rx), Poll::Ready(Some(Err(_)))));
    poll.fail(Failure::Disconnected);
    poll.seal();
    assert_eq!(poll.finish(), Err(Failure::MessageOverflow));
    assert!(identity.begin().is_err()); // failed old poll still alive
    drop(rx);
    drop(poll);
    assert!(identity.begin().is_ok());
}

#[test]
fn message_fifty_one_cannot_reach_sdk() {
    let poll = IdentityTransport::default().begin().unwrap();
    let (mut rx, _) = fixture(&poll, vec![notice(); 51]);
    for _ in 0..50 {
        assert!(matches!(next(&mut rx), Poll::Ready(Some(Ok(_)))));
    }
    assert!(matches!(next(&mut rx), Poll::Ready(Some(Err(_)))));
    assert_eq!(poll.finish(), Err(Failure::AdmissionOverflow));
}

#[test]
fn parser_depth_and_signature_refusals_are_fail_closed() {
    for text in [
        "not JSON".to_string(),
        format!("{}0{}", "[".repeat(17), "]".repeat(17)),
    ] {
        let poll = IdentityTransport::default().begin().unwrap();
        let (mut rx, _) = fixture(&poll, vec![Message::Text(text)]);
        assert!(matches!(next(&mut rx), Poll::Ready(Some(Err(_)))));
        assert_eq!(poll.finish(), Err(Failure::ParserRefused));
    }
}

#[test]
fn cancellation_with_active_sdk_worker_is_not_success() {
    let poll = IdentityTransport::default().begin().unwrap();
    let (mut rx, _) = fixture(&poll, vec![notice()]);
    assert!(matches!(next(&mut rx), Poll::Ready(Some(Ok(_)))));
    poll.seal();
    drop(rx);
    assert_eq!(poll.finish(), Err(Failure::WorkerCancelled));
}

#[test]
fn application_work_uses_same_authority_and_explicit_completion() {
    let poll = IdentityTransport::default().begin().unwrap();
    let a = poll.try_application_work().unwrap();
    let b = poll.try_application_work().unwrap();
    assert!(poll.try_application_work().is_err());
    assert_eq!(poll.stats().workers, 2);
    a.complete();
    b.complete();
    poll.seal();
    assert_eq!(poll.stats().workers, 0);
    assert_eq!(poll.finish(), Err(Failure::SubscriptionIncomplete));
}

#[test]
fn lag_or_external_refusal_survives_eose_and_cleanup() {
    let poll = IdentityTransport::default().begin().unwrap();
    let (mut rx, _) = fixture(&poll, vec![Message::Text("[\"EOSE\",\"sub\"]".into())]);
    assert!(matches!(next(&mut rx), Poll::Ready(Some(Ok(_)))));
    poll.fail(Failure::BroadcastLag);
    assert!(matches!(next(&mut rx), Poll::Ready(Some(Err(_)))));
    assert_eq!(poll.finish(), Err(Failure::BroadcastLag));
}

#[test]
fn completion_requires_quiescence_and_seal() {
    let poll = IdentityTransport::default().begin().unwrap();
    assert_eq!(poll.finish(), Err(Failure::NotQuiescent));
    poll.seal();
    assert_eq!(poll.finish(), Err(Failure::SubscriptionIncomplete));
}

#[test]
fn sdk_swallowed_refusal_blocks_completion_without_ack() {
    let poll = IdentityTransport::default().begin().unwrap();
    let (mut rx, _) = fixture(&poll, vec![notice()]);
    assert!(matches!(next(&mut rx), Poll::Ready(Some(Ok(_)))));
    // SDK receiver returned but emitted no Message notification (refusal).
    assert!(next(&mut rx).is_pending());
    poll.seal();
    assert!(matches!(next(&mut rx), Poll::Ready(None)));
    assert_eq!(poll.finish(), Err(Failure::ParserRefused));
    let notice = RelayMessage::from_json("[\"NOTICE\",\"ok\"]").unwrap();
    assert!(poll
        .acknowledge_sdk_message("wss://relay.invalid", &notice)
        .is_err()); // cannot clear failure later
}

#[test]
fn forged_signature_is_refused_before_sdk_delivery() {
    let keys =
        nostr_sdk::Keys::parse("0000000000000000000000000000000000000000000000000000000000000001")
            .unwrap();
    let event = nostr_sdk::EventBuilder::text_note("fixture")
        .sign_with_keys(&keys)
        .unwrap();
    let good = format!("[\"EVENT\",\"sub\",{}]", event.as_json());
    assert!(validate(&Message::Text(good)));
    let mut forged: serde_json::Value = serde_json::from_str(&event.as_json()).unwrap();
    forged["sig"] = serde_json::Value::String("00".repeat(64));
    assert!(!validate(&Message::Text(format!(
        "[\"EVENT\",\"sub\",{forged}]"
    ))));
}

#[tokio::test]
async fn deadline_cancels_operation_and_sticks() {
    let poll = IdentityTransport::default().begin().unwrap();
    let result: Result<(), Failure> = poll
        .bounded(Duration::from_millis(1), std::future::pending())
        .await;
    assert_eq!(result, Err(Failure::Timeout));
    assert_eq!(poll.finish(), Err(Failure::Timeout));
}

#[test]
fn sdk_background_authentication_cannot_bypass_workers() {
    assert!(!validate(&Message::Text("[\"AUTH\",\"challenge\"]".into())));
}

#[test]
fn builder_accepts_real_transport_hook() {
    let poll = IdentityTransport::default().begin().unwrap();
    let _client = nostr_sdk::Client::builder()
        .websocket_transport(poll)
        .build();
}
