//! Actual C01 publication boundary: TCP try_write, below TLS and WebSocket.
//! All connection/TLS/HTTP setup precedes arming. Once armed, every byte written
//! (including buffered TLS records) passes the original generation's final gate.
use super::*;
use futures_util::{SinkExt, StreamExt};
use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context as TaskContext, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
};

#[derive(Clone)]
struct Binding {
    data_dir: std::path::PathBuf,
    request: String,
    event: String,
}
#[derive(Default)]
struct Life {
    closed: bool,
    binding: Option<Binding>,
}
type Write = Pin<Box<dyn Future<Output = io::Result<usize>> + Send>>;
struct FinalSocket {
    tcp: Arc<TcpStream>,
    life: Arc<Mutex<Life>>,
    write: Option<Write>,
}

fn io_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::Other, error.to_string())
}

#[derive(Debug, PartialEq, Eq)]
enum WriteOutcome {
    Written(usize),
    WouldBlock,
    Cancelled,
}

fn write_bytes(tcp: &TcpStream, life: &Mutex<Life>, bytes: &[u8]) -> Result<WriteOutcome> {
    let life = life
        .lock()
        .map_err(|_| anyhow::anyhow!("C01 publication lock poisoned"))?;
    if life.closed {
        return Ok(WriteOutcome::Cancelled);
    }
    let n = match tcp.try_write(bytes) {
        Ok(n) => n,
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            return Ok(WriteOutcome::WouldBlock)
        }
        Err(error) => return Err(error.into()),
    };
    anyhow::ensure!(n != 0, "C01 socket write made no progress");
    Ok(WriteOutcome::Written(n))
}
impl Drop for FinalSocket {
    fn drop(&mut self) {
        // Serializes with the actual syscall, not with an enqueue. The parent
        // publication future is dropped before its caller's decision guard.
        self.life.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
    }
}
impl AsyncRead for FinalSocket {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        loop {
            std::task::ready!(self.tcp.poll_read_ready(cx))?;
            match self.tcp.try_read(buf.initialize_unfilled()) {
                Ok(n) => {
                    buf.advance(n);
                    return Poll::Ready(Ok(()));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
    }
}
impl AsyncWrite for FinalSocket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.write.is_none() {
            if bytes.is_empty() {
                return Poll::Ready(Ok(0));
            }
            std::task::ready!(self.tcp.poll_write_ready(cx))?;
            let binding = {
                let life = self.life.lock().unwrap_or_else(|e| e.into_inner());
                if life.closed {
                    return Poll::Ready(Err(io_error("C01 publication closed")));
                }
                life.binding.clone()
            };
            let Some(binding) = binding else {
                // TLS and HTTP upgrade only; no EVENT exists before arming.
                return match self.tcp.try_write(bytes) {
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        cx.waker().wake_by_ref();
                        Poll::Pending
                    }
                    result => Poll::Ready(result),
                };
            };
            // Bounded owned syscall input, not a transferable send permit.
            let bytes = bytes[..bytes.len().min(RAW_LIMIT)].to_vec();
            let tcp = self.tcp.clone();
            let life = self.life.clone();
            self.write = Some(Box::pin(async move {
                let written = Arc::new(Mutex::new(None));
                let result = written.clone();
                crate::federation::pending::correlation::protected_owner::at_final_publication(
                    &binding.data_dir,
                    binding.request,
                    binding.event,
                    move || {
                        // This is the actual kernel socket queue mutation. TLS
                        // buffering and asynchronous scheduling are ABOVE this
                        // point, before the owner's fresh time/fence check.
                        let n = write_bytes(&tcp, &life, &bytes)?;
                        *result.lock().unwrap() = Some(n);
                        Ok(())
                    },
                )
                .await
                .map_err(io_error)?;
                let n = written
                    .lock()
                    .map_err(io_error)?
                    .take()
                    .ok_or_else(|| io_error("C01 socket result missing"))?;
                match n {
                    WriteOutcome::Written(n) => Ok(n),
                    WriteOutcome::WouldBlock => Err(io::ErrorKind::WouldBlock.into()),
                    WriteOutcome::Cancelled => Err(io::ErrorKind::Interrupted.into()),
                }
            }));
        }
        let result = std::task::ready!(self.write.as_mut().unwrap().as_mut().poll(cx));
        self.write = None;
        if matches!(&result, Err(error) if error.kind() == io::ErrorKind::WouldBlock) {
            // The syscall admitted zero bytes. Wait for new socket readiness,
            // then submit a NEW final-gate operation, never reuse this check.
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        Poll::Ready(result)
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        // TCP has no userspace flush queue; all bytes were actually try_write'd.
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        self.life.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    async fn pair() -> (TcpStream, TcpStream) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (server, _) = listener.accept().await.unwrap();
        client.writable().await.unwrap();
        (client, server)
    }

