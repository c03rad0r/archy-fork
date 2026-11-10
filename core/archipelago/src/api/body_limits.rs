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
struct Admission {
    anonymous_readers: Semaphore,
    owner_readers: Semaphore,
    memory: Semaphore,
    anonymous_memory: Semaphore,
}

impl Admission {
    const fn new() -> Self {
        Self {
            anonymous_readers: Semaphore::const_new(12),
            owner_readers: Semaphore::const_new(4),
            memory: Semaphore::const_new(128),
            // Anonymous traffic cannot consume memory reserved for owners.
            anonymous_memory: Semaphore::const_new(32),
        }
    }
}
static ADMISSION: Admission = Admission::new();

pub(crate) struct BoundedBody<'a> {
    pub bytes: Bytes,
    // Only allocated-memory capacity remains held during dispatch. A slow
    // handler must not occupy a body-reader slot after its body is complete.
    _memory: SemaphorePermit<'a>,
    _anonymous_memory: Option<SemaphorePermit<'a>>,
}

pub(crate) async fn read(
    body: Body,
    headers: &HeaderMap,
    limit: usize,
) -> Result<BoundedBody<'static>, StatusCode> {
    read_with_timeout(
        body,
        headers,
        limit,
        Duration::from_secs(30),
        &ADMISSION,
        false,
    )
    .await
}

pub(crate) async fn read_with_session(
    body: Body,
    headers: &HeaderMap,
    limit: usize,
    sessions: &crate::session::SessionStore,
) -> Result<BoundedBody<'static>, StatusCode> {
    let owner = verified_owner(headers, sessions).await;
    read_with_timeout(
        body,
        headers,
        limit,
        Duration::from_secs(30),
        &ADMISSION,
        owner,
    )
    .await
}

async fn verified_owner(headers: &HeaderMap, sessions: &crate::session::SessionStore) -> bool {
    let session = crate::session::extract_session_cookie(headers);
    let remember = headers
        .get(hyper::header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|cookies| {
            cookies
                .split(';')
                .find_map(|cookie| cookie.trim().strip_prefix("remember="))
        });
    sessions
        .valid_for_body_admission(session.as_deref(), remember)
        .await
}

async fn read_with_timeout<'a>(
    mut body: Body,
    headers: &HeaderMap,
    limit: usize,
    timeout: Duration,
    admission: &'a Admission,
    owner: bool,
) -> Result<BoundedBody<'a>, StatusCode> {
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
    let _reader = if owner {
        &admission.owner_readers
    } else {
        &admission.anonymous_readers
    }
    .try_acquire()
    .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let units = limit
        .div_ceil(UNIT)
        .max(1)
        .try_into()
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    let anonymous_memory = if owner {
        None
    } else {
        Some(
            admission
                .anonymous_memory
                .try_acquire_many(units)
                .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?,
        )
    };
    let memory = admission
        .memory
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
        _memory: memory,
        _anonymous_memory: anonymous_memory,
    })
}

#[cfg(test)]
mod security_body_limits_tests {
    use super::*;

