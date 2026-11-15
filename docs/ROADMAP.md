# Implementation roadmap

Status: planning only, revised 2026-11-12. No application code or service has been installed.

| Phase | Deliverable | Exit condition |
|---|---|---|
| 1. Contracts | Threat model, manifest schema, IPC protocol, lifecycle rules, authority trust/enrollment design | Ownership and trust boundaries are unambiguous |
| 2. Local vertical slice | ArcoreHub interface, internal Hub runtime, two sample spokes, encrypted local storage, development authority fixture | Spokes cannot access each other's data or capabilities |
| 3. Durable execution | Jobs, cancellation, worker restrictions, recovery | Jobs survive Hub window closure and recover safely after runtime crashes |
| 4. Package lifecycle | Signed install, migration, activation, rollback, execution authorization gate | Interrupted updates preserve usable installation and data; unauthorized content never executes |
| 5. Accounts and cloud | Production authority service, login, device enrollment, sessions/leases, selected sync adapter | Offline denial, logout, revocation, and account switching are tested |
| 6. Optional extensions | Remote jobs, AI tools, machine service | Each has explicit permissions and independently tested boundaries |

The configured server authority ([security design](SECURITY.md)) is not a phase-5 add-on. Its trust design is settled in phase 1, a clearly isolated development authority is used from phase 2, and the client-side authorization gate is complete by the end of phase 4. Because launch requires online authorization, any release that runs production spokes needs the production authority service from phase 5; only synchronization can be deferred.

## First milestone

Two spokes share one per-user Hub runtime, use isolated databases, and can submit a background job that survives closing the Hub window.

Acceptance checks:

- One ArcoreHub launch entry opens the Hub and lets the user select either spoke.
- Internal runtime startup requires no separate application selection.
- Background mode and Exit ArcoreHub have explicit, consistent job behavior.
- Spoofed spoke identity and cross-spoke storage access are denied.
- A second runtime instance cannot take ownership of live databases.
- Closing and reopening the Hub window reconnects to the existing job.
- A Hub runtime crash leaves a recoverable job record without blindly repeating external effects.
- Cancellation produces an accurate terminal state and cleans up owned temporary resources.
- Logs contain useful request and job IDs without credentials or sensitive payloads.

The first milestone runs only development-signed sample spokes against the development authority fixture. It is not a production or network-delivered spoke release.

## Release validation priorities

Exercise tampered packages, archive traversal, incompatible protocols, interrupted migration, schema-incompatible rollback, permission expansion, account switching, expired leases, disk-full conditions, network loss, and the server-trust threat table (GATE-13/GATE-14). Prove denied operations as well as successful paths.

## Proposed implementation layout

```text
apps/hub-desktop/
crates/hub-runtime/
crates/protocol/
crates/policy/
crates/storage/
crates/packages/
crates/jobs/
crates/windows-platform/
crates/trust/              # authority config, metadata, grants, device proof
services/authority/        # control plane: enrollment, release approval, grants
services/authority-dev/    # isolated development authority fixture
spokes/sample-notes/
spokes/sample-jobs/
tests/integration/
tests/security/            # GATE-13 negative tests
docs/
```

This layout is a proposal; only the planning documents exist currently.

