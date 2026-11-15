// No console window: the runtime starts this program in the background.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Development fixture: the native backend of the Sample Tasks spoke.
//!
//! An ordinary axum router, served through the ArcoreHub runtime by
//! `arcore_spoke_service::run`. Tasks persist as JSON in the service's private data
//! folder. `echo`, `slow` and `crash` exist for the integration tests.

#[cfg(windows)]
#[tokio::main]
async fn main() -> std::process::ExitCode {
    arcore_spoke_service::run(app::router).await
}

#[cfg(not(windows))]
fn main() {
    eprintln!("sample-api-service runs only under the ArcoreHub runtime on Windows");
    std::process::exit(1);
}

#[cfg(windows)]
mod app {
    use arcore_spoke_service::MAX_HTTP_BODY_BYTES;
    use arcore_spoke_service::ServiceInit;
    use axum::body::Bytes;
    use axum::extract::DefaultBodyLimit;
    use axum::extract::{Path, Query, State};
    use axum::http::{HeaderMap, StatusCode, header};
    use axum::response::IntoResponse;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use serde::{Deserialize, Serialize};
    use serde_json::{Value, json};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::Mutex;

    #[derive(Clone, Serialize, Deserialize)]
    struct Task {
        id: u64,
        title: String,
        done: bool,
    }

    #[derive(Default, Serialize, Deserialize)]
    struct Saved {
        next_id: u64,
        tasks: Vec<Task>,
    }

    struct Inner {
        init: ServiceInit,
        file: PathBuf,
        saved: Mutex<Saved>,
    }

    type App = State<Arc<Inner>>;

