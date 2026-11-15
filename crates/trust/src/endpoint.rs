//! Authority endpoints: a DNS hostname or an IP address, plus a port.
//!
//! Identity never comes from the address (pins and signatures do), but the address
//! is still validated strictly so a signed configuration cannot smuggle a URL,
//! credentials, a path, or a private address that was not explicitly allowed.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::IpAddr;
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Host {
    Dns(String),
    Ip(IpAddr),
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum EndpointError {
    #[error("invalid host {0:?}: must be a DNS name or an IP address")]
    InvalidHost(String),
    #[error("port must be 1-65535")]
    InvalidPort,
    #[error(
        "{0} is a private, loopback or link-local address; the configuration must allow private endpoints"
    )]
    PrivateNotAllowed(String),
}

fn valid_dns(name: &str) -> bool {
    name.len() <= 253
        && name.contains('.')
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        // An all-numeric name would read like an IPv4 address.
        && !name.split('.').all(|l| l.bytes().all(|b| b.is_ascii_digit()))
}

fn is_private(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                // 100.64.0.0/10: carrier-grade NAT, which Tailscale uses.
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64)
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || (v6.segments()[0] & 0xfe00) == 0xfc00 // unique local
                || (v6.segments()[0] & 0xffc0) == 0xfe80 // link local
        }
    }
}

impl Endpoint {
    /// Validate and classify the host. Private addresses need explicit permission.
    pub fn host(&self, allow_private: bool) -> Result<Host, EndpointError> {
        if self.port == 0 {
            return Err(EndpointError::InvalidPort);
        }
        if let Ok(ip) = self.host.parse::<IpAddr>() {
            if is_private(&ip) && !allow_private {
                return Err(EndpointError::PrivateNotAllowed(ip.to_string()));
            }
            return Ok(Host::Ip(ip));
        }
        if valid_dns(&self.host) {
            return Ok(Host::Dns(self.host.clone()));
        }
        Err(EndpointError::InvalidHost(self.host.clone()))
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.host.contains(':') {
            write!(f, "[{}]:{}", self.host, self.port)
        } else {
            write!(f, "{}:{}", self.host, self.port)
        }
    }
}
