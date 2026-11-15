//! Multiplexed request/response over one connection.
//!
//! [`crate::client::Connection`] and [`crate::server::serve`] handle one request at a
//! time, which suits the runtime's control traffic. The link between the runtime and a
//! spoke service carries the spoke page's HTTP requests, which must overlap (a slow
//! report must not block a list refresh). Here requests are matched to responses by
//! id, so many can be in flight and complete in any order.
//!
//! - [`MuxClient`]: cloneable; a writer task owns the write half and a reader task
//!   routes responses. When the connection ends every pending request fails with
//!   [`ClientError::Closed`].
//! - [`serve_concurrent`]: runs each request in its own task, bounded by
//!   `max_in_flight`, and writes responses as they finish.

use crate::client::ClientError;
use crate::frame::{FrameError, read_frame_limited, read_json_limited, write_json_limited};
use crate::server::recover_id;
use arcore_protocol::ipc::{ErrorCode, Outcome, Request, RequestId, Response};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, split};
use tokio::sync::{Semaphore, mpsc, oneshot};

type Pending = Arc<Mutex<Option<HashMap<RequestId, oneshot::Sender<Response>>>>>;

/// Client half of a multiplexed connection.
#[derive(Clone)]
pub struct MuxClient {
    tx: mpsc::Sender<Request>,
    pending: Pending,
    protocol: u32,
    alive: Arc<AtomicBool>,
}

impl MuxClient {
    /// Take over a negotiated stream. Spawns the reader and writer tasks on the current
    /// Tokio runtime.
    pub fn new<S>(stream: S, protocol: u32, limit: usize) -> Self
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let (mut rd, mut wr) = split(stream);
        let (tx, mut rx) = mpsc::channel::<Request>(64);
        let pending: Pending = Arc::new(Mutex::new(Some(HashMap::new())));
        let alive = Arc::new(AtomicBool::new(true));

        let closed = {
            let pending = pending.clone();
            let alive = alive.clone();
            move || {
                alive.store(false, Ordering::SeqCst);
                // Dropping every sender wakes each waiting request with `Closed`.
                if let Ok(mut p) = pending.lock() {
                    p.take();
                }
            }
        };

        let on_write_end = closed.clone();
        tokio::spawn(async move {
            while let Some(req) = rx.recv().await {
                if write_json_limited(&mut wr, &req, limit).await.is_err() {
                    break;
                }
            }
            on_write_end();
        });

        let reader_pending = pending.clone();
        tokio::spawn(async move {
            // Ends on a clean close or any read error.
            while let Ok(Some(resp)) = read_json_limited::<_, Response>(&mut rd, limit).await {
                let waiter = reader_pending
                    .lock()
                    .ok()
                    .and_then(|mut p| p.as_mut().and_then(|m| m.remove(&resp.id)));
                // A response nobody waits for (timed out) is dropped.
                if let Some(w) = waiter {
                    let _ = w.send(resp);
                }
            }
            closed();
        });

        Self {
            tx,
            pending,
            protocol,
            alive,
        }
    }

    /// Whether the connection is still up. A closed client never recovers.
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub async fn request(
        &self,
        op: &str,
        payload: serde_json::Value,
        deadline: Duration,
    ) -> Result<serde_json::Value, ClientError> {
        let deadline_ms = u64::try_from(deadline.as_millis()).unwrap_or(u64::MAX);
        let mut req = Request::new(op, deadline_ms, payload);
        req.protocol = self.protocol;
        let id = req.id;
        let (done, wait) = oneshot::channel();
        {
            let mut p = self.pending.lock().map_err(|_| ClientError::Closed)?;
            p.as_mut().ok_or(ClientError::Closed)?.insert(id, done);
        }
        let forget = || {
            if let Ok(mut p) = self.pending.lock()
                && let Some(m) = p.as_mut()
            {
                m.remove(&id);
            }
        };
        if self.tx.send(req).await.is_err() {
            forget();
            return Err(ClientError::Closed);
        }
        match tokio::time::timeout(deadline + Duration::from_millis(500), wait).await {
            Ok(Ok(resp)) => match resp.outcome {
                Outcome::Ok(v) => Ok(v),
                Outcome::Error(e) => Err(ClientError::Remote(e)),
            },
            Ok(Err(_)) => Err(ClientError::Closed),
            Err(_) => {
                forget();
                Err(ClientError::Timeout)
            }
        }
    }
}