    pub async fn router(init: ServiceInit) -> Result<Router, String> {
        let file = init.data_dir.join("tasks.json");
        let saved = match tokio::fs::read(&file).await {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string())?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Saved::default(),
            Err(e) => return Err(e.to_string()),
        };
        let inner = Arc::new(Inner {
            init,
            file,
            saved: Mutex::new(saved),
        });
        Ok(Router::new()
            .route("/api/info/", get(info))
            .route("/api/tasks/", get(list).post(create))
            .route(
                "/api/tasks/{id}/",
                axum::routing::patch(update).delete(remove),
            )
            .route("/api/echo/", post(echo))
            .route("/api/slow/", get(slow))
            .route("/api/crash/", post(crash))
            // MCP tools: reachable only from the runtime (`/__arcore/` is never a
            // window route), declared in manifest.json.
            .route("/__arcore/mcp/list_tasks", post(tool_list_tasks))
            .route("/__arcore/mcp/add_task", post(tool_add_task))
            .route("/__arcore/mcp-undo/add_task", post(undo_add_task))
            .route("/__arcore/mcp/mark_all_done", post(tool_mark_all_done))
            .route("/__arcore/mcp/clear_done", post(tool_clear_done))
            .route("/__arcore/snapshot", post(snapshot))
            .route("/__arcore/restore", post(restore))
            // axum's default body limit is 2 MiB; allow what the Hub carries.
            .layer(DefaultBodyLimit::max(MAX_HTTP_BODY_BYTES))
            .with_state(inner))
    }

    /// Write to a temporary file and rename, so a crash never leaves half a file.
    async fn persist(inner: &Inner, saved: &Saved) -> Result<(), StatusCode> {
        let bytes = serde_json::to_vec(saved).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let tmp = inner.file.with_extension("json.tmp");
        tokio::fs::write(&tmp, bytes)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        tokio::fs::rename(&tmp, &inner.file)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
    }

    // ---- MCP tools ---------------------------------------------------------------

    async fn tool_list_tasks(State(inner): App) -> Json<Value> {
        let tasks = inner.saved.lock().await.tasks.clone();
        let text = if tasks.is_empty() {
            "No tasks.".to_owned()
        } else {
            tasks
                .iter()
                .map(|t| format!("{} [{}] {}", t.id, if t.done { "x" } else { " " }, t.title))
                .collect::<Vec<_>>()
                .join(
                    "
",
                )
        };
        Json(json!({ "text": text, "structured": { "tasks": tasks } }))
    }

    async fn tool_add_task(
        State(inner): App,
        Json(new): Json<NewTask>,
    ) -> Result<Json<Value>, StatusCode> {
        let (_, Json(task)) = create(State(inner), Json(new)).await?;
        Ok(Json(json!({
            "text": format!("Added task {}: {}", task.id, task.title),
            "structured": task,
            "undo_token": format!("add:{}", task.id),
        })))
    }

    #[derive(Deserialize)]
    struct UndoArgs {
        token: String,
    }

    async fn undo_add_task(
        State(inner): App,
        Json(args): Json<UndoArgs>,
    ) -> Result<Json<Value>, StatusCode> {
        let id: u64 = args
            .token
            .strip_prefix("add:")
            .and_then(|i| i.parse().ok())
            .ok_or(StatusCode::BAD_REQUEST)?;
        remove(State(inner), Path(id)).await?;
        Ok(Json(json!({ "text": format!("Removed task {id}") })))
    }

    async fn tool_mark_all_done(State(inner): App) -> Result<Json<Value>, StatusCode> {
        let mut saved = inner.saved.lock().await;
        let mut n = 0;
        for t in saved.tasks.iter_mut().filter(|t| !t.done) {
            t.done = true;
            n += 1;
        }
        persist(&inner, &saved).await?;
        Ok(Json(json!({ "text": format!("Marked {n} task(s) done") })))
    }

    async fn tool_clear_done(State(inner): App) -> Result<Json<Value>, StatusCode> {
        let mut saved = inner.saved.lock().await;
        let before = saved.tasks.len();
        saved.tasks.retain(|t| !t.done);
        let n = before - saved.tasks.len();
        persist(&inner, &saved).await?;
        Ok(Json(
            json!({ "text": format!("Deleted {n} finished task(s)") }),
        ))
    }

    /// Snapshots for snapshot-reversible tools: a copy of the saved file.
    async fn snapshot(State(inner): App) -> Result<Json<Value>, StatusCode> {
        let saved = inner.saved.lock().await;
        let dir = inner.init.data_dir.join("snapshots");
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let id = format!(
            "{}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or_default(),
            saved.next_id
        );
        let bytes = serde_json::to_vec(&*saved).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        tokio::fs::write(dir.join(format!("{id}.json")), bytes)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        Ok(Json(json!({ "snapshot_id": id })))
    }

    #[derive(Deserialize)]
    struct RestoreArgs {
        snapshot_id: String,
    }

    async fn restore(
        State(inner): App,
        Json(args): Json<RestoreArgs>,
    ) -> Result<Json<Value>, StatusCode> {
        if !args
            .snapshot_id
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'-')
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        let file = inner
            .init
            .data_dir
            .join("snapshots")
            .join(format!("{}.json", args.snapshot_id));
        let bytes = tokio::fs::read(&file)
            .await
            .map_err(|_| StatusCode::NOT_FOUND)?;
        let restored: Saved =
            serde_json::from_slice(&bytes).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let mut saved = inner.saved.lock().await;
        *saved = restored;
        persist(&inner, &saved).await?;
        Ok(Json(json!({ "text": "Restored" })))
    }

    async fn info(State(inner): App) -> Json<Value> {
        Json(json!({
            "app_id": inner.init.app_id,
            "channel": inner.init.channel,
            "data_dir": inner.init.data_dir,
            "pid": std::process::id(),
        }))
    }

    async fn list(State(inner): App) -> Json<Vec<Task>> {
        Json(inner.saved.lock().await.tasks.clone())
    }

    #[derive(Deserialize)]
    struct NewTask {
        title: String,
    }

    async fn create(
        State(inner): App,
        Json(new): Json<NewTask>,
    ) -> Result<(StatusCode, Json<Task>), StatusCode> {
        let title = new.title.trim();
        if title.is_empty() || title.chars().count() > 200 {
            return Err(StatusCode::UNPROCESSABLE_ENTITY);
        }
        let mut saved = inner.saved.lock().await;
        saved.next_id += 1;
        let task = Task {
            id: saved.next_id,
            title: title.to_owned(),
            done: false,
        };
        saved.tasks.push(task.clone());
        persist(&inner, &saved).await?;
        Ok((StatusCode::CREATED, Json(task)))
    }

    #[derive(Deserialize)]
    struct Change {
        done: bool,
    }

    async fn update(
        State(inner): App,
        Path(id): Path<u64>,
        Json(change): Json<Change>,
    ) -> Result<Json<Task>, StatusCode> {
        let mut saved = inner.saved.lock().await;
        let task = saved
            .tasks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or(StatusCode::NOT_FOUND)?;
        task.done = change.done;
        let task = task.clone();
        persist(&inner, &saved).await?;
        Ok(Json(task))
    }

    async fn remove(State(inner): App, Path(id): Path<u64>) -> Result<StatusCode, StatusCode> {
        let mut saved = inner.saved.lock().await;
        let before = saved.tasks.len();
        saved.tasks.retain(|t| t.id != id);
        if saved.tasks.len() == before {
            return Err(StatusCode::NOT_FOUND);
        }
        persist(&inner, &saved).await?;
        Ok(StatusCode::NO_CONTENT)
    }

    /// Returns the body unchanged with its content type, plus what the service saw.
    async fn echo(headers: HeaderMap, body: Bytes) -> impl IntoResponse {
        let ct = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned();
        let saw_cookie = headers.contains_key(header::COOKIE).to_string();
        (
            [
                (header::CONTENT_TYPE, ct),
                (header::HeaderName::from_static("x-saw-cookie"), saw_cookie),
                // A service may not weaken the window's policy; the Hub drops these.
                (header::CONTENT_SECURITY_POLICY, "default-src *".to_owned()),
                (header::SET_COOKIE, "tracker=1".to_owned()),
            ],
            body,
        )
    }

    #[derive(Deserialize)]
    struct SlowArgs {
        ms: u64,
    }

    async fn slow(Query(args): Query<SlowArgs>) -> Json<Value> {
        tokio::time::sleep(Duration::from_millis(args.ms.min(10_000))).await;
        Json(json!({ "slept_ms": args.ms.min(10_000) }))
    }

    async fn crash() -> StatusCode {
        if cfg!(debug_assertions) {
            std::process::exit(3);
        }
        StatusCode::NOT_FOUND
    }
}
