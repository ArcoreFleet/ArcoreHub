use crate::frame::{FrameError, read_frame_limited, write_json_limited};
use arcore_protocol::ipc::{ErrorCode, MAX_MESSAGE_BYTES, Request, RequestId, Response};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use uuid::Uuid;

/// Serve requests on a negotiated connection until the peer disconnects.
///
/// Each request is decoded with the protocol's bounds and given its own deadline.
/// A malformed request gets one structured error reply and then the connection is
/// closed, because the stream can no longer be trusted to be in sync.
pub async fn serve<S, H, Fut>(stream: &mut S, protocol: u32, handler: H) -> Result<(), FrameError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    H: FnMut(Request) -> Fut,
    Fut: Future<Output = Response>,
{
    serve_with_limit(stream, protocol, MAX_MESSAGE_BYTES, handler).await
}

/// [`serve`] with an explicit frame bound, for connections that carry HTTP bodies.
pub async fn serve_with_limit<S, H, Fut>(
    stream: &mut S,
    protocol: u32,
    limit: usize,
    mut handler: H,
) -> Result<(), FrameError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    H: FnMut(Request) -> Fut,
    Fut: Future<Output = Response>,
{
    loop {
        let Some(bytes) = read_frame_limited(stream, limit).await? else {
            return Ok(());
        };
        let req = match Request::decode_with_limit(&bytes, protocol, limit) {
            Ok(r) => r,
            Err(e) => {
                let resp = Response::error(recover_id(&bytes), e.code(), e.to_string());
                write_json_limited(stream, &resp, limit).await?;
                return Ok(());
            }
        };
        let id = req.id;
        let deadline = Duration::from_millis(req.deadline_ms);
        let resp = match tokio::time::timeout(deadline, handler(req)).await {
            Ok(r) => r,
            Err(_) => Response::error(id, ErrorCode::DeadlineExceeded, "deadline exceeded"),
        };
        write_json_limited(stream, &resp, limit).await?;
    }
}

/// Best-effort extraction of the request id from a rejected message so the client can
/// correlate the error. Falls back to the nil id.
pub(crate) fn recover_id(bytes: &[u8]) -> RequestId {
    serde_json::from_slice::<serde_json::Value>(bytes)
        .ok()
        .and_then(|v| v.get("id").cloned())
        .and_then(|id| serde_json::from_value(id).ok())
        .unwrap_or(RequestId(Uuid::nil()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{ClientError, Connection};
    use crate::frame::{read_json, write_frame};
    use arcore_protocol::ipc::Outcome;
    use serde_json::json;
    use tokio::io::duplex;

    async fn echo(req: Request) -> Response {
        match req.op.as_str() {
            "test.echo" => Response::ok(req.id, req.payload),
            "test.slow" => {
                tokio::time::sleep(Duration::from_secs(60)).await;
                Response::ok(req.id, json!(null))
            }
            _ => Response::error(req.id, ErrorCode::UnknownOperation, "unknown"),
        }
    }

    #[tokio::test]
    async fn request_response_round_trip() {
        let (c, mut s) = duplex(64 * 1024);
        tokio::spawn(async move { serve(&mut s, 1, echo).await });
        let mut conn = Connection::new(c, 1);
        let v = conn
            .request("test.echo", json!({"a": 1}), Duration::from_secs(1))
            .await
            .expect("ok");
        assert_eq!(v, json!({"a": 1}));
        match conn
            .request("test.nope", json!(null), Duration::from_secs(1))
            .await
        {
            Err(ClientError::Remote(e)) => assert_eq!(e.code, ErrorCode::UnknownOperation),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn server_enforces_request_deadline() {
        let (c, mut s) = duplex(64 * 1024);
        tokio::spawn(async move { serve(&mut s, 1, echo).await });
        let mut conn = Connection::new(c, 1);
        match conn
            .request("test.slow", json!(null), Duration::from_millis(100))
            .await
        {
            Err(ClientError::Remote(e)) => assert_eq!(e.code, ErrorCode::DeadlineExceeded),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn malformed_request_gets_error_then_close() {
        let (mut c, mut s) = duplex(64 * 1024);
        let srv = tokio::spawn(async move { serve(&mut s, 1, echo).await });
        let bad = json!({"id": "6f1c2b8e-1d2a-4c3b-9e4f-0a1b2c3d4e5f", "protocol": 1,
                         "op": "test.echo", "deadline_ms": 1000, "app_id": "spoofed"});
        write_frame(&mut c, &serde_json::to_vec(&bad).expect("enc"))
            .await
            .expect("write");
        let resp: Response = read_json(&mut c).await.expect("read").expect("some");
        assert!(
            matches!(resp.outcome, Outcome::Error(ref e) if e.code == ErrorCode::InvalidRequest)
        );
        assert_eq!(
            resp.id.0.to_string(),
            "6f1c2b8e-1d2a-4c3b-9e4f-0a1b2c3d4e5f"
        );
        assert!(srv.await.expect("join").is_ok());
        assert!(
            read_json::<_, Response>(&mut c)
                .await
                .expect("eof")
                .is_none()
        );
    }
}
