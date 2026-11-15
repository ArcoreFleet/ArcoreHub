# M0 decisions

Status: recorded 2026-11-12 as working defaults. Each entry names what would change it. Checklist IDs refer to [IMPLEMENTATION_CHECKLIST.md](../IMPLEMENTATION_CHECKLIST.md).

## DEC-01 Platform and installation

| Item | Decision |
|---|---|
| Windows versions | Windows 11 (22H2+) and Windows 10 22H2 x64. Windows 10 is supported only while Microsoft provides security updates for the targeted edition; re-evaluate each release. |
| Architectures | x86_64 first. ARM64 (`aarch64-pc-windows-msvc`) planned after M3; nothing may assume x64-only. |
| Install scope | Per-user (no administrator prompt), under `%LOCALAPPDATA%\Programs\ArcoreHub`. Data lives under `%LOCALAPPDATA%\Arcore\` with the layout in [ARCHITECTURE.md](../ARCHITECTURE.md#storage). |
| WebView | Microsoft Edge WebView2 Evergreen. The installer bootstraps it if missing; HUB-04 reports a missing runtime clearly. |
| Development baseline | Windows 11 Pro 23H2 (10.0.22631) x64, WebView2 157.0.4341.46, Visual Studio 2022 Build Tools. |

Changes if: an enterprise customer needs machine-wide install, or ARM64 demand arrives sooner.

## DEC-02 Languages, frameworks, and toolchain

- Rust for runtime, broker, and shared contracts; Tauri 2 for the desktop interface; TypeScript for Hub and spoke UI.
- Toolchain pinned in [`rust-toolchain.toml`](../../rust-toolchain.toml) to Rust 1.99.1 (MSVC). Dependency versions are pinned through committed `Cargo.lock` / `package-lock.json`.
- Node.js 24 LTS for frontend builds.
- Rust edition 2024, `unsafe_code = "forbid"` workspace-wide; crates needing Windows FFI (windows-platform) opt out explicitly with review.

Pending: Tauri compatibility spike (HUB-01) confirms Tauri 2 versions before the desktop app is committed.

## DEC-03 Window, background, and session behavior

| Event | Behavior |
|---|---|
| Close window, background mode **off** (default) | If no jobs are active, the Hub and runtime exit. If jobs are active, ask: keep running in background, wait, or cancel safely. |
| Close window, background mode **on** | Window closes; runtime keeps running; tray icon shows job status and reopens the Hub. |
| Exit ArcoreHub (tray or menu) | Lists active jobs; offers wait, cancel safely, or exit after checkpoint. Never kills jobs silently. |
| Start at sign-in | Off by default; user setting. Starts runtime only, tray icon, no window. |
| Windows logout / shutdown | Runtime checkpoints and stops jobs (no logged-out execution in v1); jobs become `interrupted` and reconcile at next start. |
| Session lease expires / network lost | Jobs checkpoint and enter `suspended: authorization required`; resume after reauthorization. Proposed bounded renewal grace: 60 s. |

## DEC-04 Initial local encryption adapter

Candidate: SQLCipher through `rusqlite` with bundled SQLCipher and vendored OpenSSL, raw 256-bit keys protected with Windows DPAPI (user scope) in the runtime.

Spike: [`spikes/storage-sqlcipher`](../../spikes/storage-sqlcipher). **Adopted 2026-11-12** after 6/6 checks passed on the development baseline; see the spike section below.

## DEC-05 v1 scope exclusions

Out of v1 unless explicitly selected later: remote job execution (OPT-01), AI tool execution (OPT-02), Windows service / logged-out work (OPT-03), and any machine-privileged operation. The runtime runs as the signed-in user only.

## Spike results

### DEC-04 SQLCipher spike

Run 1 (2026-11-12, development baseline): **blocked, not failed.** The vendored OpenSSL build needs a native Windows Perl. Git for Windows' MSYS Perl lacks `Locale::Maketext::Simple`, so OpenSSL's `Configure` aborted before any SQLCipher code compiled. No storage behavior was tested.

- Fix: install Strawberry Perl on development machines (GitHub `windows-latest` runners already include it) and re-run. Bootstrap docs (REP-04) must list it.
- Alternative considered: SQLite3 Multiple Ciphers (`sqlite3mc-src`), which needs no OpenSSL. Rejected for now because it ships only as a raw amalgamation with no maintained `rusqlite` integration; revisit if the Perl dependency proves painful.

Run 2 (2026-11-12, development baseline plus Strawberry Perl 5.42.3.1): **6/6 PASS**, SQLCipher 4.6.1 community via `rusqlite` 0.37 (`bundled-sqlcipher-vendored-openssl`, `backup`, `hooks`).

```text
PASS 1 encrypted round trip
PASS 2 wrong key fails and header is not plaintext
PASS 3 extension loading disabled
PASS 4 authorizer denies ATTACH and admin pragmas
PASS 5 encrypted backup/restore readable, backup not plaintext
PASS 6 rekey rotates key
```

Command: `cargo run --release --manifest-path spikes/storage-sqlcipher/Cargo.toml` with Strawberry Perl first on `PATH`.

Findings carried into STO-02 to STO-06:

- OpenSSL is statically linked. The binary depends only on Windows system DLLs plus `VCRUNTIME140.dll`, so end users need no Perl or OpenSSL. To avoid requiring the VC++ redistributable, either build with the static CRT (`+crt-static`) or have the installer include it; decide in REL-01.
- SQLCipher writes decryption failures (wrong key) to stderr. The runtime must route or suppress SQLCipher logging (`PRAGMA cipher_log`) so key failures go through redacted structured logs (OBS-01).
- The authorizer has to allow SQLCipher's own `ATTACH` for `sqlcipher_export` backups. Backups therefore run on a separate, runtime-internal connection, never on a spoke-facing one.
- Developer prerequisite: Strawberry Perl (build time only). GitHub `windows-latest` runners include it.

**DEC-04 decision:** adopt SQLCipher through `rusqlite` as the initial local encryption adapter. Updated 2026-11-13: encryption is optional for app data, with DPAPI local protection plus an independently saved recovery key and mandatory acknowledgment/verification. See [safe updates](../SAFE_UPDATES.md) for recovery, rotation and conversion policy; runtime/UI integration remains pending under CTR-06.

The spike checks: encrypted round trip, wrong-key rejection and non-plaintext header, extension loading disabled, authorizer denying ATTACH and administrative pragmas, encrypted export/restore, and key rotation.
