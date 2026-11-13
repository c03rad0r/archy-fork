//! Static, credential-free provider script for GitWorkshop's isolated app origin.
//! The app image references this root path; proxying it to its SPA returned HTML.
use hyper::{header, Body, Method, Response, StatusCode};
use std::path::Path;

pub(super) fn is_provider_path(app_id: &str, path: &str) -> bool {
    app_id == "archipelago-source" && path == "/nostr-provider.js"
}

pub(super) async fn serve(method: &Method, file: &Path) -> Response<Body> {
    if method != Method::GET && method != Method::HEAD {
        return Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(header::ALLOW, "GET, HEAD")
            .body(Body::empty())
            .unwrap();
    }
    match tokio::fs::read(file).await {
        Ok(bytes) if !bytes.is_empty() && bytes.len() <= 1_048_576 => Response::builder()
            .status(StatusCode::OK)
            .header(
                header::CONTENT_TYPE,
                "application/javascript; charset=utf-8",
            )
            .header(header::CONTENT_LENGTH, bytes.len())
            // A previously served SPA fallback may have been cached at an
            // older provider URL. Never let this exact script become a
            // reusable browser cache entry across node upgrades.
            .header(header::CACHE_CONTROL, "no-store")
            .header("X-Content-Type-Options", "nosniff")
            .body(if method == Method::HEAD {
                Body::empty()
            } else {
                Body::from(bytes)
            })
            .unwrap(),
        _ => Response::builder()
            .status(StatusCode::SERVICE_UNAVAILABLE)
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::from("Node signer provider is unavailable"))
            .unwrap(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_exact_source_provider_route_is_owned() {
        assert!(is_provider_path("archipelago-source", "/nostr-provider.js"));
        for path in [
            "/nostr-provider.js/",
            "/nostr-provider.js/../api",
            "/%6eostr-provider.js",
            "/api",
        ] {
            assert!(!is_provider_path("archipelago-source", path));
        }
        assert!(!is_provider_path("another-app", "/nostr-provider.js"));
    }
    #[tokio::test]
    async fn provider_is_javascript_with_head_parity_and_no_mutation_route() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("nostr-provider.js");
        tokio::fs::write(&file, b"window.nostr = {};\n")
            .await
            .unwrap();
        let get = serve(&Method::GET, &file).await;
        assert_eq!(get.status(), StatusCode::OK);
        assert_eq!(
            get.headers()[header::CONTENT_TYPE],
            "application/javascript; charset=utf-8"
        );
        assert_eq!(get.headers()[header::CACHE_CONTROL], "no-store");
        assert!(!get.headers().contains_key(header::SET_COOKIE));
        let length = get.headers()[header::CONTENT_LENGTH].clone();
        assert_eq!(
            hyper::body::to_bytes(get.into_body()).await.unwrap(),
            &b"window.nostr = {};\n"[..]
        );
        let head = serve(&Method::HEAD, &file).await;
        assert_eq!(head.headers()[header::CONTENT_LENGTH], length);
        assert!(hyper::body::to_bytes(head.into_body())
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            serve(&Method::POST, &file).await.status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        assert_eq!(
            serve(&Method::GET, &dir.path().join("missing"))
                .await
                .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
}
