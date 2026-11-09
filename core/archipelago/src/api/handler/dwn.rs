//! Public DWN transport is retired. Existing on-disk records stay owner-only.
use super::{build_response, ApiHandler};
use hyper::{Body, Response, StatusCode};

impl ApiHandler {
    pub(super) fn dwn_disabled() -> Response<Body> {
        build_response(
            StatusCode::GONE,
            "application/json",
            Body::from(r#"{"error":"Public DWN transport is disabled"}"#),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn security_dwn_public_requests_leave_store_bytes_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::network::dwn_store::DwnStore::new(dir.path())
            .await
            .unwrap();
        let record = store
            .write_message(
                "owner",
                None,
                None,
                None,
                Some(serde_json::json!({"private":"secret"})),
            )
            .await
            .unwrap();
        let record_path = dir
            .path()
            .join("dwn/messages")
            .join(format!("{}.json", record.record_id));
        let before = std::fs::read(&record_path).unwrap();
        let handler = ApiHandler::new(
            crate::config::Config {
                data_dir: dir.path().to_path_buf(),
                ..Default::default()
            },
            std::sync::Arc::new(crate::state::StateManager::new()),
            std::sync::Arc::new(crate::monitoring::MetricsStore::new()),
            None,
            None,
        )
        .await
        .unwrap();
        for operation in ["Write", "Delete", "Query", "Read"] {
            let request = hyper::Request::builder().method("POST").uri("/dwn").body(Body::from(serde_json::json!({"message":{"descriptor":{"interface":"Records","method":operation},"recordId":record.record_id}}).to_string())).unwrap();
            let response = handler.handle_request(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::GONE);
            assert_eq!(std::fs::read(&record_path).unwrap(), before);
        }
        // The old endpoint also refuses a body that never finishes: it is not read.
        let (_sender, body) = Body::channel();
        let request = hyper::Request::builder()
            .method("POST")
            .uri("/dwn")
            .body(body)
            .unwrap();
        assert_eq!(
            tokio::time::timeout(
                std::time::Duration::from_secs(1),
                handler.handle_request(request)
            )
            .await
            .unwrap()
            .unwrap()
            .status(),
            StatusCode::GONE
        );
    }
}
