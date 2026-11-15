//! Runtime IPC envelopes (CTR-03).
//!
//! Every message is a bounded JSON document. Decoding checks size before parsing and
//! validates structural limits after, so oversized or malformed input is rejected with a
//! structured error rather than partially processed.

use crate::version::{PROTOCOL_VERSION, ProtocolRange};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

/// Maximum encoded size of a single request or response.
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;
/// Larger bound for connections that carry spoke HTTP traffic: the Hub-to-runtime
/// broker connection and the runtime-to-service link. Sized for a base64-encoded
/// [`crate::http::MAX_HTTP_BODY_BYTES`] body plus headers.
pub const MAX_HTTP_MESSAGE_BYTES: usize = 24 * 1024 * 1024;
/// Maximum deadline a caller may request for one operation.
pub const MAX_DEADLINE_MS: u64 = 5 * 60 * 1000;
/// Maximum length of an operation name such as `storage.query`.
pub const MAX_OP_LEN: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RequestId(pub Uuid);

impl RequestId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for RequestId {
    fn default() -> Self {
        Self::new()
    }
}

/// First message on a new connection. Identity is not claimed here: the transport layer
/// authenticates the peer (IPC-01, TRUST-12) before any `Hello` is honoured.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub protocol: ProtocolRange,
    /// Informational build string for diagnostics only; never used for authorization.
    pub build: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub id: RequestId,
    pub protocol: u32,
    /// Dotted operation name, for example `storage.query` or `jobs.submit`.
    pub op: String,
    /// Relative deadline in milliseconds from receipt.
    pub deadline_ms: u64,
    #[serde(default)]
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub id: RequestId,
    #[serde(flatten)]
    pub outcome: Outcome,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok(serde_json::Value),
    Error(ErrorBody),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorBody {
    pub code: ErrorCode,
    /// Human-readable and redacted; must not contain credentials or payload contents.
    pub message: String,
    pub retryable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidRequest,
    MessageTooLarge,
    UnsupportedProtocol,
    UnknownOperation,
    Unauthorized,
    PermissionDenied,
    NotFound,
    Conflict,
    DeadlineExceeded,
    Cancelled,
    ResourceExhausted,
    Unavailable,
    Internal,
}

impl ErrorCode {
    pub fn default_retryable(self) -> bool {
        matches!(
            self,
            ErrorCode::DeadlineExceeded | ErrorCode::ResourceExhausted | ErrorCode::Unavailable
        )
    }
}

/// Server-pushed event for a subscription. `seq` is monotonic per subscription so a
/// reconnecting client can detect gaps and request a snapshot (IPC-02, JOB-03).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub subscription: Uuid,
    pub seq: u64,
    pub kind: String,
    #[serde(default)]
    pub payload: serde_json::Value,
}

/// Cancellation of an in-flight request by id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cancel {
    pub id: RequestId,
}

#[derive(Debug, Error)]
pub enum DecodeError {
    #[error("message is {0} bytes, over the limit")]
    TooLarge(usize),
    #[error("malformed message: {0}")]
    Malformed(#[from] serde_json::Error),
    #[error("unsupported protocol version {0}")]
    UnsupportedProtocol(u32),
    #[error("invalid operation name")]
    InvalidOp,
    #[error("deadline must be between 1 and {MAX_DEADLINE_MS} ms")]
    InvalidDeadline,
}

impl DecodeError {
    pub fn code(&self) -> ErrorCode {
        match self {
            DecodeError::TooLarge(_) => ErrorCode::MessageTooLarge,
            DecodeError::UnsupportedProtocol(_) => ErrorCode::UnsupportedProtocol,
            DecodeError::Malformed(_) | DecodeError::InvalidOp | DecodeError::InvalidDeadline => {
                ErrorCode::InvalidRequest
            }
        }
    }
}

fn valid_op(op: &str) -> bool {
    !op.is_empty()
        && op.len() <= MAX_OP_LEN
        && op.split('.').all(|seg| {
            !seg.is_empty()
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        })
        && op.contains('.')
}

impl Request {
    pub fn new(op: impl Into<String>, deadline_ms: u64, payload: serde_json::Value) -> Self {
        Self {
            id: RequestId::new(),
            protocol: PROTOCOL_VERSION,
            op: op.into(),
            deadline_ms,
            payload,
        }
    }

