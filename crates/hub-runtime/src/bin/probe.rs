//! Diagnostics probe: connects to the runtime exactly as the Hub does and prints JSON.
//!
//! `arcore-runtime-probe [--start] [--deadline-ms=N] [op] [json-payload]`
//! (default op: `runtime.status`). A payload of `@path` is read from that file.
//!
//! It must sit in the install directory like the Hub, because the runtime only accepts
//! peers from there. Integration tests use it to exercise the real transport.

#[cfg(windows)]
#[tokio::main]
async fn main() -> std::process::ExitCode {
    use arcore_hub_runtime::client;
    use arcore_windows_platform::PeerPolicy;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let start = args.iter().any(|a| a == "--start");
    let positional: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    let op = positional.first().map_or("runtime.status", |s| s.as_str());
    let deadline = args
        .iter()
        .find_map(|a| a.strip_prefix("--deadline-ms="))
        .and_then(|v| v.parse().ok())
        .map_or(client::DEFAULT_DEADLINE, std::time::Duration::from_millis);
    let payload = match positional.get(1) {
        None => serde_json::Value::Null,
        Some(raw) => {
            let text = match raw.strip_prefix('@') {
                Some(path) => match std::fs::read_to_string(path) {
                    Ok(t) => t,
                    Err(e) => return fail("payload file", &e),
                },
                None => (*raw).clone(),
            };
            match serde_json::from_str(&text) {
                Ok(v) => v,
                Err(e) => return fail("payload", &e),
            }
        }
    };

    let policy = match PeerPolicy::siblings_of_current_exe() {
        Ok(p) => p,
        Err(e) => return fail("policy", &e),
    };
    let connected = if start {
        client::connect_or_start(&policy, "arcore-runtime-probe").await
    } else {
        client::connect(&policy, "arcore-runtime-probe").await
    };
    let mut rt = match connected {
        Ok(c) => c,
        Err(e) => return fail("connect", &e),
    };
    rt.allow_http_frames();
    match rt.request_with_deadline(op, payload, deadline).await {
        Ok(v) => {
            println!("{v}");
            std::process::ExitCode::SUCCESS
        }
        Err(e) => fail("request", &e),
    }
}

#[cfg(windows)]
fn fail(stage: &str, e: &dyn std::fmt::Display) -> std::process::ExitCode {
    eprintln!("{stage}: {e}");
    std::process::ExitCode::FAILURE
}

#[cfg(not(windows))]
fn main() {
    eprintln!("arcore-runtime-probe currently supports Windows only");
    std::process::exit(1);
}
