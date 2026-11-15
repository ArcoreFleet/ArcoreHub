use crate::endpoint::{Endpoint, EndpointError};
use crate::keys::{KeyPair, PublicKey};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use thiserror::Error;

pub const PROFILE_FORMAT: &str = "arcoreprofile";
const PROFILE_VERSION: u32 = 1;
const SCHEMA: u32 = 1;
const DELEGATION_KIND: &str = "authority-config-delegation";
const CONFIG_KIND: &str = "authority-config";
/// Tolerated clock skew for `not_before` and `issued_at`.
const SKEW_SECS: u64 = 300;
const MAX_ENDPOINTS: usize = 8;
const MAX_PINS: usize = 8;
const MAX_DOWNLOADS: usize = 8;
pub const MAX_PROFILE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Environment {
    Dev,
    Prod,
}

impl Environment {
    pub fn as_str(self) -> &'static str {
        match self {
            Environment::Dev => "dev",
            Environment::Prod => "prod",
        }
    }
}

/// A trusted root embedded in a Hub build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Root {
    pub key_id: String,
    pub public_key: String,
    pub environment: Environment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignatureEntry {
    pub key_id: String,
    /// Base64 Ed25519 signature over the decoded payload bytes.
    pub sig: String,
}

/// A signed document: base64 payload bytes plus signatures over those bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signed {
    pub payload: String,
    pub signatures: Vec<SignatureEntry>,
}

/// The root's statement that a key may sign one authority's configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Delegation {
    pub schema: u32,
    pub kind: String,
    pub environment: Environment,
    pub authority_id: String,
    pub key_id: String,
    pub public_key: String,
    pub not_before: u64,
    pub expires: u64,
}

/// What a Hub needs to reach and trust its authority. All public.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorityConfig {
    pub schema: u32,
    pub kind: String,
    pub environment: Environment,
    pub authority_id: String,
    pub tenant: String,
    /// Monotonic; a Hub never accepts a lower version than one it has stored.
    pub version: u64,
    pub issued_at: u64,
    pub expires: u64,
    pub endpoints: Vec<Endpoint>,
    /// `sha256/<base64>` of each acceptable server SubjectPublicKeyInfo (current and
    /// backup keys).
    pub tls_pins: Vec<String>,
    #[serde(default)]
    pub allow_private_endpoints: bool,
    pub protocol_min: u32,
    #[serde(default)]
    pub download_locations: Vec<String>,
}

/// The `.arcoreprofile` file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub format: String,
    pub version: u32,
    pub delegation: Signed,
    pub config: Signed,
}

