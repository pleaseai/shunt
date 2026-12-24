use axum::http::{header, HeaderMap, HeaderName};

const HOP_BY_HOP_HEADERS: &[&str] = &[
    "connection",
    "host",
    "content-length",
    "transfer-encoding",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "upgrade",
];

pub fn filtered(headers: &HeaderMap) -> HeaderMap {
    let mut forwarded = HeaderMap::new();
    for (name, value) in headers {
        if !is_hop_by_hop(name) {
            forwarded.append(name, value.clone());
        }
    }
    forwarded
}

pub fn is_hop_by_hop(name: &HeaderName) -> bool {
    HOP_BY_HOP_HEADERS
        .iter()
        .any(|header| name.as_str().eq_ignore_ascii_case(header))
}

/// Whether a request either came from outside a browser (no `Origin`) or from
/// a page served by this same origin.
///
/// Fetch Metadata is the authoritative browser signal because a reverse proxy
/// may rewrite `Host`; the Origin/Host comparison remains the fallback for
/// browsers that do not send it. Neither signal is accepted when it says
/// cross-origin. The fallback also refuses `Origin: null` (a sandboxed frame, a
/// `data:` URL). With `Sec-Fetch-Site: same-origin` it passes, because a page
/// under `Referrer-Policy: no-referrer` can send that pair. On its own this does
/// not stop a rebinding attack, where the attacker's name resolves to this host
/// and the page really is same-origin.
pub(crate) fn same_origin_or_non_browser(headers: &HeaderMap) -> bool {
    if let Some(site) = headers
        .get("sec-fetch-site")
        .and_then(|value| value.to_str().ok())
    {
        return matches!(site, "same-origin" | "none");
    }

    let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    else {
        return true;
    };
    let Some(host) = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    // Host and port only, as documented for the unauthenticated endpoint, so
    // `http` and `https` on one host are not told apart here (the cookie slot
    // does compare them).
    crate::auth::jwt_slots::origin_matches_host(origin, host, None)
}

/// Request headers that describe the browser page a request came from. They are
/// dropped before a request is forwarded: shunt calls the upstream as a server,
/// not on behalf of that page. Anthropic answers an OAuth request that carries
/// `Origin` with `401 authentication_error` ("CORS requests must set
/// 'anthropic-dangerous-direct-browser-access' header"), which the pool would
/// take for a dead credential and answer with a forced refresh and a cooldown.
const BROWSER_CONTEXT_HEADERS: &[&str] = &["origin", "referer"];

/// Remove [`BROWSER_CONTEXT_HEADERS`] and every `Sec-Fetch-*` header.
pub(crate) fn strip_browser_context(headers: &mut HeaderMap) {
    for name in BROWSER_CONTEXT_HEADERS {
        headers.remove(*name);
    }
    let fetch_metadata: Vec<HeaderName> = headers
        .keys()
        .filter(|name| name.as_str().starts_with("sec-fetch-"))
        .cloned()
        .collect();
    for name in fetch_metadata {
        headers.remove(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fetch_metadata_distinguishes_same_origin_from_cross_site_with_rewritten_host() {
        let headers = |site: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::ORIGIN, "https://shunt.example".parse().unwrap());
            headers.insert(header::HOST, "127.0.0.1:8787".parse().unwrap());
            headers.insert("sec-fetch-site", site.parse().unwrap());
            headers
        };

        assert!(same_origin_or_non_browser(&headers("same-origin")));
        assert!(same_origin_or_non_browser(&headers("none")));
        assert!(!same_origin_or_non_browser(&headers("cross-site")));
        assert!(!same_origin_or_non_browser(&headers("same-site")));
    }

    #[test]
    fn origin_host_fallback_remains_strict_when_fetch_metadata_is_missing() {
        let mut headers = HeaderMap::new();
        headers.insert(header::ORIGIN, "https://shunt.example".parse().unwrap());
        headers.insert(header::HOST, "127.0.0.1:8787".parse().unwrap());
        assert!(!same_origin_or_non_browser(&headers));

        headers.insert(header::HOST, "shunt.example".parse().unwrap());
        assert!(same_origin_or_non_browser(&headers));
        headers.insert(header::ORIGIN, "https://evil.example".parse().unwrap());
        assert!(!same_origin_or_non_browser(&headers));

        headers.insert("sec-fetch-site", "same-site".parse().unwrap());
        assert!(!same_origin_or_non_browser(&headers));

        headers.remove(header::ORIGIN);
        headers.remove("sec-fetch-site");
        assert!(same_origin_or_non_browser(&headers));
    }

    #[test]
    fn strip_browser_context_drops_origin_referer_and_fetch_metadata_only() {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("origin", "https://evil.example"),
            ("referer", "https://evil.example/page"),
            ("sec-fetch-site", "cross-site"),
            ("sec-fetch-mode", "no-cors"),
            ("sec-fetch-dest", "empty"),
            ("anthropic-version", "2023-06-01"),
            ("user-agent", "claude-cli/2.1.0"),
        ] {
            headers.append(name, value.parse().unwrap());
        }
        strip_browser_context(&mut headers);
        let mut kept: Vec<_> = headers.keys().map(HeaderName::as_str).collect();
        kept.sort_unstable();
        assert_eq!(kept, ["anthropic-version", "user-agent"]);
    }
}