    /// Decode and validate a request against the negotiated protocol version.
    pub fn decode(bytes: &[u8], negotiated: u32) -> Result<Self, DecodeError> {
        Self::decode_with_limit(bytes, negotiated, MAX_MESSAGE_BYTES)
    }

    /// [`Request::decode`] with an explicit size bound, for connections that carry
    /// HTTP bodies ([`MAX_HTTP_MESSAGE_BYTES`]).
    pub fn decode_with_limit(
        bytes: &[u8],
        negotiated: u32,
        limit: usize,
    ) -> Result<Self, DecodeError> {
        if bytes.len() > limit {
            return Err(DecodeError::TooLarge(bytes.len()));
        }
        let req: Request = serde_json::from_slice(bytes)?;
        if req.protocol != negotiated {
            return Err(DecodeError::UnsupportedProtocol(req.protocol));
        }
        if !valid_op(&req.op) {
            return Err(DecodeError::InvalidOp);
        }
        if req.deadline_ms == 0 || req.deadline_ms > MAX_DEADLINE_MS {
            return Err(DecodeError::InvalidDeadline);
        }
        Ok(req)
    }
}

impl Response {
    pub fn ok(id: RequestId, value: serde_json::Value) -> Self {
        Self {
            id,
            outcome: Outcome::Ok(value),
        }
    }

    pub fn error(id: RequestId, code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            id,
            outcome: Outcome::Error(ErrorBody {
                code,
                message: message.into(),
                retryable: code.default_retryable(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn encode(v: &serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(v).expect("encode")
    }

    fn base() -> serde_json::Value {
        json!({
            "id": "6f1c2b8e-1d2a-4c3b-9e4f-0a1b2c3d4e5f",
            "protocol": 1,
            "op": "storage.query",
            "deadline_ms": 5000,
            "payload": {"sql": "select 1", "params": []}
        })
    }

    #[test]
    fn decodes_valid_request() {
        let req = Request::decode(&encode(&base()), 1).expect("valid");
        assert_eq!(req.op, "storage.query");
    }

    #[test]
    fn rejects_caller_supplied_identity_fields() {
        let mut v = base();
        v["app_id"] = json!("com.example.other");
        assert!(matches!(
            Request::decode(&encode(&v), 1),
            Err(DecodeError::Malformed(_))
        ));
    }

    #[test]
    fn rejects_oversized_message_before_parsing() {
        let big = vec![b' '; MAX_MESSAGE_BYTES + 1];
        let err = Request::decode(&big, 1).expect_err("too large");
        assert_eq!(err.code(), ErrorCode::MessageTooLarge);
    }

    #[test]
    fn rejects_wrong_protocol() {
        let mut v = base();
        v["protocol"] = json!(2);
        let err = Request::decode(&encode(&v), 1).expect_err("protocol");
        assert_eq!(err.code(), ErrorCode::UnsupportedProtocol);
    }

    #[test]
    fn rejects_bad_ops_and_deadlines() {
        for op in [
            "",
            "storage",
            "Storage.query",
            "storage..query",
            "storage.qu ery",
        ] {
            let mut v = base();
            v["op"] = json!(op);
            assert!(Request::decode(&encode(&v), 1).is_err(), "op {op:?}");
        }
        for d in [0u64, MAX_DEADLINE_MS + 1] {
            let mut v = base();
            v["deadline_ms"] = json!(d);
            assert!(Request::decode(&encode(&v), 1).is_err(), "deadline {d}");
        }
    }

    #[test]
    fn response_round_trips() {
        let id = RequestId::new();
        for resp in [
            Response::ok(id, json!({"rows": []})),
            Response::error(id, ErrorCode::PermissionDenied, "denied"),
        ] {
            let s = serde_json::to_string(&resp).expect("encode");
            let back: Response = serde_json::from_str(&s).expect("decode");
            assert_eq!(back, resp);
        }
        let s = serde_json::to_string(&Response::error(id, ErrorCode::Unavailable, "x"))
            .expect("encode");
        assert!(s.contains("\"retryable\":true"));
    }
}
