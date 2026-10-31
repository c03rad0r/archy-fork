//! Dedicated caller-owned TCP boundary beneath TLS/WebSocket buffering.
//! Wrapping does not itself authorize writes; the caller owns that policy.
use std::{net::SocketAddr, time::Duration};
use tokio::{io::{AsyncRead, AsyncWrite}, net::TcpStream};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use url::Url;
use super::Error;

pub async fn connect<S>(url: &Url, proxy: Option<SocketAddr>, timeout: Duration,
    wrap: impl FnOnce(TcpStream) -> S) -> Result<WebSocketStream<MaybeTlsStream<S>>, Error>
where S: AsyncRead + AsyncWrite + Send + Unpin + 'static {
    tokio::time::timeout(timeout, async {
        let host = url.host_str().ok_or(Error::Url(url::ParseError::EmptyHost))?;
        let port = url.port_or_known_default().ok_or(Error::Url(url::ParseError::InvalidPort))?;
        let tcp = match proxy {
            #[cfg(feature = "socks")]
            Some(proxy) => super::TcpSocks5Stream::connect(proxy, format!("{host}:{port}")).await?,
            #[cfg(not(feature = "socks"))]
            Some(_) => return Err(Error::Ws(std::io::Error::new(
                std::io::ErrorKind::Unsupported, "SOCKS support unavailable").into())),
            None => TcpStream::connect((host, port)).await
                .map_err(|e| Error::Ws(e.into()))?,
        };
        let (socket, _) = tokio_tungstenite::client_async_tls_with_config(
            url.as_str(), wrap(tcp), Some(super::d4::config()), None).await?;
        Ok(socket)
    }).await.map_err(|_| Error::Timeout)?
}
