use super::{build_response, ApiHandler};
use anyhow::Result;
use hyper::{Body, HeaderMap, Response, StatusCode};
impl ApiHandler {
    pub(super) async fn handle_cloud_source_upload(
        &self,
        req: hyper::Request<Body>,
    ) -> Result<Response<Body>> {
        let session = match crate::session::extract_session_cookie(req.headers()) {
            Some(session) if self.session_store.validate(&session).await => session,
            _ => return Ok(Self::unauthorized()),
        };
        let expected = crate::api::rpc::derive_csrf_token(&session).await?;
        use subtle::ConstantTimeEq;
        let csrf = req
            .headers()
            .get("x-csrf-token")
            .map(|v| v.as_bytes())
            .unwrap_or_default();
        if !bool::from(csrf.ct_eq(expected.as_bytes()))
            || !crate::cloud_sources::origin::allowed(
                req.headers(),
                req.extensions(),
                self.config.dev_mode,
            )
        {
            return Ok(build_response(
                StatusCode::FORBIDDEN,
                "text/plain",
                Body::from("Open Cloud from the dashboard"),
            ));
        }
        let metadata = req
            .headers()
            .get("x-cloud-upload")
            .and_then(|v| v.to_str().ok())
            .filter(|v| v.len() <= 16384);
        let request = metadata.and_then(|v| serde_json::from_str(v).ok());
        let length = req
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        let (Some(request), Some(length)) = (request, length) else {
            return Ok(build_response(
                StatusCode::BAD_REQUEST,
                "text/plain",
                Body::from("Invalid Cloud upload"),
            ));
        };
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(3600),
            self.rpc_handler
                .upload_cloud_source(&session, request, length, req.into_body()),
        )
        .await;
        match result {
            Ok(Ok(())) => Ok(build_response(StatusCode::CREATED, "application/json", Body::from("{\"uploaded\":true}"))),
            _ => Ok(build_response(StatusCode::CONFLICT, "text/plain", Body::from("Upload failed. Refresh this folder before retrying; check app permissions and use a new filename if it already exists."))),
        }
    }
    pub(super) async fn handle_cloud_source_stream(
        &self,
        path: &str,
        headers: &HeaderMap,
        extensions: &hyper::http::Extensions,
    ) -> Result<Response<Body>> {
        let session = match crate::session::extract_session_cookie(headers) {
            Some(session) if self.session_store.validate(&session).await => session,
            _ => return Ok(Self::unauthorized()),
        };
        if !crate::cloud_sources::origin::allowed(headers, extensions, self.config.dev_mode) {
            return Ok(build_response(
                StatusCode::FORBIDDEN,
                "text/plain",
                Body::from("Open this source from the dashboard"),
            ));
        }
        let handle = path.strip_prefix("/api/blob/cloud-source/").unwrap_or("");
        match self
            .rpc_handler
            .open_cloud_stream(handle, &session, headers)
            .await
        {
            Ok(response) => Ok(response),
            Err(error) => {
                if let Some(range) =
                    error.downcast_ref::<crate::cloud_sources::RangeNotSatisfiable>()
                {
                    return Ok(Response::builder()
                        .status(StatusCode::RANGE_NOT_SATISFIABLE)
                        .header("Content-Range", format!("bytes */{}", range.0))
                        .header("Cache-Control", "private, no-store")
                        .body(Body::empty())?);
                }
                // Never expose/log upstream error chains, paths or credentials.
                Ok(Response::builder().status(StatusCode::CONFLICT).header("Cache-Control", "private, no-store")
                    .header("Content-Type", "text/plain").body(Body::from("This source is unavailable or the item changed. Refresh the source and open it again."))?)
            }
        }
    }
}
