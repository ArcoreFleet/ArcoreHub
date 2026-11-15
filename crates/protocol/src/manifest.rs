//! Versioned spoke manifest schema (CTR-02).
//!
//! A manifest is a *request*: it never grants anything by itself. Effective permissions
//! are computed by `arcore-policy` from the manifest, user grant, organization policy,
//! entitlement, and the server's execution grant.

use crate::capability::Capability;
use crate::version::ProtocolRange;
use semver::Version;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use thiserror::Error;
use url::Url;

pub const MANIFEST_SCHEMA_VERSION: u32 = 1;
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
const MAX_ID_LEN: usize = 128;
const MAX_NETWORK_RULES: usize = 32;
const MAX_JOB_TYPES: usize = 32;
const MAX_JOB_CONCURRENCY: u32 = 16;
const MAX_JOB_RUNTIME_SECS: u64 = 24 * 60 * 60;
const MAX_JOB_MEMORY_MB: u32 = 16 * 1024;
const MAX_SERVICE_ROUTES: usize = 8;
const MAX_MCP_TOOLS: usize = 64;
const MAX_TOOL_SCHEMA_BYTES: usize = 16 * 1024;
const MAX_SERVICE_NAME: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpokeManifest {
    pub schema_version: u32,
    /// Reverse-DNS application id, for example `com.arcore.sample-notes`.
    pub app_id: String,
    pub publisher: String,
    pub display: Display,
    pub version: Version,
    /// Digest of the package content, `sha256:<64 lowercase hex>`.
    pub package_digest: String,
    pub compatibility: Compatibility,
    pub capabilities: CapabilityRequest,
    pub storage: StorageDecl,
    #[serde(default)]
    pub network: Vec<NetworkRule>,
    #[serde(default)]
    pub jobs: Vec<JobTypeDecl>,
    /// Optional native backend that answers the spoke page's requests under `routes`.
    #[serde(default)]
    pub service: Option<ServiceDecl>,
    /// Tools offered to local MCP clients through the Hub (requires `mcp.expose` and a
    /// service, which implements them).
    #[serde(default)]
    pub mcp: Option<McpDecl>,
    pub migration: MigrationPolicy,
}

/// MCP tools an app offers. The service implements each one as
/// `POST /__arcore/mcp/<name>`; that path is reachable only from the runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpDecl {
    pub tools: Vec<McpToolDecl>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpToolDecl {
    /// `[a-z0-9_]`, 1-48 characters, unique within the app.
    pub name: String,
    pub description: String,
    /// JSON Schema (an object schema) for the tool's arguments.
    pub input_schema: serde_json::Value,
    pub effect: ToolEffect,
    /// How a write is undone. Required for writes; must be `none` for reads.
    #[serde(default)]
    pub reversible: Reversal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolEffect {
    Read,
    Write,
}

/// How the Hub can reverse a write tool's changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reversal {
    /// Not reversible: every call needs the user's approval.
    #[default]
    None,
    /// The call returns an `undo_token`; the Hub redeems it at
    /// `POST /__arcore/mcp-undo/<name>`.
    Undo,
    /// The Hub asks the service for a snapshot (`POST /__arcore/snapshot`) before
    /// the call and can restore it (`POST /__arcore/restore`).
    Snapshot,
}

/// A spoke's native backend program (requires `native.service`).
///
/// The runtime starts it on first use, connects it over a private pipe, and forwards
/// the spoke window's HTTP requests whose path starts with one of `routes`. All other
/// paths are served from the package as static assets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceDecl {
    /// Plain file name of the program inside the package, for example `notes-api.exe`.
    pub executable: String,
    /// Path prefixes such as `/api/`; each starts and ends with `/`.
    pub routes: Vec<String>,
}

impl ServiceDecl {
    /// Whether a request path belongs to the service rather than the static package.
    pub fn routes_path(&self, path: &str) -> bool {
        self.routes.iter().any(|r| path.starts_with(r.as_str()))
    }
}

/// User-facing name and description shown in the Hub launcher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Display {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Compatibility {
    pub min_hub_version: Version,
    pub protocol: ProtocolRange,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityRequest {
    #[serde(default)]
    pub required: BTreeSet<Capability>,
    #[serde(default)]
    pub optional: BTreeSet<Capability>,
}

