//! ArcoreHub internal runtime.
//!
//! - [`server`]: the single-instance, per-user runtime process (HUB-02, IPC-01).
//! - [`client`]: how the Hub (and diagnostics) connect to it, starting it if needed.
//! - [`catalog`]: installed spokes and their assets.
//! - [`services`]: spoke native backends started and supervised by the runtime.
//!
//! Users never launch the runtime directly; ArcoreHub starts or reconnects to it.

#[cfg(windows)]
pub mod authority;
pub mod catalog;
#[cfg(windows)]
pub mod client;
#[cfg(windows)]
mod dev_jobs;
#[cfg(windows)]
pub mod mcp;
#[cfg(windows)]
mod pinned;
#[cfg(windows)]
pub mod server;
#[cfg(windows)]
pub mod services;
#[cfg(windows)]
mod usage;

/// Whether this is a development build. Development and production runtimes use
/// different pipe names and data roots and never talk to each other (TRUST-13).
pub const DEV: bool = cfg!(debug_assertions);

/// File name of the runtime executable, expected beside the Hub executable.
pub const RUNTIME_EXE: &str = "arcore-hub-runtime.exe";

/// File name of the MCP bridge executable that local MCP clients launch.
pub const MCP_EXE: &str = "arcore-hub-mcp.exe";

/// File name of the Hub executable; only it may act as broker in production.
pub const HUB_EXE: &str = "ArcoreHub.exe";

/// Environment variable selecting an isolated development instance (lowercase
/// letters only). Compiled out of production builds. Tests use it so they never touch
/// a developer's running dev Hub or its data.
pub const DEV_INSTANCE_ENV: &str = "ARCORE_DEV_INSTANCE";

/// Build channel, which scopes the runtime pipe name and the data root.
/// `prod` in release builds; `dev` (or `dev<instance>`) in debug builds.
pub fn channel() -> String {
    if !DEV {
        return "prod".into();
    }
    match std::env::var(DEV_INSTANCE_ENV) {
        Ok(i) if !i.is_empty() && i.len() <= 16 && i.bytes().all(|b| b.is_ascii_lowercase()) => {
            format!("dev{i}")
        }
        _ => "dev".into(),
    }
}

pub fn build_string(component: &str) -> String {
    format!("{component} {} ({})", env!("CARGO_PKG_VERSION"), channel())
}
