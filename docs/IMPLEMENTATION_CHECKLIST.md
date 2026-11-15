# ArcoreHub implementation checklist

Status: implementation pending. Created 2026-11-12.

References: [Architecture](ARCHITECTURE.md) | [Security](SECURITY.md) | [Roadmap](ROADMAP.md)

ArcoreHub is the Windows application users install and launch to select spoke applications. The Hub runtime is internal infrastructure, not a separately selected agent product.

Use the item IDs in issues and pull requests. Check an item only when its deliverable and relevant validation are complete; link the implementation and evidence alongside it. Unchecked decisions are not implementation commitments. Optional work is excluded from the initial release until explicitly selected.

## M0 - Decisions and contracts

Dependencies: none. Resolve decisions before implementing dependent features.

- [ ] DEC-01 Record supported Windows versions, architectures, installation scope, and WebView runtime prerequisites.
- [ ] DEC-02 Confirm Rust runtime and Tauri desktop choice; pin supported dependency/toolchain versions after a compatibility spike.
- [ ] DEC-03 Define close-window, background mode, tray, explicit Exit, sign-in startup, and Windows logout behavior, including what background jobs do when the session lease expires or connectivity is lost (with TRUST-09).
- [ ] DEC-04 Select the initial local encryption adapter and prove its Windows build, query authorization, migration, backup, and restore behavior.
- [ ] DEC-05 Record whether remote execution, AI tools, logged-out work, or machine privileges are required; default them out of v1.
- [ ] CTR-01 Document trust boundaries among WebViews, broker, runtime, workers, local users, and cloud services.
- [ ] CTR-02 Define versioned spoke manifest schema: identity, publisher, digest, compatibility, permissions, storage/schema, job types, and migration policy.
- [ ] CTR-03 Define IPC envelopes, request IDs, trusted caller identity, deadlines, bounded payloads, structured errors, cancellation, and event subscriptions.
- [ ] CTR-04 Define protocol compatibility negotiation and behavior when desktop and runtime versions differ.
- [ ] CTR-05 Define permission intersection and persistence: manifest, user grant, organization policy, and entitlement; specify permission expansion on upgrade.
- [ ] CTR-06 Define account/spoke data ownership, key lifecycle, retention, export, uninstall, and recovery policies.
- [ ] GATE-00 Review the contracts and record unresolved decisions with owners; no dependent feature proceeds on an undocumented assumption.

## M1 - Repository and Windows application foundation

Dependencies: M0 platform and process decisions.

