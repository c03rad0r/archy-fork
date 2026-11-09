//! Stream request bodies with admission, byte and total-duration bounds.
use hyper::{
    body::{Bytes, HttpBody},
    Body, HeaderMap, StatusCode,
};
use std::time::Duration;
use tokio::sync::{Semaphore, SemaphorePermit};

pub(crate) const RPC_LIMIT: usize = 2 * 1024 * 1024;
pub(crate) const PEER_LIMIT: usize = 2 * 1024 * 1024;
const UNIT: usize = 1024 * 1024;
static READERS: Semaphore = Semaphore::const_new(16);
static MEMORY: Semaphore = Semaphore::const_new(128);

pub(crate) struct BoundedBody {
    pub bytes: Bytes,
    // Hold admission for the caller's whole dispatch, not merely the read.
    _reader: SemaphorePermit<'static>,
    _memory: SemaphorePermit<'static>,
}

pub(crate) async fn read(
    body: Body,
    headers: &HeaderMap,
    limit: usize,
) -> Result<BoundedBody, StatusCode> {
    read_with_timeout(body, headers, limit, Duration::from_secs(30)).await
}

async fn read_with_timeout(
    mut body: Body,
    headers: &HeaderMap,
    limit: usize,
    timeout: Duration,
) -> Result<BoundedBody, StatusCode> {
    if let Some(length) = headers.get(hyper::header::CONTENT_LENGTH) {
        let length = length
            .to_str()
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or(StatusCode::BAD_REQUEST)?;
        if length > limit as u64 {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
    }
    if body.size_hint().lower() > limit as u64 {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let reader = READERS
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let units = limit
        .div_ceil(UNIT)
        .max(1)
        .try_into()
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    let memory = MEMORY
        .try_acquire_many(units)
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let bytes = tokio::time::timeout(timeout, async {
        let mut bytes = Vec::new();
        while let Some(chunk) = body.data().await {
            let chunk = chunk.map_err(|_| StatusCode::BAD_REQUEST)?;
            if chunk.len() > limit.saturating_sub(bytes.len()) {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok::<_, StatusCode>(Bytes::from(bytes))
    })
    .await
    .map_err(|_| StatusCode::REQUEST_TIMEOUT)??;
    Ok(BoundedBody {
        bytes,
        _reader: reader,
        _memory: memory,
    })
}

#[cfg(test)]
mod security_body_limits_tests {
    use super::*;
    #[tokio::test]
    async fn security_body_limits_reject_advertised_and_streamed_overflow_and_allow_exact_bound() {
        let mut headers = HeaderMap::new();
        headers.insert("content-length", "9".parse().unwrap());
        let (_sender, body) = Body::channel();
        assert!(matches!(
            read(body, &headers, 8).await,
            Err(StatusCode::PAYLOAD_TOO_LARGE)
        ));
        let (mut sender, body) = Body::channel();
        let send = tokio::spawn(async move {
            sender
                .send_data(Bytes::from_static(b"12345678"))
                .await
                .unwrap();
            sender.send_data(Bytes::from_static(b"9")).await.unwrap();
            let _ = sender.send_data(Bytes::from_static(b"not consumed")).await;
        });
        assert!(matches!(
            read(body, &HeaderMap::new(), 8).await,
            Err(StatusCode::PAYLOAD_TOO_LARGE)
        ));
        send.await.unwrap();
        assert_eq!(
            read(Body::from("12345678"), &HeaderMap::new(), 8)
                .await
                .unwrap()
                .bytes,
            "12345678"
        );
    }
    #[tokio::test]
    async fn security_body_limits_deadline_stops_incomplete_chunked_upload() {
        let (_sender, body) = Body::channel();
        assert!(matches!(
            read_with_timeout(body, &HeaderMap::new(), 8, Duration::from_millis(10)).await,
            Err(StatusCode::REQUEST_TIMEOUT)
        ));
    }
}
