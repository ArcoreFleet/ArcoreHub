# Safe updates, recovery and release channels

Decisions agreed 2026-11-13. Implementation status is listed below; this is not a claim of zero risk or a production release gate passing.

## Data preservation contract

Preserve all acknowledged writes. Never automatically restore a pre-update snapshot after accepting new writes. Prefer compatible code rollback or forward repair. Keep the newer database for recovery even when repair fails. Schema upgrades, encryption conversions and channel switches use the same coordinator.

Pause only the affected app. Drain UI/API/MCP writes, pause and checkpoint its jobs, stop its native backend, and close every connection before activation. The runtime owns this maintenance gate; a database lock alone does not stop writes to blobs or external services. Never let each server replica or backend startup independently run destructive migrations.

## Local update sequence

1. Authenticate exact package and migration digests, authorization and protocol compatibility. Validate readable/writable schema ranges, disk budget, backup/key availability and the complete migration path.
2. Persist an update journal binding authority/account/app, source generation, target package digest, migration checksums and encryption mode. Acquire the maintenance gate.
3. Create a consistent snapshot using a tested SQLCipher-aware export. Capture related blobs, job checkpoints and recovery metadata as one app snapshot. A raw copy of a running database without its WAL is not a backup.
4. Preserve the original generation. Run contiguous numbered, checksummed migrations in transactions against a separate candidate. Persist the schema version and migration ledger in the same transaction. Large backfills need an explicitly resumable protocol.
5. Check integrity, foreign keys and app invariants, then run the candidate backend in validation mode without external effects or user writes. A successful process launch alone is insufficient.
6. Durably activate package and data generation together, with a journal from which restart can unambiguously select the committed generation. Do not treat independent directory renames or a ready marker as a complete activation protocol.
7. Reopen writes only after the activation record is durable. Preserve the prior generation for recovery and delete it only under a separate retention policy.

Before accepting writes, failure can revert package and data together. After accepting writes, permit code-only rollback only when the old backend supports the current readable AND writable schema and semantics. Otherwise repair forward or enter a recovery flow that preserves/reconciles new writes. Channel changes never reset a database or restore an old snapshot automatically.

Use expand, backfill/validate, then contract in separate releases. Delay destructive column removal and lossy transforms beyond the rollback/client compatibility window. Package version, schema version and encryption format version are independent.

## Optional app encryption and recovery

New app setup offers standard storage or encrypted storage. Encryption is opt-in; standard storage is readable to anyone who obtains the database file. Existing encrypted databases stay encrypted until the user explicitly converts them. Authentication tokens, enrollment keys and runtime credentials remain protected regardless of app storage choice.

Encrypted setup generates two independent random 256-bit secrets locally: a database key and a recovery key. DPAPI seals the working database key for this Windows profile. AES-256-GCM independently wraps that same key with the recovery key, with a fresh nonce and authenticated version + authority/account/app/database identity. The portable envelope travels with backups. The recovery key does not travel in those backups, profiles, logs or server configuration.

The trusted Hub flow must require saving the recovery key separately, re-entering it to prove possession, and explicit acknowledgment before committing encryption:

> I understand that I must keep my recovery key in a safe place, separate from my database backups. I will need it to restore encrypted data on another device. If I lose both access to this Windows account and my recovery key, ArcoreHub cannot recover my encrypted data.

On another device, unwrap using the recovery key, validate database identity and integrity, and seal the working key with that device's DPAPI. Restoration to a different authority/account requires a deliberate import flow; do not silently rewrite authenticated identity. A copied profile never supplies recovery secrets.

Recovery-key rotation creates a new wrapping envelope and requires a newly verified saved key. Old backups retain their old wrapping and need their old recovery keys unless deliberately rewrapped. Database-key rotation and encryption on/off conversion use a fresh candidate, never an in-place change to the only copy. Before encryption is enabled, tell users that retained plaintext snapshots remain readable; deletion is a separate decision and cannot promise secure erasure on SSDs. Disabling encryption does not decrypt historical backups.

## Stable, Preview and Beta

Keep three current approved release heads per app on the application server: Stable (default), Preview (early access), and Beta (testing). A channel can be empty until its first approved release. Store immutable packages by digest; channel pointers are signed, versioned metadata. Promotion can reference the same digest without rebuilding.

Users select a maintained channel per app in Hub. Persist desired channel separately from installed version/digest and active schema. Show both once a real catalog exists. The selection follows future approved releases in that channel; it is not a pin to a particular version. Explicit version pinning is deferred.

Changing Beta to Stable may require a downgrade: check current data compatibility and explicit downgrade authorization before activation. If incompatible, retain the working installation, show why the switch is blocked, and wait for a compatible Stable release or offer a separate export/import recovery path. Never downgrade data silently.

For the proposed bundled Notes, Contacts & Organizations and Tasks apps, also check API compatibility with installed dependent apps. Maintain stable record identities during migration, and coordinate snapshots where linked records require a consistent recovery point. A channel change must not silently invalidate another app's integration.

Three channel heads does NOT mean deleting every fourth package. Retain packages referenced by active installations, supported migrations, backups, rollback windows or legal retention. Package garbage collection and local data-backup retention are separate policies. Release channels are also separate from the dev/production trust boundary.

## k3s authority updates

One migration runner holds a database-level lock. Deploy additive schema changes before rolling backend pods; preserve compatibility with old pods and desktop clients. Run resumable backfills and retire old structures in a later release. Store encrypted database backups and required recovery keys outside the cluster failure domain, separately controlled. For PostgreSQL, use tested base backups plus continuous WAL archiving/PITR; the authority database choice remains to be finalized. Kubernetes datastore snapshots do not replace application database backups.

