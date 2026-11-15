// Release builds run without a console window; the runtime is internal infrastructure.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
#[tokio::main]
async fn main() -> std::process::ExitCode {
    match arcore_hub_runtime::server::run().await {
        Ok(_) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("arcore-runtime event=fatal error={e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("arcore-hub-runtime currently supports Windows only");
    std::process::exit(1);
}
