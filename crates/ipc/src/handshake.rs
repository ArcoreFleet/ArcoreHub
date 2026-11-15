//! Protocol negotiation (CTR-04). Runs only after the transport layer has verified the
//! peer process; nothing in `Hello` is treated as identity.

use crate::frame::{FrameError, read_json, write_json};
use arcore_protocol::ProtocolRange;
use arcore_protocol::ipc::{ErrorBody, ErrorCode, Hello};
use arcore_protocol::version::NegotiationError;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite};

pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Welcome {
    pub protocol: u32,
    pub build: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandshakeReply {
    Welcome(Welcome),
    Reject(ErrorBody),
}

#[derive(Debug, Error)]
pub enum HandshakeError {
    #[error("handshake timed out")]
    Timeout,
    #[error("peer closed the connection during handshake")]
    Closed,
    #[error("peer rejected handshake: {}", .0.message)]
    Rejected(ErrorBody),
    #[error("incompatible protocol: {0}")]
    Incompatible(#[from] NegotiationError),
    #[error("negotiated version {0} is outside the local range")]
    OutOfRange(u32),
    #[error(transparent)]
    Frame(#[from] FrameError),
}

async fn timed<T>(
    fut: impl Future<Output = Result<T, HandshakeError>>,
) -> Result<T, HandshakeError> {
    tokio::time::timeout(HANDSHAKE_TIMEOUT, fut)
        .await
        .map_err(|_| HandshakeError::Timeout)?
}

/// Client side: send `Hello`, accept a `Welcome` whose version is within our range.
pub async fn client<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    local: ProtocolRange,
    build: &str,
) -> Result<Welcome, HandshakeError> {
    timed(async {
        let hello = Hello {
            protocol: local,
            build: build.to_owned(),
        };
        write_json(stream, &hello).await?;
        match read_json::<_, HandshakeReply>(stream).await? {
            None => Err(HandshakeError::Closed),
            Some(HandshakeReply::Reject(body)) => Err(HandshakeError::Rejected(body)),
            Some(HandshakeReply::Welcome(w)) if local.contains(w.protocol) => Ok(w),
            Some(HandshakeReply::Welcome(w)) => Err(HandshakeError::OutOfRange(w.protocol)),
        }
    })
    .await
}

/// Server side: read `Hello`, negotiate, reply. Returns the negotiated version.
pub async fn server<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    local: ProtocolRange,
    build: &str,
) -> Result<u32, HandshakeError> {
    timed(async {
        let hello: Hello = read_json(stream).await?.ok_or(HandshakeError::Closed)?;
        match local.negotiate(&hello.protocol) {
            Ok(v) => {
                let welcome = Welcome {
                    protocol: v,
                    build: build.to_owned(),
                };
                write_json(stream, &HandshakeReply::Welcome(welcome)).await?;
                Ok(v)
            }
            Err(e) => {
                let body = ErrorBody {
                    code: ErrorCode::UnsupportedProtocol,
                    message: format!("runtime supports protocol {}..={}", local.min, local.max),
                    retryable: false,
                };
                write_json(stream, &HandshakeReply::Reject(body)).await?;
                Err(e.into())
            }
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    fn r(min: u32, max: u32) -> ProtocolRange {
        ProtocolRange { min, max }
    }

    #[tokio::test]
    async fn negotiates_highest_common() {
        let (mut c, mut s) = duplex(4096);
        let srv = tokio::spawn(async move { server(&mut s, r(1, 3), "rt").await });
        let w = client(&mut c, r(2, 5), "hub").await.expect("client");
        assert_eq!(w.protocol, 3);
        assert_eq!(srv.await.expect("join").expect("server"), 3);
    }

    #[tokio::test]
    async fn incompatible_versions_are_rejected_with_structured_error() {
        let (mut c, mut s) = duplex(4096);
        let srv = tokio::spawn(async move { server(&mut s, r(2, 2), "rt").await });
        match client(&mut c, r(1, 1), "hub").await {
            Err(HandshakeError::Rejected(b)) => assert_eq!(b.code, ErrorCode::UnsupportedProtocol),
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(
            srv.await.expect("join"),
            Err(HandshakeError::Incompatible(_))
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn silent_peer_times_out() {
        let (_c, mut s) = duplex(4096);
        assert!(matches!(
            server(&mut s, r(1, 1), "rt").await,
            Err(HandshakeError::Timeout)
        ));
    }
}
