use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Runtime IPC protocol version implemented by this build.
pub const PROTOCOL_VERSION: u32 = 1;

/// Inclusive range of protocol versions a party supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolRange {
    pub min: u32,
    pub max: u32,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum NegotiationError {
    #[error("invalid protocol range {min}..={max}")]
    InvalidRange { min: u32, max: u32 },
    #[error("no common protocol version: local {local:?}, peer {peer:?}")]
    NoOverlap {
        local: ProtocolRange,
        peer: ProtocolRange,
    },
}

impl ProtocolRange {
    pub const CURRENT: ProtocolRange = ProtocolRange {
        min: PROTOCOL_VERSION,
        max: PROTOCOL_VERSION,
    };

    pub fn new(min: u32, max: u32) -> Result<Self, NegotiationError> {
        if min == 0 || min > max {
            return Err(NegotiationError::InvalidRange { min, max });
        }
        Ok(Self { min, max })
    }

    pub fn contains(&self, v: u32) -> bool {
        (self.min..=self.max).contains(&v)
    }

    /// Choose the highest version both parties support (CTR-04).
    ///
    /// When desktop and runtime versions differ and there is no overlap, the caller must
    /// surface an actionable "update required" error (HUB-04) rather than guessing.
    pub fn negotiate(&self, peer: &ProtocolRange) -> Result<u32, NegotiationError> {
        for r in [self, peer] {
            if r.min == 0 || r.min > r.max {
                return Err(NegotiationError::InvalidRange {
                    min: r.min,
                    max: r.max,
                });
            }
        }
        let lo = self.min.max(peer.min);
        let hi = self.max.min(peer.max);
        if lo > hi {
            return Err(NegotiationError::NoOverlap {
                local: *self,
                peer: *peer,
            });
        }
        Ok(hi)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(min: u32, max: u32) -> ProtocolRange {
        ProtocolRange { min, max }
    }

    #[test]
    fn picks_highest_common_version() {
        assert_eq!(r(1, 3).negotiate(&r(2, 5)), Ok(3));
        assert_eq!(r(2, 2).negotiate(&r(1, 4)), Ok(2));
    }

    #[test]
    fn rejects_disjoint_ranges() {
        assert!(matches!(
            r(1, 1).negotiate(&r(2, 3)),
            Err(NegotiationError::NoOverlap { .. })
        ));
    }

    #[test]
    fn rejects_malformed_ranges() {
        assert!(ProtocolRange::new(0, 1).is_err());
        assert!(ProtocolRange::new(3, 2).is_err());
        assert!(r(3, 2).negotiate(&r(1, 5)).is_err());
    }
}
