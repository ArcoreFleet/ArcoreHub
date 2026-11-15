//! `arcore-hub-mcp`: ArcoreHub's MCP server for local clients (MCP-02).
//!
//! Register this program as a stdio MCP server in Claude Desktop, Claude Code or any
//! other MCP client. It speaks MCP (JSON-RPC 2.0, one message per line) on stdin and
//! stdout and forwards to the ArcoreHub runtime over its verified local pipe,
//! starting the runtime if needed. It opens no network port, and it can only list
//! and call tools: approvals, grants, the activity log and undo stay in the Hub.
//!
//! It must sit in the ArcoreHub install folder, because the runtime accepts peers
//! only from there. Diagnostics go to stderr.

#[cfg(windows)]
#[tokio::main]
async fn main() -> std::process::ExitCode {
    bridge::run().await
}

#[cfg(not(windows))]
fn main() {
    eprintln!("arcore-hub-mcp currently supports Windows only");
    std::process::exit(1);
}

#[cfg(windows)]
mod bridge {
    use arcore_hub_runtime::client::{RuntimeClient, connect_or_start};
    use arcore_windows_platform::PeerPolicy;
    use serde_json::{Value, json};
    use std::process::ExitCode;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::sync::{Mutex, mpsc};

    /// Protocol revisions this server speaks, newest first.
    const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
    /// Approval can take up to two minutes, then the tool itself runs.
    const CALL_DEADLINE: Duration = Duration::from_secs(290);
    const MAX_LINE: usize = 4 * 1024 * 1024;

    const INSTRUCTIONS: &str = "Tools from apps installed in ArcoreHub, named <app>__<tool>. \
Read tools run directly. Tools that change data ask the user for approval in the ArcoreHub portal; \
the call waits up to two minutes for the answer. Every call is logged in ArcoreHub, where reversible \
changes can be undone.";

    fn log(event: &str, detail: impl std::fmt::Display) {
        eprintln!("arcore-hub-mcp event={event} {detail}");
    }

    fn rpc_error(id: &Value, code: i64, message: &str) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
    }

    fn rpc_result(id: &Value, result: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "result": result })
    }

    async fn connect() -> Result<RuntimeClient, String> {
        let policy = PeerPolicy::siblings_of_current_exe().map_err(|e| e.to_string())?;
        connect_or_start(&policy, "arcore-hub-mcp")
            .await
            .map_err(|e| format!("ArcoreHub is not available: {e}"))
    }

    struct Shared {
        control: Mutex<Option<RuntimeClient>>,
        client_name: Mutex<String>,
    }

    impl Shared {
        /// One request on the shared connection, reconnecting once if it was lost.
        async fn request(&self, op: &str, payload: Value) -> Result<Value, String> {
            let mut guard = self.control.lock().await;
            for attempt in 0..2 {
                if guard.is_none() {
                    *guard = Some(connect().await?);
                }
                let Some(c) = guard.as_mut() else { continue };
                match c.request(op, payload.clone()).await {
                    Ok(v) => return Ok(v),
                    Err(e) if e.is_connection_lost() && attempt == 0 => *guard = None,
                    Err(e) => return Err(e.to_string()),
                }
            }
            Err("lost the connection to ArcoreHub".into())
        }
    }

    pub async fn run() -> ExitCode {
        let shared = Arc::new(Shared {
            control: Mutex::new(None),
            client_name: Mutex::new(String::new()),
        });
        let (tx, mut rx) = mpsc::channel::<Value>(64);
        let writer = tokio::spawn(async move {
            let mut out = tokio::io::stdout();
            while let Some(msg) = rx.recv().await {
                let mut line = msg.to_string();
                line.push('\n');
                if out.write_all(line.as_bytes()).await.is_err() || out.flush().await.is_err() {
                    break;
                }
            }
        });

        let mut lines = BufReader::new(tokio::io::stdin()).lines();
        loop {
            let line = match lines.next_line().await {
                Ok(Some(l)) => l,
                Ok(None) => break,
                Err(e) => {
                    log("stdin_error", format_args!("error={e}"));
                    break;
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            if line.len() > MAX_LINE {
                let _ = tx
                    .send(rpc_error(&Value::Null, -32600, "message too large"))
                    .await;
                continue;
            }
            let msg: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(_) => {
                    let _ = tx
                        .send(rpc_error(&Value::Null, -32700, "parse error"))
                        .await;
                    continue;
                }
            };
            if !msg.is_object() {
                let _ = tx
                    .send(rpc_error(&Value::Null, -32600, "batches are not supported"))
                    .await;
                continue;
            }
            let id = msg.get("id").cloned();
            let method = msg["method"].as_str().unwrap_or_default().to_owned();
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            let Some(id) = id else {
                // Notifications (initialized, cancelled, ...) need no answer.
                continue;
            };
            let shared = shared.clone();
            let tx = tx.clone();
            match method.as_str() {
                "initialize" => {
                    let requested = params["protocolVersion"].as_str().unwrap_or_default();
                    let version = PROTOCOL_VERSIONS
                        .iter()
                        .find(|v| **v == requested)
                        .copied()
                        .unwrap_or(PROTOCOL_VERSIONS[0]);
                    let name = params["clientInfo"]["name"]
                        .as_str()
                        .unwrap_or("unknown client");
                    *shared.client_name.lock().await = name.chars().take(64).collect();
                    log(
                        "initialize",
                        format_args!("client={name:?} protocol={version}"),
                    );
                    let _ = tx
                        .send(rpc_result(
                            &id,
                            json!({
                                "protocolVersion": version,
                                "capabilities": { "tools": { "listChanged": false } },
                                "serverInfo": {
                                    "name": "arcorehub",
                                    "title": "ArcoreHub",
                                    "version": env!("CARGO_PKG_VERSION"),
                                },
                                "instructions": INSTRUCTIONS,
                            }),
                        ))
                        .await;
                }
                "ping" => {
                    let _ = tx.send(rpc_result(&id, json!({}))).await;
                }
                "tools/list" => {
                    tokio::spawn(async move {
                        let reply = match shared.request("mcp.list", Value::Null).await {
                            Ok(v) => rpc_result(&id, v),
                            Err(e) => rpc_error(&id, -32603, &e),
                        };
                        let _ = tx.send(reply).await;
                    });
                }
                "tools/call" => {
                    // Its own connection: a call may wait minutes for the user's approval,
                    // and other requests must not queue behind it.
                    tokio::spawn(async move {
                        let Some(name) = params["name"].as_str().map(str::to_owned) else {
                            let _ = tx
                                .send(rpc_error(&id, -32602, "tools/call needs a name"))
                                .await;
                            return;
                        };
                        let client = shared.client_name.lock().await.clone();
                        let payload = json!({
                            "client": client,
                            "name": name,
                            "arguments": params.get("arguments").cloned().unwrap_or(json!({})),
                        });
                        let reply = match connect().await {
                            Ok(mut c) => match c
                                .request_with_deadline("mcp.call", payload, CALL_DEADLINE)
                                .await
                            {
                                Ok(v) => rpc_result(&id, v),
                                Err(e) => rpc_error(&id, -32603, &e.to_string()),
                            },
                            Err(e) => rpc_error(&id, -32603, &e),
                        };
                        let _ = tx.send(reply).await;
                    });
                }
                other => {
                    let _ = tx
                        .send(rpc_error(
                            &id,
                            -32601,
                            &format!("method {other} is not supported"),
                        ))
                        .await;
                }
            }
        }
        drop(tx);
        let _ = writer.await;
        ExitCode::SUCCESS
    }
}
