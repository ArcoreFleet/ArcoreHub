//! MCP bridge: app tools offered to local MCP clients through the Hub (MCP-01..06).
//!
//! `arcore-hub-mcp.exe` speaks MCP over stdio to the client and calls `mcp.list` and
//! `mcp.call` here. This module decides whether a call may run, forwards it to the
//! app's service as `POST /__arcore/mcp/<tool>`, and records it.
//!
//! - **Read tools** run once the app holds `mcp.expose`.
//! - **Write tools** need a decision: a remembered per-tool grant, or the user's
//!   answer to an approval request shown in the Hub portal. A tool may be remembered
//!   only if its changes can be reversed (an undo token, or a snapshot taken before
//!   the call); otherwise every call is approved individually.
//! - **Every call** is logged with time, client, app, tool, effect, argument digest,
//!   approval and outcome. Argument values are never stored.
//! - **Undo** redeems the call's undo token or restores its snapshot, once.

use crate::catalog::{Catalog, Spoke};
use crate::services::Services;
use arcore_protocol::Capability;
use arcore_protocol::http::{HttpRequest, HttpResponse};
use arcore_protocol::manifest::{McpToolDecl, Reversal, ToolEffect};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::oneshot;

/// How long a call waits for the user to answer an approval request.
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(120);
/// Longest a single tool call may run in the app's service.
const TOOL_DEADLINE: Duration = Duration::from_secs(120);
const SEPARATOR: &str = "__";
const MAX_ARGS_BYTES: usize = 1024 * 1024;
const MAX_ACTIVITY: u32 = 500;
/// Tools the Hub offers itself.
const HUB_PREFIX: &str = "hub";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    AllowOnce,
    AllowAlways,
    Deny,
    DenyAlways,
}

struct Pending {
    view: Value,
    answer: oneshot::Sender<Decision>,
}

pub struct Mcp {
    db: Mutex<Connection>,
    pending: Mutex<HashMap<u64, Pending>>,
    next: Mutex<u64>,
    /// Called when an approval is needed, so the Hub can be started to show it.
    on_approval_needed: Box<dyn Fn() + Send + Sync>,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// `com.arecorellc.arcoreestate` -> `arcoreestate`
pub fn app_prefix(app_id: &str) -> &str {
    app_id.rsplit('.').next().unwrap_or(app_id)
}

pub fn tool_name(app_id: &str, tool: &str) -> String {
    format!("{}{SEPARATOR}{tool}", app_prefix(app_id))
}

fn effect_str(e: ToolEffect) -> &'static str {
    match e {
        ToolEffect::Read => "read",
        ToolEffect::Write => "write",
    }
}

fn reversal_str(r: Reversal) -> &'static str {
    match r {
        Reversal::None => "none",
        Reversal::Undo => "undo",
        Reversal::Snapshot => "snapshot",
    }
}

/// A tool result in MCP's `CallToolResult` shape.
fn tool_result(text: &str, structured: Option<Value>, is_error: bool) -> Value {
    let mut v = json!({
        "content": [{ "type": "text", "text": text }],
        "isError": is_error,
    });
    if let Some(s) = structured {
        v["structuredContent"] = s;
    }
    v
}

fn error_result(text: &str) -> Value {
    tool_result(text, None, true)
}

