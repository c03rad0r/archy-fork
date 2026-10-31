use super::{build_response, ApiHandler};
use anyhow::Result;
use hyper::{Body, HeaderMap, Response, StatusCode};
impl ApiHandler {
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
