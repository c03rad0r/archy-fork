// Copyright (c) 2022-2024 Yuki Kishimoto
// Distributed under the MIT software license.
//! Narrow D4 configured entry point. Existing native::connect remains unchanged.
use super::Error;
use crate::{ConnectionMode, WebSocket};
use std::time::Duration;
use tokio::time;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use url::Url;

/// Native limits are applied BEFORE handshake data is given to the WebSocket codec.
/// No extension/compression request is added. Pinned tungstenite rejects RSV bits.
pub fn config() -> WebSocketConfig {
    let mut c = WebSocketConfig::default();
    c.read_buffer_size = 4096;
    c.write_buffer_size = 4096;
    c.max_write_buffer_size = 65536;
    c.max_message_size = Some(32768);
    c.max_frame_size = Some(32768);
    c.accept_unmasked_frames = false;
    // Additional conservative finite-work fuse, including empty fragments/control.
    // Requires the companion optional-counter patch; default clients are unchanged.
    c.max_read_frames = Some(32768);
    c
}

/// Preserve Direct/SOCKS/Tor route and TLS verification; never fall back to Direct.
/// The outer timeout also covers proxy/Tor setup, unlike the old entry point's
/// TLS/WebSocket-only timeout. Dropping this future drops its owned connection.
pub async fn connect(
    url: &Url,
    mode: &ConnectionMode,
    timeout: Duration,
) -> Result<WebSocket, Error> {
    // Bound HTTP request/host material before connector copies; callers must also
    // bound configured URL input before SDK Url construction/add_relay.
    if url.as_str().len() > 32768 {
        return Err(Error::Ws(tokio_tungstenite::tungstenite::Error::Io(
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "relay URL exceeds handshake bound",
            ),
        )));
    }
    Box::pin(time::timeout(timeout, async {
        match mode {
            ConnectionMode::Direct => {
                let (stream, _) = tokio_tungstenite::connect_async_with_config(
                    url.as_str(),
                    Some(config()),
                    false,
                )
                .await?;
                Ok(WebSocket::Tokio(stream))
            }
            #[cfg(feature = "socks")]
            ConnectionMode::Proxy(proxy) => {
                let host = url.host_str().ok_or_else(Error::empty_host)?;
                let port = url
                    .port_or_known_default()
                    .ok_or_else(Error::invalid_port)?;
                // Remote DNS and existing SOCKS behavior are preserved.
                let conn =
                    super::TcpSocks5Stream::connect(*proxy, format!("{host}:{port}")).await?;
                let (stream, _) = tokio_tungstenite::client_async_tls_with_config(
                    url.as_str(),
                    conn,
                    Some(config()),
                    None,
                )
                .await?;
                Ok(WebSocket::Tokio(stream))
            }
            #[cfg(feature = "tor")]
            ConnectionMode::Tor { custom_path } => {
                let host = url.host_str().ok_or_else(Error::empty_host)?;
                let port = url
                    .port_or_known_default()
                    .ok_or_else(Error::invalid_port)?;
                let conn = super::tor::connect(host, port, custom_path.as_ref()).await?;
                let (stream, _) = tokio_tungstenite::client_async_tls_with_config(
                    url.as_str(),
                    conn,
                    Some(config()),
                    None,
                )
                .await?;
                Ok(WebSocket::Tor(stream))
            }
        }
    }))
    .await
    .map_err(|_| Error::Timeout)?
}
