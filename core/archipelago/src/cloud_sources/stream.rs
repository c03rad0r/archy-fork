//! Conditional, bounded upstream byte responses. No credential or upstream URL
//! is returned to the browser; dropping the HTTP body drops the upstream stream.
use anyhow::{ensure, Context, Result};
use hyper::{Body, HeaderMap as DownstreamHeaders, Response, StatusCode};
use reqwest::header::{HeaderMap as UpstreamHeaders, HeaderValue};
use std::time::{Duration, Instant};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Representation {
    pub length: u64,
    pub etag: HeaderValue,
    pub modified: Option<HeaderValue>,
}
impl Representation {
    pub fn from_head(response: &reqwest::Response) -> Result<Self> {
        ensure!(
            response.status().as_u16() == 200,
            "Source representation unavailable"
        );
        let length = response
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
            .context("Source representation size unavailable")?;
        let etag = response
            .headers()
            .get("etag")
            .cloned()
            .context("Source revision validator unavailable")?;
        ensure!(
            !etag.is_empty() && etag.as_bytes().len() <= 1024,
            "Invalid source revision validator"
        );
        Ok(Self {
            length,
            etag,
            modified: response.headers().get("last-modified").cloned(),
        })
    }
    pub fn request(
        &self,
        request: reqwest::RequestBuilder,
        range: Option<(u64, u64)>,
    ) -> Result<reqwest::RequestBuilder> {
        let mut request = request;
        if !self.etag.as_bytes().starts_with(b"W/") {
            request = request.header("If-Match", self.etag.clone());
        } else {
            // Express sendFile (Immich 2.7.4) emits a weak HTTP ETag. It is
            // not the asset checksum and must never be used as strong If-Match.
            let modified = self
                .modified
                .as_ref()
                .context("Weak source validator requires modification time")?;
            request = request.header("If-Unmodified-Since", modified.clone());
        }
        if let Some((start, end)) = range {
            request = request.header("Range", format!("bytes={start}-{end}"));
        }
        Ok(request)
    }
    fn validate(
        &self,
        status: u16,
        headers: &UpstreamHeaders,
        range: Option<(u64, u64)>,
    ) -> Result<u64> {
        ensure!(
            status == if range.is_some() { 206 } else { 200 },
            "Source did not honor conditional byte request"
        );
        ensure!(
            headers.get("etag") == Some(&self.etag),
            "Source representation changed"
        );
        if self.etag.as_bytes().starts_with(b"W/") {
            ensure!(
                headers.get("last-modified") == self.modified.as_ref(),
                "Source modification time changed"
            );
        }
        ensure!(
            headers
                .get("content-encoding")
                .is_none_or(|v| v == "identity"),
            "Encoded source bytes cannot satisfy exact ranges"
        );
        let length = range
            .map(|(start, end)| end - start + 1)
            .unwrap_or(self.length);
        ensure!(
            headers
                .get("content-length")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok())
                == Some(length),
            "Source byte length changed"
        );
        if let Some((start, end)) = range {
            let expected = format!("bytes {start}-{end}/{}", self.length);
            ensure!(
                headers.get("content-range").and_then(|v| v.to_str().ok())
                    == Some(expected.as_str()),
                "Source returned a different byte range"
            );
        } else {
            ensure!(
                !headers.contains_key("content-range"),
                "Unexpected partial source response"
            );
        }
        Ok(length)
    }
}
pub(super) fn inline_mime(mime: &str) -> bool {
    let base = mime.split(';').next().unwrap_or("").trim();
    matches!(
        base,
        "image/jpeg"
            | "image/png"
            | "image/webp"
            | "image/gif"
            | "image/avif"
            | "text/plain"
            | "application/pdf"
    ) || base.starts_with("audio/")
        || base.starts_with("video/")
}
#[derive(Debug)]
pub(crate) struct RangeNotSatisfiable(pub u64);
impl std::fmt::Display for RangeNotSatisfiable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Requested source range is unsatisfiable")
    }
}
impl std::error::Error for RangeNotSatisfiable {}
pub(super) fn selected_range(
    headers: &DownstreamHeaders,
    total: u64,
) -> Result<Option<(u64, u64)>> {
    if headers.get_all("range").iter().count() > 1 {
        return Err(RangeNotSatisfiable(total).into());
    }
    headers
        .get("range")
        .map(|value| {
            crate::media_stream::range(value.to_str().unwrap_or(""), total)
                .ok_or_else(|| anyhow::Error::new(RangeNotSatisfiable(total)))
        })
        .transpose()
}
pub(super) fn response(
    upstream: reqwest::Response,
    representation: Representation,
    range: Option<(u64, u64)>,
    mime: &str,
    filename: &str,
    download: bool,
) -> Result<Response<Body>> {
    let length = representation.validate(upstream.status().as_u16(), upstream.headers(), range)?;
    let deadline = Instant::now() + Duration::from_secs(2 * 60 * 60);
    let chunks = futures_util::stream::try_unfold(
        (upstream, length, deadline),
        |(mut upstream, left, deadline)| async move {
            if left == 0 {
                return Ok::<_, std::io::Error>(None);
            }
            if Instant::now() >= deadline {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "Source transfer deadline exceeded",
                ));
            }
            let chunk = tokio::time::timeout(Duration::from_secs(30), upstream.chunk())
                .await
                .map_err(|_| {
                    std::io::Error::new(std::io::ErrorKind::TimedOut, "Source transfer stalled")
                })?
                .map_err(|_| std::io::Error::other("Source transfer failed"))?
                .ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "Source transfer ended early",
                    )
                })?;
            if chunk.len() as u64 > left {
                return Err(std::io::Error::other(
                    "Source exceeded declared byte length",
                ));
            }
            let remaining = left - chunk.len() as u64;
            Ok(Some((chunk, (upstream, remaining, deadline))))
        },
    );
    let safe_name =
        percent_encoding::utf8_percent_encode(filename, percent_encoding::NON_ALPHANUMERIC);
    let mut response = Response::builder()
        .status(if range.is_some() {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        })
        .header("Content-Type", mime)
        .header("Content-Length", length)
        .header("Accept-Ranges", "bytes")
        .header("Cache-Control", "private, no-store")
        .header("X-Content-Type-Options", "nosniff")
        .header("Content-Security-Policy", "sandbox; default-src 'none'")
        .header(
            "Content-Disposition",
            format!(
                "{}; filename*=UTF-8''{safe_name}",
                if download { "attachment" } else { "inline" }
            ),
        );
    if let Some((start, end)) = range {
        response = response.header(
            "Content-Range",
            format!("bytes {start}-{end}/{}", representation.length),
        );
    }
    Ok(response.body(Body::wrap_stream(chunks))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wrong_revision_range_length_encoding_or_ignored_range_fails_before_bytes() {
        let expected = Representation {
            length: 10,
            etag: "\"revision\"".parse().unwrap(),
            modified: None,
        };
        let mut headers = UpstreamHeaders::new();
        headers.insert("etag", expected.etag.clone());
        headers.insert("content-length", "4".parse().unwrap());
        headers.insert("content-range", "bytes 2-5/10".parse().unwrap());
        assert_eq!(expected.validate(206, &headers, Some((2, 5))).unwrap(), 4);
        assert!(expected.validate(200, &headers, Some((2, 5))).is_err());
        headers.insert("content-length", "5".parse().unwrap());
        assert!(expected.validate(206, &headers, Some((2, 5))).is_err());
        headers.insert("content-length", "4".parse().unwrap());
        headers.insert("etag", "\"changed\"".parse().unwrap());
        assert!(expected.validate(206, &headers, Some((2, 5))).is_err());
        headers.insert("etag", expected.etag.clone());
        headers.insert("content-range", "bytes 3-6/10".parse().unwrap());
        assert!(expected.validate(206, &headers, Some((2, 5))).is_err());
        headers.insert("content-range", "bytes 2-5/10".parse().unwrap());
        headers.insert("content-encoding", "gzip".parse().unwrap());
        assert!(expected.validate(206, &headers, Some((2, 5))).is_err());
    }

    #[test]
    fn downstream_ranges_and_upstream_weak_validators_keep_separate_http_types() {
        let mut downstream = DownstreamHeaders::new();
        downstream.insert("range", "bytes=2-5".parse().unwrap());
        assert_eq!(selected_range(&downstream, 10).unwrap(), Some((2, 5)));
        downstream.append("range", "bytes=6-9".parse().unwrap());
        assert!(selected_range(&downstream, 10).is_err());

        let expected = Representation {
            length: 10,
            etag: "W/\"revision\"".parse().unwrap(),
            modified: Some("Mon, 09 Nov 2026 12:00:00 GMT".parse().unwrap()),
        };
        let mut upstream = UpstreamHeaders::new();
        upstream.insert("etag", expected.etag.clone());
        upstream.insert("last-modified", expected.modified.clone().unwrap());
        upstream.insert("content-length", "10".parse().unwrap());
        assert_eq!(expected.validate(200, &upstream, None).unwrap(), 10);
        upstream.insert(
            "last-modified",
            "Mon, 09 Nov 2026 12:00:01 GMT".parse().unwrap(),
        );
        assert!(expected.validate(200, &upstream, None).is_err());
        upstream.remove("last-modified");
        assert!(expected.validate(200, &upstream, None).is_err());
    }
}
