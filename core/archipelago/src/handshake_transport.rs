//! Dedicated native handshake transport. Not a replacement for the general Nostr client.
//! Requires the separately reviewed async-wsocket/tungstenite narrow patches in this packet.
//! No application cursor is stored here: only finish() can issue a clean transport receipt.
#![cfg(not(target_arch = "wasm32"))]
use async_wsocket::{ConnectionMode, Message};
use futures_util::{task::AtomicWaker, Sink, Stream};
use nostr_sdk::pool::transport::{
    error::TransportError,
    websocket::{WebSocketSink, WebSocketStream, WebSocketTransport},
};
use nostr_sdk::{util::BoxedFuture, JsonUtil, RelayMessage, Url};
use std::{
    fmt,
    pin::Pin,
    sync::{Arc, Mutex, Weak},
    task::{Context, Poll},
    time::Duration,
};

pub const RAW_LIMIT: usize = 32768;
pub const QUEUED_MESSAGES: usize = 50;
pub const QUEUED_BYTES: usize = 1638400;
pub const WORKERS: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    PollAlreadyActive,
    QueueOverflow,
    MessageOverflow,
    AdmissionOverflow,
    Transport,
    Disconnected,
    Timeout,
    ParserRefused,
    BroadcastLag,
    WorkerCancelled,
    ConnectCancelled,
    Undrained,
    NotQuiescent,
    Sealed,
    SubscriptionIncomplete,
    SubscriptionRefused,
    UnexpectedSubscription,
    InvalidExpectations,
}
impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "handshake transport: {self:?}")
    }
}
impl std::error::Error for Failure {}
fn error(f: Failure) -> TransportError {
    TransportError::backend(f)
}

/// Store ONE instance beside the identity's existing poll gate, not per relay/RPC.
#[derive(Debug, Default)]
pub struct IdentityTransport(Mutex<Weak<Shared>>);
impl IdentityTransport {
    pub fn begin(&self) -> Result<PollTransport, Failure> {
        let mut current = self.0.lock().unwrap();
        if current.upgrade().is_some() {
            return Err(Failure::PollAlreadyActive);
        }
        let shared = Arc::new(Shared::default());
        *current = Arc::downgrade(&shared);
        Ok(PollTransport(shared))
    }
}
#[derive(Debug, Default)]
struct State {
    failure: Option<Failure>,
    sealed: bool,
    queued: usize,
    workers: usize,
    admitted: usize,
    awaiting_sdk: usize,
    outgoing: usize,
    connecting: usize,
    started: usize,
    connections: Vec<Weak<Connection>>,
    subscriptions: Vec<SubscriptionCompletion>,
}
#[derive(Debug)]
struct SubscriptionCompletion {
    relay: String,
    subscription: String,
    eose: bool,
}
#[derive(Debug, Default)]
struct Shared {
    state: Mutex<State>,
}
impl Shared {
    fn wake(&self) {
        let connections = self.state.lock().unwrap().connections.clone();
        for c in connections.into_iter().filter_map(|c| c.upgrade()) {
            c.waker.wake();
        }
    }
    fn stopped(&self) -> Option<Failure> {
        let s = self.state.lock().unwrap();
        s.failure.or(if s.sealed {
            Some(Failure::Sealed)
        } else {
            None
        })
    }
    fn fail(&self, reason: Failure) {
        {
            let mut s = self.state.lock().unwrap();
            s.failure.get_or_insert(reason);
            s.sealed = true;
        }
        self.close_sockets();
    }
    fn close_sockets(&self) {
        // Never hold State while dropping reservations or taking socket locks.
        let connections = self.state.lock().unwrap().connections.clone();
        for c in connections.into_iter().filter_map(|c| c.upgrade()) {
            c.raw.lock().unwrap().take();
            c.waker.wake();
            c.sink_waker.wake();
        }
    }
    fn reserve(self: &Arc<Self>) -> Result<Reservation, Failure> {
        let mut s = self.state.lock().unwrap();
        if let Some(f) = s.failure {
            return Err(f);
        }
        if s.sealed {
            return Err(Failure::Sealed);
        }
        if s.queued == QUEUED_MESSAGES {
            drop(s);
            self.fail(Failure::QueueOverflow);
            return Err(Failure::QueueOverflow);
        }
        s.queued += 1;
        Ok(Reservation {
            shared: self.clone(),
            live: true,
        })
    }
}
struct Reservation {
    shared: Arc<Shared>,
    live: bool,
}
impl Drop for Reservation {
    fn drop(&mut self) {
        if self.live {
            self.shared.state.lock().unwrap().queued -= 1;
        }
    }
}
/// The same worker authority covers SDK parse/verify and application proof/decrypt.
/// Dropping without complete() is cancellation and permanently poisons this poll.
pub struct WorkPermit {
    shared: Arc<Shared>,
    live: bool,
}
impl WorkPermit {
    pub fn complete(mut self) {
        self.release();
    }
    fn release(&mut self) {
        if self.live {
            self.live = false;
            self.shared.state.lock().unwrap().workers -= 1;
            self.shared.wake();
        }
    }
}
impl Drop for WorkPermit {
    fn drop(&mut self) {
        if self.live {
            self.shared.fail(Failure::WorkerCancelled);
            self.release();
        }
    }
}
struct OperationGuard {
    shared: Arc<Shared>,
    done: bool,
}
impl Drop for OperationGuard {
    fn drop(&mut self) {
        if !self.done {
            self.shared.fail(Failure::WorkerCancelled);
        }
    }
}
struct ConnectGuard {
    shared: Arc<Shared>,
    done: bool,
}
impl Drop for ConnectGuard {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().connecting -= 1;
        if !self.done {
            self.shared.fail(Failure::ConnectCancelled);
        }
    }
}
trait RawSocket:
    Stream<Item = Result<Message, async_wsocket::Error>>
    + Sink<Message, Error = async_wsocket::Error>
    + Send
    + Unpin
{
}
impl<T> RawSocket for T where
    T: Stream<Item = Result<Message, async_wsocket::Error>>
        + Sink<Message, Error = async_wsocket::Error>
        + Send
        + Unpin
{
}
struct Raw {
    socket: Box<dyn RawSocket>,
    _assembly: Reservation,
}
struct Connection {
    raw: Mutex<Option<Raw>>,
    waker: AtomicWaker,
    sink_waker: AtomicWaker,
}
impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Connection(<redacted>)")
    }
}