- [x] REP-01 Establish version control and ignore rules without tracking credentials, runtime data, downloaded packages, or generated build output. (Initial repository and `.gitignore` created 2026-11-12; extend ignores as toolchains are added.)
- [ ] REP-02 *(in progress: protocol, policy, ipc, windows-platform, hub-runtime, hub-desktop exist; storage, packages, jobs, trust, authority-dev pending)* Create apps/hub-desktop, crates for hub-runtime, protocol, policy, storage, packages, jobs, trust, and windows-platform, and services/authority-dev (see [Roadmap layout](ROADMAP.md#proposed-implementation-layout)).
- [ ] REP-03 *(sample-notes, sample-jobs and sample-api (Sample Tasks, with a native service) exist with integration and e2e coverage; packaged-fixture form waits on M4)* Add sample-notes and sample-jobs spokes plus integration-test fixtures.
- [x] REP-04 *(docs/DEVELOPMENT.md; toolchain and lockfiles pinned)* Add documented bootstrap, development, build, lint, formatting, and test commands with pinned dependencies.
- [ ] REP-05 *(.github/workflows/ci.yml; first run 43360349248 passed on windows-latest for commit f89e798: frontend build, fmt, clippy, tests, DEC-04 spike. Dependency review still to add)* Configure Windows CI for build, contract tests, integration checks, and dependency review.
- [x] HUB-01 Implement one ArcoreHub application launch entry and a launcher that opens the two sample spokes. Evidence: `apps/hub-desktop/e2e/spoke-smoke.mjs` opens both samples, 2026-11-13.
- [x] HUB-02 Start or reconnect to the internal runtime automatically; prevent duplicate runtime ownership per Windows user. Evidence: `crates/hub-runtime/tests/runtime.rs` and manual launch, 2026-11-12, Windows 11 23H2 x64.
- [ ] HUB-03 *(in progress: runtime stays alive for active jobs and supports explicit Exit (checkpoint or cancel); tray icon done, and closing the Hub window keeps it in the tray; close-window prompt and background-mode setting pending)* Implement the chosen close-window, tray, background mode, explicit Exit, and optional sign-in startup flows.
- [ ] HUB-04 Show actionable runtime startup, missing prerequisite, and version incompatibility errors.
- [ ] IPC-01 *(in progress: per-user protected DACL, remote rejection, first-instance anti-squatting, session and install-directory peer checks, handshake done; Authenticode peer verification pending)* Implement local named-pipe transport with explicit ACLs, peer validation, session binding, and protocol handshake; the authenticated bootstrap and anti-squatting requirements of TRUST-12 apply here, not later.
- [ ] IPC-02 Implement bounded requests, timeouts, disconnect/reconnect behavior, event resubscription, and cancellation transport.
- [x] GATE-01 Verify that launching ArcoreHub requires no separate runtime selection and that a second launch reconnects safely. Evidence: `crates/hub-runtime/tests/runtime.rs` and manual launch, 2026-11-12, Windows 11 23H2 x64.

## M2 - Spoke isolation and local storage

Dependencies: M1 and selected local storage adapter.

- [x] SEC-01 Bind each WebView to trusted spoke identity in native code; ignore caller-supplied identity claims. Evidence: `crates/hub-runtime/tests/runtime.rs`, `crates/storage/src/tests.rs`, `apps/hub-desktop/e2e/spoke-smoke.mjs` (22/22), 2026-11-13, Windows 11 23H2 x64.
- [x] SEC-02 Configure explicit native-command capabilities and deny undeclared operations by default. Evidence: `crates/hub-runtime/tests/runtime.rs`, `crates/storage/src/tests.rs`, `apps/hub-desktop/e2e/spoke-smoke.mjs` (22/22), 2026-11-13, Windows 11 23H2 x64.
- [ ] SEC-03 *(in progress: per-spoke WebView2 data directories, strict CSP verified via browser violation reports, navigation pinned, new windows refused; eval blocking not yet verified; single shared spoke origin relies on data-directory isolation)* Isolate spoke origins, enforce CSP, constrain navigation, and prevent remote pages from inheriting native privileges.
- [x] SEC-04 Revalidate delegated permissions in the runtime for every operation. Evidence: `crates/hub-runtime/tests/runtime.rs`, `crates/storage/src/tests.rs`, `apps/hub-desktop/e2e/spoke-smoke.mjs` (22/22), 2026-11-13, Windows 11 23H2 x64.
- [ ] SEC-05 *(not started: spoke pages reach only their own origin (CSP connect-src 'self' plus IPC), which the Hub serves; services have no brokered network path yet, see SVC-05)* Scope network access, redirects, credential injection, response sizes, and timeouts; deny unintended local/private destinations.
- [x] STO-01 Create per-account/per-spoke storage roots and a single runtime owner for database connections. Evidence: `crates/hub-runtime/tests/runtime.rs`, `crates/storage/src/tests.rs`, `apps/hub-desktop/e2e/spoke-smoke.mjs` (22/22), 2026-11-13, Windows 11 23H2 x64.
- [ ] STO-02 *(in progress: SQLCipher per app with random 256-bit DPAPI-sealed keys; recovery and rotation policy pending CTR-06)* Implement encrypted local databases and Windows-protected keys; verify recovery and rotation behavior.
- [ ] STO-03 *(in progress: bound parameters, row/size/SQL/parameter limits, deadlines done; explicit transactions and admin restrictions pending)* Implement parameterized queries, bounded results, transactions, timeouts, and administrative-operation restrictions.
- [x] STO-04 Disable extension loading and cross-database attachment; validate equivalent controls for every supported adapter. Evidence: `crates/hub-runtime/tests/runtime.rs`, `crates/storage/src/tests.rs`, `apps/hub-desktop/e2e/spoke-smoke.mjs` (22/22), 2026-11-13, Windows 11 23H2 x64.
- [ ] STO-05 Implement scoped blob/cache access and directory grants with traversal, reparse-point, and link escape protections.
- [ ] STO-06 Implement migration tracking, backup, restoration, disk-full handling, and protection rules for blobs/logs/backups.
- [x] UI-01 Give sample-notes a minimal create/read/update/delete flow using the storage contract. Evidence: `crates/hub-runtime/tests/runtime.rs`, `crates/storage/src/tests.rs`, `apps/hub-desktop/e2e/spoke-smoke.mjs` (22/22), 2026-11-13, Windows 11 23H2 x64.
- [ ] GATE-02 *(passing for identity spoofing, cross-spoke reads/writes and filesystem escapes; undeclared network access cannot be tested until SEC-05 adds a network path)* Prove that identity spoofing, cross-spoke reads/writes, undeclared network access, and filesystem escapes fail.
- [x] GATE-03 Restart the application and verify persisted data, encryption behavior, and independent sample-spoke storage. Evidence: `crates/hub-runtime/tests/runtime.rs`, `crates/storage/src/tests.rs`, `apps/hub-desktop/e2e/spoke-smoke.mjs` (22/22), 2026-11-13, Windows 11 23H2 x64.

## M3 - Durable jobs and first milestone

Dependencies: M2.

- [x] JOB-01 Persist job identity, account, spoke, type, parameters, idempotency key, attempts, deadlines, progress, and output references. Evidence: `crates/jobs/src/tests.rs` (15), `crates/hub-runtime/tests/runtime.rs`, `apps/hub-desktop/e2e/spoke-smoke.mjs` (26/26), 2026-11-13, Windows 11 23H2 x64.
- [x] JOB-02 Implement queued, running, succeeded, failed, cancelled, and interrupted states with valid transitions. Evidence: `crates/jobs/src/tests.rs` (15), `crates/hub-runtime/tests/runtime.rs`, `apps/hub-desktop/e2e/spoke-smoke.mjs` (26/26), 2026-11-13, Windows 11 23H2 x64.
- [ ] JOB-03 *(in progress: bounded global and per-type concurrency and reconnect snapshots via jobs.get/list done; pushed progress events pending (spokes poll))* Implement progress events, reconnect snapshots, bounded concurrency, and scheduling limits.
- [ ] JOB-04 *(in progress: cooperative cancellation, forced stop after a 5 s grace, and per-job temp cleanup done; jobs still run as in-process tasks, so bounded *process* termination waits on JOB-06 workers)* Add cooperative cancellation, bounded worker termination where safe, and owned-resource cleanup.
- [x] JOB-05 Add checkpoints and startup reconciliation; distinguish safe retries from actions with uncertain external effects. Evidence: `crates/jobs/src/tests.rs` (15), `crates/hub-runtime/tests/runtime.rs`, `apps/hub-desktop/e2e/spoke-smoke.mjs` (26/26), 2026-11-13, Windows 11 23H2 x64.
- [ ] JOB-06 *(not started: job executors run inside the runtime process; only development-fixture executors are registered)* Define worker token, filesystem, network, process-tree, and resource restrictions; do not treat process separation alone as sandboxing.
- [x] JOB-07 Implement a sample-jobs workflow that demonstrates background processing and output retrieval. Evidence: `crates/jobs/src/tests.rs` (15), `crates/hub-runtime/tests/runtime.rs`, `apps/hub-desktop/e2e/spoke-smoke.mjs` (26/26), 2026-11-13, Windows 11 23H2 x64.
- [ ] OBS-01 *(in progress: runtime events log request/job/app ids without payloads or SQL; structured format, retention and health status pending)* Add structured request/job logs, health status, bounded log retention, and credential/payload redaction.
- [x] GATE-04 With background mode enabled, close and reopen the Hub window and reconnect to a running job. Evidence: `crates/jobs/src/tests.rs` (15), `crates/hub-runtime/tests/runtime.rs`, `apps/hub-desktop/e2e/spoke-smoke.mjs` (26/26), 2026-11-13, Windows 11 23H2 x64.
- [x] GATE-05 Crash and restart the runtime; reconcile interrupted jobs without blindly repeating external side effects. Evidence: `crates/jobs/src/tests.rs` (15), `crates/hub-runtime/tests/runtime.rs`, `apps/hub-desktop/e2e/spoke-smoke.mjs` (26/26), 2026-11-13, Windows 11 23H2 x64.
- [ ] GATE-06 *(passing for cancellation, duplicate submission, worker failure (error and panic), and explicit Exit in checkpoint and cancel modes; worker-restriction proof waits on JOB-06)* Verify cancellation, duplicate submission, worker failure, and explicit Exit while work is active; prove each worker class cannot exceed its JOB-06 filesystem, network, and process restrictions.

First milestone is complete only when GATE-01 through GATE-06 pass: one user-facing Hub, two isolated spokes, and recoverable background work. It runs development-signed sample spokes against the isolated development authority (SRV-01, TRUST-13) and does not enable production spokes.

## M3b - Spoke native services (first real app: ArcoreEstate)

Full applications keep their backend logic in a native service reached through the Hub (see ARCHITECTURE "Spoke native services"). ArcoreEstate is the first candidate; its broad network grant for user-supplied listing-photo URLs was approved on 2026-11-13.

- [x] SVC-01 Manifest `service` declaration (plain `.exe` name, `/route/` prefixes) and the `native.service` capability, required together. Evidence: `crates/protocol/src/manifest.rs` and `http.rs` tests.
- [x] SVC-02 Start services on demand: random single-instance pipe with a current-user DACL, suspended start in a kill-on-close Job Object, child process-id match, handshake, and `service.init` with a private data folder. Evidence: `crates/hub-runtime/tests/runtime.rs` (`spoke_service_requests_restarts_and_lifetime`), `apps/hub-desktop/e2e/spoke-smoke.mjs` (36/36), 2026-11-13, Windows 11 23H2 x64. Also `crates/windows-platform/src/job.rs` tests.
- [x] SVC-03 Hub routes declared paths through a pooled broker connection. The runtime rechecks the app, grant and route, and refuses traversal. Cookies and origin are stripped, security headers enforced, bodies up to 16 MiB, requests concurrent (`crates/ipc/src/mux.rs`). Evidence: `crates/hub-runtime/tests/runtime.rs` (`spoke_service_requests_restarts_and_lifetime`), `apps/hub-desktop/e2e/spoke-smoke.mjs` (36/36), 2026-11-13, Windows 11 23H2 x64.
- [x] SVC-04 Restart after a crash with data intact, refuse crash loops (3 starts per minute), and stop services with the runtime even when it is killed outright. Evidence: `crates/hub-runtime/tests/runtime.rs` (`spoke_service_requests_restarts_and_lifetime`), `apps/hub-desktop/e2e/spoke-smoke.mjs` (36/36), 2026-11-13, Windows 11 23H2 x64.
- [ ] SVC-05 Service network access under `network.fetch`: exact-origin rules plus an explicit broad-download grant for user-supplied URLs, with redirect, private-address and size limits (shares SEC-05).
- [x] SVC-06 SQLCipher for service databases: for `local_encrypted` spokes the runtime passes a 256-bit key in `service.init` (memory only, redacted from logs), sealed with DPAPI in `apps\<app>\service-key`, outside the service folder. Hub and service link their own SQLCipher in separate processes, so their rusqlite versions need not match. Evidence: ArcoreEstate `desktop/hub-service/hub-smoke.mjs` (10/10) and `cargo test` in that folder (SQLCipher at rest), `crates/storage/src/tests.rs`, 2026-11-13, Windows 11 23H2 x64.
- [ ] SVC-07 Hub-held secrets for services (for example AI provider keys), DPAPI-protected, never in the app database or share bundles.
- [ ] SVC-08 `files.save` and `shell.open_url` capabilities: downloads to a user-chosen or Downloads folder, external links in the system browser.
- [ ] SVC-09 Restricted service processes (token, filesystem, network), shared with JOB-06.
- [ ] SVC-10 *(in progress on ArcoreEstate branch `hub-spoke`: pipe entry (`hub-service`), Hub-mode request handling, SQLCipher database, package script and Hub smoke test done. Not yet done: consented import of existing desktop data, bundled fonts in place of Google Fonts, and a parity harness run.)* Port ArcoreEstate: pipe entry beside its TCP server, Hub-mode request authentication in place of the session cookie and CSRF, SQLCipher, consented one-time import of the existing database and `media/`, CSP compatibility of the React build, and the parity harness still passing.
- [ ] GATE-15 *(partial: app shell, sign-in, property create/list, deep-route reload and encryption at rest pass in the real Hub (10/10); parity harness and data import pending)* ArcoreEstate runs as a Hub spoke on Windows: parity harness, data import, and its screens verified, with the exact build and playtest commands recorded.

## M3c - Portal and MCP bridge

Decided 2026-11-13: separate app windows plus a portal popup; system-wide shortcut plus tray; local MCP clients only in v1; write tools granted per tool, with every change logged and reversible.

- [x] PRT-01 Portal window (trusted Hub window): installed apps with live state (window open, service running, active jobs), search, open or focus, close. Spoke windows are denied every portal command. Evidence: `apps/hub-desktop/e2e/spoke-smoke.mjs` (49/49 on three consecutive runs), 2026-11-13, Windows 11 23H2 x64.
- [x] PRT-02 Open several apps at once; save, open, and delete named app groups (persisted in the Hub settings folder). Evidence: `apps/hub-desktop/e2e/spoke-smoke.mjs` (49/49 on three consecutive runs), 2026-11-13, Windows 11 23H2 x64.
- [x] PRT-03 System-wide shortcut (`Ctrl+Alt+Space`, falling back to `Ctrl+Alt+H`) and tray icon; a clear message when both are taken. On the test machine `Ctrl+Alt+Space` was taken and the fallback registered. Evidence: `apps/hub-desktop/e2e/spoke-smoke.mjs` (49/49 on three consecutive runs), 2026-11-13, Windows 11 23H2 x64. The tray menu was checked by build only, not driven by a test.
- [x] PRT-04 e2e coverage: portal state, multi-open, groups, close, Escape-to-hide, and command denial from spokes. Evidence: `apps/hub-desktop/e2e/spoke-smoke.mjs` (49/49 on three consecutive runs), 2026-11-13, Windows 11 23H2 x64.
- [ ] MCP-01 *(done except the optional MCP executable: tools with JSON schemas, `effect` and `reversible`; `mcp.expose` required together with a service; `/__arcore/` reserved from window routes. Evidence: `crates/protocol/src/manifest.rs` tests)* Manifest `mcp` declaration (tools with JSON schemas and `effect`, optional MCP executable) and the `mcp.expose` capability.
- [x] MCP-02 `arcore-hub-mcp.exe` stdio server: peer-verified runtime connection, MCP-only operations, tool listing prefixed with app names (`<app>__<tool>`), and Hub tools (`hub__list_apps`). Speaks MCP 2025-06-18, 2025-03-26 and 2024-11-05; each call uses its own connection so approvals never block listing. Evidence: `crates/hub-runtime/tests/runtime.rs` (`mcp_bridge_lists_calls_approves_logs_and_undoes`), `apps/hub-desktop/e2e/spoke-smoke.mjs` (61/61), 2026-11-13, Windows 11 23H2 x64.
- [ ] MCP-03 *(in progress: calls are forwarded to the app's service as `POST /__arcore/mcp/<tool>`; a spoke's own stdio MCP executable is not supported yet)* Forward tool calls to services (`service.mcp`) or to a spoke's own MCP executable in the same Job Object.
- [x] MCP-04 Grants: read tools on `mcp.expose`; write tools allowed or denied per tool and remembered (allow only for reversible tools); portal prompts (the portal opens itself, and the runtime starts the Hub if none is connected), Forget to revoke. Unanswered requests are denied after two minutes. Evidence: `crates/hub-runtime/tests/runtime.rs` (`mcp_bridge_lists_calls_approves_logs_and_undoes`), `apps/hub-desktop/e2e/spoke-smoke.mjs` (61/61), 2026-11-13, Windows 11 23H2 x64.
- [x] MCP-05 Activity log of every call (time, client, app, tool, effect, approval, outcome, SHA-256 argument digest; no argument values) in the encrypted runtime database `runtime\mcp.db`. Evidence: `crates/hub-runtime/tests/runtime.rs` (`mcp_bridge_lists_calls_approves_logs_and_undoes`), `apps/hub-desktop/e2e/spoke-smoke.mjs` (61/61), 2026-11-13, Windows 11 23H2 x64.
- [x] MCP-06 Reversibility: undo tokens (`POST /__arcore/mcp-undo/<tool>`) or pre-call snapshots (`/__arcore/snapshot`, `/__arcore/restore`; no snapshot means no change); writes with neither are approved call by call; Undo in the portal log, once per call. Evidence: `crates/hub-runtime/tests/runtime.rs` (`mcp_bridge_lists_calls_approves_logs_and_undoes`), `apps/hub-desktop/e2e/spoke-smoke.mjs` (61/61), 2026-11-13, Windows 11 23H2 x64.
- [ ] MCP-07 *(blocked: the server launch authority (TRUST gate) does not exist yet; MCP calls currently follow the same development grants as app windows)* Calls require the same launch authorization and lease as opening the app.
- [x] MCP-08 *(ArcoreEstate, branch `hub-spoke`: list/get/analyze/portfolio reads; create_property and update_property writes with undo tokens. Undo refuses when the property changed after the agent's call (its `updated_at` moved on) rather than using the audit history. The ArcoreFleet gateway has no per-app tool definitions to match (it offers generic list_endpoints/describe_endpoint/call_api), so these tools are curated for the desktop. Evidence: `desktop/hub-service` unit tests (6) and `hub-smoke.mjs` (16/16) against ArcoreHub dc42793, 2026-11-13, Windows 11 23H2 x64.)* ArcoreEstate tools over its `/api` routes, matching the ArcoreFleet gateway's tool definitions where possible, with undo via its audit history.
- [ ] GATE-16 *(passing for list, call, approve, deny, remembered allow/deny, revoke, unreversible-write approval, logging and undo with the Sample Tasks fixture; waits on MCP-07 and ArcoreEstate tools (MCP-08))* An MCP client lists, calls, and undoes app tools. Denied, ungranted, and unreversible writes behave as specified, and the log is complete.

## M4 - Signed packages and update lifecycle

Dependencies: M3 and approved signing/migration contracts.

- [ ] PKG-01 Define catalog/package signing, trusted publishers, key rotation/revocation, freshness, and authorized downgrade policy, using the TUF-compatible roles of TRUST-05.
- [ ] PKG-02 Implement manifest validation, digest/signature verification, and minimum Hub/runtime compatibility checks.
- [ ] PKG-03 Stage downloads and reject invalid archive paths, links, excessive expansion, file counts, and oversized files.
- [ ] PKG-04 Install immutable versioned packages and track installation/activation state durably.
- [ ] PKG-05 Drain incompatible work and coordinate migration, backup, activation, and health checks.
- [ ] PKG-06 Keep a known-good version and block schema-incompatible rollback; document restore consequences and data-loss boundaries.
- [ ] PKG-07 Require new permission grants before activating an update that expands access.
- [ ] PKG-08 Coordinate desktop/runtime updates and provide an urgent security release path.
- [ ] GATE-07 Reject tampered, expired, incompatible, replayed, and unauthorized-downgrade metadata/packages.
- [ ] GATE-08 Interrupt download, extraction, migration, and activation; verify recovery to a usable installation and consistent data.
- [ ] GATE-09 Demonstrate compatible rollback and rejection of incompatible rollback using realistic schema changes.

## M5 - Accounts, entitlements, and cloud storage

Dependencies: M4. Cloud provider and synchronization choices must be recorded first.

- [ ] CLD-01 Select identity, package delivery, and storage providers (hosting decided: owner-managed k3s cluster); document service boundaries and tenant isolation.
- [ ] AUTH-01 Implement login/logout, session renewal, and credential protection without exposing tokens to WebViews.
- [ ] AUTH-02 Implement user-facing device enrollment, replacement, recovery, and revocation flows on top of TRUST-07 device keys and SRV-02.
- [ ] AUTH-03 Define signed entitlement lease validation, expiration, and clock anomalies; offline launch stays disabled per the baseline, and local data remains exportable through Hub-owned flows.
- [ ] AUTH-04 Enforce cloud access server-side and distinguish package authenticity from local license enforcement limitations.
- [ ] AUTH-05 Isolate credentials, databases, job queues, and events across account switching; define in-flight job behavior.
- [ ] SYNC-01 Select and validate one synchronization adapter; state offline-read and offline-write capabilities separately.
- [ ] SYNC-02 Define conflict handling, deletion propagation, retry/idempotency, schema evolution, and sync status presentation.
- [ ] SYNC-03 Implement only the validated sync semantics behind the storage contract.
- [ ] GATE-10 Verify offline startup (Hub opens, spoke launch denied with a clear message, local data export works), expired lease, revoked device, logout, token expiry, and account switching.
- [ ] GATE-11 Verify network loss during writes/sync and prove account/tenant isolation on both client and server.

## M6 - Windows release readiness

Dependencies: applicable M1-M5 gates and the required security gate. Because spoke launch requires online server authorization, a release that runs production spokes cannot defer the authority service, accounts, or device enrollment (CLD-01, AUTH-01 to AUTH-05, SRV-*). It may defer synchronization (SYNC-*) explicitly. A fully local release without an authority would contradict [SECURITY.md](SECURITY.md) and needs a recorded decision changing the invariant.

- [ ] REL-01 Package one generic ArcoreHub installer and launch entry with the chosen per-user installation behavior and WebView prerequisites, published as a GitHub release and configured by a server-issued profile (SRV-09 to SRV-11).
- [ ] REL-02 Define executable/installer signing, provenance, release versioning, and reproducible build expectations.
- [ ] REL-03 Test clean install, upgrade, repair, and uninstall; preserve or remove user data according to an explicit choice.
- [ ] REL-04 Verify standard-user operation, multiple Windows users, locked sessions, logout, reboot, and startup preference behavior.
- [ ] REL-05 Test keyboard navigation, focus, accessible labels, display scaling, and usable error/recovery flows.
- [ ] REL-06 Set and measure startup, idle CPU/memory, job throughput, and package-size budgets on representative hardware.
- [ ] REL-07 Provide permission management, background-job status, data export/recovery, and redacted support diagnostics.
- [ ] REL-08 Record dependency/security review results and remaining release risks with owners.
- [ ] GATE-12 Publish release evidence for all selected milestone gates; list deferred capabilities explicitly.

## Required security gate - configured server authority

Dependencies: resolve trust/enrollment design in M0; implement with M1-M4. These requirements override any sequencing that would otherwise defer execution authorization to M5. Before this gate passes, use only explicitly isolated development fixtures; do not enable production or network-delivered executable spokes. See [Security and server trust](SECURITY.md).

- [ ] TRUST-01 *(in progress: development authority `arcore-dev` (tenant arecorellc) with its root in `crates/trust/roots/dev-root.json`; root private key kept on the owner's machine outside every repository; production root waits on the key ceremony)* Record canonical authority origin/ID, tenant scope, independently authenticated bootstrap roots, and enrollment/change ownership.
- [ ] TRUST-02 *(in progress: `crates/trust` verifies root -> delegation -> signed configuration with hostname-or-IP endpoints, version rollback refusal, private-address opt-in and dev/prod separation; the runtime stores it encrypted and changes it only through signed refreshes or a user-confirmed import. Development builds also honour `ARCORE_DEV_TEST_ROOT` for tests (compiled out of production). Evidence: `crates/trust` tests (11, including a portal-signed fixture), `crates/hub-runtime/tests/runtime.rs` (`authority_import_check_refresh_and_rejections`), 2026-11-13, Windows 11 23H2 x64)* Implement signed, versioned authority configuration with a configurable hostname-or-IP endpoint and port; deny spoke, environment, deep-link, ordinary IPC, and unsigned local endpoint overrides.
- [ ] TRUST-03 *(in progress: pinned TLS client (`crates/hub-runtime/src/pinned.rs`): SPKI pins, certificate validity, exact DNS/IP SAN, TLS 1.2+, no redirects, bounded responses; proxy and revocation policy not reviewed yet. Evidence: authority integration test (pin mismatch and wrong-name refusals), 2026-11-13, Windows 11 23H2 x64)* Enforce certificate/hostname validation, protocol minimums, exact origins, control-plane SPKI pins, redirect restrictions, and reviewed proxy/revocation behavior.
- [ ] TRUST-04 Implement authenticated root/key/pin rotation, backup pins, revocation, and recovery without disabling verification.
- [ ] TRUST-05 Validate release metadata using maintained TUF-compatible verification; separate root, release, launch, and device keys and roles.
- [ ] TRUST-06 Specify and verify signed grants binding authority, audience, account, device, action, exact content/manifest digests, capabilities, freshness, policy, and challenge.
- [ ] TRUST-07 Implement device proof of possession and protected private-key storage; keep tokens/keys out of WebViews.
- [ ] TRUST-08 Atomically consume online launch grants, reject replay, issue scoped runtime sessions, and validate them at every privileged operation/job dispatch.
- [ ] TRUST-09 Implement online-only launch baseline and bounded session renewal/revocation; resolve proposed durations and safe job shutdown behavior.
- [ ] TRUST-10 Cover cached apps, migrations, workers, restarts, and rollback with the same execution-authorization gate and actual-byte verification.
- [ ] TRUST-11 Prevent executable remote modules/scripts and time-of-check/time-of-use package substitution.
- [ ] TRUST-12 Authenticate local broker/runtime bootstrap, reject remote pipe clients and pipe squatting, and verify peer/session identity beyond same-user ACLs.
- [ ] TRUST-13 Isolate development trust/configuration and remove production verification bypasses.
- [ ] TRUST-14 Add redacted authorization/denial audit events and signing-key compromise response procedures.

Server side (the TRUST items above are client enforcement; these provide the authority they verify):

- [ ] SRV-01 *(in progress: the development authority is built into ArcoreFleet's portal (`portal/hubauthority`, branch feat/hub-authority): signed configuration publishing and profile download. Device enrollment, release approval and launch grants remain)* Build an isolated development authority (separate roots, origin, keys, and visibly marked builds) that issues device enrollment, release approval, and launch grants for sample spokes. Needed from M2.
- [ ] SRV-02 Implement production device enrollment, proof-of-possession verification, and device/account revocation.
- [ ] SRV-03 Implement release approval: publisher onboarding, exact-digest targets metadata, and offline/threshold root and release signing ceremonies.
- [ ] SRV-04 Implement the online launch signer: challenge-bound single-use grants, policy evaluation, replay tracking, and session lease issuance/renewal/revocation.
- [ ] SRV-05 Operate signing keys in managed key protection with role and environment separation, audit logging, monitoring, and emergency revocation.
- [ ] SRV-06 Define availability targets and outage behavior, since authority downtime blocks all new launches.
- [ ] SRV-07 *(in progress: ArcoreFleet `portal/k3s/hub-authority.yaml` runs the control plane from the portal image with its own pinned TLS key (NodePort 30443, tailnet). Deployed to the development cluster, and version 1 published. From the node, the pinned fetch succeeds, a wrong pin is refused, and the certificate SAN is the tailnet name. The served profile verifies against the embedded development root)* Package the authority as containers plus k3s manifests (TLS via a pinned certificate, secrets outside the repo) so it can be redeployed on another cluster or later on a client's own cluster.
- [ ] SRV-09 *(in progress: `/hub/` in the Arcore Portal (behind Cloudflare Access): admins publish signed configuration versions, users download `.arcoreprofile`; pre-provisioning tokens and the device list remain)* Portal profile issuance: authenticated page that downloads a signed `.arcoreprofile` (public config only, signed with a root-delegated configuration key), optional single-use pre-provisioning tokens, and a device list with revocation in the account.
- [ ] SRV-10 Release pipeline in the public `ArcoreHub-releases` repo: check out the private source with a read-only deploy key, build the generic installer with the owner root public key embedded, Authenticode-sign it through OIDC-federated Azure Trusted Signing (no key in secrets), publish attestations and digests, gate with a required-reviewer environment, and keep the root private key offline.
- [ ] SRV-11 *(in progress: profile import with preview and confirmation, `ArcoreHub.exe <file>.arcoreprofile` hand-off, signature/chain and pin verification, Server card with check, refresh and remove; browser sign-in and device enrollment remain)* Hub first run: profile file association and import, signature/chain and pin verification, browser sign-in (authorization code with PKCE), local device-key generation and enrollment, and clear handling of rejected, already-enrolled, and expired-token cases.
- [ ] SRV-08 *(in progress: a signed refresh that moves the endpoint and pins is accepted, and rollback, tampering, unpinned keys and wrong names are refused (authority integration test); verified again end to end with the real development keys against the portal's control-plane code served locally over TLS, 2026-11-13, Windows 11 23H2 x64. On the cluster, the served v1 profile verifies; a Hub-to-cluster check from this PC is blocked by a Tailscale ACL (tag:cloud is not visible to this device))* Verify endpoint changes: moving the authority to a new hostname or IP through signed configuration works, and an unsigned or spoofed endpoint is rejected (add to GATE-13).
- [ ] GATE-13 Automate modified-installer, phishing/foreign-root profile, copied profile without sign-in, reused/expired pre-provisioning token, MITM, wrong-authority, token replay, device/account mismatch, stale metadata, tampered cache, pipe spoofing, and unauthorized executable-content denial tests.
- [ ] GATE-14 Demonstrate legitimate key/pin rotation, revocation, server outage behavior, and trusted recovery on supported Windows configurations.

## Optional extensions - require scope approval

These are not blockers for the local Hub milestone or local-only release.

- [ ] OPT-01 Remote jobs: define device targeting, outbound authenticated transport, scoped authorization, durable acknowledgements, replay protection, and revocation.
- [ ] OPT-02 AI tools: route validated tool calls through existing capabilities/jobs and define approval policies for sensitive operations.
- [ ] OPT-03 Windows service: document the specific logged-out or privileged requirement before adding a narrowly scoped service interface.
- [ ] OPT-04 Validate each selected extension's isolation, audit trail, failure recovery, and user controls before release.

## Safe updates and optional encryption (2026-11-13)

See [SAFE_UPDATES.md](SAFE_UPDATES.md) for the agreed behavior and exact implementation limits.

- [ ] UPD-01 Runtime global maintenance gate now drains managed storage and refuses protection mutations while jobs run. Native services, API/MCP adapters, blob snapshots and affected-app-only coordination remain.
- [ ] UPD-02 Candidate preparation foundation implemented in storage/update.rs: consistent export, checksummed transactional migrations, integrity checks, writer lock and source preservation. Durable database-generation activation is implemented. Package authentication and blob snapshot coordination remain.
- [ ] UPD-03 Database generation/package-digest/key selection and process-crash recovery implemented in storage/activation.rs. Actual executable-package activation and coordinated blob/backend switching remain; never restore old data after accepting new writes.
- [ ] ENC-01 Recovery wrapping and saved-code/acknowledgment verification implemented in storage/recovery.rs. Trusted save/verify/acknowledge and recover-access screens plus Hub-only runtime IPC implemented. Complete portable backup import and native backend integration remain.
- [ ] ENC-02 Hub-managed apps now default to standard storage and support explicit encryption/conversion through the coordinator, preserving existing encryption and prior snapshots. Native backend adapters remain; warnings cover retained plaintext and old encrypted backups.
- [ ] ENC-03 Exercise recovery on a second Windows account/device and production DPAPI resealing; offline portable unwrap is unit-tested.
- [ ] CHN-01 Hub per-app Stable/Preview/Beta preference selector and schema-range contracts implemented. Authority/account scoping and installed-versus-desired version UI remain.
- [ ] CHN-02 Publish three signed current channel heads on the server; retain packages referenced by recovery/migration/active clients separately.
- [ ] CHN-03 Connect channel preferences to authorized downloads and safe activation; block incompatible downgrades.
- [ ] UPD-04 Automate disk-full, interrupted export/activation, missing-key and post-update-write recovery cases. Tests cover failed migration/validation, conversion, recovery wrapping, writer exclusion, four process-exit checkpoints, missing-local-key recovery through the UI, and post-activation writes. Disk-full and physical power-cut injection remain.

## Evidence record format

For each completed gate, record:

- Gate ID and implementation commit or pull request.
- Windows version, architecture, dependency versions, and tested configuration.
- Test command or manual reproduction steps and observed result.
- Relevant logs/screenshots with secrets removed.
- Known limitations, follow-up issue, and owner when applicable.

