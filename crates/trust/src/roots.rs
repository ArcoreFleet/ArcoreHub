//! Roots embedded in this Hub build.
//!
//! - **Development** builds trust the development authority's root
//!   (`roots/dev-root.json`, public key only; the private key stays on the
//!   developer's machine, never in a repository or the cluster).
//! - **Production** builds trust no root yet: the production root comes from the
//!   offline key ceremony (SRV-03, SRV-05). Until then production rejects every
//!   profile, and development roots are never accepted by production (TRUST-13).

use crate::model::{Environment, Root};

const DEV_ROOT: &str = include_str!("../roots/dev-root.json");

/// The environment this build belongs to.
pub fn build_environment() -> Environment {
    if cfg!(debug_assertions) {
        Environment::Dev
    } else {
        Environment::Prod
    }
}

/// Roots for `environment` embedded in this build.
pub fn embedded(environment: Environment) -> Vec<Root> {
    match environment {
        Environment::Dev => serde_json::from_str::<Root>(DEV_ROOT)
            .ok()
            .filter(|r| r.environment == Environment::Dev)
            .into_iter()
            .collect(),
        Environment::Prod => Vec::new(),
    }
}
