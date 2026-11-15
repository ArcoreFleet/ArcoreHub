# Developing ArcoreHub

Windows only for now (DEC-01). Commands run from the repository root unless noted.

## Prerequisites (build time only; end users need none of these)

| Tool | Version | Why |
|---|---|---|
| Rust (rustup) | pinned by `rust-toolchain.toml` (1.99.1, MSVC) | runtime, broker, contracts |
| Visual Studio 2022 Build Tools | "Desktop development with C++" | MSVC linker and Windows SDK |
| Node.js | 24 LTS | Hub frontend build |
| Strawberry Perl | 5.42+ | builds vendored OpenSSL for SQLCipher; Git's bundled Perl does not work |
| WebView2 Runtime | Evergreen | present on current Windows 11 |

```bash
winget install --id StrawberryPerl.StrawberryPerl -e
```

## Layout

```text
crates/protocol          manifest schema, IPC envelopes, protocol negotiation
crates/policy            effective-permission computation
crates/ipc               framing, handshake, request/response (transport-neutral)
crates/windows-platform  secured named pipes, peer process verification, detached spawn
crates/storage           per-app SQLCipher storage owned by the runtime
crates/jobs              durable job journal, scheduler, cancellation and crash recovery
crates/hub-runtime       internal runtime, spoke catalog, service supervisor, client library, arcore-runtime-probe
crates/spoke-service     SDK for spoke native services (serve an axum/tower router through the Hub)
apps/hub-desktop         Tauri 2 desktop interface and capability broker (ArcoreHub.exe)
spokes/                  development-fixture sample spokes (dev channel only); sample-api/service is a workspace member
spikes/                  decision spikes, outside the workspace
```

## Build and test

```bash
cd apps/hub-desktop && npm ci && npm run build && cd ../..
```

```bash
cargo fmt --all -- --check
```

```bash
cargo clippy --workspace --all-targets -- -D warnings
```

```bash
cargo build -p sample-api-service
```

```bash
cargo test --workspace
```

The frontend must be built before compiling `apps/hub-desktop/src-tauri`, because the Tauri build embeds `dist/`.

## Run

```bash
cd apps/hub-desktop && npx tauri dev
```

Or build with the embedded frontend and run the binary, which starts the runtime beside it automatically. A plain debug `cargo build` loads the Vite dev server URL instead, so the window stays blank unless `npm run dev` is running.

```bash
cargo build -p arcore-hub -p arcore-hub-runtime -p sample-api-service --features arcore-hub/custom-protocol
```

```bash
target/debug/ArcoreHub.exe
```

Diagnostics: `target/debug/arcore-runtime-probe.exe --start runtime.status` prints the runtime's status as JSON, including running services. `--deadline-ms=N` and an `@file` payload help with large `spoke.http` requests. The probe must sit beside the runtime, because the runtime rejects peers whose executable is outside its install directory.

## End-to-end smoke test

Drives the real Hub and spoke windows over the Chrome DevTools Protocol on an isolated `smoke` instance (no third-party dependencies). Build with the embedded frontend first, then:

```bash
node apps/hub-desktop/e2e/spoke-smoke.mjs
```

Add `--screenshots <dir>` to save PNGs of the Hub and the spokes. It covers note create/edit/delete, Hub-command denial from spokes, identity spoofing, ATTACH refusal, CSP enforcement (via the browser's violation reports), navigation and new-window blocking, undeclared-capability denial, Sample Tasks through its native service (create, update, delete, a 3 MiB body both ways, cookie stripping, CSP that the service cannot replace), and the background-job reconnect.

## Authority (development)

ArcoreHub enrolls with one authority. The development authority, `arcore-dev`, is part of ArcoreFleet's portal (`portal/hubauthority`). Development builds embed its root from `crates/trust/roots/dev-root.json`; production builds embed none yet.

- **Keys:** `target/debug/arcore-trust.exe` provides `keygen`, `root-entry`, `delegate`, `tls-cert`, `pin`, `sign-config` and `verify`. The development keys and certificate are in `%USERPROFILE%\.arcore\dev-authority` (`root.key`, `config.key`, `delegation.json`, `tls.crt`, `tls.key`, `tls.pin`). Keep `root.key` offline.
- **Enrolling a Hub:** in the Hub window's **Server** card, choose **Import profile…** and pick an `.arcoreprofile` (download it from the portal's `/hub/` page). You can also start the Hub with the file as its argument.
- **From the command line:** the probe runs `authority.status`, `authority.preview`, `authority.import`, `authority.check`, `authority.refresh` and `authority.remove`. Payloads take `@file` JSON: `{"profile": "<file text>", "replace": false}`.
- **Tests:** `ARCORE_DEV_TEST_ROOT` (debug builds only) adds a test root, so integration tests can sign profiles without the development root's private key.

