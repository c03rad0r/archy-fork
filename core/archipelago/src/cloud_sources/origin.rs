//! Full dashboard origin binding for private account APIs. The external origin
//! header is authoritative only on loopback proxy connections and must be
//! overwritten by the paired nginx template/migration.
use hyper::{http::Extensions, HeaderMap};
use reqwest::Url;
const PROXY_ORIGIN: &str = "x-archipelago-dashboard-origin";
fn one(headers: &HeaderMap, name: &str) -> Result<Option<String>, ()> {
    let mut values = headers.get_all(name).iter();
    let value = values.next();
    if values.next().is_some() {
        return Err(());
    }
    value
        .map(|value| value.to_str().map(str::to_owned).map_err(|_| ()))
        .transpose()
}
fn origin(value: &str, allow_path: bool) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && (allow_path || (url.path() == "/" && url.query().is_none() && url.fragment().is_none())))
    .then_some(url)
}
pub(crate) fn allowed(headers: &HeaderMap, extensions: &Extensions, dev_mode: bool) -> bool {
    let Ok(Some(host)) = one(headers, "host") else {
        return false;
    };
    let Some(direct) = origin(&format!("http://{host}"), false) else {
        return false;
    };
    let Ok(proxy) = one(headers, PROXY_ORIGIN) else {
        return false;
    };
    let loopback = extensions
        .get::<crate::api::rpc::PeerAddr>()
        .is_some_and(|peer| peer.0.ip().is_loopback());
    let expected = if loopback {
        match proxy {
            Some(value) => match origin(&value, false) {
                Some(url) if url.host_str() == direct.host_str() => url,
                _ => return false,
            },
            None => direct,
        }
    } else {
        direct
    };
    let Ok(site) = one(headers, "sec-fetch-site") else {
        return false;
    };
    if site
        .as_deref()
        .is_some_and(|site| !matches!(site, "same-origin" | "none"))
    {
        return false;
    }
    for (header, allow_path) in [("origin", false), ("referer", true)] {
        let Ok(value) = one(headers, header) else {
            return false;
        };
        if let Some(value) = value {
            let Some(actual) = origin(&value, allow_path) else {
                return false;
            };
            let same = actual.origin() == expected.origin();
            let vite = dev_mode
                && loopback
                && actual.scheme() == "http"
                && actual.port_or_known_default() == Some(8100)
                && matches!(actual.host_str(), Some("localhost" | "127.0.0.1"))
                && matches!(expected.host_str(), Some("localhost" | "127.0.0.1"));
            if !same && !vite {
                return false;
            }
        }
    }
    // Originless media/navigation and local CLI remain session gated. Their
    // opaque handle can be minted only by the owner via CSRF-protected RPC.
    true
}
#[cfg(test)]
mod tests {
    use super::*;
    fn request(peer: &str, origin: Option<&str>, proxy: Option<&str>) -> (HeaderMap, Extensions) {
        let mut headers = HeaderMap::new();
        headers.insert("host", "node.local".parse().unwrap());
        if let Some(value) = origin {
            headers.insert("origin", value.parse().unwrap());
        }
        if let Some(value) = proxy {
            headers.insert(PROXY_ORIGIN, value.parse().unwrap());
        }
        let mut extensions = Extensions::new();
        extensions.insert(crate::api::rpc::PeerAddr(peer.parse().unwrap()));
        (headers, extensions)
    }
    #[test]
    fn only_actual_dashboard_origin_can_use_private_sources() {
        let (mut headers, ext) = request(
            "127.0.0.1:3210",
            Some("https://node.local"),
            Some("https://node.local"),
        );
        assert!(allowed(&headers, &ext, false));
        for origin in [
            "https://foreign.example",
            "http://node.local:2283",
            "null",
            "http://node.local",
        ] {
            headers.insert("origin", origin.parse().unwrap());
            assert!(!allowed(&headers, &ext, false), "{origin}");
        }
        headers.remove("origin");
        headers.insert(
            "referer",
            "https://node.local/dashboard/cloud".parse().unwrap(),
        );
        headers.insert("sec-fetch-site", "same-origin".parse().unwrap());
        assert!(allowed(&headers, &ext, false));
        headers.insert("sec-fetch-site", "same-site".parse().unwrap());
        assert!(!allowed(&headers, &ext, false));
        let (headers, ext) = request(
            "192.0.2.5:1234",
            Some("https://node.local"),
            Some("https://node.local"),
        );
        assert!(!allowed(&headers, &ext, false));
        let (headers, ext) = request("127.0.0.1:1234", Some("https://node.local"), None);
        assert!(!allowed(&headers, &ext, false));
        let (mut headers, ext) = request(
            "127.0.0.1:1234",
            Some("https://node.local"),
            Some("https://node.local"),
        );
        headers.append(PROXY_ORIGIN, "https://node.local".parse().unwrap());
        assert!(!allowed(&headers, &ext, false));
        let (headers, ext) = request("192.0.2.5:1234", None, None);
        assert!(allowed(&headers, &ext, false));
    }
}