Restore drills must verify actual data, keys and app behavior. Define measurable recovery point/time objectives before production; a zero-loss cluster-disaster guarantee needs additional replication/durability decisions.

## Implementation status and release gates

Implemented for Hub-managed SQLite apps:
- `crates/storage/src/recovery.rs`: random recovery codes, authenticated portable wrapping, acknowledgment and saved-code verification; secret types omit Debug/Serialize and zeroize their owned secret buffers.
- `crates/storage/src/update.rs`: source-preserving SQLCipher export, contiguous checksummed migrations, integrity checks and a source writer lock. Preparation alone never activates a candidate.
- `crates/storage/src/activation.rs`: a FULL-synchronous SQLite journal selects the database generation, package digest and encryption mode in one transaction, after candidate data, recovery envelope and local key are flushed. Previous generations remain intact. Restart follows the committed selection; missing/corrupt active metadata or a missing active database fails closed instead of restoring older data. Validated schema activation is available to trusted coordinator code; runtime UI currently exposes only same-package protection conversions.
- `crates/hub-runtime/src/protection.rs`: Hub-only, bounded, ten-minute setup sessions; confirmation is consumed once. Runtime maintenance blocks new requests and drains admitted storage operations, including operations whose client has timed out. This first implementation takes a global gate and refuses mutations while any jobs are active. Native-service apps are explicitly unsupported until they implement the snapshot/migration handshake.
- Hub Storage & recovery screens: native save dialog (never overwrites an existing key file), separate saved-key acknowledgment, re-entry and loss/migration acknowledgment, optional encryption, standard conversion and recovery of the selected database's local key. Recovery validates the key against actual data before DPAPI resealing; it never restores a stale database. Secret fields clear on completion/cancellation. Spokes and the portal cannot invoke these commands. Mutation transport does not automatically retry a lost response; users reload status.
- Runtime-created Hub-managed app databases default to standard storage. Existing encrypted databases remain encrypted until explicit conversion. Retained plaintext snapshots stay readable; retained encrypted snapshots require their original keys. Retained copies are never removed automatically. The Hub's Storage & recovery screen lists them and, after an explicit permanent-delete acknowledgment, deletes either the unencrypted ones (the default, since they are the exposure) or all of them (`protection.cleanup`, scope `plaintext` or `all`). The active generation is never deleted, a stale view of which generation is active deletes nothing, unencrypted files are overwritten with zeros first (best effort on SSDs), and deleting encrypted copies means the data as it was before the last protection change can no longer be restored, even with its recovery key. The Hub raises a notification while an unencrypted copy remains.
- `crates/protocol/src/updates.rs`: three channel heads and schema compatibility contracts. Hub persists per-app Stable/Preview/Beta preferences locally in dev scope. No server catalog or channel downloader exists yet.

Pending before production updates and portable backup restoration:
- Authenticated executable package download/selection, fresh execution grants, installed-versus-desired state reconciliation, incompatible-channel-switch UX and server publishing/retention. Recording a digest in the activation journal is not package authentication or executable switching.
- Native backend migration/validation adapters, affected-app-only maintenance, job checkpoint coordination and consistent blob snapshots. Unsupported apps cannot change protection through this UI.
- Complete portable backup export/import and cross-authority/account import. Current recovery reseals access to the selected database already present on the device, within its existing authenticated identity.
- Real second-account/device DPAPI drills, disk-full and physical power-cut tests, disk-budget preflight and backup-retention management. Process termination tests do not prove hardware power-loss durability.
- Production authority/account scoping and testing every supported migration path and app invariant.

### Local verification, 2026-11-13

Windows 11 Pro 23H2 (10.0.22631), x64, pinned Rust 1.99.1. Baseline for this implementation: `abb2848`. Commands run against the implementation working tree:

- `npm run build` in `apps/hub-desktop`: passed TypeScript and Vite build.
- `cargo build -p sample-api-service -p arcore-hub -p arcore-hub-runtime --features arcore-hub/custom-protocol`: passed.
- `cargo fmt --all -- --check`: passed.
- `cargo clippy --workspace --all-targets -- -D warnings`: passed.
- `cargo test --workspace`: 110 tests passed, including 23 storage tests. Abrupt child-process exits at snapshot, local-key flush, before commit and after commit select the correct generation on restart. Failed app validation leaves source data active; writes after activation survive reopening.
- `node apps/hub-desktop/e2e/spoke-smoke.mjs`: 65/65 passed. Exercises standard defaults, saved-key/acknowledgment gating, encryption, actual DPAPI local-key removal and recovery, data-preserving standard conversion, retained snapshots, unsupported backend refusal, and spoke denial of recovery commands. The test saves and re-enters a temporary key through the manual saved-copy route; it does not automate the OS save dialog. The settings screenshot after conversion was visually reviewed and contains no recovery key.

Not run: native save-dialog interaction, second-account/device DPAPI restore, physical power-cut/disk-full injection, server deployments or live executable-package activation. None are marked complete by these tests. Run desktop smoke tests separately from Cargo builds/tests: Windows locks running binaries.

References: [SQLCipher export and key APIs](https://www.zetetic.net/sqlcipher/sqlcipher-api/), [SQLite online backups](https://www.sqlite.org/backup.html), [PostgreSQL recovery](https://www.postgresql.org/docs/current/continuous-archiving.html).
