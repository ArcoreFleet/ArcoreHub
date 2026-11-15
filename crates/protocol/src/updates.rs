//! Release channels are independent of the runtime's dev/production trust boundary.
//! These contracts do not authenticate catalog metadata or authorize execution.
use semver::Version;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseChannel {
    #[default]
    Stable,
    Preview,
    Beta,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseHead {
    pub version: Version,
    pub digest: String,
    pub min_readable_schema: u32,
    pub max_readable_schema: u32,
    pub min_writable_schema: u32,
    pub max_writable_schema: u32,
}

impl ReleaseHead {
    /// Necessary compatibility check for a code-only rollback/channel switch.
    /// Permission, signature, protocol and authorization checks remain mandatory.
    pub fn supports_existing_data(&self, schema: u32) -> bool {
        (self.min_readable_schema..=self.max_readable_schema).contains(&schema)
            && (self.min_writable_schema..=self.max_writable_schema).contains(&schema)
    }
}

/// One current approved head per channel; old packages needed for recovery are
/// retained separately. Channels may be empty until a release is approved.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseHeads {
    pub stable: Option<ReleaseHead>,
    pub preview: Option<ReleaseHead>,
    pub beta: Option<ReleaseHead>,
}
impl ReleaseHeads {
    pub fn get(&self, channel: ReleaseChannel) -> Option<&ReleaseHead> {
        match channel {
            ReleaseChannel::Stable => self.stable.as_ref(),
            ReleaseChannel::Preview => self.preview.as_ref(),
            ReleaseChannel::Beta => self.beta.as_ref(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn newer_database_blocks_incompatible_channel_switch() {
        let head = ReleaseHead {
            version: Version::new(1, 0, 0),
            digest: "fixture".into(),
            min_readable_schema: 1,
            max_readable_schema: 3,
            min_writable_schema: 1,
            max_writable_schema: 2,
        };
        assert!(head.supports_existing_data(2));
        assert!(!head.supports_existing_data(3));
        assert!(!head.supports_existing_data(0));
        assert!(serde_json::from_str::<ReleaseChannel>("\"nightly\"").is_err());
        assert_eq!(ReleaseChannel::default(), ReleaseChannel::Stable);
        assert!(
            ReleaseHeads::default()
                .get(ReleaseChannel::Stable)
                .is_none()
        );
    }
}
