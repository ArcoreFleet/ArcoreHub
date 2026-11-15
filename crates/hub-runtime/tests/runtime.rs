//! End-to-end checks against the real runtime binary over the real named pipe.
//!
//! Each test uses its own development instance (`ARCORE_DEV_INSTANCE`), so it has its
//! own pipe and data root and never touches a developer's running dev Hub.

#![cfg(windows)]

use arcore_hub_runtime::DEV_INSTANCE_ENV;
use arcore_ipc::handshake;
use arcore_protocol::ProtocolRange;
use arcore_windows_platform::{
    connect_client, local_app_data, process_image_path, runtime_pipe_name,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

struct Instance {
    name: &'static str,
}

struct Out {
    ok: bool,
    stdout: String,
    stderr: String,
}

impl Out {
    fn json(&self) -> Value {
        assert!(self.ok, "probe failed: {}", self.stderr);
        serde_json::from_str(self.stdout.trim()).expect("json")
    }
}

impl Instance {
    fn new(name: &'static str) -> Self {
        let inst = Self { name };
        inst.kill_runtime();
        let _ = std::fs::remove_dir_all(inst.data_root());
        inst
    }

    fn channel(&self) -> String {
        format!("dev{}", self.name)
    }

    fn data_root(&self) -> PathBuf {
        local_app_data()
            .expect("local app data")
            .join("Arcore")
            .join(self.channel())
    }

    fn probe(&self, args: &[&str]) -> Out {
        self.probe_with(args, &[])
    }

    fn probe_with(&self, args: &[&str], envs: &[(&str, &str)]) -> Out {
        let out = Command::new(env!("CARGO_BIN_EXE_arcore-runtime-probe"))
            .env(DEV_INSTANCE_ENV, self.name)
            .env("ARCORE_MCP_NO_HUB_LAUNCH", "1")
            .envs(envs.iter().copied())
            .args(args)
            .output()
            .expect("run probe");
        Out {
            ok: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    fn status(&self) -> Value {
        self.probe(&["--start", "runtime.status"]).json()
    }

    fn delegate(&self, app: &str, op: &str, args: Value) -> Out {
        let payload = json!({ "app_id": app, "op": op, "args": args }).to_string();
        self.probe(&["--start", "spoke.delegate", &payload])
    }

    fn kill_runtime(&self) {
        let out = self.probe(&["runtime.status"]);
        if !out.ok {
            return;
        }
        let pid = out.json()["pid"].as_u64().expect("pid").to_string();
        let _ = Command::new("taskkill").args(["/F", "/PID", &pid]).output();
        let start = Instant::now();
        while self.probe(&["runtime.status"]).ok && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        self.kill_runtime();
        let _ = std::fs::remove_dir_all(self.data_root());
    }
}

const NOTES: &str = "com.arcore.sample-notes";
const JOBS: &str = "com.arcore.sample-jobs";
const API: &str = "com.arcore.sample-api";

#[tokio::test]
async fn runtime_lifecycle_and_peer_rules() {
    let inst = Instance::new("life");

    // GATE-01: first connection starts the runtime with no separate user action.
    let first = inst.status();
    let pid = first["pid"].as_u64().expect("pid");
    assert_eq!(first["channel"], inst.channel());
    assert_eq!(first["protocol"], 1);

    // A second launch reconnects to the same runtime instead of starting another.
    assert_eq!(inst.status()["pid"].as_u64(), Some(pid));

    // Starting the runtime binary directly while one is running exits promptly
    // without taking ownership (HUB-02).
    let started = Instant::now();
    let second = Command::new(env!("CARGO_BIN_EXE_arcore-hub-runtime"))
        .env(DEV_INSTANCE_ENV, inst.name)
        .output()
        .expect("run second runtime");
    assert!(second.status.success());
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(String::from_utf8_lossy(&second.stderr).contains("already_running"));
    assert_eq!(inst.status()["pid"].as_u64(), Some(pid));

    // Spokes are listed from validated manifests; unknown operations are refused.
    let spokes = inst.probe(&["spokes.list"]).json();
    let ids: Vec<&str> = spokes
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|s| s["app_id"].as_str())
        .collect();
    assert_eq!(ids, vec![API, JOBS, NOTES]);
    let nope = inst.probe(&["runtime.nope"]);
    assert!(
        !nope.ok && nope.stderr.contains("unknown operation"),
        "{}",
        nope.stderr
    );

    // This test executable lives outside the install directory, so the runtime must
    // refuse it before any handshake (peer image verification).
    let name = runtime_pipe_name(&inst.channel()).expect("name");
    let mut pipe = connect_client(&name, Duration::from_secs(2))
        .await
        .expect("pipe open");
    let res = handshake::client(&mut pipe, ProtocolRange::CURRENT, "untrusted-test").await;
    assert!(
        res.is_err(),
        "untrusted peer completed a handshake: {res:?}"
    );
}

/// GATE-02: spoofing, cross-spoke access, undeclared capabilities and filesystem
/// escapes are all refused by the runtime itself.
#[test]
fn spoke_isolation_is_enforced_by_the_runtime() {
    let inst = Instance::new("iso");

    let ok = inst.delegate(
        NOTES,
        "storage.execute",
        json!({"sql": "CREATE TABLE t(v)"}),
    );
    assert!(ok.ok, "{}", ok.stderr);

    // An app without storage capabilities is refused even though storage exists.
    let denied = inst.delegate(JOBS, "storage.query", json!({"sql": "SELECT 1"}));
    assert!(
        !denied.ok && denied.stderr.contains("requires capability storage.read"),
        "{}",
        denied.stderr
    );

    // Spokes cannot reach runtime control operations through delegation.
    let ctl = inst.delegate(NOTES, "runtime.status", json!({}));
    assert!(
        !ctl.ok && ctl.stderr.contains("spokes may not call"),
        "{}",
        ctl.stderr
    );

    // Unknown apps and extra identity fields are refused.
    let unknown = inst.delegate(
        "com.example.other",
        "storage.query",
        json!({"sql": "SELECT 1"}),
    );
    assert!(
        !unknown.ok && unknown.stderr.contains("not installed"),
        "{}",
        unknown.stderr
    );
    let spoof = json!({"app_id": NOTES, "op": "storage.query", "args": {"sql": "SELECT 1"}, "caller": JOBS});
    let spoofed = inst.probe(&["--start", "spoke.delegate", &spoof.to_string()]);
    assert!(
        !spoofed.ok && spoofed.stderr.contains("unknown field"),
        "{}",
        spoofed.stderr
    );

    // Assets: a package can serve its own files only.
    let asset = |path: &str| {
        let p = json!({"app_id": NOTES, "path": path}).to_string();
        inst.probe(&["--start", "spoke.asset", &p])
    };
    assert!(
        asset("/index.html").json()["mime"]
            .as_str()
            .is_some_and(|m| m.starts_with("text/html"))
    );
    for escape in [
        "/../sample-jobs/index.html",
        "/..\\sample-jobs\\app.js",
        "/.git/config",
    ] {
        let r = asset(escape);
        assert!(
            !r.ok && r.stderr.contains("invalid asset path"),
            "{escape}: {}",
            r.stderr
        );
    }
    assert!(!asset("/manifest.json").ok);
}

/// New app data defaults to standard storage and survives runtime restart.
/// Encrypted conversions/recovery are covered in storage and Hub end-to-end tests.
#[test]
fn standard_storage_persists_across_runtime_restart() {
    let inst = Instance::new("persist");
    let marker = "gate03 plaintext marker";

    for sql in [
        json!({"sql": "CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT)"}),
        json!({"sql": "INSERT INTO notes(body) VALUES (?1)", "params": [marker]}),
    ] {
        let r = inst.delegate(NOTES, "storage.execute", sql);
        assert!(r.ok, "{}", r.stderr);
    }
    let first_pid = inst.status()["pid"].as_u64();

    inst.kill_runtime();
    let second_pid = inst.status()["pid"].as_u64();
    assert_ne!(first_pid, second_pid, "runtime was not restarted");

    let rows = inst
        .delegate(
            NOTES,
            "storage.query",
            json!({"sql": "SELECT body FROM notes"}),
        )
        .json();
    assert_eq!(rows["rows"], json!([[marker]]));

    inst.kill_runtime();
    let db_dir = inst
        .data_root()
        .join(r"authorities\dev-local\accounts\local\apps")
        .join(NOTES)
        .join("database");
    let generation = std::fs::read_dir(db_dir.join("generations"))
        .expect("generations")
        .next()
        .expect("one generation")
        .expect("directory")
        .path();
    let on_disk = std::fs::read(generation.join("data.db")).expect("database");
    assert!(
        on_disk.starts_with(b"SQLite format 3"),
        "new app database should be standard storage"
    );
    assert!(!generation.join("key.sealed").exists());
    let denied = inst.probe(&[
        "--start",
        "protection.begin",
        &json!({"app_id":NOTES}).to_string(),
    ]);
    assert!(
        !denied.ok && denied.stderr.contains("only the Hub"),
        "diagnostics must not obtain recovery keys"
    );

    // The other spoke has no database at all.
    assert!(
        !inst
            .data_root()
            .join(r"authorities\dev-local\accounts\local\apps")
            .join(JOBS)
            .exists()
    );
}

// ---------------------------------------------------------------------------
// M3: durable jobs (GATE-04, GATE-05, GATE-06)
// ---------------------------------------------------------------------------

fn job_call(inst: &Instance, op: &str, args: Value) -> Out {
    inst.delegate(JOBS, op, args)
}

fn submit(inst: &Instance, params: Value) -> Value {
    job_call(
        inst,
        "jobs.submit",
        json!({"job_type": "count-to", "params": params}),
    )
    .json()
}

fn job(inst: &Instance, id: &str) -> Value {
    job_call(inst, "jobs.get", json!({"id": id})).json()
}

fn wait_job(inst: &Instance, id: &str, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
    let start = Instant::now();
    loop {
        let j = job(inst, id);
        if pred(&j) {
            return j;
        }
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "timed out waiting for {what}: {j}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn temp_dir(inst: &Instance, id: &str) -> PathBuf {
    inst.data_root()
        .join(r"authorities\dev-local\accounts\local\runtime\job-temp")
        .join(id)
}

/// GATE-04: with no client connected (Hub window closed), an active job keeps the
/// runtime alive past the idle timeout, and a new client reconnects to it.
#[test]
fn running_job_survives_hub_disconnect_and_idle_timeout() {
    let inst = Instance::new("bg");
    let j = submit(&inst, json!({"to": 300, "step_ms": 100}));
    let id = j["id"].as_str().expect("id").to_owned();
    let first = wait_job(&inst, &id, "running", |j| {
        j["state"] == "running" && j["progress"].as_f64() > Some(0.0)
    });
    let pid = inst.status()["pid"].as_u64();

    // Every probe has disconnected; wait past IDLE_EXIT (15 s).
    std::thread::sleep(Duration::from_secs(17));
    let status = inst.probe(&["runtime.status"]);
    assert!(
        status.ok,
        "runtime exited while a job was running: {}",
        status.stderr
    );
    assert_eq!(status.json()["pid"].as_u64(), pid);
    let later = job(&inst, &id);
    assert_eq!(later["state"], "running");
    assert!(
        later["progress"].as_f64() > first["progress"].as_f64(),
        "job made no progress while disconnected"
    );
    assert_eq!(
        job_call(&inst, "jobs.cancel", json!({"id": id})).json()["id"],
        id.as_str()
    );
}

/// GATE-05: kill the runtime mid-job; the next start reconciles the interrupted job
/// and resumes it from its checkpoint instead of starting over.
#[test]
fn crashed_runtime_resumes_job_from_checkpoint() {
    let inst = Instance::new("crash");
    let id = submit(&inst, json!({"to": 60, "step_ms": 50}))["id"]
        .as_str()
        .expect("id")
        .to_owned();
    wait_job(&inst, &id, "progress", |j| {
        j["progress"].as_f64() >= Some(0.25)
    });
    let old_pid = inst.status()["pid"].as_u64();

    inst.kill_runtime();
    assert_ne!(inst.status()["pid"].as_u64(), old_pid);

    let done = wait_job(&inst, &id, "success", |j| j["state"] == "succeeded");
    assert_eq!(done["attempt"], 2, "{done}");
    let resumed_from = done["result"]["resumed_from"]
        .as_u64()
        .expect("resumed_from");
    assert!(
        resumed_from >= 15,
        "restarted from {resumed_from} instead of the checkpoint"
    );
    assert_eq!(done["result"]["counted"], 60);
    assert!(!temp_dir(&inst, &id).exists(), "temp files left behind");
}

/// GATE-06: cancellation, duplicate submission, failure, scoping, undeclared types, and
/// explicit Exit while work is active.
#[test]
fn job_cancellation_failure_duplicates_and_exit() {
    let inst = Instance::new("ops");

    // Duplicate submission returns the same job; reusing the key differently conflicts.
    let args = json!({"job_type": "count-to", "params": {"to": 500, "step_ms": 50}, "idempotency_key": "nightly"});
    let a = job_call(&inst, "jobs.submit", args.clone()).json();
    let b = job_call(&inst, "jobs.submit", args).json();
    assert_eq!(a["id"], b["id"]);
    let conflict = job_call(
        &inst,
        "jobs.submit",
        json!({"job_type": "count-to", "params": {"to": 5}, "idempotency_key": "nightly"}),
    );
    assert!(
        !conflict.ok && conflict.stderr.contains("idempotency key"),
        "{}",
        conflict.stderr
    );

    // Cancel a running job: accurate terminal state and owned temp files removed.
    let id = a["id"].as_str().expect("id").to_owned();
    wait_job(&inst, &id, "running", |j| j["state"] == "running");
    wait_job(&inst, &id, "temp file", |_| {
        temp_dir(&inst, &id).join("progress.txt").exists()
    });
    job_call(&inst, "jobs.cancel", json!({"id": id}));
    let c = wait_job(&inst, &id, "cancelled", |j| j["state"] == "cancelled");
    assert!(c["progress"].as_f64() < Some(1.0));
    assert!(
        !temp_dir(&inst, &id).exists(),
        "cancelled job left temp files"
    );

    // Worker failure becomes a failed job with the reason.
    let f = submit(&inst, json!({"to": 5, "step_ms": 20, "fail_at": 3}));
    let failed = wait_job(&inst, f["id"].as_str().expect("id"), "failed", |j| {
        j["state"] == "failed"
    });
    assert_eq!(failed["error"], "asked to fail at 3");

    // Undeclared job types and apps without job capabilities are refused.
    let undeclared = job_call(
        &inst,
        "jobs.submit",
        json!({"job_type": "rm-rf", "params": {}}),
    );
    assert!(
        !undeclared.ok && undeclared.stderr.contains("unknown job type"),
        "{}",
        undeclared.stderr
    );
    let notes = inst.delegate(NOTES, "jobs.list", json!({}));
    assert!(
        !notes.ok && notes.stderr.contains("requires capability jobs.observe"),
        "{}",
        notes.stderr
    );

    // Explicit Exit with "checkpoint" stops the runtime and the job resumes next start.
    let long = submit(&inst, json!({"to": 1000, "step_ms": 20}))["id"]
        .as_str()
        .expect("id")
        .to_owned();
    wait_job(&inst, &long, "progress", |j| {
        j["progress"].as_f64() > Some(0.02)
    });
    let pid = inst.status()["pid"].as_u64();
    let exit = inst.probe(&["runtime.shutdown", r#"{"mode":"checkpoint"}"#]);
    assert!(exit.ok, "{}", exit.stderr);
    let start = Instant::now();
    while inst.probe(&["runtime.status"]).ok && start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(!inst.probe(&["runtime.status"]).ok, "runtime did not exit");
    assert_ne!(inst.status()["pid"].as_u64(), pid);
    let resumed = wait_job(&inst, &long, "resumed", |j| {
        j["state"] == "running" && j["attempt"] == 2
    });
    assert!(resumed["progress"].as_f64() > Some(0.0));

    // Explicit Exit with "cancel" cancels it.
    let exit = inst.probe(&["runtime.shutdown", r#"{"mode":"cancel"}"#]);
    assert!(exit.ok, "{}", exit.stderr);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(job(&inst, &long)["state"], "cancelled");
}

/// Response of a `spoke.http` call, decoded.
struct Http {
    status: u64,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Http {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("json body")
    }
}

fn http_raw(inst: &Instance, app: &str, method: &str, target: &str, ct: &str, body: &[u8]) -> Out {
    let payload = json!({
        "app_id": app,
        "request": {
            "method": method,
            "target": target,
            "headers": [["content-type", ct], ["cookie", "session=secret"], ["x-test", "1"]],
            "body_base64": STANDARD.encode(body),
        }
    });
    // Large bodies exceed the command-line limit, so pass the payload as a file.
    let file = std::env::temp_dir().join(format!(
        "arcore-http-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::write(&file, payload.to_string()).expect("payload file");
    let out = inst.probe(&[
        "--start",
        "--deadline-ms=30000",
        "spoke.http",
        &format!("@{}", file.display()),
    ]);
    let _ = std::fs::remove_file(&file);
    out
}

fn http(inst: &Instance, method: &str, target: &str, body: Value) -> Http {
    let raw = if body.is_null() {
        vec![]
    } else {
        body.to_string().into_bytes()
    };
    decode(http_raw(
        inst,
        API,
        method,
        target,
        "application/json",
        &raw,
    ))
}

fn decode(out: Out) -> Http {
    let v = out.json();
    Http {
        status: v["status"].as_u64().expect("status"),
        headers: serde_json::from_value(v["headers"].clone()).expect("headers"),
        body: STANDARD
            .decode(v["body_base64"].as_str().unwrap_or_default())
            .expect("body"),
    }
}

fn service_alive(pid: u64) -> bool {
    process_image_path(u32::try_from(pid).expect("pid"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()))
        .is_some_and(|n| n == "sample-api-service.exe")
}

fn wait_until(what: &str, pred: impl Fn() -> bool) {
    let start = Instant::now();
    while !pred() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Spoke native services: started on first use, reached only through declared routes,
/// stripped of cookies and security-header overrides, concurrent, restarted after a
/// crash with data intact, killed with the runtime, and refused when crash-looping.
#[test]
fn spoke_service_requests_restarts_and_lifetime() {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_arcore-runtime-probe"))
        .with_file_name("sample-api-service.exe");
    assert!(
        exe.is_file(),
        "{exe:?} is missing; run `cargo build -p sample-api-service` first"
    );
    let inst = Instance::new("svc");

    // First request starts the service with its private data folder.
    let info = http(&inst, "GET", "/api/info/", Value::Null);
    assert_eq!(info.status, 200);
    let info = info.json();
    assert_eq!(info["app_id"], API);
    assert_eq!(info["channel"], inst.channel());
    let data_dir = PathBuf::from(info["data_dir"].as_str().expect("data_dir"));
    assert!(data_dir.starts_with(inst.data_root()), "{data_dir:?}");
    assert!(
        data_dir.ends_with(r"apps\com.arcore.sample-api\service"),
        "{data_dir:?}"
    );
    let pid1 = info["pid"].as_u64().expect("pid");
    assert!(service_alive(pid1));
    let status = inst.status();
    assert_eq!(status["services"], json!([{ "app_id": API, "pid": pid1 }]));

    // Ordinary REST round trip; the same process answers the next request.
    let created = http(&inst, "POST", "/api/tasks/", json!({ "title": "first" }));
    assert_eq!(created.status, 201);
    let listed = http(&inst, "GET", "/api/tasks/", Value::Null).json();
    assert_eq!(listed[0]["title"], "first");
    assert_eq!(
        http(&inst, "GET", "/api/info/", Value::Null).json()["pid"].as_u64(),
        Some(pid1)
    );

    // A 3 MiB binary body survives both directions byte for byte. Cookies never reach
    // the service, and the service cannot set cookies or replace the window's CSP.
    let big: Vec<u8> = (0..3 * 1024 * 1024u32)
        .map(|i| (i.wrapping_mul(31) % 251) as u8)
        .collect();
    let echo = decode(http_raw(
        &inst,
        API,
        "POST",
        "/api/echo/",
        "application/x-test",
        &big,
    ));
    assert_eq!(echo.status, 200);
    assert!(echo.body == big, "echoed body differs");
    assert_eq!(echo.header("content-type"), Some("application/x-test"));
    assert_eq!(echo.header("x-saw-cookie"), Some("false"));
    assert_eq!(echo.header("set-cookie"), None);
    assert_eq!(echo.header("content-security-policy"), None);

    // Requests overlap: two 1.5 s requests from separate broker connections finish
    // together rather than one after the other.
    let started = Instant::now();
    std::thread::scope(|s| {
        let a = s.spawn(|| http(&inst, "GET", "/api/slow/?ms=1500", Value::Null));
        let b = s.spawn(|| http(&inst, "GET", "/api/slow/?ms=1500", Value::Null));
        assert_eq!(a.join().expect("a").status, 200);
        assert_eq!(b.join().expect("b").status, 200);
    });
    assert!(
        started.elapsed() < Duration::from_millis(2800),
        "slow requests were serialized: {:?}",
        started.elapsed()
    );

    // Only declared routes reach the service; traversal and other apps are refused.
    let page = http_raw(&inst, API, "GET", "/index.html", "text/plain", b"");
    assert!(
        !page.ok && page.stderr.contains("not one of the app's service routes"),
        "{}",
        page.stderr
    );
    let up = http_raw(
        &inst,
        API,
        "GET",
        "/api/../manifest.json",
        "text/plain",
        b"",
    );
    assert!(
        !up.ok && up.stderr.contains("dot segments"),
        "{}",
        up.stderr
    );
    let none = http_raw(&inst, NOTES, "GET", "/api/info/", "text/plain", b"");
    assert!(
        !none.ok && none.stderr.contains("app has no service"),
        "{}",
        none.stderr
    );
    let spoof = json!({"app_id": API, "caller": NOTES, "request": {"method": "GET", "target": "/api/info/"}});
    let spoofed = inst.probe(&["--start", "spoke.http", &spoof.to_string()]);
    assert!(
        !spoofed.ok && spoofed.stderr.contains("unknown field"),
        "{}",
        spoofed.stderr
    );

    // A crash fails the in-flight request; the next request restarts the service and
    // its data is still there.
    let crashed = http_raw(&inst, API, "POST", "/api/crash/", "text/plain", b"");
    assert!(
        !crashed.ok && crashed.stderr.contains("stopped"),
        "{}",
        crashed.stderr
    );
    let info2 = http(&inst, "GET", "/api/info/", Value::Null).json();
    let pid2 = info2["pid"].as_u64().expect("pid");
    assert_ne!(pid2, pid1);
    assert_eq!(
        http(&inst, "GET", "/api/tasks/", Value::Null).json()[0]["title"],
        "first"
    );

    // Killing the runtime outright (no clean shutdown) still stops the service: it is
    // in the runtime's kill-on-close job.
    inst.kill_runtime();
    wait_until("service to exit with the runtime", || !service_alive(pid2));

    // A service that keeps crashing is not restarted endlessly.
    for _ in 0..3 {
        assert_eq!(http(&inst, "GET", "/api/info/", Value::Null).status, 200);
        let c = http_raw(&inst, API, "POST", "/api/crash/", "text/plain", b"");
        assert!(!c.ok);
    }
    let refused = http_raw(&inst, API, "GET", "/api/info/", "text/plain", b"");
    assert!(
        !refused.ok && refused.stderr.contains("keeps stopping"),
        "{}",
        refused.stderr
    );
}

/// A minimal MCP client driving `arcore-hub-mcp.exe` over stdio.
struct McpClient {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    lines: std::sync::mpsc::Receiver<String>,
    next: u64,
}

impl McpClient {
    fn start(inst: &Instance) -> Self {
        use std::io::BufRead;
        let mut child = Command::new(env!("CARGO_BIN_EXE_arcore-hub-mcp"))
            .env(DEV_INSTANCE_ENV, inst.name)
            .env("ARCORE_MCP_NO_HUB_LAUNCH", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start MCP bridge");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout)
                .lines()
                .map_while(Result::ok)
            {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin,
            lines,
            next: 1,
        }
    }

    fn send(&mut self, method: &str, params: Value) -> u64 {
        use std::io::Write;
        let id = self.next;
        self.next += 1;
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        writeln!(self.stdin, "{msg}").expect("write");
        self.stdin.flush().expect("flush");
        id
    }

    fn notify(&mut self, method: &str) {
        use std::io::Write;
        writeln!(
            self.stdin,
            "{}",
            json!({ "jsonrpc": "2.0", "method": method })
        )
        .expect("write");
    }

    /// Wait for the response with this id.
    fn reply(&mut self, id: u64, within: Duration) -> Value {
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self
                .lines
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("no reply to {id}"));
            let v: Value = serde_json::from_str(&line).expect("json-rpc");
            if v["id"] == id {
                return v;
            }
        }
    }

    fn call(&mut self, name: &str, args: Value) -> u64 {
        self.send("tools/call", json!({ "name": name, "arguments": args }))
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

/// More clients than pipe instances must make the extra ones wait, not end the runtime.
/// Before this was handled, creating the next listener past the cap failed with
/// ERROR_PIPE_BUSY and the accept loop exited, taking every service with it.
#[test]
fn connection_limit_makes_clients_wait_instead_of_crashing_the_runtime() {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_arcore-runtime-probe"))
        .with_file_name("sample-api-service.exe");
    assert!(
        exe.is_file(),
        "build the fixture service first: cargo build -p sample-api-service"
    );
    let inst = Instance::new("limit");
    // Three connected clients at a time; the setting is read when the runtime starts.
    let started = inst
        .probe_with(
            &["--start", "runtime.status"],
            &[("ARCORE_MAX_CONNECTIONS", "3")],
        )
        .json();
    let pid = started["pid"].as_u64().expect("pid");
    assert_eq!(
        http(&inst, "GET", "/api/info/", Value::Null).status,
        200,
        "warm the service"
    );

    // Six requests of one second each cannot all hold a connection at once, so they
    // complete in two waves; every one of them must still succeed.
    let begun = Instant::now();
    let statuses: Vec<u64> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..6)
            .map(|_| scope.spawn(|| http(&inst, "GET", "/api/slow/?ms=1000", Value::Null).status))
            .collect();
        workers
            .into_iter()
            .map(|w| w.join().expect("worker"))
            .collect()
    });
    let took = begun.elapsed();
    assert_eq!(
        statuses,
        vec![200; 6],
        "every waiting client is eventually served"
    );
    assert!(
        took >= Duration::from_millis(1800),
        "the limit was not applied (all six ran at once): {took:?}"
    );
    assert_eq!(
        inst.status()["pid"].as_u64(),
        Some(pid),
        "the runtime survived hitting its connection limit"
    );
}

/// `storage.usage` measures what the real runtime wrote: a Hub-managed database, a
/// native service's files, and the disk, and the parts add up.
#[test]
fn storage_usage_splits_database_files_and_disk() {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_arcore-runtime-probe"))
        .with_file_name("sample-api-service.exe");
    assert!(
        exe.is_file(),
        "build the fixture service first: cargo build -p sample-api-service"
    );
    let inst = Instance::new("usage");
    let blob = "x".repeat(20_000);
    for sql in [
        json!({"sql": "CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT)"}),
        json!({"sql": "INSERT INTO notes(body) VALUES (?1)", "params": [blob]}),
    ] {
        let r = inst.delegate(NOTES, "storage.execute", sql);
        assert!(r.ok, "{}", r.stderr);
    }
    // The sample service keeps its tasks in a JSON file in its own folder.
    assert_eq!(
        http(&inst, "POST", "/api/tasks/", json!({ "title": "measured" })).status,
        201
    );

    let usage = inst
        .probe(&["--start", "storage.usage", r#"{"fresh":true}"#])
        .json();
    let app = |id: &str| {
        usage["apps"]
            .as_array()
            .expect("apps")
            .iter()
            .find(|a| a["app_id"] == id)
            .unwrap_or_else(|| panic!("{id} missing: {usage}"))
            .clone()
    };
    let n = |v: &Value, k: &str| v[k].as_u64().unwrap_or_else(|| panic!("{k} in {v}"));

    let notes = app(NOTES);
    assert!(n(&notes, "database") >= 20_000, "{notes}");
    assert_eq!(n(&notes, "previous_copies"), 0);
    assert_eq!(notes["installed"], true);
    assert_eq!(notes["name"], "Sample Notes");

    let api = app(API);
    assert!(n(&api, "files") > 0, "tasks.json is a file: {api}");
    assert_eq!(
        n(&api, "database"),
        0,
        "a JSON file is not a database: {api}"
    );
    for a in usage["apps"].as_array().expect("apps") {
        assert_eq!(
            n(a, "total"),
            n(a, "database") + n(a, "previous_copies") + n(a, "files") + n(a, "cache"),
            "{a}"
        );
    }
    let totals = &usage["totals"];
    assert_eq!(
        n(totals, "total"),
        usage["apps"]
            .as_array()
            .expect("apps")
            .iter()
            .map(|a| n(a, "total"))
            .sum::<u64>()
    );
    let disk = &usage["disk"];
    assert!(
        n(disk, "total") > 0 && n(disk, "available") <= n(disk, "total"),
        "{disk}"
    );

    // A repeat within the cache window gives the same answer; fresh re-measures.
    assert_eq!(
        inst.probe(&["storage.usage"]).json()["totals"],
        usage["totals"]
    );
    let r = inst.delegate(
        NOTES,
        "storage.execute",
        json!({"sql": "INSERT INTO notes(body) VALUES (?1)", "params": ["y".repeat(20_000)]}),
    );
    assert!(r.ok, "{}", r.stderr);
    let after = inst.probe(&["storage.usage", r#"{"fresh":true}"#]).json();
    assert!(
        n(&after["totals"], "database") > n(totals, "database"),
        "a fresh report sees the new rows"
    );
    // Only the Hub may ask; the payload is validated.
    assert!(!inst.probe(&["storage.usage", r#"{"nope":1}"#]).ok);
}

fn result_text(reply: &Value) -> String {
    reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// Wait for exactly one pending approval and return it.
fn pending_one(inst: &Instance) -> Value {
    let start = Instant::now();
    loop {
        let p = inst.probe(&["mcp.pending"]).json();
        if let Some(first) = p.as_array().and_then(|a| a.first()) {
            return first.clone();
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "no approval request appeared"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn decide(inst: &Instance, id: &Value, decision: &str) -> Out {
    inst.probe(&[
        "mcp.decide",
        &json!({ "id": id, "decision": decision }).to_string(),
    ])
}

/// MCP-01..06 and GATE-16: an MCP client lists and calls app tools through the Hub;
/// reads run, writes wait for approval, remembered grants apply only to reversible
/// tools, every call is logged without argument values, and changes can be undone.
#[test]
fn mcp_bridge_lists_calls_approves_logs_and_undoes() {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_arcore-runtime-probe"))
        .with_file_name("sample-api-service.exe");
    assert!(
        exe.is_file(),
        "{exe:?} is missing; run `cargo build -p sample-api-service` first"
    );
    let inst = Instance::new("mcpb");
    let mut mcp = McpClient::start(&inst);
    let long = Duration::from_secs(30);

    let id = mcp.send(
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "test-agent", "version": "1" }
        }),
    );
    let init = mcp.reply(id, long);
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "arcorehub");
    mcp.notify("notifications/initialized");

    // Only apps granted mcp.expose appear, with read/destructive hints.
    let id = mcp.send("tools/list", json!({}));
    let tools = mcp.reply(id, long)["result"]["tools"].clone();
    let names: Vec<&str> = tools
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for want in [
        "hub__list_apps",
        "sample-api__list_tasks",
        "sample-api__add_task",
        "sample-api__mark_all_done",
        "sample-api__clear_done",
    ] {
        assert!(names.contains(&want), "{want} missing from {names:?}");
    }
    assert!(
        !names.iter().any(|n| n.starts_with("sample-notes")),
        "{names:?}"
    );
    let tool = |n: &str| {
        tools
            .as_array()
            .expect("tools")
            .iter()
            .find(|t| t["name"] == n)
            .expect("tool")
            .clone()
    };
    assert_eq!(
        tool("sample-api__list_tasks")["annotations"]["readOnlyHint"],
        true
    );
    assert_eq!(
        tool("sample-api__clear_done")["annotations"]["destructiveHint"],
        true
    );
    assert_eq!(
        tool("sample-api__add_task")["annotations"]["destructiveHint"],
        false
    );

    // A read runs without approval.
    let id = mcp.call("sample-api__list_tasks", json!({}));
    let r = mcp.reply(id, long);
    assert_eq!(r["result"]["isError"], false, "{r}");
    assert_eq!(result_text(&r), "No tasks.");

    // A reversible write waits for approval; "allow always" is remembered.
    let id = mcp.call("sample-api__add_task", json!({ "title": "from agent" }));
    let p = pending_one(&inst);
    assert_eq!(p["tool"], "sample-api__add_task");
    assert_eq!(p["client"], "test-agent");
    assert_eq!(p["can_remember"], true);
    assert_eq!(p["arguments"]["title"], "from agent");
    assert!(decide(&inst, &p["id"], "allow_always").ok);
    let r = mcp.reply(id, long);
    assert_eq!(result_text(&r), "Added task 1: from agent", "{r}");
    let id = mcp.call("sample-api__add_task", json!({ "title": "second" }));
    let r = mcp.reply(id, Duration::from_secs(10));
    assert_eq!(
        result_text(&r),
        "Added task 2: second",
        "remembered grant should not ask again: {r}"
    );

    // A snapshot-reversible write, allowed once.
    let id = mcp.call("sample-api__mark_all_done", json!({}));
    let p = pending_one(&inst);
    assert_eq!(p["reversal"], "snapshot");
    assert!(decide(&inst, &p["id"], "allow_once").ok);
    assert_eq!(result_text(&mcp.reply(id, long)), "Marked 2 task(s) done");

    // An unreversible write can never be remembered, and a refusal reaches the agent.
    let id = mcp.call("sample-api__clear_done", json!({}));
    let p = pending_one(&inst);
    assert_eq!(p["can_remember"], false);
    let refused = decide(&inst, &p["id"], "allow_always");
    assert!(
        !refused.ok && refused.stderr.contains("cannot be undone"),
        "{}",
        refused.stderr
    );
    assert!(decide(&inst, &p["id"], "deny").ok);
    let r = mcp.reply(id, long);
    assert_eq!(r["result"]["isError"], true);
    assert!(result_text(&r).contains("declined"), "{r}");

    // Every call is logged with a digest, never the argument values.
    let log = inst.probe(&["mcp.activity"]).json();
    let rows = log.as_array().expect("activity");
    assert_eq!(rows.len(), 5, "{log}");
    assert!(
        !log.to_string().contains("from agent"),
        "argument values leaked into the log"
    );
    assert!(
        rows.iter()
            .all(|r| r["args_sha256"].as_str().is_some_and(|d| d.len() == 64))
    );
    assert_eq!(rows[0]["tool"], "sample-api__clear_done");
    assert_eq!(rows[0]["outcome"], "refused");
    assert_eq!(rows[0]["can_undo"], false);

    // Undo by snapshot (mark all done) and by token (the first add), once each.
    let id_of = |tool: &str| {
        rows.iter()
            .rev()
            .find(|r| r["tool"] == tool)
            .expect("logged call")["id"]
            .clone()
    };
    let undo = |call: &Value| inst.probe(&["mcp.undo", &json!({ "call_id": call }).to_string()]);
    assert!(undo(&id_of("sample-api__mark_all_done")).ok);
    let first_add = id_of("sample-api__add_task");
    assert!(undo(&first_add).ok);
    let again = undo(&first_add);
    assert!(
        !again.ok && again.stderr.contains("already undone"),
        "{}",
        again.stderr
    );
    let id = mcp.call("sample-api__list_tasks", json!({}));
    let tasks = mcp.reply(id, long)["result"]["structuredContent"]["tasks"].clone();
    assert_eq!(
        tasks,
        json!([{ "id": 2, "title": "second", "done": false }]),
        "{tasks}"
    );

    // A remembered denial applies immediately; revoking it asks again.
    let id = mcp.call("sample-api__add_task", json!({ "title": "third" }));
    let r = mcp.reply(id, Duration::from_secs(10));
    assert_eq!(r["result"]["isError"], false, "still granted: {r}");
    let grants = inst.probe(&["mcp.grants"]).json();
    assert_eq!(grants[0]["decision"], "allow");
    assert!(
        inst.probe(&["mcp.revoke", r#"{"tool":"sample-api__add_task"}"#])
            .ok
    );
    let id = mcp.call("sample-api__add_task", json!({ "title": "fourth" }));
    let p = pending_one(&inst);
    assert!(decide(&inst, &p["id"], "deny_always").ok);
    assert_eq!(mcp.reply(id, long)["result"]["isError"], true);
    let id = mcp.call("sample-api__add_task", json!({ "title": "fifth" }));
    let r = mcp.reply(id, Duration::from_secs(10));
    assert!(result_text(&r).contains("denied"), "{r}");

    // Unknown tools are refused as tool errors.
    let id = mcp.call("sample-notes__anything", json!({}));
    assert!(result_text(&mcp.reply(id, long)).contains("Unknown tool"));
}

// ---- authority (TRUST-02, TRUST-03, SRV-08) ------------------------------------

/// A control plane in the test process: TLS with its own key, serving /healthz and
/// whatever bundle the test puts in `serves`.
struct ControlPlane {
    port: u16,
    pin: String,
    serves: std::sync::Arc<std::sync::Mutex<String>>,
}

fn control_plane(san: &str) -> ControlPlane {
    use base64::Engine as _;
    use sha2::Digest as _;
    let key = rcgen::KeyPair::generate().expect("key");
    let params = rcgen::CertificateParams::new(vec![san.to_owned()]).expect("params");
    let cert = params.self_signed(&key).expect("cert");
    let (_, parsed) = x509_parser::parse_x509_certificate(cert.der()).expect("parse");
    let pin = format!(
        "sha256/{}",
        STANDARD.encode(sha2::Sha256::digest(parsed.tbs_certificate.subject_pki.raw))
    );
    let config = rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("versions")
    .with_no_client_auth()
    .with_single_cert(
        vec![cert.der().clone()],
        rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()),
    )
    .expect("server config");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let serves = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let body = serves.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            listener.set_nonblocking(true).expect("nonblocking");
            let listener = tokio::net::TcpListener::from_std(listener).expect("listener");
            let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(config));
            loop {
                let Ok((tcp, _)) = listener.accept().await else { continue };
                let acceptor = acceptor.clone();
                let body = body.clone();
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(tcp).await else { return };
                    let mut buf = vec![0u8; 4096];
                    let n = tls.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let content = if req.starts_with("GET /healthz ") {
                        "ok".to_owned()
                    } else if req.starts_with("GET /v1/config ") {
                        body.lock().map(|b| b.clone()).unwrap_or_default()
                    } else {
                        String::new()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{content}",
                        content.len()
                    );
                    let _ = tls.write_all(resp.as_bytes()).await;
                    let _ = tls.shutdown().await;
                });
            }
        });
    });
    ControlPlane { port, pin, serves }
}

struct TestAuthority {
    root: arcore_trust::KeyPair,
    config_key: arcore_trust::KeyPair,
}

impl TestAuthority {
    fn root_json(&self) -> String {
        serde_json::to_string(&arcore_trust::Root {
            key_id: self.root.public().key_id(),
            public_key: self.root.public().to_base64(),
            environment: arcore_trust::Environment::Dev,
        })
        .expect("root")
    }

    fn profile(
        &self,
        env: arcore_trust::Environment,
        authority: &str,
        version: u64,
        endpoints: &[u16],
        pins: &[&str],
    ) -> String {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_secs();
        let d = arcore_trust::Delegation::new(
            env,
            authority,
            &self.config_key.public(),
            now - 60,
            now + 30 * 86_400,
        );
        let mut c = arcore_trust::AuthorityConfig::new(
            env,
            authority,
            "test-tenant",
            version,
            now - 60,
            now + 7 * 86_400,
            endpoints
                .iter()
                .map(|p| arcore_trust::Endpoint {
                    host: "127.0.0.1".into(),
                    port: *p,
                })
                .collect(),
            pins.iter().map(|p| (*p).to_owned()).collect(),
        );
        c.allow_private_endpoints = true;
        let profile = arcore_trust::Profile::new(
            arcore_trust::sign(&d, &self.root).expect("sign"),
            arcore_trust::sign(&c, &self.config_key).expect("sign"),
        );
        serde_json::to_string(&profile).expect("profile")
    }
}

fn profile_call(inst: &Instance, root: &str, op: &str, profile: &str, replace: bool) -> Out {
    let file = std::env::temp_dir().join(format!(
        "arcore-profile-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::write(
        &file,
        json!({ "profile": profile, "replace": replace }).to_string(),
    )
    .expect("write");
    let out = inst.probe_with(
        &[
            "--start",
            "--deadline-ms=30000",
            op,
            &format!("@{}", file.display()),
        ],
        &[("ARCORE_DEV_TEST_ROOT", root)],
    );
    let _ = std::fs::remove_file(&file);
    out
}

#[test]
fn authority_import_check_refresh_and_rejections() {
    let inst = Instance::new("auth");
    let ta = TestAuthority {
        root: arcore_trust::KeyPair::from_seed(&[11; 32]),
        config_key: arcore_trust::KeyPair::from_seed(&[12; 32]),
    };
    let root = ta.root_json();
    let run = |args: &[&str]| inst.probe_with(args, &[("ARCORE_DEV_TEST_ROOT", root.as_str())]);
    use arcore_trust::Environment::{Dev, Prod};

    let a = control_plane("127.0.0.1");
    let b = control_plane("127.0.0.1");
    let v1 = ta.profile(Dev, "test-dev", 1, &[a.port], &[&a.pin]);

    // Before enrollment.
    assert_eq!(
        run(&["--start", "authority.status"]).json()["enrolled"],
        false
    );

    // Preview, then import: verified against the (test) root and stored.
    let preview = profile_call(&inst, &root, "authority.preview", &v1, false).json();
    assert_eq!(preview["authority_id"], "test-dev");
    assert_eq!(preview["replaces"], Value::Null);
    assert_eq!(
        run(&["authority.status"]).json()["enrolled"],
        false,
        "preview must not store"
    );
    let imported = profile_call(&inst, &root, "authority.import", &v1, false).json();
    assert_eq!(imported["version"], 1);
    let status = run(&["authority.status"]).json();
    assert_eq!(
        (status["enrolled"].clone(), status["valid"].clone()),
        (json!(true), json!(true))
    );

    // Pinned TLS reaches the control plane.
    let check = run(&["--deadline-ms=30000", "authority.check"]).json();
    assert_eq!(check["reachable"], true, "{check}");
    assert_eq!(check["endpoint"], format!("127.0.0.1:{}", a.port));

    // A signed refresh moves the endpoint and the pin (SRV-08).
    *a.serves.lock().expect("lock") = ta.profile(Dev, "test-dev", 2, &[b.port], &[&b.pin]);
    let refreshed = run(&["--deadline-ms=30000", "authority.refresh"]).json();
    assert_eq!(
        (refreshed["version"].clone(), refreshed["updated"].clone()),
        (json!(2), json!(true))
    );
    let check = run(&["--deadline-ms=30000", "authority.check"]).json();
    assert_eq!(
        check["endpoint"],
        format!("127.0.0.1:{}", b.port),
        "{check}"
    );

    // An older configuration is refused (rollback), and the stored one stays.
    *b.serves.lock().expect("lock") = v1.clone();
    let rollback = run(&["--deadline-ms=30000", "authority.refresh"]);
    assert!(
        !rollback.ok && rollback.stderr.contains("older"),
        "{}",
        rollback.stderr
    );
    assert_eq!(run(&["authority.status"]).json()["version"], 2);

    // A tampered configuration is refused.
    let mut tampered: Value =
        serde_json::from_str(&ta.profile(Dev, "test-dev", 3, &[b.port], &[&b.pin])).expect("json");
    let other = ta.profile(Dev, "test-dev", 9, &[b.port], &[&b.pin]);
    tampered["config"]["payload"] =
        serde_json::from_str::<Value>(&other).expect("json")["config"]["payload"].clone();
    *b.serves.lock().expect("lock") = tampered.to_string();
    let bad = run(&["--deadline-ms=30000", "authority.refresh"]);
    assert!(
        !bad.ok && bad.stderr.contains("signature"),
        "{}",
        bad.stderr
    );

    // A server whose key is not pinned, or whose certificate names another host, is refused.
    let c = control_plane("127.0.0.1");
    let named = control_plane("authority.test");
    *b.serves.lock().expect("lock") = ta.profile(Dev, "test-dev", 3, &[c.port], &[&b.pin]);
    assert_eq!(
        run(&["--deadline-ms=30000", "authority.refresh"]).json()["version"],
        3
    );
    let check = run(&["--deadline-ms=30000", "authority.check"]).json();
    assert_eq!(check["reachable"], false);
    assert!(
        check["errors"][0]["error"]
            .as_str()
            .unwrap_or_default()
            .contains("pins"),
        "{check}"
    );
    let v4 = ta.profile(Dev, "test-dev", 4, &[named.port], &[&named.pin]);
    assert!(profile_call(&inst, &root, "authority.import", &v4, false).ok);
    let check = run(&["--deadline-ms=30000", "authority.check"]).json();
    assert!(
        check["errors"][0]["error"]
            .as_str()
            .unwrap_or_default()
            .contains("does not name"),
        "{check}"
    );

    // Switching authority needs explicit confirmation.
    let other = ta.profile(Dev, "other-dev", 1, &[a.port], &[&a.pin]);
    assert_eq!(
        profile_call(&inst, &root, "authority.preview", &other, false).json()["replaces"],
        "test-dev"
    );
    let refused = profile_call(&inst, &root, "authority.import", &other, false);
    assert!(
        !refused.ok && refused.stderr.contains("confirm"),
        "{}",
        refused.stderr
    );
    assert!(profile_call(&inst, &root, "authority.import", &other, true).ok);
    assert_eq!(
        run(&["authority.status"]).json()["authority_id"],
        "other-dev"
    );

    // Production profiles and untrusted roots are refused by a development Hub.
    let prod = ta.profile(Prod, "test-prod", 1, &[a.port], &[&a.pin]);
    let refused = profile_call(&inst, &root, "authority.preview", &prod, false);
    assert!(!refused.ok, "{}", refused.stdout);
    let stranger = TestAuthority {
        root: arcore_trust::KeyPair::from_seed(&[13; 32]),
        config_key: arcore_trust::KeyPair::from_seed(&[14; 32]),
    };
    let phish = stranger.profile(Dev, "test-dev", 50, &[a.port], &[&a.pin]);
    let refused = profile_call(&inst, &root, "authority.preview", &phish, false);
    assert!(
        !refused.ok && refused.stderr.contains("not signed by a server"),
        "{}",
        refused.stderr
    );

    // Removal.
    assert!(run(&["authority.remove"]).ok);
    assert_eq!(run(&["authority.status"]).json()["enrolled"], false);
}