    #[tokio::test]
    async fn cancelled_socket_rejects_even_a_retained_owner_job() {
        let (tcp, peer) = pair().await;
        let tcp = Arc::new(tcp);
        let life = Arc::new(Mutex::new(Life::default()));
        let socket = FinalSocket {
            tcp: tcp.clone(),
            life: life.clone(),
            write: None,
        };
        // These two Arcs represent the exact state retained by a queued owner
        // job, not a replacement socket or a synthetic cancellation flag.
        drop(socket);
        assert_eq!(
            write_bytes(&tcp, &life, b"must never be sent").unwrap(),
            WriteOutcome::Cancelled
        );
        let mut bytes = [0; 32];
        assert_eq!(
            peer.try_read(&mut bytes).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[tokio::test]
    async fn armed_socket_without_matching_owner_cannot_emit_bytes() {
        let (tcp, peer) = pair().await;
        let data = tempfile::tempdir().unwrap();
        let life = Arc::new(Mutex::new(Life {
            closed: false,
            binding: Some(Binding {
                data_dir: data.path().to_owned(),
                request: "01".repeat(32),
                event: "02".repeat(32),
            }),
        }));
        let mut socket = FinalSocket {
            tcp: Arc::new(tcp),
            life,
            write: None,
        };
        assert!(socket.write_all(b"must never be sent").await.is_err());
        let mut bytes = [0; 32];
        assert_eq!(
            peer.try_read(&mut bytes).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }
}

pub(super) async fn publish(
    identity_dir: &Path,
    proof: &Event,
    event: &Event,
    relays: &[String],
    proxy: Option<&str>,
) -> Result<()> {
    let data_dir = identity_dir
        .parent()
        .context("C01 identity root missing")?
        .to_owned();
    let proxy = proxy
        .map(|value| parse_proxy_addr(value).context("Invalid Nostr Tor proxy"))
        .transpose()?;
    let wire = serde_json::to_string(&serde_json::json!(["EVENT", event]))?;
    anyhow::ensure!(
        wire.len() <= RAW_LIMIT,
        "C01 publication exceeds wire bound"
    );
    // Validate every URL before any effect, preserving configured membership.
    let snapshot = HandshakeSnapshot::new(relays)?;
    let mut setup_error = None;
    for url in snapshot.relays {
        let life = Arc::new(Mutex::new(Life::default()));
        let shared = life.clone();
        let url = nostr_sdk::Url::parse(url.as_str())?;
        let mut socket = match async_wsocket::native::guarded::connect(
            &url,
            proxy,
            Duration::from_secs(10),
            move |tcp| FinalSocket {
                tcp: Arc::new(tcp),
                life: shared,
                write: None,
            },
        )
        .await
        {
            Ok(socket) => socket,
            // No EVENT has been admitted yet; trying another configured relay
            // is connection setup, not retrying an uncertain publication effect.
            Err(error) => {
                setup_error = Some(error);
                continue;
            }
        };
        life.lock().unwrap().binding = Some(Binding {
            data_dir: data_dir.clone(),
            request: proof.id.to_hex(),
            event: event.id.to_hex(),
        });
        let outcome = tokio::time::timeout(Duration::from_secs(15), async {
            socket
                .send(async_wsocket::native::Message::Text(wire.clone().into()))
                .await?;
            for _ in 0..QUEUED_MESSAGES {
                let message = socket
                    .next()
                    .await
                    .context("C01 publication relay closed")??;
                if let async_wsocket::native::Message::Text(text) = message {
                    match RelayMessage::from_json(text.as_str())? {
                        RelayMessage::Ok {
                            event_id, status, ..
                        } if event_id == event.id => {
                            anyhow::ensure!(status, "C01 relay refused publication");
                            return Ok::<(), anyhow::Error>(());
                        }
                        _ => anyhow::bail!("C01 unexpected publication reply"),
                    }
                }
            }
            anyhow::bail!("C01 publication reply budget exhausted")
        })
        .await;
        // Dropping the socket closes write authority, including an owner job
        // whose waiter timed out. No background SDK task or reconnect exists.
        drop(socket);
        outcome.context("C01 publication uncertain: timeout")??;
        return Ok(()); // explicit relay OK, not enqueue or socket-write success
    }
    if let Some(error) = setup_error {
        return Err(error.into());
    }
    anyhow::bail!("No relays configured")
}
