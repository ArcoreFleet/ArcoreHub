use crate::frame::{FrameError, read_json_limited, write_json_limited};
use arcore_protocol::ipc::MAX_MESSAGE_BYTES;
use arcore_protocol::ipc::{ErrorBody, Outcome, Request, Response};
use std::time::Duration;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite};

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("runtime returned an error: {}", .0.message)]
    Remote(ErrorBody),
    #[error("runtime closed the connection")]
    Closed,
    #[error("response id did not match request")]
    Mismatch,
    #[error("request timed out")]
    Timeout,
    #[error(transparent)]
    Frame(#[from] FrameError),
}

impl ClientError {
    /// Whether the connection should be discarded and re-established.
    pub fn is_connection_lost(&self) -> bool {
        !matches!(self, ClientError::Remote(_))
    }
}

/// A negotiated connection. Requests are sequential; concurrent requests, cancellation
/// and event subscriptions arrive with the job system (JOB-03).
pub struct Connection<S> {
    stream: S,
    protocol: u32,
    max_frame: usize,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Connection<S> {
    pub fn new(stream: S, protocol: u32) -> Self {
        Self {
            stream,
            protocol,
            max_frame: MAX_MESSAGE_BYTES,
        }
    }

    /// Raise or lower the frame bound for this connection; the server must agree.
    pub fn with_max_frame(mut self, limit: usize) -> Self {
        self.max_frame = limit;
        self
    }

    pub fn set_max_frame(&mut self, limit: usize) {
        self.max_frame = limit;
    }

    pub fn protocol(&self) -> u32 {
        self.protocol
    }

    pub async fn request(
        &mut self,
        op: &str,
        payload: serde_json::Value,
        deadline: Duration,
    ) -> Result<serde_json::Value, ClientError> {
        let deadline_ms = u64::try_from(deadline.as_millis()).unwrap_or(u64::MAX);
        let mut req = Request::new(op, deadline_ms, payload);
        req.protocol = self.protocol;
        let id = req.id;
        let stream = &mut self.stream;
        let limit = self.max_frame;
        let exchange = async move {
            write_json_limited(stream, &req, limit).await?;
            let resp: Response = read_json_limited(stream, limit)
                .await?
                .ok_or(ClientError::Closed)?;
            if resp.id != id {
                return Err(ClientError::Mismatch);
            }
            match resp.outcome {
                Outcome::Ok(v) => Ok(v),
                Outcome::Error(e) => Err(ClientError::Remote(e)),
            }
        };
        // Allow a little transport slack beyond the server-side deadline.
        tokio::time::timeout(deadline + Duration::from_millis(500), exchange)
            .await
            .map_err(|_| ClientError::Timeout)?
    }
}
