# ArcoreHub application architecture

Status: proposed baseline, 2026-11-12. This plan extends the supplied Hub & Spoke Architecture reference; recommendations are not yet implementation commitments.

## System structure

ArcoreHub is the Windows application the user installs, selects, and launches. It presents the launcher and available spoke applications. Its internal Hub runtime owns durable work and data; its desktop interface owns windows and user interaction. Spokes are separately packaged applications opened through ArcoreHub.

```mermaid
flowchart TB
    Cloud[Configured authority: identity, entitlements, release approval, launch grants] <-->|Outbound pinned HTTPS| Runtime
    Packages[Signed package storage] --> Runtime
    Hub[Hub desktop interface] --> Broker[Rust capability broker]
    Spokes[Spoke WebViews] --> Broker
    Broker <-->|Authenticated local IPC| Runtime[Internal Hub runtime]
    Runtime --> Data[Per-account, per-spoke storage]
    Runtime --> Workers[Restricted worker processes]
    Runtime -.-> Service[Optional Windows service]
```

| Component | Responsibility | Boundary |
|---|---|---|
| Hub desktop interface | Launcher, windows, settings, permissions UI, notifications | Closing its window can leave accepted background jobs running |
| Capability broker | Trusted WebView identity, request validation, delegated permissions | JavaScript cannot choose caller identity |
| Hub runtime | Storage, credentials, packages, jobs, synchronization | Signed-in user's permissions |
| Workers | Heavy processing and approved tool execution | Separate processes with explicit access and resource limits |
| Cloud control plane (configured authority) | Accounts, devices, entitlements, release approval, launch grants, sessions, revocation | Sole execution authority; cloud access is enforced server-side |
| Optional service | Logged-out processing or narrowly defined machine operations | Separate privilege and installation boundary |

## Product experience

