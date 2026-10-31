//! Actual tokio-tungstenite codec feeding the actual aggregate stream over bounded
//! in-memory I/O. No server/socket/network needed. UNRUN under current gate.
use super::*;
use futures_util::{FutureExt, StreamExt};
use tokio::io::AsyncWriteExt;
use tokio_tungstenite_026::{
    tungstenite::{protocol::Role, Message as NativeMessage},
    WebSocketStream as NativeStream,
};

struct CodecSocket(NativeStream<tokio::io::DuplexStream>);
impl Stream for CodecSocket {
    type Item = Result<Message, async_wsocket::Error>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.0).poll_next(cx).map(|item| {
            item.map(|r| {
                r.map(|m| match m {
                    NativeMessage::Text(t) => Message::Text(t.to_string()),
                    NativeMessage::Binary(b) => Message::Binary(b.to_vec()),
                    NativeMessage::Ping(b) => Message::Ping(b.to_vec()),
                    NativeMessage::Pong(b) => Message::Pong(b.to_vec()),
                    NativeMessage::Close(c) => Message::Close(c.map(Into::into)),
                    NativeMessage::Frame(_) => unreachable!(),
                })
                .map_err(Into::into)
            })
        })
    }
}
impl Sink<Message> for CodecSocket {
    type Error = async_wsocket::Error;
    fn poll_ready(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Pin::new(&mut self.0).poll_ready(cx).map_err(Into::into)
    }
    fn start_send(mut self: Pin<&mut Self>, m: Message) -> Result<(), Self::Error> {
        Pin::new(&mut self.0)
            .start_send(m.into())
            .map_err(Into::into)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Pin::new(&mut self.0).poll_flush(cx).map_err(Into::into)
    }
    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Pin::new(&mut self.0).poll_close(cx).map_err(Into::into)
    }
}
fn frame(fin: bool, opcode: u8, body: &[u8]) -> Vec<u8> {
    let mut b = vec![(if fin { 128 } else { 0 }) | opcode];
    if body.len() < 126 {
        b.push(body.len() as u8);
    } else {
        b.push(126);
        b.extend_from_slice(&(body.len() as u16).to_be_bytes());
    }
    b.extend_from_slice(body);
    b
}
#[tokio::test]
async fn actual_fragmented_codec_overflow_poisons_aggregate_transport() {
    let poll = IdentityTransport::default().begin().unwrap();
    let (assembly, ready, guard) = poll.begin_connect().unwrap();
    let (mut producer, consumer) = tokio::io::duplex(65536);
    let socket = NativeStream::from_raw_socket(
        consumer,
        Role::Client,
        Some(async_wsocket::native::d4::config()),
    )
    .await;
    let (_tx, mut rx) = poll
        .attach(Box::new(CodecSocket(socket)), assembly, ready, guard)
        .unwrap();
    let mut bytes = frame(false, 1, &vec![b'x'; 20000]);
    bytes.extend(frame(true, 9, b"ping"));
    bytes.extend(frame(true, 0, &vec![b'x'; 20000]));
    producer.write_all(&bytes).await.unwrap();
    assert!(matches!(rx.next().await, Some(Ok(Message::Ping(_)))));
    assert_eq!(poll.stats().workers, 1);
    assert_eq!(poll.stats().queued, 1); // incomplete fragmented message remains reserved
    assert!(matches!(rx.next().await, Some(Err(_))));
    let mut old_cursor = 7;
    if poll.finish().is_ok() {
        old_cursor = 8;
    }
    assert_eq!(old_cursor, 7);
    drop(rx);
    drop(producer);
    assert_eq!(poll.stats().queued, 0);
    assert_eq!(poll.stats().workers, 0);
}
#[tokio::test]
async fn cancelling_entire_operation_is_sticky_even_without_a_worker() {
    let poll = IdentityTransport::default().begin().unwrap();
    let mut operation = Box::pin(poll.bounded(
        Duration::from_secs(1),
        std::future::pending::<Result<(), Failure>>(),
    ));
    assert!((&mut operation).now_or_never().is_none());
    drop(operation);
    poll.seal();
    assert_eq!(poll.finish(), Err(Failure::WorkerCancelled));
}