    #[tokio::test]
    async fn security_anonymous_reader_saturation_reserves_owner_capacity_and_recovers() {
        let admission = std::sync::Arc::new(Admission::new());
        let mut senders = Vec::new();
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..12 {
            let (sender, body) = Body::channel();
            senders.push(sender);
            let admission = admission.clone();
            tasks.spawn(async move {
                read_with_timeout(
                    body,
                    &HeaderMap::new(),
                    RPC_LIMIT,
                    Duration::from_secs(5),
                    &admission,
                    false,
                )
                .await
                .map(|bounded| bounded.bytes.len())
            });
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            while admission.anonymous_readers.available_permits() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(matches!(
            read_with_timeout(
                Body::empty(),
                &HeaderMap::new(),
                RPC_LIMIT,
                Duration::from_secs(1),
                &admission,
                false
            )
            .await,
            Err(StatusCode::TOO_MANY_REQUESTS)
        ));
        let owner = read_with_timeout(
            Body::from("owner"),
            &HeaderMap::new(),
            RPC_LIMIT,
            Duration::from_secs(1),
            &admission,
            true,
        )
        .await
        .unwrap();
        assert_eq!(owner.bytes, "owner");
        // Complete bodies retain memory but no reader slots through dispatch.
        assert_eq!(admission.owner_readers.available_permits(), 4);
        drop(senders);
        while let Some(result) = tasks.join_next().await {
            assert_eq!(result.unwrap().unwrap(), 0);
        }
        assert_eq!(admission.anonymous_readers.available_permits(), 12);
        drop(owner);
        assert_eq!(admission.memory.available_permits(), 128);
        assert_eq!(admission.anonymous_memory.available_permits(), 32);
    }

    #[tokio::test]
    async fn security_dispatch_memory_cannot_consume_reserved_owner_budget() {
        let admission = Admission::new();
        let headers = HeaderMap::new();
        let mut dispatched = Vec::new();
        for _ in 0..16 {
            dispatched.push(
                read_with_timeout(
                    Body::empty(),
                    &headers,
                    RPC_LIMIT,
                    Duration::from_secs(1),
                    &admission,
                    false,
                )
                .await
                .unwrap(),
            );
        }
        assert_eq!(admission.anonymous_readers.available_permits(), 12);
        assert!(matches!(
            read_with_timeout(
                Body::empty(),
                &headers,
                RPC_LIMIT,
                Duration::from_secs(1),
                &admission,
                false
            )
            .await,
            Err(StatusCode::TOO_MANY_REQUESTS)
        ));
        let owner = read_with_timeout(
            Body::empty(),
            &headers,
            64 * UNIT,
            Duration::from_secs(1),
            &admission,
            true,
        )
        .await
        .unwrap();
        assert_eq!(admission.owner_readers.available_permits(), 4);
        drop(dispatched);
        drop(owner);
        assert_eq!(admission.memory.available_permits(), 128);
        let (_sender, body) = Body::channel();
        assert!(matches!(
            read_with_timeout(
                body,
                &headers,
                RPC_LIMIT,
                Duration::from_millis(1),
                &admission,
                false
            )
            .await,
            Err(StatusCode::REQUEST_TIMEOUT)
        ));
        assert_eq!(admission.memory.available_permits(), 128);
        assert_eq!(admission.anonymous_readers.available_permits(), 12);
    }

    #[tokio::test]
    async fn security_reserved_admission_requires_real_unrevoked_full_or_remember_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let sessions =
            crate::session::SessionStore::new_for_tests(dir.path().join("sessions.json"));
        let headers = |cookie: String| {
            let mut headers = HeaderMap::new();
            headers.insert(hyper::header::COOKIE, cookie.parse().unwrap());
            headers
        };
        assert!(
            !verified_owner(
                &headers(format!(
                    "session={}; remember={}",
                    "a".repeat(64),
                    "b".repeat(64)
                )),
                &sessions
            )
            .await
        );
        let pending = sessions.create_pending(vec![0; 32]).await;
        assert!(!verified_owner(&headers(format!("session={pending}")), &sessions).await);
        let owner = sessions.create().await;
        let remember = sessions.create_remember_token(&owner, None).await.unwrap();
        let before = std::fs::read(dir.path().join("sessions.json")).unwrap();
        let count = sessions.active_session_count().await;
        assert!(verified_owner(&headers(format!("session={owner}")), &sessions).await);
        assert!(verified_owner(&headers(format!("remember={remember}")), &sessions).await);
        assert_eq!(sessions.active_session_count().await, count);
        assert_eq!(
            std::fs::read(dir.path().join("sessions.json")).unwrap(),
            before
        );
        sessions.remove(&owner).await.unwrap();
        assert!(
            !verified_owner(
                &headers(format!("session={owner}; remember={remember}")),
                &sessions
            )
            .await
        );
    }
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
            read_with_timeout(
                body,
                &HeaderMap::new(),
                8,
                Duration::from_millis(10),
                &Admission::new(),
                false
            )
            .await,
            Err(StatusCode::REQUEST_TIMEOUT)
        ));
    }
}
