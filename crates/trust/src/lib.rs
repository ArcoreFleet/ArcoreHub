//! Authority trust for ArcoreHub (TRUST-01, TRUST-02).
//!
//! A Hub trusts exactly one *authority*: an immutable authority ID, an environment
//! (development or production), and roots embedded in the Hub build. The chain is
//!
//! ```text
//! root key (embedded in the Hub; private half offline)
//!   └─ signs ─▶ Delegation (authority-config key, authority ID, environment, validity)
//!                 └─ signs ─▶ AuthorityConfig (endpoints, TLS pins, version, ...)
//! ```
//!
//! An `.arcoreprofile` file carries the delegation and the configuration. It holds
//! only public data, so a copied profile grants nothing by itself.
//!
//! Signatures cover the exact payload bytes (base64 in the envelope), so signers in
//! other languages (the ArcoreFleet portal signs with Python) need no canonical JSON.
//!
//! Development and production never cross: a development root cannot verify a
//! production profile and vice versa, and production builds currently embed no root.

mod endpoint;
mod keys;
mod model;
pub mod roots;

pub use endpoint::{Endpoint, EndpointError, Host};
pub use keys::{KeyPair, PublicKey, key_id};
pub use model::{
    AuthorityConfig, Delegation, Environment, PROFILE_FORMAT, Profile, Root, SignatureEntry,
    Signed, TrustError, Verified, sign, verify_profile,
};

#[cfg(test)]
mod tests;
