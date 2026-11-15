//! Hub-only recovery setup. Pending secrets are bounded, expire, and never appear
//! in diagnostic responses/logs. Only the actual Hub process can use this endpoint.
use super::*;
use arcore_storage::activation::CleanupScope;
use arcore_storage::recovery::{ACKNOWLEDGMENT, PendingEncryption};
use arcore_storage::update::TargetProtection;
use std::collections::HashMap;

struct Pending {
    app: String,
    owner: u32,
    generation: String,
    expires: Instant,
    setup: PendingEncryption,
}
#[derive(Default)]
pub(super) struct SetupSessions(Mutex<HashMap<String, Pending>>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    app_id: String,
    #[serde(default)]
    token: String,
    #[serde(default)]
    recovery_key: String,
    #[serde(default)]
    acknowledged: bool,
    #[serde(default)]
    expected_generation: String,
    /// `protection.cleanup`: `plaintext` (default) or `all`.
    #[serde(default)]
    scope: String,
}

fn context(app: &str) -> String {
    format!("{}/local/{app}/database", authority_id())
}

pub(super) async fn handle(state: Arc<State>, peer: Arc<PeerInfo>, req: Request) -> Response {
    if !peer
        .image
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(HUB_EXE))
    {
        return Response::error(
            req.id,
            ErrorCode::PermissionDenied,
            "only the Hub may manage recovery",
        );
    }
    let args: Args = match serde_json::from_value(req.payload.clone()) {
        Ok(a) => a,
        Err(_) => return invalid(&req, "invalid recovery request"), // Never echo secret input.
    };
    if args.app_id.len() > 128
        || args.token.len() > 64
        || args.recovery_key.len() > 128
        || args.expected_generation.len() > 32
        || args.scope.len() > 16
    {
        return invalid(&req, "recovery request exceeds limits");
    }
    let Some(spoke) = state.catalog.get(&args.app_id) else {
        return invalid(&req, "app is not installed");
    };
    let supported = spoke.manifest.service.is_none()
        && spoke.manifest.storage.adapter != arcore_protocol::manifest::StorageAdapter::None;
    if !supported {
        if req.op == "protection.status" {
            return Response::ok(
                req.id,
                json!({"supported":false,"reason":"This app does not yet support Hub-managed protection changes."}),
            );
        }
        return Response::error(
            req.id,
            ErrorCode::PermissionDenied,
            "app backend requires a snapshot/migration adapter before protection can change",
        );
    }
    let digest = spoke.manifest.package_digest.clone();
    // Hold this guard inside the blocking operation: a client timeout must not
    // release maintenance while a database conversion is still running.
    let maintenance = state.maintenance.clone().write_owned().await;
    let id = req.id;
    let result = tokio::task::spawn_blocking(move || {
        let _maintenance = maintenance;
        let operation = || -> Result<serde_json::Value, StorageError> {
            let mut sessions = state.protection.0.lock().map_err(|_| StorageError::Invalid("setup unavailable".into()))?;
            sessions.retain(|_, p| p.expires > Instant::now());
            let status = state.store.protection_status(&args.app_id)?;
            match req.op.as_str() {
                "protection.status" => {
                    let retired = state.store.retired_copies(&args.app_id)?;
                    Ok(json!({"supported":true,"storage":status,"retired":retired}))
                }
                "protection.begin" => {
                    sessions.retain(|_, p| p.app != args.app_id || p.owner != peer.pid);
                    if sessions.len() >= 16 { return Err(StorageError::Limit("too many pending recovery setups".into())); }
                    let setup = PendingEncryption::new(&context(&args.app_id))?;
                    let mut random = [0;16]; getrandom::fill(&mut random).map_err(|_| StorageError::Key("random source unavailable".into()))?;
                    let token: String = random.iter().map(|b| format!("{b:02x}")).collect();
                    let response = json!({"token": token, "recovery_key": setup.recovery_key().as_str(), "acknowledgment": ACKNOWLEDGMENT});
                    sessions.insert(token, Pending {app:args.app_id, owner:peer.pid,generation:status.generation,expires:Instant::now()+Duration::from_secs(600),setup});
                    Ok(response)
                }
                "protection.cancel" => {
                    if sessions.get(&args.token).is_some_and(|p| p.app == args.app_id && p.owner == peer.pid) { sessions.remove(&args.token); }
                    Ok(json!({"cancelled":true}))
                }
                "protection.enable" => {
                    if state.jobs.active_count_for(&args.app_id)>0 { return Err(StorageError::Invalid("Wait for running jobs to finish before changing protection.".into())); }
                    let allowed = sessions.get(&args.token).is_some_and(|p| p.app == args.app_id && p.owner==peer.pid && p.generation==status.generation);
                    if !allowed { return Err(StorageError::Invalid("Setup expired or storage changed. Start setup again.".into())); }
                    let pending = sessions.remove(&args.token).ok_or_else(|| StorageError::Invalid("setup unavailable".into()))?;
                    let confirmed = pending.setup.confirm(&args.recovery_key,args.acknowledged)?;
                    let active = state.store.activate(&args.app_id,&pending.generation,&digest,TargetProtection::Encrypted(&confirmed),&[])?;
                    Ok(json!({"supported":true,"storage":active}))
                }
                "protection.standard" => {
                    if !args.acknowledged { return Err(StorageError::Invalid("Acknowledge that standard storage is readable without a key.".into())); }
                    if state.jobs.active_count_for(&args.app_id)>0 { return Err(StorageError::Invalid("Wait for running jobs to finish before changing protection.".into())); }
                    let active = state.store.activate(&args.app_id,&args.expected_generation,&digest,TargetProtection::Standard,&[])?;
                    Ok(json!({"supported":true,"storage":active}))
                }
                "protection.cleanup" => {
                    // Permanent: the caller must have shown the user what will be deleted.
                    if !args.acknowledged { return Err(StorageError::Invalid("Confirm that the previous copies will be permanently deleted.".into())); }
                    let scope = if args.scope.is_empty() { Some(CleanupScope::Plaintext) } else { CleanupScope::parse(&args.scope) }
                        .ok_or_else(|| StorageError::Invalid("unknown cleanup scope".into()))?;
                    let removed = state.store.remove_retired(&args.app_id,&args.expected_generation,scope)?;
                    log("storage_cleanup", format_args!("app={} scope={:?} removed={} bytes={}", args.app_id, scope, removed.copies.len(), removed.bytes));
                    Ok(json!({"supported":true,"removed":removed,"storage":state.store.protection_status(&args.app_id)?,"retired":state.store.retired_copies(&args.app_id)?}))
                }
                "protection.recover" => {
                    if state.jobs.active_count_for(&args.app_id)>0 { return Err(StorageError::Invalid("Wait for running jobs to finish before recovering access.".into())); }
                    state.store.recover_access(&args.app_id,&context(&args.app_id),&args.recovery_key)?;
                    Ok(json!({"supported":true,"storage":state.store.protection_status(&args.app_id)?}))
                }
                _ => Err(StorageError::Invalid("unknown protection operation".into())),
            }
        };
        operation()
    }).await;
    match result {
        Ok(Ok(v)) => Response::ok(id, v),
        Ok(Err(e)) => Response::error(id, ErrorCode::InvalidRequest, e.to_string()),
        Err(_) => Response::error(
            id,
            ErrorCode::Internal,
            "Protection operation interrupted. Reload settings to check the committed state.",
        ),
    }
}