#[derive(Clone, Debug)]
pub struct PollTransport(Arc<Shared>);
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    pub queued: usize,
    pub queued_bytes: usize,
    pub workers: usize,
    pub admitted_messages: usize,
    pub connecting: usize,
    pub awaiting_sdk: usize,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CleanTransportReceipt {
    pub admitted_messages: usize,
}
impl PollTransport {
    pub fn fail(&self, reason: Failure) {
        self.0.fail(reason);
    }
    pub fn stats(&self) -> Stats {
        let s = self.0.state.lock().unwrap();
        Stats {
            queued: s.queued,
            queued_bytes: s.queued * RAW_LIMIT,
            workers: s.workers,
            admitted_messages: s.admitted,
            connecting: s.connecting,
            awaiting_sdk: s.awaiting_sdk,
        }
    }
    /// Stop new input and drop all owned native sockets (no background producers).
    /// Drive/drop the SDK tasks, then call finish. Dropped active workers fail closed.
    pub fn seal(&self) {
        self.0.state.lock().unwrap().sealed = true;
        self.0.close_sockets();
    }
    /// Read after cleanup; never converts failure to an empty successful batch.
    /// NotQuiescent is a barrier refusal, not a failure latch (cleanup may continue).
    pub fn finish(&self) -> Result<CleanTransportReceipt, Failure> {
        let s = self.0.state.lock().unwrap();
        if let Some(f) = s.failure {
            return Err(f);
        }
        if !s.sealed || s.queued != 0 || s.workers != 0 || s.connecting != 0 {
            return Err(Failure::NotQuiescent);
        }
        // A swallowed SDK parser/filter/signature refusal cannot become an empty success.
        if s.awaiting_sdk != 0 {
            drop(s);
            self.fail(Failure::ParserRefused);
            return Err(Failure::ParserRefused);
        }
        // SDK fetch/stream termination (including its swallowed timeout) is not EOSE.
        if s.subscriptions.is_empty() || s.subscriptions.iter().any(|item| !item.eose) {
            drop(s);
            self.fail(Failure::SubscriptionIncomplete);
            return Err(Failure::SubscriptionIncomplete);
        }
        Ok(CleanTransportReceipt {
            admitted_messages: s.admitted,
        })
    }
    /// Freeze the exact nonempty expected relay/subscription set BEFORE any connect.
    /// Borrowed inputs are checked before copying: at most 50 entries and RAW_LIMIT
    /// aggregate identifier bytes. Metadata is separate from raw queue accounting.
    /// Use the SDK's exact relay.as_str()/subscription.as_str(), not display aliases.
    pub fn expect_subscriptions(&self, expected: &[(&str, &str)]) -> Result<(), Failure> {
        let mut bytes = 0usize;
        let valid = !expected.is_empty()
            && expected.len() <= QUEUED_MESSAGES
            && expected
                .iter()
                .enumerate()
                .all(|(i, &(relay, subscription))| {
                    if relay.is_empty()
                        || subscription.is_empty()
                        || expected[..i].contains(&(relay, subscription))
                    {
                        return false;
                    }
                    bytes = match bytes
                        .checked_add(relay.len())
                        .and_then(|n| n.checked_add(subscription.len()))
                    {
                        Some(n) if n <= RAW_LIMIT => n,
                        _ => return false,
                    };
                    true
                });
        let mut s = self.0.state.lock().unwrap();
        if let Some(f) = s.failure {
            return Err(f);
        }
        if !valid || s.sealed || s.started != 0 || !s.subscriptions.is_empty() {
            drop(s);
            self.fail(Failure::InvalidExpectations);
            return Err(Failure::InvalidExpectations);
        }
        s.subscriptions = expected
            .iter()
            .map(|&(relay, subscription)| SubscriptionCompletion {
                relay: relay.to_owned(),
                subscription: subscription.to_owned(),
                eose: false,
            })
            .collect();
        Ok(())
    }
    /// Setup/request refusal and per-relay deadline failure MUST be reported
    /// independently of event-only pool results. Never remove a failed expectation.
    pub fn subscription_failed(
        &self,
        relay: &str,
        subscription: &str,
        reason: Failure,
    ) -> Result<(), Failure> {
        let mut s = self.0.state.lock().unwrap();
        let known = s
            .subscriptions
            .iter()
            .any(|item| item.relay == relay && item.subscription == subscription);
        let reason = if known
            && matches!(
                reason,
                Failure::Timeout
                    | Failure::SubscriptionRefused
                    | Failure::Transport
                    | Failure::Disconnected
            ) {
            reason
        } else {
            Failure::UnexpectedSubscription
        };
        let failure = *s.failure.get_or_insert(reason);
        s.sealed = true;
        drop(s);
        self.0.close_sockets();
        Err(failure)
    }
    /// Exactly once per Message from the SINGLE dedicated SDK notification reader.
    /// Original relay and parsed message are mandatory; a bare counter ack cannot
    /// establish completion. Do not also acknowledge Event/EOSE notification variants.
    /// Drain before finish; lag/closed reader must call fail(BroadcastLag).
    pub fn acknowledge_sdk_message(
        &self,
        relay: &str,
        message: &RelayMessage<'_>,
    ) -> Result<(), Failure> {
        let mut s = self.0.state.lock().unwrap();
        if let Some(f) = s.failure {
            return Err(f);
        }
        if s.awaiting_sdk == 0 {
            drop(s);
            self.fail(Failure::ParserRefused);
            return Err(Failure::ParserRefused);
        }
        let semantic = match message {
            RelayMessage::Auth { .. } | RelayMessage::Closed { .. } | RelayMessage::Ok { .. } => {
                Err(Failure::SubscriptionRefused)
            }
            RelayMessage::Event {
                subscription_id, ..
            }
            | RelayMessage::EndOfStoredEvents(subscription_id) => {
                match s.subscriptions.iter_mut().find(|item| {
                    item.relay == relay && item.subscription == subscription_id.as_ref().as_str()
                }) {
                    Some(item) if !item.eose => {
                        if matches!(message, RelayMessage::EndOfStoredEvents(_)) {
                            item.eose = true;
                        }
                        Ok(())
                    }
                    _ => Err(Failure::UnexpectedSubscription),
                }
            }
            RelayMessage::Notice(_) if s.subscriptions.iter().any(|item| item.relay == relay) => {
                Ok(())
            }
            _ => Err(Failure::UnexpectedSubscription),
        };
        if let Err(f) = semantic {
            drop(s);
            self.fail(f);
            return Err(f);
        }
        s.awaiting_sdk -= 1;
        Ok(())
    }
    /// Enclose the entire dedicated poll, notification drain and application work.
    /// Timeout drops the operation future and closes raw sockets; caller still joins
    /// SDK-owned tasks before finish. No timer task or producer is detached here.
    pub async fn bounded<T>(
        &self,
        timeout: Duration,
        operation: impl std::future::Future<Output = Result<T, Failure>>,
    ) -> Result<T, Failure> {
        let mut guard = OperationGuard {
            shared: self.0.clone(),
            done: false,
        };
        let result = match tokio::time::timeout(timeout, operation).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(f)) => {
                self.fail(f);
                Err(f)
            }
            Err(_) => {
                self.fail(Failure::Timeout);
                Err(Failure::Timeout)
            }
        };
        guard.done = true;
        result
    }
    /// Err(NotQuiescent) means both workers busy: keep the item in bounded staging.
    /// Do NOT create a second semaphore. No queue or waiter is allocated here.
    pub fn try_application_work(&self) -> Result<WorkPermit, Failure> {
        let mut s = self.0.state.lock().unwrap();
        if let Some(f) = s.failure {
            return Err(f);
        }
        if s.sealed {
            return Err(Failure::Sealed);
        }
        if s.workers == WORKERS {
            return Err(Failure::NotQuiescent);
        }
        s.workers += 1;
        Ok(WorkPermit {
            shared: self.0.clone(),
            live: true,
        })
    }
    fn begin_connect(&self) -> Result<(Reservation, Reservation, ConnectGuard), Failure> {
        // Two reservations before connector/handshake allocation: persistent assembly,
        // plus one returned raw item. Ping may be delivered with a fragment still held.
        let assembly = self.0.reserve()?;
        let ready = self.0.reserve()?;
        let mut s = self.0.state.lock().unwrap();
        if let Some(f) = s.failure {
            return Err(f);
        }
        if s.sealed {
            return Err(Failure::Sealed);
        }
        if s.started == QUEUED_MESSAGES {
            drop(s);
            self.fail(Failure::AdmissionOverflow);
            return Err(Failure::AdmissionOverflow);
        }
        s.started += 1;
        s.connecting += 1;
        Ok((
            assembly,
            ready,
            ConnectGuard {
                shared: self.0.clone(),
                done: false,
            },
        ))
    }
    fn attach(
        &self,
        socket: Box<dyn RawSocket>,
        assembly: Reservation,
        ready: Reservation,
        mut guard: ConnectGuard,
    ) -> Result<(BoundedSink, BoundedStream), Failure> {
        let connection = Arc::new(Connection {
            raw: Mutex::new(Some(Raw {
                socket,
                _assembly: assembly,
            })),
            waker: AtomicWaker::new(),
            sink_waker: AtomicWaker::new(),
        });
        {
            let mut s = self.0.state.lock().unwrap();
            if let Some(f) = s.failure {
                return Err(f);
            }
            if s.sealed {
                return Err(Failure::Sealed);
            }
            // At most 50 connection attempts in the poll. No unbounded registry growth.
            s.connections.push(Arc::downgrade(&connection));
        }
        guard.done = true;
        let tx = BoundedSink {
            shared: self.0.clone(),
            connection: connection.clone(),
        };
        let rx = BoundedStream {
            shared: self.0.clone(),
            connection,
            reservation: Some(ready),
            buffered: None,
            worker: None,
            ended: false,
            #[cfg(test)]
            after_read: None,
            #[cfg(test)]
            after_validation: None,
        };
        Ok((tx, rx))
    }
}
impl WebSocketTransport for PollTransport {
    fn support_ping(&self) -> bool {
        true
    }
    fn connect<'a>(
        &'a self,
        url: &'a Url,
        mode: &'a ConnectionMode,
        timeout: Duration,
    ) -> BoxedFuture<'a, Result<(WebSocketSink, WebSocketStream), TransportError>> {
        Box::pin(async move {
            let (assembly, ready, guard) = self.begin_connect().map_err(error)?;
            // Actual configured connector, never the SDK's default WebSocket::connect.
            let result = async_wsocket::native::d4::connect(url, mode, timeout).await;
            match result {
                Ok(socket) => {
                    let (tx, rx) = self
                        .attach(Box::new(socket), assembly, ready, guard)
                        .map_err(error)?;
                    Ok((
                        Box::new(tx) as WebSocketSink,
                        Box::pin(rx) as WebSocketStream,
                    ))
                }
                Err(_) => {
                    self.fail(Failure::Transport);
                    Err(error(Failure::Transport))
                }
            }
        })
    }
}
struct BoundedStream {
    shared: Arc<Shared>,
    connection: Arc<Connection>,
    reservation: Option<Reservation>,
    buffered: Option<Message>,
    worker: Option<WorkPermit>,
    ended: bool,
    #[cfg(test)]
    after_read: Option<Box<dyn FnOnce() + Send>>,
    #[cfg(test)]
    after_validation: Option<Box<dyn FnOnce() + Send>>,
}
impl BoundedStream {
    fn end(&mut self) -> Poll<Option<Result<Message, TransportError>>> {
        // Every exit that discards an admitted buffered item is a failed drain,
        // including seal between raw-read/admission and queue-to-worker transfer.
        if self.buffered.take().is_some() {
            self.shared.fail(Failure::Undrained);
        }
        self.reservation.take();
        self.connection.raw.lock().unwrap().take();
        self.ended = true;
        match self.shared.state.lock().unwrap().failure {
            Some(f) => Poll::Ready(Some(Err(error(f)))),
            None => Poll::Ready(None),
        }
    }
}
impl Stream for BoundedStream {
    type Item = Result<Message, TransportError>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.ended {
            return Poll::Ready(None);
        }
        // The verified SDK awaits handle_relay_message before this next poll.
        // Never release at yield: this is the actual parse/signature worker lifetime.
        if let Some(worker) = self.worker.take() {
            worker.complete();
        }
        self.connection.waker.register(cx.waker());
        if self.shared.stopped().is_some() {
            if self.buffered.is_some() {
                self.shared.fail(Failure::Undrained);
            }
            return self.end();
        }
        if self.reservation.is_none() {
            match self.shared.reserve() {
                Ok(r) => self.reservation = Some(r),
                Err(_) => return self.end(),
            }
        }
        if self.buffered.is_none() {
            // Reservation exists BEFORE polling the native codec, including Pending fragments.
            let incoming = {
                let mut raw = self.connection.raw.lock().unwrap();
                match raw.as_mut() {
                    Some(raw) => Pin::new(&mut *raw.socket).poll_next(cx),
                    None => Poll::Ready(None),
                }
            };
            let message = match incoming {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(m))) => m,
                Poll::Ready(Some(Err(_))) => {
                    self.shared.fail(Failure::Transport);
                    return self.end();
                }
                Poll::Ready(None) => {
                    self.shared.fail(Failure::Disconnected);
                    return self.end();
                }
            };
            // Defense in depth only: allocator cap is already in the connector config.
            #[cfg(test)]
            if let Some(hook) = self.after_read.take() {
                hook();
            }
            if message.len() > RAW_LIMIT {
                self.shared.fail(Failure::MessageOverflow);
                return self.end();
            }
            if matches!(&message, Message::Close(_)) {
                self.shared.fail(Failure::Disconnected);
                return self.end();
            }
            let accepted = {
                let mut s = self.shared.state.lock().unwrap();
                if s.admitted == QUEUED_MESSAGES {
                    false
                } else {
                    s.admitted += 1;
                    true
                }
            };
            if !accepted {
                self.shared.fail(Failure::AdmissionOverflow);
                return self.end();
            }
            self.buffered = Some(message);
        }
        // Atomic QUEUED -> ACTIVE transfer, never a released slot waiting for worker.
        let shared = self.shared.clone();
        let mut s = shared.state.lock().unwrap();
        if s.failure.is_some() || s.sealed {
            drop(s);
            return self.end();
        }
        if s.workers == WORKERS {
            return Poll::Pending;
        }
        s.workers += 1;
        s.queued -= 1;
        self.reservation.as_mut().unwrap().live = false;
        self.reservation.take();
        drop(s);
        self.worker = Some(WorkPermit { shared, live: true });
        let message = self.buffered.take().unwrap();
        if !validate(&message) {
            self.shared.fail(Failure::ParserRefused);
            if let Some(worker) = self.worker.take() {
                worker.complete();
            }
            return self.end();
        }
        #[cfg(test)]
        if let Some(hook) = self.after_validation.take() {
            hook();
        }
        {
            let shared = self.shared.clone();
            let mut s = shared.state.lock().unwrap();
            if s.failure.is_some() || s.sealed {
                // The item is now local, not buffered, but remains undelivered.
                s.failure.get_or_insert(Failure::Undrained);
                drop(s);
                self.shared.close_sockets();
                if let Some(worker) = self.worker.take() {
                    worker.complete();
                }
                return self.end();
            }
            if matches!(&message, Message::Text(_)) {
                s.awaiting_sdk += 1;
            }
        }
        Poll::Ready(Some(Ok(message)))
    }
}
impl Drop for BoundedStream {
    fn drop(&mut self) {
        if self.buffered.is_some() {
            self.shared.fail(Failure::Undrained);
        }
        if self.shared.stopped().is_none() {
            self.shared.fail(Failure::Disconnected);
        }
        self.connection.raw.lock().unwrap().take();
        // worker Drop deliberately latches cancellation even after seal.
    }
}

