//! SDK for a spoke's native service.
//!
//! A spoke whose manifest declares `service` ships a program built with this crate. The
//! ArcoreHub runtime starts it on first use with a private pipe name, and it serves the
//! spoke window's requests under the declared routes:
//!
//! ```text
//! spoke window ──fetch /api/..──▶ Hub ──spoke.http──▶ runtime ──service.http──▶ this program
//! ```
//!
//! Write the HTTP side as any `tower` service, for example an `axum::Router`, and hand
//! it to [`run`]. Requests arrive as ordinary `http::Request`s; there is no cookie or
//! CSRF dance because only the runtime can reach the pipe, and the Hub has already
//! established which app the request belongs to.
//!
//! Bodies up to [`MAX_HTTP_BODY_BYTES`] are carried each way. Frameworks have their own,
//! often lower, defaults (axum allows 2 MiB unless `DefaultBodyLimit` is raised).
//!
//! Every request carries `Host: spoke.localhost`, the window's own origin.
//!
//! The program must not be launched by hand: without the runtime's pipe it exits.

#![cfg(windows)]

use arcore_ipc::frame::{read_frame_limited, write_json_limited};
use arcore_ipc::handshake;
use arcore_ipc::mux::serve_concurrent;
use arcore_protocol::ProtocolRange;
use arcore_protocol::http::{HttpRequest, HttpResponse, SPOKE_HOST};
pub use arcore_protocol::http::{MAX_HTTP_BODY_BYTES, ServiceInit};
use arcore_protocol::ipc::{ErrorCode, MAX_HTTP_MESSAGE_BYTES, Request, Response};
use arcore_windows_platform::{
    connect_client, current_session_id, process_image_path, process_session_id, server_process_id,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use std::fmt::Display;
use std::process::ExitCode;
use std::time::Duration;
use tower_service::Service;

/// Command-line flag the runtime uses to pass the pipe name.
pub const PIPE_ARG: &str = "--arcore-pipe";
/// File name of the only process allowed to own a service pipe.
const RUNTIME_EXE: &str = "arcore-hub-runtime.exe";
/// Requests handled at once; further requests wait their turn.
const MAX_IN_FLIGHT: usize = 32;

/// The body type requests arrive with.
pub type Body = Full<Bytes>;

/// Run the service: connect to the runtime, receive [`ServiceInit`], build the HTTP
/// service with `make`, then answer requests until the runtime disconnects.
pub async fn run<M, MF, S, B, E>(make: M) -> ExitCode
where
    M: FnOnce(ServiceInit) -> MF,
    MF: Future<Output = Result<S, E>>,
    E: Display,
    S: Service<http::Request<Body>, Response = http::Response<B>> + Clone + Send + Sync + 'static,
    S::Future: Send + 'static,
    S::Error: Display,
    B: http_body::Body<Data = Bytes> + Send + 'static,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    match run_inner(make).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("arcore-service event=fatal error={e}");
            ExitCode::FAILURE
        }
    }
}

fn pipe_from_args() -> Result<String, String> {
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == PIPE_ARG {
            return args
                .next()
                .ok_or_else(|| format!("{PIPE_ARG} needs a value"));
        }
    }
    Err("this program is started by ArcoreHub and cannot be run directly".into())
}

/// The pipe's owner must be the ArcoreHub runtime in our Windows session.
fn verify_runtime(pid: u32) -> Result<(), String> {
    let ours = current_session_id().map_err(|e| e.to_string())?;
    if process_session_id(pid).map_err(|e| e.to_string())? != ours {
        return Err("service pipe is owned by another session".into());
    }
    let image = process_image_path(pid).map_err(|e| e.to_string())?;
    let name = image
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    if !name.eq_ignore_ascii_case(RUNTIME_EXE) {
        return Err(format!(
            "service pipe is owned by {name:?}, not the runtime"
        ));
    }
    Ok(())
}

