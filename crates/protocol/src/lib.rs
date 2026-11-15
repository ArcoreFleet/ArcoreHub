//! Engine-neutral contracts shared by the ArcoreHub desktop interface, broker, and runtime.
//!
//! - [`manifest`]: versioned spoke manifest schema and validation (checklist CTR-02).
//! - [`capability`]: capability identifiers used by manifests and policy.
//! - [`ipc`]: request/response/event envelopes, bounds, and errors (CTR-03).
//! - [`version`]: protocol compatibility negotiation (CTR-04).
//! - [`http`]: HTTP envelopes carried between a spoke window and its native service.
//!
//! Caller identity is deliberately absent from every envelope: the broker derives it from
//! its trusted WebView registration, and the runtime revalidates scope (SEC-01, SEC-04).

pub mod capability;
pub mod http;
pub mod ipc;
pub mod manifest;
pub mod updates;
pub mod version;

pub use capability::Capability;
pub use manifest::{ManifestError, SpokeManifest};
pub use version::{PROTOCOL_VERSION, ProtocolRange};