fn body_text(resp: &HttpResponse) -> String {
    STANDARD
        .decode(&resp.body_base64)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

impl Mcp {
    pub fn new(
        conn: Connection,
        on_approval_needed: Box<dyn Fn() + Send + Sync>,
    ) -> rusqlite::Result<Self> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS grants(
                app_id TEXT NOT NULL, tool TEXT NOT NULL, decision TEXT NOT NULL,
                decided_at INTEGER NOT NULL, PRIMARY KEY(app_id, tool));
             CREATE TABLE IF NOT EXISTS calls(
                id INTEGER PRIMARY KEY, at INTEGER NOT NULL, client TEXT NOT NULL,
                app_id TEXT NOT NULL, tool TEXT NOT NULL, effect TEXT NOT NULL,
                args_sha256 TEXT NOT NULL, approval TEXT NOT NULL, outcome TEXT NOT NULL,
                reversal TEXT NOT NULL, undo_token TEXT, snapshot_id TEXT, undone_at INTEGER);",
        )?;
        Ok(Self {
            db: Mutex::new(conn),
            pending: Mutex::new(HashMap::new()),
            next: Mutex::new(1),
            on_approval_needed,
        })
    }

    fn with_db<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, String> {
        let db = self
            .db
            .lock()
            .map_err(|_| "MCP log unavailable".to_owned())?;
        f(&db).map_err(|e| e.to_string())
    }

    /// Tools visible to MCP clients: every installed app granted `mcp.expose`, plus
    /// the Hub's own tools.
    pub fn list(
        &self,
        catalog: &Catalog,
        granted: impl Fn(&Spoke) -> BTreeSet<Capability>,
    ) -> Value {
        let mut tools = vec![json!({
            "name": format!("{HUB_PREFIX}{SEPARATOR}list_apps"),
            "description": "List the apps installed in ArcoreHub and the MCP tools each offers.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
            "annotations": { "readOnlyHint": true },
        })];
        for spoke in catalog.iter() {
            let Some(mcp) = &spoke.manifest.mcp else {
                continue;
            };
            if !granted(spoke).contains(&Capability::McpExpose) {
                continue;
            }
            for t in &mcp.tools {
                let write = t.effect == ToolEffect::Write;
                let note = if !write {
                    String::new()
                } else if t.reversible == Reversal::None {
                    " (Changes data; each call needs approval in ArcoreHub.)".to_owned()
                } else {
                    " (Changes data; needs approval in ArcoreHub, and can be undone there.)"
                        .to_owned()
                };
                tools.push(json!({
                    "name": tool_name(&spoke.manifest.app_id, &t.name),
                    "title": format!("{}: {}", spoke.manifest.display.name, t.name.replace('_', " ")),
                    "description": format!("{}{note}", t.description),
                    "inputSchema": t.input_schema,
                    "annotations": {
                        "readOnlyHint": !write,
                        "destructiveHint": write && t.reversible == Reversal::None,
                    },
                }));
            }
        }
        json!({ "tools": tools })
    }

    fn resolve<'a>(catalog: &'a Catalog, name: &str) -> Option<(&'a Spoke, &'a McpToolDecl)> {
        let (prefix, tool) = name.split_once(SEPARATOR)?;
        catalog.iter().find_map(|spoke| {
            if app_prefix(&spoke.manifest.app_id) != prefix {
                return None;
            }
            let decl = spoke
                .manifest
                .mcp
                .as_ref()?
                .tools
                .iter()
                .find(|t| t.name == tool)?;
            Some((spoke, decl))
        })
    }

    fn stored_decision(&self, app_id: &str, tool: &str) -> Option<String> {
        self.with_db(|db| {
            db.query_row(
                "SELECT decision FROM grants WHERE app_id = ?1 AND tool = ?2",
                params![app_id, tool],
                |r| r.get(0),
            )
            .optional()
        })
        .ok()
        .flatten()
    }

    /// Ask the user (through the portal) and wait for the answer.
    async fn ask(&self, view: Value) -> Decision {
        let (tx, rx) = oneshot::channel();
        let id = {
            let Ok(mut next) = self.next.lock() else {
                return Decision::Deny;
            };
            let id = *next;
            *next += 1;
            id
        };
        let mut view = view;
        view["id"] = json!(id);
        view["requested_at"] = json!(now());
        if let Ok(mut p) = self.pending.lock() {
            p.insert(id, Pending { view, answer: tx });
        }
        (self.on_approval_needed)();
        let decision = tokio::time::timeout(APPROVAL_TIMEOUT, rx).await;
        if let Ok(mut p) = self.pending.lock() {
            p.remove(&id);
        }
        match decision {
            Ok(Ok(d)) => d,
            _ => Decision::Deny,
        }
    }

    /// Approval requests waiting for the user, oldest first.
    pub fn pending(&self) -> Value {
        let mut list: Vec<Value> = self
            .pending
            .lock()
            .map(|p| p.values().map(|x| x.view.clone()).collect())
            .unwrap_or_default();
        list.sort_by_key(|v| v["id"].as_u64());
        json!(list)
    }

    pub fn decide(&self, id: u64, decision: Decision) -> Result<(), String> {
        let mut pending = self.pending.lock().map_err(|_| "approvals unavailable")?;
        let request = pending
            .get(&id)
            .ok_or("that request is no longer waiting")?;
        // Refuse before removing, so the request stays open for a valid answer.
        if decision == Decision::AllowAlways && request.view["can_remember"] != true {
            return Err(
                "this tool's changes cannot be undone, so it is approved call by call".into(),
            );
        }
        if let Some(request) = pending.remove(&id) {
            let _ = request.answer.send(decision);
        }
        Ok(())
    }

    fn remember(&self, app_id: &str, tool: &str, decision: &str) -> Result<(), String> {
        self.with_db(|db| {
            db.execute(
                "INSERT INTO grants(app_id, tool, decision, decided_at) VALUES(?1, ?2, ?3, ?4)
                 ON CONFLICT(app_id, tool) DO UPDATE SET decision = ?3, decided_at = ?4",
                params![app_id, tool, decision, now()],
            )
            .map(drop)
        })
    }

    pub fn grants(&self) -> Result<Value, String> {
        self.with_db(|db| {
            let mut st = db.prepare(
                "SELECT app_id, tool, decision, decided_at FROM grants ORDER BY app_id, tool",
            )?;
            let rows = st
                .query_map([], |r| {
                    let app: String = r.get(0)?;
                    let tool: String = r.get(1)?;
                    Ok(json!({
                        "app_id": app, "tool": tool_name(&app, &tool),
                        "decision": r.get::<_, String>(2)?, "decided_at": r.get::<_, i64>(3)?,
                    }))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json!(rows))
        })
    }

    pub fn revoke(&self, catalog: &Catalog, tool: &str) -> Result<(), String> {
        let (spoke, decl) = Self::resolve(catalog, tool).ok_or("unknown tool")?;
        let app_id = spoke.manifest.app_id.clone();
        let name = decl.name.clone();
        self.with_db(|db| {
            db.execute(
                "DELETE FROM grants WHERE app_id = ?1 AND tool = ?2",
                params![app_id, name],
            )
            .map(drop)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn log(
        &self,
        client: &str,
        app_id: &str,
        tool: &McpToolDecl,
        digest: &str,
        approval: &str,
        outcome: &str,
        undo_token: Option<&str>,
        snapshot_id: Option<&str>,
    ) -> Option<i64> {
        self.with_db(|db| {
            db.execute(
                "INSERT INTO calls(at, client, app_id, tool, effect, args_sha256, approval, outcome,
                                   reversal, undo_token, snapshot_id)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    now(), client, app_id, tool.name, effect_str(tool.effect), digest, approval,
                    outcome, reversal_str(tool.reversible), undo_token, snapshot_id
                ],
            )?;
            Ok(db.last_insert_rowid())
        })
        .ok()
    }

    pub fn activity(&self, limit: u32) -> Result<Value, String> {
        let limit = limit.clamp(1, MAX_ACTIVITY);
        self.with_db(|db| {
            let mut st = db.prepare(
                "SELECT id, at, client, app_id, tool, effect, args_sha256, approval, outcome,
                        reversal, undo_token IS NOT NULL OR snapshot_id IS NOT NULL, undone_at
                 FROM calls ORDER BY id DESC LIMIT ?1",
            )?;
            let rows = st
                .query_map([limit], |r| {
                    let app: String = r.get(3)?;
                    let tool: String = r.get(4)?;
                    let undone: Option<i64> = r.get(11)?;
                    let undoable: bool = r.get(10)?;
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?, "at": r.get::<_, i64>(1)?,
                        "client": r.get::<_, String>(2)?, "app_id": app,
                        "tool": tool_name(&app, &tool), "effect": r.get::<_, String>(5)?,
                        "args_sha256": r.get::<_, String>(6)?, "approval": r.get::<_, String>(7)?,
                        "outcome": r.get::<_, String>(8)?, "reversal": r.get::<_, String>(9)?,
                        "can_undo": undoable && undone.is_none(), "undone_at": undone,
                    }))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json!(rows))
        })
    }

    async fn post(
        services: &Services,
        spoke: &Spoke,
        path: &str,
        body: &Value,
    ) -> Result<HttpResponse, String> {
        let bytes = serde_json::to_vec(body).map_err(|e| e.to_string())?;
        let req = HttpRequest {
            method: "POST".into(),
            target: path.into(),
            headers: vec![("content-type".into(), "application/json".into())],
            body_base64: STANDARD.encode(bytes),
        };
        services
            .http(spoke, req, TOOL_DEADLINE)
            .await
            .map_err(|e| e.to_string())
    }

    /// Run one tool call from an MCP client. Always returns an MCP `CallToolResult`;
    /// refusals are results with `isError`, so the client can tell the user why.
    pub async fn call(
        &self,
        catalog: &Catalog,
        services: &Services,
        granted: impl Fn(&Spoke) -> BTreeSet<Capability>,
        client: &str,
        name: &str,
        args: Value,
    ) -> Value {
        if name == format!("{HUB_PREFIX}{SEPARATOR}list_apps") {
            let apps: Vec<Value> = catalog
                .iter()
                .map(|s| {
                    let exposed = s.manifest.mcp.is_some()
                        && granted(s).contains(&Capability::McpExpose);
                    json!({
                        "app": s.manifest.display.name,
                        "app_id": s.manifest.app_id,
                        "tools": if exposed {
                            s.manifest.mcp.as_ref().map(|m| m.tools.iter()
                                .map(|t| tool_name(&s.manifest.app_id, &t.name)).collect::<Vec<_>>())
                        } else { None },
                    })
                })
                .collect();
            let structured = json!({ "apps": apps });
            return tool_result(&structured.to_string(), Some(structured), false);
        }
        let Some((spoke, tool)) = Self::resolve(catalog, name) else {
            return error_result(&format!("Unknown tool {name}."));
        };
        let app_id = spoke.manifest.app_id.as_str();
        if !granted(spoke).contains(&Capability::McpExpose) {
            return error_result("This app's tools are not enabled in ArcoreHub.");
        }
        let args = if args.is_null() { json!({}) } else { args };
        let arg_bytes = serde_json::to_vec(&args).unwrap_or_default();
        if !args.is_object() || arg_bytes.len() > MAX_ARGS_BYTES {
            return error_result("Tool arguments must be a JSON object of at most 1 MiB.");
        }
        let digest = format!("{:x}", Sha256::digest(&arg_bytes));
        let client = client
            .chars()
            .filter(|c| !c.is_control())
            .take(64)
            .collect::<String>();
        let client = if client.is_empty() {
            "unknown client".to_owned()
        } else {
            client
        };

        // Decide.
        let approval = if tool.effect == ToolEffect::Read {
            "read".to_owned()
        } else {
            let reversible = tool.reversible != Reversal::None;
            match self.stored_decision(app_id, &tool.name).as_deref() {
                Some("deny") => {
                    self.log(
                        &client,
                        app_id,
                        tool,
                        &digest,
                        "denied (remembered)",
                        "refused",
                        None,
                        None,
                    );
                    return error_result("The user has denied this tool in ArcoreHub.");
                }
                Some("allow") if reversible => "allowed (remembered)".to_owned(),
                _ => {
                    let view = json!({
                        "client": client,
                        "app": spoke.manifest.display.name,
                        "app_id": app_id,
                        "tool": tool_name(app_id, &tool.name),
                        "description": tool.description,
                        "reversal": reversal_str(tool.reversible),
                        "can_remember": reversible,
                        "args_sha256": digest,
                        "arguments": args,
                    });
                    match self.ask(view).await {
                        Decision::AllowOnce => "allowed once".to_owned(),
                        Decision::AllowAlways => {
                            if let Err(e) = self.remember(app_id, &tool.name, "allow") {
                                return error_result(&format!("Could not save the grant: {e}"));
                            }
                            "allowed (chose always)".to_owned()
                        }
                        d @ (Decision::Deny | Decision::DenyAlways) => {
                            if d == Decision::DenyAlways {
                                let _ = self.remember(app_id, &tool.name, "deny");
                            }
                            self.log(
                                &client, app_id, tool, &digest, "denied", "refused", None, None,
                            );
                            return error_result(
                                "The user declined this call in ArcoreHub, or did not answer within two minutes.",
                            );
                        }
                    }
                }
            }
        };

        // A snapshot before the call, for snapshot-reversible tools.
        let mut snapshot_id = None;
        if tool.effect == ToolEffect::Write && tool.reversible == Reversal::Snapshot {
            match Self::post(
                services,
                spoke,
                "/__arcore/snapshot",
                &json!({ "tool": tool.name }),
            )
            .await
            {
                Ok(r) if (200..300).contains(&r.status) => {
                    snapshot_id = serde_json::from_str::<Value>(&body_text(&r))
                        .ok()
                        .and_then(|v| v["snapshot_id"].as_str().map(str::to_owned));
                }
                _ => {}
            }
            if snapshot_id.is_none() {
                self.log(
                    &client,
                    app_id,
                    tool,
                    &digest,
                    &approval,
                    "refused: no snapshot",
                    None,
                    None,
                );
                return error_result(
                    "The app could not take a snapshot, so the change was not made.",
                );
            }
        }

        let resp = Self::post(
            services,
            spoke,
            &format!("/__arcore/mcp/{}", tool.name),
            &args,
        )
        .await;
        let (result, outcome, undo_token) = match resp {
            Ok(r) if (200..300).contains(&r.status) => {
                let text = body_text(&r);
                let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                let undo = parsed["undo_token"].as_str().map(str::to_owned);
                let shown = parsed
                    .get("text")
                    .and_then(Value::as_str)
                    .map_or_else(|| text.clone(), str::to_owned);
                let structured = parsed.get("structured").cloned();
                (
                    tool_result(&shown, structured, false),
                    "ok".to_owned(),
                    undo,
                )
            }
            Ok(r) => (
                error_result(&format!("The app answered {}: {}", r.status, body_text(&r))),
                format!("error {}", r.status),
                None,
            ),
            Err(e) => (error_result(&e), "unavailable".to_owned(), None),
        };
        if tool.effect == ToolEffect::Write
            && tool.reversible == Reversal::Undo
            && outcome == "ok"
            && undo_token.is_none()
        {
            // Logged, but flagged: the app broke its promise to return an undo token.
            self.log(
                &client,
                app_id,
                tool,
                &digest,
                &approval,
                "ok (no undo token returned)",
                None,
                None,
            );
            return result;
        }
        self.log(
            &client,
            app_id,
            tool,
            &digest,
            &approval,
            &outcome,
            undo_token.as_deref(),
            snapshot_id.as_deref(),
        );
        result
    }

    /// Reverse a logged write, once.
    pub async fn undo(
        &self,
        catalog: &Catalog,
        services: &Services,
        call_id: i64,
    ) -> Result<Value, String> {
        type Row = (String, String, Option<String>, Option<String>, Option<i64>);
        let row: Option<Row> = self.with_db(|db| {
            db.query_row(
                "SELECT app_id, tool, undo_token, snapshot_id, undone_at FROM calls WHERE id = ?1",
                [call_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
        })?;
        let (app_id, tool, token, snapshot, undone) = row.ok_or("no such call")?;
        if undone.is_some() {
            return Err("this call was already undone".into());
        }
        let spoke = catalog
            .get(&app_id)
            .ok_or("the app is no longer installed")?;
        let resp = match (token, snapshot) {
            (Some(token), _) => {
                Self::post(
                    services,
                    spoke,
                    &format!("/__arcore/mcp-undo/{tool}"),
                    &json!({ "token": token }),
                )
                .await?
            }
            (None, Some(id)) => {
                Self::post(
                    services,
                    spoke,
                    "/__arcore/restore",
                    &json!({ "snapshot_id": id }),
                )
                .await?
            }
            (None, None) => return Err("this call cannot be undone".into()),
        };
        if !(200..300).contains(&resp.status) {
            return Err(format!(
                "the app could not undo it ({}): {}",
                resp.status,
                body_text(&resp)
            ));
        }
        self.with_db(|db| {
            db.execute(
                "UPDATE calls SET undone_at = ?1 WHERE id = ?2",
                params![now(), call_id],
            )
            .map(drop)
        })?;
        Ok(json!({ "undone": call_id }))
    }
}