/// Preflight parsing is under the SAME active permit and is bounded before allocation.
/// SDK-specific filter/policy refusals still MUST be reported by lane55 via fail().
fn validate(message: &Message) -> bool {
    match message {
        Message::Text(text) => {
            let (mut depth, mut string, mut escaped) = (0usize, false, false);
            for b in text.bytes() {
                if string {
                    if escaped {
                        escaped = false;
                    } else if b == b'\\' {
                        escaped = true;
                    } else if b == b'"' {
                        string = false;
                    }
                } else {
                    match b {
                        b'"' => string = true,
                        b'[' | b'{' => {
                            depth += 1;
                            if depth > 16 {
                                return false;
                            }
                        }
                        b']' | b'}' => {
                            if depth == 0 {
                                return false;
                            }
                            depth -= 1;
                        }
                        _ => {}
                    }
                }
            }
            if depth != 0 || string {
                return false;
            }
            match RelayMessage::from_json(text) {
                Ok(RelayMessage::Event { event, .. }) => event.verify().is_ok(),
                // NIP42's SDK ingester signs outside this transport permit. Dedicated
                // handshake clients must disable auto-auth; refuse the trigger as well.
                // Read-only collection has no authorized OK operation. Refuse CLOSED
                // even without AUTH so the SDK cannot swallow auth-required/refusal.
                Ok(
                    RelayMessage::Auth { .. }
                    | RelayMessage::Closed { .. }
                    | RelayMessage::Ok { .. },
                ) => false,
                Ok(_) => true,
                Err(_) => false,
            }
        }
        Message::Ping(bytes) | Message::Pong(bytes) => bytes.len() <= 125,
        _ => false,
    }
}