/// Narrow migration of the shipped dashboard RPC/blob locations. Unknown proxy
/// layouts stay unchanged and fail closed at the API boundary.
pub(crate) fn nginx_headers(content: &str) -> String {
    let lines: Vec<_> = content.lines().collect();
    let mut output = String::new();
    let mut cursor = 0;
    while cursor < lines.len() {
        let line = lines[cursor];
        let selected = matches!(
            line.trim(),
            "location = /rpc/v1 {" | "location /rpc/ {" | "location /api/blob {"
        );
        if !selected {
            output.push_str(line);
            output.push('\n');
            cursor += 1;
            continue;
        }
        let start = cursor;
        let mut depth: i32 = 0;
        loop {
            let code = lines[cursor].split('#').next().unwrap_or("");
            depth += code.bytes().filter(|v| *v == b'{').count() as i32;
            depth -= code.bytes().filter(|v| *v == b'}').count() as i32;
            cursor += 1;
            if depth == 0 || cursor == lines.len() {
                break;
            }
        }
        if depth != 0 {
            return content.to_owned();
        }
        let block = &lines[start..cursor];
        let backend = block
            .iter()
            .any(|line| line.trim() == "proxy_pass http://127.0.0.1:5678;");
        let host = block.iter().any(|line| {
            matches!(
                line.trim(),
                "proxy_set_header Host $host;" | "proxy_set_header Host $http_host;"
            )
        });
        for line in block {
            let fields: Vec<_> = line.split_whitespace().collect();
            let marker = fields.first() == Some(&"proxy_set_header")
                && fields
                    .get(1)
                    .is_some_and(|value| value.eq_ignore_ascii_case(PROXY_ORIGIN));
            if backend && host && marker {
                continue;
            }
            output.push_str(line);
            output.push('\n');
            if backend
                && host
                && matches!(
                    line.trim(),
                    "proxy_set_header Host $host;" | "proxy_set_header Host $http_host;"
                )
            {
                let indent: String = line
                    .chars()
                    .take_while(|value| value.is_whitespace())
                    .collect();
                output.push_str(&format!("{indent}proxy_set_header X-Archipelago-Dashboard-Origin $scheme://$http_host;\n"));
            }
        }
    }
    if !content.ends_with('\n') {
        output.pop();
    }
    output
}

#[cfg(test)]
mod migration_tests {
    use super::*;
    #[test]
    fn every_shipped_rpc_and_blob_proxy_has_exact_overwrite_and_legacy_migration_matches() {
        let template = include_str!("../../../../image-recipe/configs/nginx-archipelago.conf");
        let marker = "proxy_set_header X-Archipelago-Dashboard-Origin $scheme://$http_host;";
        assert_eq!(template.matches(marker).count(), 5);
        assert_eq!(nginx_headers(template), template);
        let legacy = template
            .lines()
            .filter(|line| !line.contains("X-Archipelago-Dashboard-Origin"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        assert_eq!(nginx_headers(&legacy), template);
    }
    #[test]
    fn shipped_proxy_header_is_overwritten_once_and_custom_app_routes_unchanged() {
        let block = "location = /rpc/v1 {\n    if ($request_method = GET) {\n        return 303 /;\n    }\n    proxy_pass http://127.0.0.1:5678;\n    proxy_set_header Host $host;\n    proxy_set_header X-Archipelago-Dashboard-Origin $http_x_archipelago_dashboard_origin;\n    proxy_set_header X-Archipelago-Dashboard-Origin \"spoof\";\n}\n";
        let app = "location /app/custom/ {\n    proxy_pass http://127.0.0.1:2283;\n    proxy_set_header Host $host;\n}\n";
        let fixed = nginx_headers(&format!("{block}{app}"));
        assert_eq!(
            fixed
                .matches("proxy_set_header X-Archipelago-Dashboard-Origin")
                .count(),
            1
        );
        assert!(
            fixed.contains("proxy_set_header X-Archipelago-Dashboard-Origin $scheme://$http_host;")
        );
        assert!(fixed.ends_with(app));
        assert_eq!(nginx_headers(&fixed), fixed);
    }
}
