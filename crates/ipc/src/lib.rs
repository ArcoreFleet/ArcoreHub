//! Transport-neutral runtime IPC (IPC-02).
//!
//! - [`frame`]: length-prefixed frames bounded by [`MAX_MESSAGE_BYTES`].
//! - [`handshake`]: protocol negotiation performed after the transport has authenticated
//!   the peer process (see `arcore-windows-platform`).
//! - [`client`] / [`server`]: request/response over an established connection.
//! - [`mux`]: concurrent, out-of-order request/response over one connection.
//!
//! The transport is any `AsyncRead + AsyncWrite`, so everything here is tested with
//! in-memory streams; Windows named-pipe specifics live in `arcore-windows-platform`.

pub mod client;
pub mod frame;
pub mod handshake;
pub mod mux;
pub mod server;

pub use arcore_protocol::ipc::MAX_MESSAGE_BYTES;
