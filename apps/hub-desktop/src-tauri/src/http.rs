//! Forwarding spoke windows' service requests to the runtime (`spoke.http`).
//!
//! Service calls use their own small pool of runtime connections, separate from the
//! Hub's control connection, so a slow API call never blocks asset loading, storage
//! calls, or another API call. Each pooled connection accepts the larger HTTP frame
//! size, which the runtime grants only to the broker.

use crate::{SPOKE_CSP, http_error};
use arcore_hub_runtime::client::{RuntimeClient, connect_or_start};
use arcore_ipc::client::ClientError;
use arcore_protocol::http::{
    HttpRequest, HttpResponse, MAX_HTTP_BODY_BYTES, STRIPPED_REQUEST_HEADERS,
    STRIPPED_RESPONSE_HEADERS, filter_headers,
};
use arcore_protocol::ipc::ErrorCode;
use arcore_windows_platform::PeerPolicy;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::json;
use std::sync::Mutex;
use std::time::Duration;
use tauri::http::{HeaderName, HeaderValue, Response, StatusCode, header};
use tokio::sync::Semaphore;

/// Longest a single service request may take, end to end.
const HTTP_DEADLINE: Duration = Duration::from_secs(120);
/// Service requests in flight at once across all spoke windows.
const MAX_CONCURRENT: usize = 8;

pub struct HttpPool {
    idle: Mutex<Vec<RuntimeClient>>,
    permits: Semaphore,
}

impl Default for HttpPool {
    fn default() -> Self {
        Self {
            idle: Mutex::new(Vec::new()),
            permits: Semaphore::new(MAX_CONCURRENT),
        }
    }
}

enum CallError {
    Connect(String),
    Client(ClientError),
}

impl HttpPool {
    async fn connection(&self) -> Result<RuntimeClient, CallError> {
        if let Some(c) = self.idle.lock().ok().and_then(|mut v| v.pop()) {
            return Ok(c);
        }
        let policy =
            PeerPolicy::siblings_of_current_exe().map_err(|e| CallError::Connect(e.to_string()))?;
        let mut client = connect_or_start(&policy, "arcore-hub-http")
            .await
            .map_err(|e| CallError::Connect(e.to_string()))?;
        client.allow_http_frames();
        Ok(client)
    }

    fn give_back(&self, client: RuntimeClient) {
        if let Ok(mut v) = self.idle.lock()
            && v.len() < MAX_CONCURRENT
        {
            v.push(client);
        }
    }

    /// One `spoke.http` call. A pooled connection may have gone stale (the runtime
    /// restarted); safe methods are retried once on a fresh connection, others are not,
    /// because the service may already have acted on them.
    async fn call(
        &self,
        payload: serde_json::Value,
        retry_safe: bool,
    ) -> Result<serde_json::Value, CallError> {
        let _permit = self
            .permits
            .acquire()
            .await
            .map_err(|e| CallError::Connect(e.to_string()))?;
        for attempt in 0..2 {
            let mut client = self.connection().await?;
            match client
                .request_with_deadline("spoke.http", payload.clone(), HTTP_DEADLINE)
                .await
            {
                Ok(v) => {
                    self.give_back(client);
                    return Ok(v);
                }
                Err(e) if e.is_connection_lost() => {
                    if attempt == 0 && retry_safe {
                        continue;
                    }
                    return Err(CallError::Client(e));
                }
                Err(e) => {
                    self.give_back(client);
                    return Err(CallError::Client(e));
                }
            }
        }
        Err(CallError::Connect("runtime connection lost".into()))
    }
}

fn status_for(e: &CallError) -> StatusCode {
    match e {
        CallError::Connect(_) => StatusCode::SERVICE_UNAVAILABLE,
        CallError::Client(ClientError::Timeout) => StatusCode::GATEWAY_TIMEOUT,
        CallError::Client(ClientError::Remote(b)) => match b.code {
            ErrorCode::InvalidRequest => StatusCode::BAD_REQUEST,
            ErrorCode::PermissionDenied | ErrorCode::Unauthorized => StatusCode::FORBIDDEN,
            ErrorCode::NotFound => StatusCode::NOT_FOUND,
            ErrorCode::DeadlineExceeded => StatusCode::GATEWAY_TIMEOUT,
            ErrorCode::ResourceExhausted | ErrorCode::MessageTooLarge => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            _ => StatusCode::BAD_GATEWAY,
        },
        CallError::Client(_) => StatusCode::BAD_GATEWAY,
    }
}