struct BoundedSink {
    shared: Arc<Shared>,
    connection: Arc<Connection>,
}
impl BoundedSink {
    fn run(
        &self,
        action: impl FnOnce(&mut dyn RawSocket) -> Poll<Result<(), async_wsocket::Error>>,
    ) -> Poll<Result<(), TransportError>> {
        if let Some(f) = self.shared.stopped() {
            return Poll::Ready(Err(error(f)));
        }
        let result = {
            let mut raw = self.connection.raw.lock().unwrap();
            match raw.as_mut() {
                Some(raw) => action(&mut *raw.socket),
                None => return Poll::Ready(Err(error(Failure::Disconnected))),
            }
        };
        match result {
            Poll::Ready(Err(_)) => {
                self.shared.fail(Failure::Transport);
                Poll::Ready(Err(error(Failure::Transport)))
            }
            Poll::Ready(Ok(())) => Poll::Ready(Ok(())),
            Poll::Pending => Poll::Pending,
        }
    }
}
impl Sink<Message> for BoundedSink {
    type Error = TransportError;
    fn poll_ready(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.connection.sink_waker.register(cx.waker());
        self.run(|s| Pin::new(s).poll_ready(cx))
    }
    fn start_send(self: Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
        if item.len() > RAW_LIMIT {
            self.shared.fail(Failure::MessageOverflow);
            return Err(error(Failure::MessageOverflow));
        }
        let admit = {
            let mut s = self.shared.state.lock().unwrap();
            if s.outgoing == QUEUED_MESSAGES {
                false
            } else {
                s.outgoing += 1;
                true
            }
        };
        if !admit {
            self.shared.fail(Failure::AdmissionOverflow);
            return Err(error(Failure::AdmissionOverflow));
        }
        match self.run(|s| Poll::Ready(Pin::new(s).start_send(item))) {
            Poll::Ready(r) => r,
            Poll::Pending => unreachable!(),
        }
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.connection.sink_waker.register(cx.waker());
        self.run(|s| Pin::new(s).poll_flush(cx))
    }
    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        if self.shared.stopped().is_none() {
            self.shared.fail(Failure::Disconnected);
        }
        self.connection.raw.lock().unwrap().take();
        Poll::Ready(Ok(()))
    }
}
#[cfg(test)]
#[path = "handshake_transport_review_tests.rs"]
mod review_tests;
#[cfg(test)]
#[path = "handshake_transport_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "handshake_transport_wire_tests.rs"]
mod wire_tests;
