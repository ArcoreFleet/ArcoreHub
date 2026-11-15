//! Effective-permission computation (CTR-05, PKG-07).
//!
//! Effective permissions are the intersection of every source of authority. No single
//! source can widen access: a manifest request without a user grant, or a user grant
//! without server authorization, yields nothing.

use arcore_protocol::Capability;
use arcore_protocol::manifest::SpokeManifest;
use std::collections::BTreeSet;

pub type CapSet = BTreeSet<Capability>;

/// All inputs that bound what a spoke session may do.
#[derive(Debug, Clone, Default)]
pub struct PolicyInputs {
    /// What the manifest requests (required plus optional).
    pub requested: CapSet,
    /// What the user has granted for this app.
    pub user_granted: CapSet,
    /// What organization policy allows; `None` means no organization restriction.
    pub org_allowed: Option<CapSet>,
    /// What the account's entitlement covers.
    pub entitled: CapSet,
    /// What the server's execution grant authorizes for this exact digest (TRUST-06).
    pub server_authorized: CapSet,
}

impl PolicyInputs {
    pub fn from_manifest(manifest: &SpokeManifest) -> Self {
        Self {
            requested: manifest.capabilities.all(),
            ..Self::default()
        }
    }
}

/// Outcome of evaluating a launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchDecision {
    /// Launch is allowed with exactly these capabilities.
    Allow(CapSet),
    /// Required capabilities are missing; the spoke cannot run. Lists what is missing.
    MissingRequired(CapSet),
}

pub fn effective(inputs: &PolicyInputs) -> CapSet {
    inputs
        .requested
        .iter()
        .filter(|c| inputs.user_granted.contains(c))
        .filter(|c| inputs.org_allowed.as_ref().is_none_or(|o| o.contains(c)))
        .filter(|c| inputs.entitled.contains(c))
        .filter(|c| inputs.server_authorized.contains(c))
        .copied()
        .collect()
}

/// Decide a launch: all required capabilities must survive the intersection.
pub fn decide_launch(required: &CapSet, inputs: &PolicyInputs) -> LaunchDecision {
    let eff = effective(inputs);
    let missing: CapSet = required.difference(&eff).copied().collect();
    if missing.is_empty() {
        LaunchDecision::Allow(eff)
    } else {
        LaunchDecision::MissingRequired(missing)
    }
}

/// Capability a spoke needs for a runtime operation it may delegate through the Hub.
/// `None` means spokes may not call the operation at all (deny by default).
pub fn capability_for_op(op: &str) -> Option<Capability> {
    match op {
        "storage.query" => Some(Capability::StorageRead),
        "storage.execute" => Some(Capability::StorageWrite),
        "jobs.submit" | "jobs.cancel" => Some(Capability::JobsSubmit),
        "jobs.get" | "jobs.list" => Some(Capability::JobsObserve),
        _ => None,
    }
}

/// Capabilities an update requests that the user has not previously granted (PKG-07).
/// A non-empty result means activation must wait for a new user grant; prior grants
/// are never silently extended to new capabilities.
pub fn needs_new_grant(previous_user_grant: &CapSet, updated: &SpokeManifest) -> CapSet {
    updated
        .capabilities
        .all()
        .difference(previous_user_grant)
        .copied()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use Capability::*;

    fn set(caps: &[Capability]) -> CapSet {
        caps.iter().copied().collect()
    }

    fn full(caps: &[Capability]) -> PolicyInputs {
        PolicyInputs {
            requested: set(caps),
            user_granted: set(caps),
            org_allowed: None,
            entitled: set(caps),
            server_authorized: set(caps),
        }
    }

    #[test]
    fn only_known_ops_map_to_capabilities() {
        assert_eq!(capability_for_op("storage.query"), Some(StorageRead));
        assert_eq!(capability_for_op("storage.execute"), Some(StorageWrite));
        assert_eq!(capability_for_op("jobs.submit"), Some(JobsSubmit));
        assert_eq!(capability_for_op("jobs.cancel"), Some(JobsSubmit));
        assert_eq!(capability_for_op("jobs.list"), Some(JobsObserve));
        for op in [
            "runtime.status",
            "spoke.delegate",
            "spoke.asset",
            "storage.attach",
            "",
        ] {
            assert_eq!(capability_for_op(op), None, "{op}");
        }
    }

    #[test]
    fn every_source_can_only_narrow() {
        let all = [StorageRead, StorageWrite, NetworkFetch];
        assert_eq!(effective(&full(&all)), set(&all));

        let mut i = full(&all);
        i.user_granted.remove(&NetworkFetch);
        assert_eq!(effective(&i), set(&[StorageRead, StorageWrite]));

        let mut i = full(&all);
        i.org_allowed = Some(set(&[StorageRead]));
        assert_eq!(effective(&i), set(&[StorageRead]));

        let mut i = full(&all);
        i.server_authorized.clear();
        assert!(effective(&i).is_empty());
    }

    #[test]
    fn grants_beyond_the_request_are_ignored() {
        let mut i = full(&[StorageRead]);
        i.user_granted.insert(NetworkFetch);
        i.entitled.insert(NetworkFetch);
        i.server_authorized.insert(NetworkFetch);
        assert_eq!(effective(&i), set(&[StorageRead]));
    }

    #[test]
    fn launch_requires_all_required_capabilities() {
        let mut i = full(&[StorageRead, StorageWrite, NetworkFetch]);
        i.entitled.remove(&StorageWrite);
        let required = set(&[StorageRead, StorageWrite]);
        assert_eq!(
            decide_launch(&required, &i),
            LaunchDecision::MissingRequired(set(&[StorageWrite]))
        );
        i.entitled.insert(StorageWrite);
        i.user_granted.remove(&NetworkFetch); // optional loss is fine
        assert_eq!(
            decide_launch(&required, &i),
            LaunchDecision::Allow(set(&[StorageRead, StorageWrite]))
        );
    }
}