## MCP bridge

`target/debug/arcore-hub-mcp.exe` is ArcoreHub's MCP server for local clients. Register it as a stdio server, for example with `claude mcp add arcorehub -- "<path>\arcore-hub-mcp.exe"`; the portal's Agents tab shows the exact command and JSON. It must sit beside the runtime. Integration tests set `ARCORE_MCP_NO_HUB_LAUNCH=1` (debug builds only) so an approval request does not open a Hub window.

## Spoke native services

A spoke with a backend declares `service` in its manifest and requires `native.service`. To try a spoke from another repository before packages exist, list its package folders in `ARCORE_DEV_SPOKE_DIRS` (`;`-separated, debug builds only); ArcoreEstate's `desktop/hub-service` does this. Spoke repositories can drive Hub windows in their own tests with `apps/hub-desktop/e2e/cdp.mjs`. Development builds look for the program in the spoke folder, then beside the runtime in `target/debug`, so build fixture services before running the tests: `cargo test` builds only test copies of binaries, under hashed names. The service test names the missing program if you forget. The service gets its private data folder from `ServiceInit`; it must not be started by hand. Frameworks keep their own body limits: axum allows 2 MiB unless `DefaultBodyLimit` is raised to the Hub's 16 MiB.

## Runtime connection limit

The runtime listens on one named pipe, and each connected client (the Hub's control
connection, up to 8 for app HTTP traffic, one per recovery call, each MCP agent and each
diagnostics tool) occupies one pipe instance. The cap is our own setting, not a
library or Windows limit at this size: it is the `nMaxInstances` argument of Win32
`CreateNamedPipeW`, set through tokio's `ServerOptions::max_instances` in
`crates/windows-platform/src/pipe.rs`. Windows allows 1 to 254 instances of a limited pipe.

- **Default:** 16 connected clients (17 instances, as one always listens).
- **When full:** the runtime keeps running. New clients wait up to 2 seconds for a slot
  (the client library retries a busy pipe) and then get "runtime pipe busy"; the runtime
  logs `connection_limit_reached` once. Before this was handled, creating the next
  instance past the cap failed with `ERROR_PIPE_BUSY` and ended the runtime.
- **Raising it:** set `max_connections` in `%LOCALAPPDATA%\Arcore\<channel>\runtime.json`
  (for example `{ "max_connections": 64 }`), or set `ARCORE_MAX_CONNECTIONS` for one
  process tree (the environment wins). Values are clamped to 2..=253; a missing or
  broken file is ignored. Restart the runtime to apply it.
- **Estate and other apps** do not hold connections: app windows share the Hub's pooled
  connections, so the limit is reached only by many simultaneous Hub or agent processes.

## Isolated dev instances

`ARCORE_DEV_INSTANCE=<lowercase letters>` (debug builds only) gives the Hub and runtime their own pipe and data root, `%LOCALAPPDATA%\Arcore\dev<instance>`. Integration and smoke tests use it so they never touch a running dev Hub or its data.

## Channels

Debug builds use the `dev` channel and release builds use `prod`. Each channel has its own runtime pipe name, so development and production builds never connect to each other (TRUST-13).

## Storage & recovery

For Hub-managed apps such as Sample Notes, open **Storage & recovery** on the Hub app card. New databases use standard storage. Encryption requires saving the displayed recovery key separately, re-entering it and acknowledging its importance. The native save dialog refuses to overwrite existing files so an older backup's key cannot be accidentally replaced. Recovery restores local access to the currently selected encrypted generation; it is not yet a portable backup importer. Native-service apps report unsupported until they provide a migration/snapshot adapter.

Each protection change keeps the previous database copy. The dialog lists those copies under the buttons and offers **Delete old unencrypted copies…** and, when encrypted ones exist, **Delete all previous copies…**; both need a checkbox acknowledging the deletion is permanent. The active database is never touched.

## App storage layout and the Storage card