/// A configuration that passed every check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Verified {
    pub authority_id: String,
    pub environment: Environment,
    pub tenant: String,
    pub version: u64,
    pub expires: u64,
    pub endpoints: Vec<Endpoint>,
    pub tls_pins: Vec<[u8; 32]>,
    pub allow_private_endpoints: bool,
    pub protocol_min: u32,
    pub download_locations: Vec<String>,
    pub root_key_id: String,
    pub config_key_id: String,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum TrustError {
    #[error("the file is not an ArcoreHub profile")]
    NotAProfile,
    #[error("malformed {0}: {1}")]
    Malformed(&'static str, String),
    #[error("this ArcoreHub build has no trusted {0} root")]
    NoRoots(&'static str),
    #[error("the profile is not signed by a server this ArcoreHub trusts")]
    UntrustedRoot,
    #[error("{0} signature is invalid")]
    BadSignature(&'static str),
    #[error("this is a {found} profile, but this ArcoreHub only accepts {expected} profiles")]
    WrongEnvironment {
        expected: &'static str,
        found: &'static str,
    },
    #[error("the configuration key is not authorized for authority {0}")]
    WrongAuthority(String),
    #[error("the {0} is not valid yet")]
    NotYetValid(&'static str),
    #[error("the {0} has expired")]
    Expired(&'static str),
    #[error("configuration version {found} is older than the stored version {stored}")]
    Rollback { stored: u64, found: u64 },
    #[error("configuration outlives its delegation")]
    OutlivesDelegation,
    #[error("invalid endpoint: {0}")]
    Endpoint(#[from] EndpointError),
    #[error("invalid TLS pin {0:?}")]
    InvalidPin(String),
    #[error("invalid {0}")]
    Invalid(&'static str),
}

/// Sign `value` as JSON with `key`.
pub fn sign<T: Serialize>(value: &T, key: &KeyPair) -> Result<Signed, serde_json::Error> {
    let bytes = serde_json::to_vec(value)?;
    Ok(Signed {
        payload: STANDARD.encode(&bytes),
        signatures: vec![SignatureEntry {
            key_id: key.public().key_id(),
            sig: STANDARD.encode(key.sign(&bytes)),
        }],
    })
}

impl Signed {
    fn bytes(&self, what: &'static str) -> Result<Vec<u8>, TrustError> {
        STANDARD
            .decode(&self.payload)
            .map_err(|e| TrustError::Malformed(what, e.to_string()))
    }

    /// The key id of the first signature by one of `keys` that verifies.
    fn verified_by<'a>(
        &self,
        keys: &'a [(String, PublicKey)],
        what: &'static str,
    ) -> Result<&'a str, TrustError> {
        let bytes = self.bytes(what)?;
        let mut any_known = false;
        for entry in &self.signatures {
            let Some((id, key)) = keys.iter().find(|(id, _)| *id == entry.key_id) else {
                continue;
            };
            any_known = true;
            let Ok(sig) = STANDARD.decode(&entry.sig) else {
                continue;
            };
            if key.verify(&bytes, &sig) {
                return Ok(id.as_str());
            }
        }
        Err(if any_known || what == "configuration" {
            TrustError::BadSignature(what)
        } else {
            TrustError::UntrustedRoot
        })
    }

    fn decode<T: DeserializeOwned>(&self, what: &'static str) -> Result<T, TrustError> {
        serde_json::from_slice(&self.bytes(what)?)
            .map_err(|e| TrustError::Malformed(what, e.to_string()))
    }
}

fn valid_authority_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
        && !id.starts_with(['-', '.'])
}

fn parse_pin(pin: &str) -> Option<[u8; 32]> {
    let b64 = pin.strip_prefix("sha256/")?;
    STANDARD.decode(b64).ok()?.try_into().ok()
}

impl Profile {
    pub fn from_json(bytes: &[u8]) -> Result<Self, TrustError> {
        if bytes.len() > MAX_PROFILE_BYTES {
            return Err(TrustError::Malformed("profile", "too large".into()));
        }
        let p: Profile = serde_json::from_slice(bytes).map_err(|_| TrustError::NotAProfile)?;
        if p.format != PROFILE_FORMAT {
            return Err(TrustError::NotAProfile);
        }
        if p.version != PROFILE_VERSION {
            return Err(TrustError::Malformed(
                "profile",
                format!("unsupported version {}", p.version),
            ));
        }
        Ok(p)
    }
}

/// Verify a profile (or a refreshed configuration bundle, which has the same shape)
/// against the Hub's embedded `roots` for `environment`.
///
/// `stored` is the authority ID and configuration version already trusted, if any:
/// a different authority or a lower version is refused (authority changes need an
/// explicit enrollment flow; lower versions are rollbacks).
pub fn verify_profile(
    profile: &Profile,
    roots: &[Root],
    environment: Environment,
    now: u64,
    stored: Option<(&str, u64)>,
) -> Result<Verified, TrustError> {
    let roots: Vec<(String, PublicKey)> = roots
        .iter()
        .filter(|r| r.environment == environment)
        .filter_map(|r| {
            let key = PublicKey::from_base64(&r.public_key)?;
            (key.key_id() == r.key_id).then(|| (r.key_id.clone(), key))
        })
        .collect();
    if roots.is_empty() {
        return Err(TrustError::NoRoots(environment.as_str()));
    }

    // Root -> delegation.
    let root_key_id = profile
        .delegation
        .verified_by(&roots, "delegation")?
        .to_owned();
    let d: Delegation = profile.delegation.decode("delegation")?;
    if d.schema != SCHEMA || d.kind != DELEGATION_KIND {
        return Err(TrustError::Invalid("delegation kind"));
    }
    if d.environment != environment {
        return Err(TrustError::WrongEnvironment {
            expected: environment.as_str(),
            found: d.environment.as_str(),
        });
    }
    if !valid_authority_id(&d.authority_id) {
        return Err(TrustError::Invalid("authority id"));
    }
    if now + SKEW_SECS < d.not_before {
        return Err(TrustError::NotYetValid("delegation"));
    }
    if now >= d.expires {
        return Err(TrustError::Expired("delegation"));
    }
    let config_key =
        PublicKey::from_base64(&d.public_key).ok_or(TrustError::Invalid("delegated key"))?;
    if config_key.key_id() != d.key_id {
        return Err(TrustError::Invalid("delegated key id"));
    }

    // Delegation -> configuration.
    let delegated = [(d.key_id.clone(), config_key)];
    let config_key_id = profile
        .config
        .verified_by(&delegated, "configuration")?
        .to_owned();
    let c: AuthorityConfig = profile.config.decode("configuration")?;
    if c.schema != SCHEMA || c.kind != CONFIG_KIND {
        return Err(TrustError::Invalid("configuration kind"));
    }
    if c.environment != environment {
        return Err(TrustError::WrongEnvironment {
            expected: environment.as_str(),
            found: c.environment.as_str(),
        });
    }
    if c.authority_id != d.authority_id {
        return Err(TrustError::WrongAuthority(c.authority_id));
    }
    if now + SKEW_SECS < c.issued_at {
        return Err(TrustError::NotYetValid("configuration"));
    }
    if now >= c.expires {
        return Err(TrustError::Expired("configuration"));
    }
    if c.expires > d.expires {
        return Err(TrustError::OutlivesDelegation);
    }
    if let Some((stored_id, stored_version)) = stored {
        if stored_id != c.authority_id {
            return Err(TrustError::WrongAuthority(c.authority_id));
        }
        if c.version < stored_version {
            return Err(TrustError::Rollback {
                stored: stored_version,
                found: c.version,
            });
        }
    }
    if c.tenant.trim().is_empty() || c.tenant.len() > 64 || c.tenant.chars().any(char::is_control) {
        return Err(TrustError::Invalid("tenant"));
    }
    if c.endpoints.is_empty() || c.endpoints.len() > MAX_ENDPOINTS {
        return Err(TrustError::Invalid("endpoint list"));
    }
    for e in &c.endpoints {
        e.host(c.allow_private_endpoints)?;
    }
    if c.tls_pins.is_empty() || c.tls_pins.len() > MAX_PINS {
        return Err(TrustError::Invalid("TLS pin list"));
    }
    let mut seen = HashSet::new();
    let mut pins = Vec::new();
    for p in &c.tls_pins {
        let pin = parse_pin(p).ok_or_else(|| TrustError::InvalidPin(p.clone()))?;
        if seen.insert(pin) {
            pins.push(pin);
        }
    }
    if c.download_locations.len() > MAX_DOWNLOADS
        || c.download_locations
            .iter()
            .any(|u| !u.starts_with("https://") || u.len() > 512)
    {
        return Err(TrustError::Invalid("download locations"));
    }
    if c.protocol_min == 0 {
        return Err(TrustError::Invalid("protocol minimum"));
    }
    Ok(Verified {
        authority_id: c.authority_id,
        environment,
        tenant: c.tenant,
        version: c.version,
        expires: c.expires,
        endpoints: c.endpoints,
        tls_pins: pins,
        allow_private_endpoints: c.allow_private_endpoints,
        protocol_min: c.protocol_min,
        download_locations: c.download_locations,
        root_key_id,
        config_key_id,
    })
}

impl Delegation {
    pub fn new(
        environment: Environment,
        authority_id: &str,
        key: &PublicKey,
        not_before: u64,
        expires: u64,
    ) -> Self {
        Self {
            schema: SCHEMA,
            kind: DELEGATION_KIND.into(),
            environment,
            authority_id: authority_id.into(),
            key_id: key.key_id(),
            public_key: key.to_base64(),
            not_before,
            expires,
        }
    }
}

impl AuthorityConfig {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        environment: Environment,
        authority_id: &str,
        tenant: &str,
        version: u64,
        issued_at: u64,
        expires: u64,
        endpoints: Vec<Endpoint>,
        tls_pins: Vec<String>,
    ) -> Self {
        Self {
            schema: SCHEMA,
            kind: CONFIG_KIND.into(),
            environment,
            authority_id: authority_id.into(),
            tenant: tenant.into(),
            version,
            issued_at,
            expires,
            endpoints,
            tls_pins,
            allow_private_endpoints: false,
            protocol_min: 1,
            download_locations: Vec::new(),
        }
    }
}

impl Profile {
    pub fn new(delegation: Signed, config: Signed) -> Self {
        Self {
            format: PROFILE_FORMAT.into(),
            version: PROFILE_VERSION,
            delegation,
            config,
        }
    }
}