impl CapabilityRequest {
    pub fn all(&self) -> BTreeSet<Capability> {
        self.required.union(&self.optional).copied().collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageAdapter {
    None,
    /// Legacy wire name for the local SQLCipher-capable adapter. Runtime-managed
    /// apps select standard/encrypted mode through trusted Hub settings.
    LocalEncrypted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageDecl {
    pub adapter: StorageAdapter,
    pub schema_version: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

/// An allowed network destination. Only exact HTTPS origins are accepted; redirects and
/// private-address checks are enforced at request time (SEC-05).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkRule {
    pub origin: String,
    pub methods: BTreeSet<HttpMethod>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobTypeDecl {
    pub name: String,
    pub max_concurrency: u32,
    pub max_runtime_secs: u64,
    pub max_memory_mb: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RollbackPolicy {
    /// Rolling back to the previous package is allowed while the schema stays compatible.
    Compatible,
    /// This release performs a migration the previous package cannot read.
    Forbidden,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationPolicy {
    pub rollback: RollbackPolicy,
    /// Oldest storage schema version this package can still open.
    pub min_readable_schema: u32,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ManifestError {
    #[error("manifest is {0} bytes; limit is {MAX_MANIFEST_BYTES}")]
    TooLarge(usize),
    #[error("malformed manifest: {0}")]
    Malformed(String),
    #[error("unsupported manifest schema version {0}")]
    UnsupportedSchema(u32),
    #[error("invalid app id {0:?}")]
    InvalidAppId(String),
    #[error("publisher must be 1-128 printable characters")]
    InvalidPublisher,
    #[error("display name must be 1-64 and description 0-280 printable characters")]
    InvalidDisplay,
    #[error("package digest must be sha256:<64 lowercase hex>")]
    InvalidDigest,
    #[error("invalid protocol range")]
    InvalidProtocol,
    #[error("capability {0} is listed as both required and optional")]
    DuplicateCapability(Capability),
    #[error("network.fetch must be requested when network rules are declared, and vice versa")]
    NetworkCapabilityMismatch,
    #[error("jobs.submit must be requested when job types are declared, and vice versa")]
    JobsCapabilityMismatch,
    #[error("storage capabilities require a storage adapter")]
    StorageCapabilityMismatch,
    #[error("native.service must be requested when a service is declared, and vice versa")]
    ServiceCapabilityMismatch,
    #[error("invalid service executable {0:?}: must be a plain .exe file name")]
    InvalidServiceExecutable(String),
    #[error("invalid service route {0:?}: must look like /api/")]
    InvalidServiceRoute(String),
    #[error("mcp.expose must be requested when MCP tools are declared, and vice versa")]
    McpCapabilityMismatch,
    #[error("MCP tools are implemented by the app's service; declare a service")]
    McpNeedsService,
    #[error("invalid MCP tool {0:?}")]
    InvalidMcpTool(String),
    #[error("invalid network origin {0:?}: must be an exact https origin")]
    InvalidOrigin(String),
    #[error("network rule {0:?} declares no methods")]
    EmptyMethods(String),
    #[error("duplicate {0} {1:?}")]
    Duplicate(&'static str, String),
    #[error("invalid job type {0:?}")]
    InvalidJob(String),
    #[error("too many {0}")]
    TooMany(&'static str),
    #[error("migration min_readable_schema exceeds storage schema_version")]
    InvalidMigration,
}

fn valid_app_id(id: &str) -> bool {
    let segs: Vec<&str> = id.split('.').collect();
    id.len() <= MAX_ID_LEN
        && segs.len() >= 2
        && segs.iter().all(|s| {
            !s.is_empty()
                && !s.starts_with('-')
                && !s.ends_with('-')
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

fn valid_digest(d: &str) -> bool {
    d.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn valid_service_executable(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.len() <= MAX_SERVICE_NAME
        && lower.ends_with(".exe")
        && lower.len() > 4
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// `/seg/` or `/seg/seg/`: lowercase segments, never the package root `/`.
fn valid_service_route(route: &str) -> bool {
    let Some(inner) = route.strip_prefix('/').and_then(|r| r.strip_suffix('/')) else {
        return false;
    };
    route.len() <= 64
        && !inner.is_empty()
        // `/__arcore/` is reserved for runtime-only service endpoints (MCP tools).
        && !inner.starts_with("__")
        && inner.split('/').all(|seg| {
            !seg.is_empty()
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        })
}

fn valid_job_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 64
        && n.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Normalize an origin string, accepting only `https://host[:port]` with nothing else.
fn normalize_origin(raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    let exact = url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.host().is_some()
        && (url.path() == "/" || url.path().is_empty())
        && url.query().is_none()
        && url.fragment().is_none()
        && !raw.trim_end_matches('/').ends_with(':');
    if !exact || raw.contains('*') {
        return None;
    }
    Some(url.origin().ascii_serialization())
}

impl SpokeManifest {
    /// Parse and validate a manifest from JSON bytes.
    pub fn from_json(bytes: &[u8]) -> Result<Self, ManifestError> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(ManifestError::TooLarge(bytes.len()));
        }
        let m: SpokeManifest =
            serde_json::from_slice(bytes).map_err(|e| ManifestError::Malformed(e.to_string()))?;
        m.validate()?;
        Ok(m)
    }

    pub fn validate(&self) -> Result<(), ManifestError> {
        if self.schema_version != MANIFEST_SCHEMA_VERSION {
            return Err(ManifestError::UnsupportedSchema(self.schema_version));
        }
        if !valid_app_id(&self.app_id) {
            return Err(ManifestError::InvalidAppId(self.app_id.clone()));
        }
        let p = self.publisher.trim();
        if p.is_empty() || p.len() > 128 || p.chars().any(char::is_control) {
            return Err(ManifestError::InvalidPublisher);
        }
        let printable = |t: &str| !t.chars().any(char::is_control);
        let name = self.display.name.trim();
        if name.is_empty()
            || name.chars().count() > 64
            || self.display.description.chars().count() > 280
            || !printable(name)
            || !printable(&self.display.description)
        {
            return Err(ManifestError::InvalidDisplay);
        }
        if !valid_digest(&self.package_digest) {
            return Err(ManifestError::InvalidDigest);
        }
        let pr = self.compatibility.protocol;
        if pr.min == 0 || pr.min > pr.max {
            return Err(ManifestError::InvalidProtocol);
        }

        let caps = &self.capabilities;
        if let Some(c) = caps.required.intersection(&caps.optional).next() {
            return Err(ManifestError::DuplicateCapability(*c));
        }
        let all = caps.all();

        if all.contains(&Capability::NetworkFetch) != !self.network.is_empty() {
            return Err(ManifestError::NetworkCapabilityMismatch);
        }
        if all.contains(&Capability::JobsSubmit) != !self.jobs.is_empty() {
            return Err(ManifestError::JobsCapabilityMismatch);
        }
        if all.contains(&Capability::NativeService) != self.service.is_some() {
            return Err(ManifestError::ServiceCapabilityMismatch);
        }
        if all.contains(&Capability::McpExpose) != self.mcp.is_some() {
            return Err(ManifestError::McpCapabilityMismatch);
        }
        if let Some(mcp) = &self.mcp {
            if self.service.is_none() {
                return Err(ManifestError::McpNeedsService);
            }
            if mcp.tools.is_empty() || mcp.tools.len() > MAX_MCP_TOOLS {
                return Err(ManifestError::TooMany("MCP tools"));
            }
            let mut seen = HashSet::new();
            for tool in &mcp.tools {
                let schema_ok = tool.input_schema.get("type").and_then(|t| t.as_str())
                    == Some("object")
                    && serde_json::to_vec(&tool.input_schema)
                        .map(|b| b.len() <= MAX_TOOL_SCHEMA_BYTES)
                        .unwrap_or(false);
                let reversal_ok = match tool.effect {
                    ToolEffect::Read => tool.reversible == Reversal::None,
                    ToolEffect::Write => true,
                };
                let ok = !tool.name.is_empty()
                    && tool.name.len() <= 48
                    && tool
                        .name
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                    && !tool.description.trim().is_empty()
                    && tool.description.chars().count() <= 1024
                    && !tool.description.chars().any(char::is_control)
                    && schema_ok
                    && reversal_ok;
                if !ok {
                    return Err(ManifestError::InvalidMcpTool(tool.name.clone()));
                }
                if !seen.insert(tool.name.as_str()) {
                    return Err(ManifestError::Duplicate("MCP tool", tool.name.clone()));
                }
            }
        }
        if let Some(svc) = &self.service {
            if !valid_service_executable(&svc.executable) {
                return Err(ManifestError::InvalidServiceExecutable(
                    svc.executable.clone(),
                ));
            }
            if svc.routes.is_empty() {
                return Err(ManifestError::InvalidServiceRoute(String::new()));
            }
            if svc.routes.len() > MAX_SERVICE_ROUTES {
                return Err(ManifestError::TooMany("service routes"));
            }
            let mut seen = HashSet::new();
            for route in &svc.routes {
                if !valid_service_route(route) {
                    return Err(ManifestError::InvalidServiceRoute(route.clone()));
                }
                if !seen.insert(route.as_str()) {
                    return Err(ManifestError::Duplicate("service route", route.clone()));
                }
            }
        }
        let wants_storage = [
            Capability::StorageRead,
            Capability::StorageWrite,
            Capability::BlobRead,
            Capability::BlobWrite,
        ]
        .iter()
        .any(|c| all.contains(c));
        if wants_storage && self.storage.adapter == StorageAdapter::None {
            return Err(ManifestError::StorageCapabilityMismatch);
        }

        if self.network.len() > MAX_NETWORK_RULES {
            return Err(ManifestError::TooMany("network rules"));
        }
        let mut origins = HashSet::new();
        for rule in &self.network {
            let norm = normalize_origin(&rule.origin)
                .ok_or_else(|| ManifestError::InvalidOrigin(rule.origin.clone()))?;
            if rule.methods.is_empty() {
                return Err(ManifestError::EmptyMethods(rule.origin.clone()));
            }
            if !origins.insert(norm.clone()) {
                return Err(ManifestError::Duplicate("network origin", norm));
            }
        }

        if self.jobs.len() > MAX_JOB_TYPES {
            return Err(ManifestError::TooMany("job types"));
        }
        let mut names = HashSet::new();
        for job in &self.jobs {
            let ok = valid_job_name(&job.name)
                && (1..=MAX_JOB_CONCURRENCY).contains(&job.max_concurrency)
                && (1..=MAX_JOB_RUNTIME_SECS).contains(&job.max_runtime_secs)
                && (1..=MAX_JOB_MEMORY_MB).contains(&job.max_memory_mb);
            if !ok {
                return Err(ManifestError::InvalidJob(job.name.clone()));
            }
            if !names.insert(job.name.as_str()) {
                return Err(ManifestError::Duplicate("job type", job.name.clone()));
            }
        }

        if self.migration.min_readable_schema > self.storage.schema_version {
            return Err(ManifestError::InvalidMigration);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn sample() -> Value {
        json!({
            "schema_version": 1,
            "app_id": "com.arcore.sample-jobs",
            "publisher": "Arcore",
            "display": {"name": "Sample Jobs", "description": "Background work."},
            "version": "0.1.0",
            "package_digest": format!("sha256:{}", "a".repeat(64)),
            "compatibility": {"min_hub_version": "0.1.0", "protocol": {"min": 1, "max": 1}},
            "capabilities": {
                "required": ["storage.read", "storage.write", "jobs.submit", "jobs.observe"],
                "optional": ["network.fetch"]
            },
            "storage": {"adapter": "local_encrypted", "schema_version": 2},
            "network": [{"origin": "https://api.example.com", "methods": ["GET"]}],
            "jobs": [{"name": "thumbnail", "max_concurrency": 2, "max_runtime_secs": 600, "max_memory_mb": 512}],
            "migration": {"rollback": "compatible", "min_readable_schema": 1}
        })
    }

    fn parse(v: &Value) -> Result<SpokeManifest, ManifestError> {
        SpokeManifest::from_json(&serde_json::to_vec(v).expect("encode"))
    }

    fn with(path: &[&str], val: Value) -> Value {
        let mut v = sample();
        let mut cur = &mut v;
        for p in &path[..path.len() - 1] {
            cur = &mut cur[*p];
        }
        cur[path[path.len() - 1]] = val;
        v
    }

    #[test]
    fn valid_sample_parses() {
        let m = parse(&sample()).expect("valid");
        assert!(m.capabilities.all().contains(&Capability::NetworkFetch));
    }

    #[test]
    fn rejects_unknown_fields_and_capabilities() {
        assert!(matches!(
            parse(&with(&["grant_all"], json!(true))),
            Err(ManifestError::Malformed(_))
        ));
        assert!(matches!(
            parse(&with(&["capabilities", "required"], json!(["shell.exec"]))),
            Err(ManifestError::Malformed(_))
        ));
    }

    #[test]
    fn rejects_bad_identity_fields() {
        for id in [
            "notes",
            "Com.Arcore.Notes",
            "com..notes",
            "com.-notes",
            "com.no tes",
        ] {
            assert!(
                matches!(
                    parse(&with(&["app_id"], json!(id))),
                    Err(ManifestError::InvalidAppId(_))
                ),
                "{id}"
            );
        }
        for d in [
            "a".repeat(64),
            format!("sha256:{}", "A".repeat(64)),
            "sha256:abc".into(),
        ] {
            assert_eq!(
                parse(&with(&["package_digest"], json!(d))),
                Err(ManifestError::InvalidDigest)
            );
        }
    }

    #[test]
    fn rejects_non_exact_origins() {
        for o in [
            "http://api.example.com",
            "https://api.example.com/path",
            "https://user@api.example.com",
            "https://*.example.com",
            "https://api.example.com?x=1",
            "ftp://api.example.com",
        ] {
            assert!(
                matches!(
                    parse(&with(
                        &["network"],
                        json!([{"origin": o, "methods": ["GET"]}])
                    )),
                    Err(ManifestError::InvalidOrigin(_))
                ),
                "{o}"
            );
        }
    }

    #[test]
    fn rejects_duplicate_normalized_origins() {
        let v = with(
            &["network"],
            json!([
                {"origin": "https://API.example.com", "methods": ["GET"]},
                {"origin": "https://api.example.com:443", "methods": ["POST"]}
            ]),
        );
        assert!(matches!(parse(&v), Err(ManifestError::Duplicate(..))));
    }

    #[test]
    fn capability_declarations_must_agree() {
        assert_eq!(
            parse(&with(&["network"], json!([]))),
            Err(ManifestError::NetworkCapabilityMismatch)
        );
        assert_eq!(
            parse(&with(&["jobs"], json!([]))),
            Err(ManifestError::JobsCapabilityMismatch)
        );
        assert_eq!(
            parse(&with(&["storage", "adapter"], json!("none"))),
            Err(ManifestError::StorageCapabilityMismatch)
        );
        assert!(matches!(
            parse(&with(
                &["capabilities", "optional"],
                json!(["network.fetch", "storage.read"])
            )),
            Err(ManifestError::DuplicateCapability(Capability::StorageRead))
        ));
    }

    #[test]
    fn rejects_unbounded_jobs_and_bad_migration() {
        let mut v = sample();
        v["jobs"][0]["max_concurrency"] = json!(0);
        assert!(matches!(parse(&v), Err(ManifestError::InvalidJob(_))));
        let mut v = sample();
        v["jobs"][0]["max_runtime_secs"] = json!(MAX_JOB_RUNTIME_SECS + 1);
        assert!(matches!(parse(&v), Err(ManifestError::InvalidJob(_))));
        assert_eq!(
            parse(&with(&["migration", "min_readable_schema"], json!(3))),
            Err(ManifestError::InvalidMigration)
        );
    }

    #[test]
    fn service_declaration_is_validated() {
        let svc = |v: Value| {
            let mut m = sample();
            m["capabilities"]["required"]
                .as_array_mut()
                .expect("array")
                .push(json!("native.service"));
            m["service"] = v;
            parse(&m)
        };
        let m = svc(json!({"executable": "notes-api.exe", "routes": ["/api/", "/media/v1/"]}))
            .expect("valid");
        let decl = m.service.expect("service");
        assert!(decl.routes_path("/api/notes/"));
        assert!(decl.routes_path("/media/v1/a.png"));
        assert!(!decl.routes_path("/index.html"));
        assert!(!decl.routes_path("/apix"));

        for exe in [
            "..\\x.exe",
            "sub/x.exe",
            "x.dll",
            ".exe",
            ".x.exe",
            "x y.exe",
            "C:x.exe",
        ] {
            assert!(
                matches!(
                    svc(json!({"executable": exe, "routes": ["/api/"]})),
                    Err(ManifestError::InvalidServiceExecutable(_))
                ),
                "{exe}"
            );
        }
        for route in [
            "/",
            "api/",
            "/api",
            "/API/",
            "/a//b/",
            "/../",
            "/a b/",
            "/__arcore/",
        ] {
            assert!(
                matches!(
                    svc(json!({"executable": "x.exe", "routes": [route]})),
                    Err(ManifestError::InvalidServiceRoute(_))
                ),
                "{route}"
            );
        }
        assert!(matches!(
            svc(json!({"executable": "x.exe", "routes": []})),
            Err(ManifestError::InvalidServiceRoute(_))
        ));
        assert!(matches!(
            svc(json!({"executable": "x.exe", "routes": ["/api/", "/api/"]})),
            Err(ManifestError::Duplicate(..))
        ));
        // A service without the capability, or the capability without a service.
        assert_eq!(
            parse(&with(
                &["service"],
                json!({"executable": "x.exe", "routes": ["/api/"]})
            )),
            Err(ManifestError::ServiceCapabilityMismatch)
        );
        let mut m = sample();
        m["capabilities"]["optional"] = json!(["network.fetch", "native.service"]);
        assert_eq!(parse(&m), Err(ManifestError::ServiceCapabilityMismatch));
    }

    #[test]
    fn mcp_declaration_is_validated() {
        let with_mcp = |tools: Value| {
            let mut m = sample();
            let req = m["capabilities"]["required"].as_array_mut().expect("array");
            req.push(json!("native.service"));
            req.push(json!("mcp.expose"));
            m["service"] = json!({"executable": "x.exe", "routes": ["/api/"]});
            m["mcp"] = json!({ "tools": tools });
            parse(&m)
        };
        let schema = json!({"type": "object", "properties": {}});
        let ok = with_mcp(json!([
            {"name": "list_tasks", "description": "List tasks.", "input_schema": schema, "effect": "read"},
            {"name": "add_task", "description": "Add a task.", "input_schema": schema, "effect": "write", "reversible": "undo"},
            {"name": "clear_done", "description": "Clear done tasks.", "input_schema": schema, "effect": "write"}
        ]))
        .expect("valid");
        let tools = ok.mcp.expect("mcp").tools;
        assert_eq!(tools[2].reversible, Reversal::None);

        for bad in [
            json!({"name": "Bad-Name", "description": "x", "input_schema": schema, "effect": "read"}),
            json!({"name": "a", "description": "", "input_schema": schema, "effect": "read"}),
            json!({"name": "a", "description": "x", "input_schema": {"type": "string"}, "effect": "read"}),
            json!({"name": "a", "description": "x", "input_schema": schema, "effect": "read", "reversible": "undo"}),
        ] {
            assert!(
                matches!(
                    with_mcp(json!([bad])),
                    Err(ManifestError::InvalidMcpTool(_))
                ),
                "{bad}"
            );
        }
        let dup =
            json!({"name": "a", "description": "x", "input_schema": schema, "effect": "read"});
        assert!(matches!(
            with_mcp(json!([dup.clone(), dup])),
            Err(ManifestError::Duplicate(..))
        ));
        // Tools without the capability, or without a service to implement them.
        assert_eq!(
            parse(&with(&["mcp"], json!({"tools": []}))),
            Err(ManifestError::McpCapabilityMismatch)
        );
        let mut m = sample();
        m["capabilities"]["required"]
            .as_array_mut()
            .expect("array")
            .push(json!("mcp.expose"));
        m["mcp"] = json!({"tools": [{"name": "a", "description": "x", "input_schema": schema, "effect": "read"}]});
        assert_eq!(parse(&m), Err(ManifestError::McpNeedsService));
    }

    #[test]
    fn rejects_bad_display() {
        assert_eq!(
            parse(&with(&["display", "name"], json!("  "))),
            Err(ManifestError::InvalidDisplay)
        );
        assert_eq!(
            parse(&with(&["display", "name"], json!("ab"))),
            Err(ManifestError::InvalidDisplay)
        );
    }

    #[test]
    fn rejects_oversized_manifest() {
        let big = vec![b' '; MAX_MANIFEST_BYTES + 1];
        assert!(matches!(
            SpokeManifest::from_json(&big),
            Err(ManifestError::TooLarge(_))
        ));
    }
}