- One product name, installer, and launch entry: ArcoreHub.
- Customers install ArcoreHub from a public GitHub release, open a signed authority profile downloaded from the server portal, and sign in. They never configure keys or server addresses. See [distribution](SECURITY.md#distribution-github-installer-plus-server-issued-authority-profile).
- Users select spoke applications inside the Hub.
- Background components are internal Hub infrastructure, not a separate agent application.
- Closing the window may keep jobs running when background mode is enabled; a tray entry exposes status and reopens the Hub.
- Exit ArcoreHub is distinct from closing its window and must explain active jobs, offering to wait or cancel safely.
- Remote execution and AI tools remain optional capabilities, not implied by the application name.

## Windows process model

The user launches ArcoreHub.exe. It starts or reconnects to a single-instance, per-user Hub runtime. A separate arcore-hub-runtime.exe helper is an internal implementation option for durable background work, not a separately selected product. Use Rust for the runtime and shared contracts; Tauri is the proposed desktop interface. Start-at-sign-in is an optional user setting.

The runtime provides a durable job journal, cancellation, crash recovery, scoped storage, credential handling, verified package installation, health reporting, and redacted logs.

Use a local named pipe with explicit access controls, peer validation, and protocol negotiation. A pipe name is not authentication. Bind broker connections to the intended user and session, and authenticate delegated spoke requests. Do not expose an unauthenticated localhost control API.

Desktop automation belongs in the signed-in user's session. Add a Windows service only when a concrete requirement needs execution before login, after logout, or narrowly scoped machine privileges. A service must not execute arbitrary spoke commands as SYSTEM.

## Multiple applications and the portal

Each app opens in its own window, one per app; opening an app that is already open focuses its window. Any number of apps can be open at once. They share one runtime, and each keeps its own WebView data, app storage (optionally encrypted), backend process, and jobs.

The **portal** is a small, trusted Hub window for moving between them (decided 2026-11-13):

- **Opening it:** a system-wide shortcut, the tray icon, or the Hub window. The Hub registers `Ctrl+Alt+Space` or, if another program owns it, `Ctrl+Alt+H`, and shows the one it got. If both are taken it says so, and the tray still works.
- **Closing the Hub window** keeps ArcoreHub in the tray, so the portal and running apps stay reachable; "Quit ArcoreHub" in the tray exits. This is interim until the close prompt and background-mode setting (HUB-03).
- **What it shows:** installed apps with live state: window open, backend running, jobs active.
- **What it does:** search, then open or focus an app; select several and open them together; close an app's window; save named groups of apps and open a group in one step.
- **What it is not:** it never displays spoke content and holds only Hub permissions.
- **Approvals:** MCP approval prompts and the agent activity log (below) appear in the portal.

A single tabbed window was considered and deferred. Tauri's multi-webview windows are still marked unstable, and separate windows keep the per-app isolation already proven by the e2e tests.

## Proposed bundled shared apps

Product direction discussed 2026-11-13: bundled apps should be useful building blocks for other installed apps, rather than only sample demonstrations. The existing Sample Notes and Sample Tasks remain development fixtures, not finished bundled products.

- **Notes:** reusable notes, tagging and links to records owned by other apps.
- **Contacts & Organizations:** a basic CRM/contact directory with people, organizations, contact methods and relationships. Sales pipelines and campaign automation are later extensions.
- **Tasks:** assignments, due dates, status and links back to the originating app/record.

Each app owns its database and exposes a small versioned API through the runtime. Other apps may link to or request operations on records only through explicit user-granted scopes; they never receive direct database access or another app's encryption key. Bundling does not implicitly grant data sharing. Read, create and update permissions must be independently expressible and revocable.

References use stable authority/account/app/record identities that survive ordinary updates and backup restoration. A cross-authority/account import requires explicit identity mapping. Resolve missing/unavailable targets without deleting source records. Core apps must remain independently usable; other apps should handle a missing optional integration gracefully.

Update compatibility must include app-to-app API versions, not just database schemas. Selecting Beta for Contacts must not silently break a Stable estate app. Check dependent clients before activation, retain compatible APIs during the transition, and use resumable/idempotent operations for multi-app workflows. Cross-app actions do not imply an atomic transaction across separate databases. Define coordinated snapshots for backups that need consistent linked records.

This is a proposed product/API boundary; no CRM or cross-app data API is implemented yet.

## MCP bridge

Agents register **one** MCP server: ArcoreHub's. Apps never expose MCP servers of their own to the machine.

```text
MCP client (Claude Desktop, Claude Code, ...)
   └─stdio─▶ arcore-hub-mcp.exe ──verified runtime pipe──▶ runtime ──service link──▶ app service (tools)
```

- **Transport (v1, decided):** local only. Clients launch `arcore-hub-mcp.exe`, which connects to the runtime like the Hub does, so no network port is opened. Remote callers, such as the ArcoreFleet gateway in the cluster, belong to OPT-01 and are out of v1.
- **Tools:** a spoke declares its tools in the manifest (`mcp.tools`, each with a JSON schema and `effect`: `read` or `write`) and requests `mcp.expose`. The runtime lists them prefixed with the app's name, for example `arcoreestate.list_properties`, and forwards calls over the existing service link (`service.mcp`). A spoke whose program already speaks MCP over stdio can name it as an MCP executable instead; the runtime runs it in the same Job Object and relays to it.
- **Hub tools:** a few tools of the Hub's own, such as listing apps, opening an app, and showing status.
- **Grants (decided):** read tools run once the app's `mcp.expose` is granted. Write tools are granted **per tool**: allowed once and remembered, or denied.
- **Logging:** every call, read or write, is logged with time, client, app, tool, outcome, and argument digest. Arguments themselves are not logged.
- **Reversibility:** a write tool may hold a remembered grant only if it is reversible in one of two ways. Either the app returns an undo token that the Hub can later redeem through `service.mcp_undo`, or the app takes a snapshot before the call (`service.snapshot`) that can be restored. A write tool with neither is approved call by call.
- **Undo:** the activity log in the portal offers Undo for each reversible write.
- **Implementation:** apps implement tools as ordinary HTTP handlers at `POST /__arcore/mcp/<tool>`, returning `{ "text", "structured", "undo_token" }`. Undo endpoints are `/__arcore/mcp-undo/<tool>`, and snapshots are `/__arcore/snapshot` and `/__arcore/restore`. `/__arcore/` can never be a window route, so only the runtime reaches these paths. Grants and the activity log live in the encrypted runtime database `runtime\mcp.db`.
- **Approvals:** the portal opens on its Agents tab when a request arrives. If no Hub is running, the runtime starts one. An unanswered request is denied after two minutes, and the agent is told why.
- **Same rules as the app:** MCP calls count as using the app. They need the same server launch authorization and lease as opening its window, and they stop when the lease ends.

## Configured server execution authority

The configured application server is the sole authority permitted to authorize spokes within the official runtime. Implement the [security and server trust design](SECURITY.md) before enabling production or network-delivered spokes.

For v1 the project owner runs the authority on a self-managed k3s cluster, and that is the only server interface. Its endpoint can be configured as a hostname or IP address through signed authority configuration, so moving the cluster needs no rebuild. Trust is anchored in the authority's keys, not its address. Client-managed authorities are a planned future deployment of the same stack (see [Authority deployment](SECURITY.md#authority-deployment-and-endpoint-configuration)).

Bind server identity to authenticated origin and signing roots. Require validated TLS with managed control-plane public-key pins, approved release metadata, and a device/account-bound execution grant for the exact app digest and capabilities. A package signature or CDN download alone never authorizes execution. Verify cached content and enforce the same gate for launch, migration, worker execution, and resume.

The proposed baseline requires fresh online launch authorization and bounded renewable session leases. Offline launch requires a separately approved explicit policy; local storage availability does not imply permission to launch offline. Server authorization does not itself enable unsolicited remote launches. Runtime checks supplement, and cannot replace, server-side access control on a compromised local machine.

## Capability contract

The signed spoke manifest declares:

- Stable application ID, publisher, version, and package digest.
- Supported Hub and runtime protocol versions.
- Required and optional capabilities.
- Storage adapter and schema version.
- Network destinations and permitted operations.
- Background job types and resource limits.
- An optional native service: its program and the request paths it owns.
- Migration compatibility and rollback policy.

Effective permissions are the intersection of manifest request, user grant, organization policy, and current entitlement. Permission expansion during an update requires a new grant rather than silent inheritance.

Each request includes a request ID, protocol version, operation, deadline, and validated payload. The broker derives identity from its trusted WebView registration. The runtime validates the delegated scope again. Define bounded payloads, structured errors, cancellation, and event subscriptions.

Keep the reference's storage, network, blob, and auth capability families, but add explicit transactions and job lifecycle operations. Avoid freezing the API at exactly five functions.

Tauri application commands require explicit permission configuration and cross-spoke denial tests. Isolate spoke origins and prevent navigation to remote content from retaining native privileges. Network permissions must cover redirects and prevent credential forwarding to unintended origins.

## Storage

Make the runtime the sole owner of application database connections. Shells and workers use its API.

Logical directory structure:

```text
Arcore/
  runtime/
  authorities/<authority-id>/
    trust/                       # versioned, rollback-protected trust metadata
    packages/<content-digest>/   # immutable, content-addressed
    accounts/<account>/
      device/                    # enrollment state; private key stays in Windows key storage
      apps/<app>/
        database/
        blobs/
        cache/
        backups/
  logs/
```

The layout implemented today, and how the Hub accounts for the space each part uses, is in [Development](DEVELOPMENT.md#app-storage-layout-and-the-storage-card).

Everything is namespaced by authority and account, as the [security design](SECURITY.md) requires; changing authority never reuses another authority's packages, grants, or device identity. Packages are stored by content digest so verified bytes cannot be swapped at a mutable version path; an index maps app/version to digest.

Offer optional encryption for app databases, with standard storage as the default for new setup and explicit recovery-key verification and acknowledgment before encryption is enabled. Preserve existing encrypted data until an explicit conversion. Credentials stay protected independently. See [safe updates and recovery](SAFE_UPDATES.md) for the agreed policy and implementation status. Define storage adapters rather than assuming SQLCipher and libSQL share driver, authorizer, encryption, or migration behavior.

Local SQL access must be scoped to one database, use bound parameters, disable extension loading and cross-database attachment, constrain administrative operations, and enforce query/result limits. Apply suitable equivalent controls in each remote adapter.

Protect keys with Windows user-bound credential protection. Define key recovery, rotation, account switching, and backup restoration before production. Database encryption does not encrypt blobs, logs, or backups automatically.

Treat offline reads and offline writes as separate capabilities. Cloud-forwarded writes do not establish offline editing. A synchronization design must define conflict handling, deletion propagation, retries, and account isolation.

## Jobs and execution

Persist the lifecycle:

```text
queued -> running -> succeeded / failed / cancelled
                  -> interrupted -> reconciled or retried
```

Jobs include account and spoke identity, job type, validated parameters, idempotency key, attempt number, timestamps, deadline, progress, and output references. Persist checkpoints and distinguish retryable failures from permanent failures.

After a crash, reconcile external side effects before retrying uploads, file changes, or other non-idempotent operations. Do not promise exactly-once execution. Cancellation is cooperative first, with bounded process termination where safe.

Job dispatch and resumption require a valid session authorization lease (see [Security](SECURITY.md)). With the proposed five-minute lease, a background job loses authorization shortly after network loss, revocation, or a reboot without connectivity. Each job type must therefore declare checkpoint-and-suspend behavior on lease expiry and resume only after fresh authorization. The UI must present "suspended: authorization required" as distinct from failure. Lease duration, grace for brief network drops, and per-job behavior are open decisions (DEC-03, TRUST-09).

Use separate workers for expensive or risky operations. A child process alone is not a sandbox: define the actual Windows token, filesystem, network, and process restrictions for each worker class.

## Spoke native services

Some spokes are full applications with their own backend logic, which would be wrong to rewrite as page JavaScript over raw SQL. The first is ArcoreEstate: an axum server of roughly 19,500 lines with a React frontend that calls a relative `/api`. A spoke can therefore declare a **service**: a native program in its package plus the path prefixes it owns.

```text
spoke window ──fetch /api/..──▶ Hub (spoke protocol) ──spoke.http──▶ runtime ──service.http──▶ service program
             ◀──── response, Hub security headers ◀──────────────────────── HTTP envelope ◀─────
```

```json
"capabilities": { "required": ["native.service"] },
"service": { "executable": "estate-api.exe", "routes": ["/api/", "/media/"] }
```

- **Routing.** Requests whose path starts with a declared route go to the service, in any method. Everything else is a static package asset, GET only. The page needs no SDK and no address: `fetch("/api/...")` works because the spoke origin is served by the Hub itself (CSP `connect-src 'self'`).
- **Lifecycle.** The runtime starts the service on the first request and keeps it while the runtime runs. A crashed service restarts on the next request, at most three times a minute. Services are in the runtime's kill-on-close Job Object, so they never outlive it. They do not keep the runtime alive; durable work belongs in jobs.
- **Connection.** Each service gets a fresh, randomly named pipe that only it can answer: the runtime verifies the connecting process id is the child it started. Requests are multiplexed, so a slow call does not block others. The Hub uses a separate pool of runtime connections for service traffic, so API calls never queue behind asset loads or each other.
- **Envelope.** Method, path and query, filtered headers, and a base64 body of up to 16 MiB each way. Cookies, origin and referrer never reach the service; the Hub's CSP and security headers always replace the service's. Identity is not a header: the service is told its app id once, at start (`service.init`), together with its private data folder `<account>\apps\<app_id>\service`.
- **SDK.** `crates/spoke-service` serves any `tower` service, such as an `axum::Router`, so an existing axum backend needs only a different entry point. The plain TCP mode can stay for development and parity testing.
- **Storage key.** A spoke that declares `local_encrypted` storage gets a 256-bit database key in `service.init`. The runtime keeps it sealed with DPAPI outside the service's folder.
- **Host and routes.** Every request carries `Host: spoke.localhost`, so absolute URLs a service builds point back to its window. Extension-less paths load `index.html`, so a single-page app's client-side routes survive a reload.
- **Not yet.** Services still run with the user's rights (shared with JOB-06 worker restrictions). Their network, secrets, file saving, and link opening come next (SVC-05, SVC-07, SVC-08).

## Packaging and updates

The detailed [safe update, recovery and release-channel plan](SAFE_UPDATES.md) governs this sequence. Maintain Stable, Preview and Beta as three selectable current server release heads per app, separate from recovery retention. Switching channels must pass schema read/write compatibility checks and never silently restore older data.

1. Verify signed catalog metadata, freshness, and compatibility.
2. Download and verify the package signature and digest.
3. Extract into staging with traversal, link, size, and file-count protections.
4. Validate migrations and create a recoverable backup where required.
5. Activate at a safe boundary after draining incompatible work.
6. Run health checks and commit activation.

Retain the previous package. Package rollback is permitted only when its schema remains compatible. Prefer additive migrations and delay destructive cleanup. Use signed authorization for emergency downgrades and maintain a key rotation/revocation policy.

Hub and runtime releases need protocol compatibility negotiation and coordinated activation. Plan regular releases plus an urgent security path; do not promise a fixed quarterly-only binary schedule.

## Identity and licensing

Prefer enrolled device keys with explicit replacement and recovery over hard dependence on a hardware UUID. Keep credentials out of WebView memory. Define lease expiration, clock anomalies, logout, device revocation, and local-data export behavior. Offline *launch* is disabled in the baseline; any offline grace applies only to an already-running session within its bounded lease. Local data stays readable or exportable through Hub-owned flows (not spoke execution) when authorization is unavailable, subject to CTR-06.

Signing proves package integrity and publisher authenticity; it does not prevent copying already downloaded paid code. Enforce cloud entitlements server-side. A locally modified open-source client cannot be assumed to enforce licensing reliably.

## Optional remote and AI execution

These are not part of the confirmed baseline. If adopted, use an outbound authenticated runtime connection, explicit device enrollment, scoped job authorization, durable delivery acknowledgement, replay protection, revocation, and local execution policy.

AI tool calls must pass through the same capability and job controls. Define approval rules for sensitive operations and separate read-only inspection from mutation. Model output must never directly become an unrestricted privileged shell command.

## Decisions still open

- Is the runtime local-only, a remote worker, or both with AI tools?
- Must jobs continue after Windows logout, or only after closing the Hub?
- Which operations require native workers or desktop automation?
- Which spokes require offline writes or shared multi-user data?
- Which cloud identity and storage providers are intended? Hosting is decided: the owner's k3s cluster.
- What are the key recovery, data retention, and paid-access expiration policies?
- How do long-running background jobs behave when the session lease expires (suspend, checkpoint, or bounded completion)?
- Is a development authority acceptable for the first milestone? (Proposed: yes, isolated as in TRUST-13.) The authority operator is decided: the project owner.

## Sources

- Original supplied reference: [Arcore Hub & Spoke Architecture](reference/Arcore-Hub-Spoke-Architecture.pdf).
- [Microsoft: named pipe security](https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-security-and-access-rights).
- [Microsoft: interactive services and Session 0](https://learn.microsoft.com/en-us/windows/win32/services/interactive-services).
- [Tauri capabilities](https://v2.tauri.app/security/capabilities/).
- [SQLCipher](https://github.com/sqlcipher/sqlcipher).
- [libSQL](https://github.com/tursodatabase/libsql).

Technical references were consulted on 2026-11-12. Exact dependency versions and platform behavior still require implementation-time validation.