async fn run_inner<M, MF, S, B, E>(make: M) -> Result<(), String>
where
    M: FnOnce(ServiceInit) -> MF,
    MF: Future<Output = Result<S, E>>,
    E: Display,
    S: Service<http::Request<Body>, Response = http::Response<B>> + Clone + Send + Sync + 'static,
    S::Future: Send + 'static,
    S::Error: Display,
    B: http_body::Body<Data = Bytes> + Send + 'static,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let name = pipe_from_args()?;
    if !name.starts_with(r"\\.\pipe\ArcoreHub.") {
        return Err("unexpected pipe name".into());
    }
    let mut pipe = connect_client(&name, Duration::from_secs(5))
        .await
        .map_err(|e| format!("connect: {e}"))?;
    verify_runtime(server_process_id(&pipe).map_err(|e| e.to_string())?)?;
    let build = format!("arcore-spoke-service {}", env!("CARGO_PKG_VERSION"));
    let protocol = handshake::server(&mut pipe, ProtocolRange::CURRENT, &build)
        .await
        .map_err(|e| format!("handshake: {e}"))?;

    // The first request must be `service.init`.
    let bytes = read_frame_limited(&mut pipe, MAX_HTTP_MESSAGE_BYTES)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("runtime closed before init")?;
    let req = Request::decode_with_limit(&bytes, protocol, MAX_HTTP_MESSAGE_BYTES)
        .map_err(|e| e.to_string())?;
    if req.op != "service.init" {
        return Err(format!("expected service.init, got {}", req.op));
    }
    let init: ServiceInit =
        serde_json::from_value(req.payload.clone()).map_err(|e| format!("init: {e}"))?;
    let svc = match make(init).await {
        Ok(s) => s,
        Err(e) => {
            let resp = Response::error(
                req.id,
                ErrorCode::Internal,
                format!("service failed to start: {e}"),
            );
            let _ = write_json_limited(&mut pipe, &resp, MAX_HTTP_MESSAGE_BYTES).await;
            return Err(e.to_string());
        }
    };
    write_json_limited(
        &mut pipe,
        &Response::ok(
            req.id,
            serde_json::json!({ "ready": true, "pid": std::process::id() }),
        ),
        MAX_HTTP_MESSAGE_BYTES,
    )
    .await
    .map_err(|e| e.to_string())?;

    serve_concurrent(
        pipe,
        protocol,
        MAX_HTTP_MESSAGE_BYTES,
        MAX_IN_FLIGHT,
        move |req| {
            let svc = svc.clone();
            async move { handle(svc, req).await }
        },
    )
    .await
    .map_err(|e| e.to_string())
}

async fn handle<S, B>(svc: S, req: Request) -> Response
where
    S: Service<http::Request<Body>, Response = http::Response<B>>,
    S::Error: Display,
    B: http_body::Body<Data = Bytes>,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    match req.op.as_str() {
        "service.ping" => Response::ok(req.id, serde_json::json!({ "pong": true })),
        "service.http" => {
            let resp = match serde_json::from_value::<HttpRequest>(req.payload) {
                Ok(r) => call(svc, r).await,
                Err(e) => HttpResponse::text(400, &format!("bad request envelope: {e}")),
            };
            match serde_json::to_value(resp) {
                Ok(v) => Response::ok(req.id, v),
                Err(e) => Response::error(req.id, ErrorCode::Internal, e.to_string()),
            }
        }
        other => Response::error(
            req.id,
            ErrorCode::UnknownOperation,
            format!("unknown service operation {other}"),
        ),
    }
}

