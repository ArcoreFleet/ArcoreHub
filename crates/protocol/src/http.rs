//! HTTP envelopes for spoke services.
//!
//! A spoke window's request to one of its service routes travels
//! Hub -> runtime (`spoke.http`) -> service (`service.http`) as an [`HttpRequest`], and
//! the answer comes back as an [`HttpResponse`]. Bodies are base64 in JSON.
//!
//! Header filtering happens at both ends of the trust boundary: the Hub strips
//! cookies and origin data before forwarding, and replaces security headers on the way
//! back, so a service can neither read another site's cookies nor weaken the window's
//! content security policy. Identity is never a header: the runtime knows which app a
//! request belongs to from the broker's verified registration.

use serde::{Deserialize, Serialize};

/// Largest request or response body carried to or from a service.
pub const MAX_HTTP_BODY_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_HTTP_HEADERS: usize = 64;
pub const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
pub const MAX_HTTP_TARGET: usize = 4096;

pub const METHODS: &[&str] = &["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];

/// Request headers never forwarded to a service: transport details the runtime owns,
/// and ambient credentials (cookies) that would let one origin's state leak into
/// another's.
pub const STRIPPED_REQUEST_HEADERS: &[&str] = &[
    "host",
    "cookie",
    "origin",
    "referer",
    "connection",
    "keep-alive",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "content-length",
];

/// Response headers a service may not set. The Hub supplies its own security headers
/// and the transport supplies framing.
pub const STRIPPED_RESPONSE_HEADERS: &[&str] = &[
    "set-cookie",
    "set-cookie2",
    "content-security-policy",
    "content-security-policy-report-only",
    "x-content-type-options",
    "x-frame-options",
    "referrer-policy",
    "permissions-policy",
    "strict-transport-security",
    "cross-origin-opener-policy",
    "cross-origin-embedder-policy",
    "cross-origin-resource-policy",
    "access-control-allow-origin",
    "access-control-allow-credentials",
    "access-control-allow-headers",
    "access-control-allow-methods",
    "access-control-expose-headers",
    "connection",
    "keep-alive",
    "transfer-encoding",
    "content-length",
    "trailer",
    "upgrade",
];

/// Host header every service request carries: the spoke window's own origin, so
/// absolute URLs a service builds (pagination links, image URLs) point back to it.
pub const SPOKE_HOST: &str = "spoke.localhost";

/// What the runtime tells a service before any request (`service.init`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceInit {
    pub app_id: String,
    /// Build channel (`prod`, `dev`, `dev<instance>`).
    pub channel: String,
    /// Private, persistent folder for this app's service data. Already created.
    pub data_dir: std::path::PathBuf,
    /// 256-bit database key (64 hex characters) for spokes whose manifest declares
    /// `storage.adapter = local_encrypted`. The runtime keeps it sealed with DPAPI
    /// outside `data_dir`; the service holds it only in memory (SVC-06).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_key_hex: Option<String>,
}

