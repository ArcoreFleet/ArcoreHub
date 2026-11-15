use serde::{Deserialize, Serialize};
use std::fmt;

/// A permission a spoke may request. Serialized as dotted strings such as `storage.read`.
///
/// The set is intentionally open to growth (the reference's five functions are not a
/// frozen API); unknown strings fail to parse so a manifest cannot request a capability
/// this runtime does not understand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Capability {
    #[serde(rename = "storage.read")]
    StorageRead,
    #[serde(rename = "storage.write")]
    StorageWrite,
    #[serde(rename = "blob.read")]
    BlobRead,
    #[serde(rename = "blob.write")]
    BlobWrite,
    #[serde(rename = "network.fetch")]
    NetworkFetch,
    #[serde(rename = "jobs.submit")]
    JobsSubmit,
    #[serde(rename = "jobs.observe")]
    JobsObserve,
    #[serde(rename = "notifications.show")]
    NotificationsShow,
    #[serde(rename = "auth.identity")]
    AuthIdentity,
    /// Run the spoke's own native backend program (its `service` declaration). The
    /// program runs as the user until restricted workers exist (JOB-06), so consent
    /// must say so plainly.
    #[serde(rename = "native.service")]
    NativeService,
    /// Offer the tools in the manifest's `mcp` declaration to local MCP clients
    /// through the Hub. Write tools additionally need a per-tool grant.
    #[serde(rename = "mcp.expose")]
    McpExpose,
}

impl Capability {
    pub const ALL: [Capability; 11] = [
        Capability::StorageRead,
        Capability::StorageWrite,
        Capability::BlobRead,
        Capability::BlobWrite,
        Capability::NetworkFetch,
        Capability::JobsSubmit,
        Capability::JobsObserve,
        Capability::NotificationsShow,
        Capability::AuthIdentity,
        Capability::NativeService,
        Capability::McpExpose,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Capability::StorageRead => "storage.read",
            Capability::StorageWrite => "storage.write",
            Capability::BlobRead => "blob.read",
            Capability::BlobWrite => "blob.write",
            Capability::NetworkFetch => "network.fetch",
            Capability::JobsSubmit => "jobs.submit",
            Capability::JobsObserve => "jobs.observe",
            Capability::NotificationsShow => "notifications.show",
            Capability::AuthIdentity => "auth.identity",
            Capability::NativeService => "native.service",
            Capability::McpExpose => "mcp.expose",
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serde_names_match_as_str() {
        for cap in Capability::ALL {
            let json = serde_json::to_string(&cap).expect("serialize");
            assert_eq!(json, format!("\"{}\"", cap.as_str()));
            let back: Capability = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(back, cap);
        }
    }

    #[test]
    fn unknown_capability_is_rejected() {
        assert!(serde_json::from_str::<Capability>("\"shell.exec\"").is_err());
    }
}