/// Serve requests concurrently until the peer disconnects. Each request gets its own
/// deadline; at most `max_in_flight` handlers run at once (further requests wait).
pub async fn serve_concurrent<S, H, Fut>(
    stream: S,
    protocol: u32,
    limit: usize,
    max_in_flight: usize,
    handler: H,
) -> Result<(), FrameError>
where
    S: AsyncRead + AsyncWrite + Send + 'static,
    H: Fn(Request) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Response> + Send + 'static,
{
    let (mut rd, mut wr) = split(stream);
    let (tx, mut rx) = mpsc::channel::<Response>(64);
    let writer = tokio::spawn(async move {
        while let Some(resp) = rx.recv().await {
            write_json_limited(&mut wr, &resp, limit).await?;
        }
        Ok::<(), FrameError>(())
    });
    let handler = Arc::new(handler);
    let permits = Arc::new(Semaphore::new(max_in_flight.max(1)));
    let result = loop {
        let bytes = match read_frame_limited(&mut rd, limit).await {
            Ok(Some(b)) => b,
            Ok(None) => break Ok(()),
            Err(e) => break Err(e),
        };
        let req = match Request::decode_with_limit(&bytes, protocol, limit) {
            Ok(r) => r,
            Err(e) => {
                // The stream is out of sync: answer once, then stop reading.
                let _ = tx
                    .send(Response::error(recover_id(&bytes), e.code(), e.to_string()))
                    .await;
                break Ok(());
            }
        };
        let Ok(permit) = permits.clone().acquire_owned().await else {
            break Ok(());
        };
        let handler = handler.clone();
        let tx = tx.clone();
        tokio::spawn(async move {
            let id = req.id;
            let deadline = Duration::from_millis(req.deadline_ms);
            let resp = match tokio::time::timeout(deadline, handler(req)).await {
                Ok(r) => r,
                Err(_) => Response::error(id, ErrorCode::DeadlineExceeded, "deadline exceeded"),
            };
            drop(permit);
            let _ = tx.send(resp).await;
        });
    };
    drop(tx);
    // Let in-flight handlers finish writing their responses.
    match writer.await {
        Ok(Err(e)) if result.is_ok() => Err(e),
        _ => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcore_protocol::ipc::MAX_MESSAGE_BYTES;
    use serde_json::json;
    use std::time::Instant;
    use tokio::io::duplex;

    async fn handler(req: Request) -> Response {
        match req.op.as_str() {
            "test.sleep" => {
                let ms = req.payload["ms"].as_u64().unwrap_or(0);
                tokio::time::sleep(Duration::from_millis(ms)).await;
                Response::ok(req.id, json!({ "slept": ms }))
            }
            "test.echo" => Response::ok(req.id, req.payload),
            _ => Response::error(req.id, ErrorCode::UnknownOperation, "unknown"),
        }
    }

    fn pair() -> MuxClient {
        let (c, s) = duplex(1024 * 1024);
        tokio::spawn(serve_concurrent(s, 1, MAX_MESSAGE_BYTES, 8, handler));
        MuxClient::new(c, 1, MAX_MESSAGE_BYTES)
    }

    #[tokio::test]
    async fn requests_overlap_and_complete_out_of_order() {
        let client = pair();
        let started = Instant::now();
        let slow = {
            let c = client.clone();
            tokio::spawn(async move {
                c.request("test.sleep", json!({"ms": 400}), Duration::from_secs(5))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        let fast = client
            .request("test.sleep", json!({"ms": 10}), Duration::from_secs(5))
            .await
            .expect("fast");
        assert_eq!(fast, json!({"slept": 10}));
        assert!(
            started.elapsed() < Duration::from_millis(300),
            "fast request waited for slow one"
        );
        assert_eq!(
            slow.await.expect("join").expect("slow"),
            json!({"slept": 400})
        );
    }

    #[tokio::test]
    async fn many_concurrent_requests_match_their_responses() {
        let client = pair();
        let tasks: Vec<_> = (0..40)
            .map(|i| {
                let c = client.clone();
                tokio::spawn(async move {
                    let v = c
                        .request("test.echo", json!({ "i": i }), Duration::from_secs(5))
                        .await
                        .expect("echo");
                    assert_eq!(v, json!({ "i": i }));
                })
            })
            .collect();
        for t in tasks {
            t.await.expect("join");
        }
    }

    #[tokio::test]
    async fn remote_errors_and_deadlines() {
        let client = pair();
        match client
            .request("test.nope", json!(null), Duration::from_secs(1))
            .await
        {
            Err(ClientError::Remote(e)) => assert_eq!(e.code, ErrorCode::UnknownOperation),
            other => panic!("unexpected {other:?}"),
        }
        match client
            .request(
                "test.sleep",
                json!({"ms": 2000}),
                Duration::from_millis(100),
            )
            .await
        {
            Err(ClientError::Remote(e)) => assert_eq!(e.code, ErrorCode::DeadlineExceeded),
            other => panic!("unexpected {other:?}"),
        }
        assert!(client.is_alive());
    }

    #[tokio::test]
    async fn peer_close_fails_pending_requests() {
        let (c, s) = duplex(64 * 1024);
        let client = MuxClient::new(c, 1, MAX_MESSAGE_BYTES);
        let waiting = {
            let c = client.clone();
            tokio::spawn(async move {
                c.request("test.echo", json!(1), Duration::from_secs(5))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(s);
        assert!(matches!(
            waiting.await.expect("join"),
            Err(ClientError::Closed)
        ));
        assert!(!client.is_alive());
        assert!(matches!(
            client
                .request("test.echo", json!(1), Duration::from_secs(1))
                .await,
            Err(ClientError::Closed)
        ));
    }
}