impl std::fmt::Debug for ServiceInit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceInit")
            .field("app_id", &self.app_id)
            .field("channel", &self.channel)
            .field("data_dir", &self.data_dir)
            .field(
                "database_key_hex",
                &self.database_key_hex.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpRequest {
    pub method: String,
    /// Path and optional query, for example `/api/notes/?page=2`.
    pub target: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub body_base64: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpResponse {
    pub status: u16,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub body_base64: String,
}

impl HttpRequest {
    /// The path part of `target`, without the query.
    pub fn path(&self) -> &str {
        self.target.split_once('?').map_or(&self.target, |(p, _)| p)
    }

    /// Structural validation shared by the runtime and the service SDK.
    pub fn validate(&self) -> Result<(), String> {
        if !METHODS.contains(&self.method.as_str()) {
            return Err(format!("method {} is not allowed", self.method));
        }
        let t = &self.target;
        if !t.starts_with('/')
            || t.starts_with("//")
            || t.len() > MAX_HTTP_TARGET
            || t.bytes()
                .any(|b| b.is_ascii_control() || b == b' ' || b == b'#')
        {
            return Err("invalid request target".into());
        }
        // Dot segments would let `/api/../x` reach a path outside the declared route.
        if self
            .path()
            .split('/')
            .any(|seg| seg == ".." || seg == "." || seg.eq_ignore_ascii_case("%2e%2e"))
            || self.path().to_ascii_lowercase().contains("%2f")
            || self.path().contains('\\')
        {
            return Err("request path may not contain dot segments or encoded slashes".into());
        }
        validate_headers(&self.headers)
    }
}

impl HttpResponse {
    pub fn validate(&self) -> Result<(), String> {
        if !(100..=599).contains(&self.status) {
            return Err(format!("invalid status {}", self.status));
        }
        validate_headers(&self.headers)
    }

    /// A plain-text response, used for errors raised before a service answers.
    pub fn text(status: u16, message: &str) -> Self {
        use base64::Engine as _;
        Self {
            status,
            headers: vec![("content-type".into(), "text/plain; charset=utf-8".into())],
            body_base64: base64::engine::general_purpose::STANDARD.encode(message),
        }
    }
}

fn valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

fn validate_headers(headers: &[(String, String)]) -> Result<(), String> {
    if headers.len() > MAX_HTTP_HEADERS {
        return Err("too many headers".into());
    }
    let mut total = 0;
    for (k, v) in headers {
        total += k.len() + v.len();
        if !valid_header_name(k) {
            return Err(format!("invalid header name {k:?}"));
        }
        // No CR/LF or other controls: no header injection through the envelope.
        if v.bytes()
            .any(|b| (b.is_ascii_control() && b != b'\t') || b == 0x7f)
        {
            return Err(format!("invalid value for header {k}"));
        }
    }
    if total > MAX_HTTP_HEADER_BYTES {
        return Err("headers too large".into());
    }
    Ok(())
}

/// Drop headers on `stripped` (case-insensitive), lowercasing the names kept.
pub fn filter_headers<'a>(
    headers: impl IntoIterator<Item = (&'a str, &'a str)>,
    stripped: &[&str],
) -> Vec<(String, String)> {
    headers
        .into_iter()
        .filter(|(k, _)| !stripped.iter().any(|s| s.eq_ignore_ascii_case(k)))
        .map(|(k, v)| (k.to_ascii_lowercase(), v.to_owned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(method: &str, target: &str) -> HttpRequest {
        HttpRequest {
            method: method.into(),
            target: target.into(),
            headers: vec![],
            body_base64: String::new(),
        }
    }

    #[test]
    fn accepts_ordinary_requests() {
        assert!(req("GET", "/api/notes/?q=a%20b&page=2").validate().is_ok());
        assert_eq!(req("GET", "/api/x?y=1").path(), "/api/x");
    }

    #[test]
    fn rejects_traversal_and_bad_targets() {
        for t in [
            "api/x",
            "//evil.example/x",
            "/api/../secret",
            "/api/./x",
            "/api/%2E%2E/x",
            "/api/a%2Fb",
            "/api\\x",
            "/api/x y",
            "/api/x#frag",
        ] {
            assert!(req("GET", t).validate().is_err(), "{t}");
        }
        assert!(req("TRACE", "/api/").validate().is_err());
        assert!(req("CONNECT", "/api/").validate().is_err());
    }

    #[test]
    fn rejects_header_injection() {
        let mut r = req("GET", "/api/");
        r.headers = vec![("x-a".into(), "1\r\nset-cookie: a=b".into())];
        assert!(r.validate().is_err());
        r.headers = vec![("bad name".into(), "1".into())];
        assert!(r.validate().is_err());
        let resp = HttpResponse {
            status: 200,
            headers: vec![("x".into(), "a\nb".into())],
            body_base64: String::new(),
        };
        assert!(resp.validate().is_err());
    }

    #[test]
    fn service_init_never_prints_its_key() {
        let init = ServiceInit {
            app_id: "com.example.a".into(),
            channel: "dev".into(),
            data_dir: "C:/x".into(),
            database_key_hex: Some("ab".repeat(32)),
        };
        let shown = format!("{init:?}");
        assert!(!shown.contains("abab"), "{shown}");
        assert!(shown.contains("<redacted>"));
    }

    #[test]
    fn filters_case_insensitively() {
        let kept = filter_headers(
            [
                ("Cookie", "a=b"),
                ("Content-Type", "application/json"),
                ("SET-COOKIE", "x"),
            ],
            &[STRIPPED_REQUEST_HEADERS, STRIPPED_RESPONSE_HEADERS].concat(),
        );
        assert_eq!(
            kept,
            vec![("content-type".into(), "application/json".into())]
        );
    }
}