/// Translate one envelope into an `http::Request`, call the service, and translate back.
pub async fn call<S, B>(mut svc: S, env: HttpRequest) -> HttpResponse
where
    S: Service<http::Request<Body>, Response = http::Response<B>>,
    S::Error: Display,
    B: http_body::Body<Data = Bytes>,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    if let Err(e) = env.validate() {
        return HttpResponse::text(400, &e);
    }
    let body = match STANDARD.decode(&env.body_base64) {
        Ok(b) if b.len() <= MAX_HTTP_BODY_BYTES => b,
        Ok(_) => return HttpResponse::text(413, "request body too large"),
        Err(_) => return HttpResponse::text(400, "request body is not valid base64"),
    };
    let mut builder = http::Request::builder()
        .method(env.method.as_str())
        .uri(env.target.as_str());
    // The Hub strips the window's Host; give the service the spoke origin instead so
    // any absolute URL it builds points back to the same window.
    builder = builder.header(http::header::HOST, SPOKE_HOST);
    for (k, v) in &env.headers {
        if !k.eq_ignore_ascii_case("host") {
            builder = builder.header(k.as_str(), v.as_str());
        }
    }
    let request = match builder.body(Full::new(Bytes::from(body))) {
        Ok(r) => r,
        Err(e) => return HttpResponse::text(400, &e.to_string()),
    };
    if let Err(e) = std::future::poll_fn(|cx| svc.poll_ready(cx)).await {
        return HttpResponse::text(503, &e.to_string());
    }
    let response = match svc.call(request).await {
        Ok(r) => r,
        Err(e) => return HttpResponse::text(500, &e.to_string()),
    };
    let (parts, body) = response.into_parts();
    let bytes = match Limited::new(body, MAX_HTTP_BODY_BYTES).collect().await {
        Ok(c) => c.to_bytes(),
        Err(_) => return HttpResponse::text(502, "response body too large or failed"),
    };
    let headers = parts
        .headers
        .iter()
        .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
        .collect();
    HttpResponse {
        status: parts.status.as_u16(),
        headers,
        body_base64: STANDARD.encode(&bytes),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::Infallible;
    use std::task::{Context, Poll};

    /// Echoes method, target, one header and the body length.
    #[derive(Clone)]
    struct Echo;

    impl Service<http::Request<Body>> for Echo {
        type Response = http::Response<Full<Bytes>>;
        type Error = Infallible;
        type Future =
            std::pin::Pin<Box<dyn Future<Output = Result<Self::Response, Infallible>> + Send>>;

        fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, req: http::Request<Body>) -> Self::Future {
            Box::pin(async move {
                let method = req.method().to_string();
                let target = req.uri().to_string();
                let ct = req
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let host = req
                    .headers()
                    .get("host")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let body = req
                    .into_body()
                    .collect()
                    .await
                    .map(|c| c.to_bytes())
                    .unwrap_or_default();
                let text = format!("{method} {target} {ct} {} {host}", body.len());
                Ok(http::Response::builder()
                    .status(201)
                    .header("content-type", "text/plain")
                    .header("x-app", "echo")
                    .body(Full::new(Bytes::from(text)))
                    .expect("response"))
            })
        }
    }

    fn env(method: &str, target: &str, body: &[u8]) -> HttpRequest {
        HttpRequest {
            method: method.into(),
            target: target.into(),
            headers: vec![("content-type".into(), "application/octet-stream".into())],
            body_base64: STANDARD.encode(body),
        }
    }

    fn text(r: &HttpResponse) -> String {
        String::from_utf8(STANDARD.decode(&r.body_base64).expect("b64")).expect("utf8")
    }

    #[tokio::test]
    async fn translates_requests_and_responses() {
        let r = call(Echo, env("POST", "/api/x?y=1", &[0, 1, 2, 255])).await;
        assert_eq!(r.status, 201);
        assert_eq!(
            text(&r),
            "POST /api/x?y=1 application/octet-stream 4 spoke.localhost"
        );
        assert!(r.headers.contains(&("x-app".into(), "echo".into())));
    }

    #[tokio::test]
    async fn rejects_bad_envelopes_before_the_service() {
        assert_eq!(call(Echo, env("GET", "/api/../x", b"")).await.status, 400);
        assert_eq!(call(Echo, env("TRACE", "/api/", b"")).await.status, 400);
        let mut bad = env("POST", "/api/", b"");
        bad.body_base64 = "***".into();
        assert_eq!(call(Echo, bad).await.status, 400);
    }
}