fn error_text(e: &CallError) -> String {
    match e {
        CallError::Connect(m) => format!("The ArcoreHub runtime is unavailable: {m}"),
        CallError::Client(ClientError::Remote(b)) => b.message.clone(),
        CallError::Client(other) => other.to_string(),
    }
}

/// Forward one request from a spoke window to its service and build the response.
pub async fn forward(
    pool: &HttpPool,
    app_id: &str,
    request: tauri::http::Request<Vec<u8>>,
) -> Response<Vec<u8>> {
    let (parts, body) = request.into_parts();
    if body.len() > MAX_HTTP_BODY_BYTES {
        return http_error(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let target = parts
        .uri
        .path_and_query()
        .map_or_else(|| parts.uri.path().to_owned(), |pq| pq.as_str().to_owned());
    let headers = filter_headers(
        parts
            .headers
            .iter()
            .filter_map(|(k, v)| Some((k.as_str(), v.to_str().ok()?))),
        STRIPPED_REQUEST_HEADERS,
    );
    let method = parts.method.as_str().to_owned();
    let retry_safe = matches!(method.as_str(), "GET" | "HEAD" | "OPTIONS");
    let envelope = HttpRequest {
        method,
        target,
        headers,
        body_base64: STANDARD.encode(&body),
    };
    let payload = json!({ "app_id": app_id, "request": envelope });
    let resp = match pool.call(payload, retry_safe).await {
        Ok(v) => match serde_json::from_value::<HttpResponse>(v) {
            Ok(r) => r,
            Err(_) => return http_error(StatusCode::BAD_GATEWAY),
        },
        Err(e) => HttpResponse::text(status_for(&e).as_u16(), &error_text(&e)),
    };
    build(resp)
}

/// Turn a service response into the window's response, keeping the service's own
/// headers except those the Hub controls, and adding the Hub's security headers.
fn build(resp: HttpResponse) -> Response<Vec<u8>> {
    let Ok(body) = STANDARD.decode(&resp.body_base64) else {
        return http_error(StatusCode::BAD_GATEWAY);
    };
    let Ok(status) = StatusCode::from_u16(resp.status) else {
        return http_error(StatusCode::BAD_GATEWAY);
    };
    let mut builder = Response::builder().status(status);
    let mut has_cache_control = false;
    for (k, v) in filter_headers(
        resp.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())),
        STRIPPED_RESPONSE_HEADERS,
    ) {
        let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(&v),
        ) else {
            continue;
        };
        has_cache_control |= name == header::CACHE_CONTROL;
        builder = builder.header(name, value);
    }
    if !has_cache_control {
        builder = builder.header(header::CACHE_CONTROL, "no-store");
    }
    builder
        .header("Content-Security-Policy", SPOKE_CSP)
        .header("X-Content-Type-Options", "nosniff")
        .header("Referrer-Policy", "no-referrer")
        .body(body)
        .unwrap_or_else(|_| http_error(StatusCode::BAD_GATEWAY))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn security_headers_cannot_be_overridden() {
        let resp = build(HttpResponse {
            status: 201,
            headers: vec![
                ("content-type".into(), "application/json".into()),
                ("content-security-policy".into(), "default-src *".into()),
                ("set-cookie".into(), "a=b".into()),
                ("x-app".into(), "1".into()),
            ],
            body_base64: STANDARD.encode("{}"),
        });
        assert_eq!(resp.status(), StatusCode::CREATED);
        let h = resp.headers();
        assert_eq!(h["content-security-policy"], SPOKE_CSP);
        assert!(h.get("set-cookie").is_none());
        assert_eq!(h["x-app"], "1");
        assert_eq!(h["cache-control"], "no-store");
        assert_eq!(h.get_all("content-security-policy").iter().count(), 1);
    }
}