Every app has one folder, `%LOCALAPPDATA%\Arcore\<channel>\authorities\<authority>\accounts\<account>\apps\<app_id>\`,
and one browser-data folder beside the account, `...\<channel>\webview\<app_id>`. What is in each is fixed by its
name, so the Hub can account for it without asking the app:

| Location | Owner | Holds |
|---|---|---|
| `apps\<app_id>\database\` | the runtime | the app's Hub-managed database: the active generation, plus retired copies (`generations\`, older install files) |
| `apps\<app_id>\service\` | the app's native service | everything the service stores (its `data_dir`): its own database file, media, documents, snapshots |
| `apps\<app_id>\service-key\` | the runtime | the sealed key for a service's encrypted database |
| `webview\<app_id>\` | WebView2 | the app window's browser data (cache, cookies, local storage) |

The **Storage** card in the Hub window shows what the apps use and what is left on the disk, from the runtime's
`storage.usage` operation (Hub only; `{"fresh": true}` skips a 20-second cache). Each app's space is four parts
that add up to its total:

- **Database**: the active Hub-managed database, any database files the service keeps in `service\` (recognised by
  file type: `.sqlite`, `.sqlite3`, `.db`, `.db3`, `.sdb` and their `-wal`, `-shm`, `-journal` companions), and the
  sealed key.
- **Previous copies**: retired database copies, which can be deleted under Storage & recovery.
- **Files**: everything else the app stores, including anything unexpected found in the app's folder.
- **Cache**: the app window's browser data.

Apps that are no longer installed but still have data are listed too, so the total is what the Hub's apps really
take. "Remaining space" is the free space on the disk that holds the Hub's data, as available to the signed-in
user. Measuring never follows links (a junction inside app data cannot count files elsewhere) and stops at two
million files per folder, reporting a lower bound.

**Rules for apps.** Keep everything in the `data_dir` the Hub gives the service; do not write elsewhere. Name database
files with one of the extensions above so they are counted as database. Those two rules are what make the numbers
exact.

**Making the split exact is a protocol change, deferred.** A service's database is told apart from its other files by
file type, because the handshake tells a service only its `data_dir`. Telling it a separate `database_dir` and
`files_dir` would make the split exact, but the service SDK rejects handshake fields it does not know, so every
already-built service would stop starting. Do it together with the next protocol version bump, and move existing
data (Estate's `arcoreestate.sqlite3` sits at the top of its `service\` folder) with a migration step in the app.

## Notifications

The bell in the Hub window's header lists alerts that need attention: an unencrypted copy of an app's data still on the PC (raised from the runtime's `storage.retired` check and cleared when the copy is deleted), an unreachable runtime, and an app that failed to open. Alerts are stored in `%LOCALAPPDATA%\Arcore\<channel>\hub\notifications.json` (titles and counts only, never secrets; the newest 100 are kept). An alert has a key: pushing the same key again updates it, resolving the key removes it. Code that wants to raise one calls `Notifications::push` in `apps/hub-desktop/src-tauri/src/notifications.rs`, or the Hub window's `notifications_push` command. Spoke apps cannot raise alerts yet; that needs a capability and a runtime route (planned for update and source notices).

Protection conversions preserve prior generations and use a durable activation journal. Do not manually replace active pointers or delete old snapshots. See [SAFE_UPDATES.md](SAFE_UPDATES.md) for implementation boundaries and recovery evidence.

The desktop smoke test covers encryption, removal/recovery of its isolated local DPAPI key, and conversion back to standard storage with records preserved. Run it after Cargo builds/tests finish: concurrent Cargo activity can attempt to replace the runtime executable while Windows has it locked. Smoke screenshots never capture the displayed recovery key.

### Hub theme and app overrides

The Hub theme button is the default for spoke windows. Notes, Tasks and Jobs
provide an Appearance selector: **Follow Hub**, **Light**, or **Dark**. Explicit
app choices persist across launches and are unaffected by subsequent Hub theme
changes; Follow Hub removes the override. Native title bars follow the resolved
app theme. Theme preferences are non-sensitive, stored by channel in
`%LOCALAPPDATA%/Arcore/<channel>/themes.json`.

The spoke SDK exposes `Arcore.theme.get()`, `Arcore.theme.set(preference)` and
`Arcore.theme.subscribe(listener)` (returns an unsubscribe function). The
snapshot contains `master`, `preference` and `resolved`. The host initializes
`data-theme` before paint, and the SDK keeps it and `color-scheme` up to date.
Apps should style `[data-theme="light"]` / `[data-theme="dark"]` and load the
SDK before their stylesheet; custom applications must adopt those theme tokens
to theme their own surfaces. A spoke can change only its own preference; master
changes use the Hub-only command permission.

Validation: build the desktop with `custom-protocol`, then run
`node apps/hub-desktop/e2e/theme-smoke.mjs`. It uses an isolated runtime instance,
checks resolved CSS colors, live inheritance, overrides, reload persistence,
reset-to-Hub behavior and denial of master-theme access from a spoke. It does
not create notes/tasks or delete app data.
