# Sample spokes (development fixtures)

These are development-only fixtures loaded by **dev-channel** runtimes from this folder. Production runtimes never load them; production spokes arrive as signed, server-authorized packages (M4 and the TRUST gate).

- `sample-notes`: CRUD through the runtime's encrypted storage.
- `sample-jobs`: a durable background job.
- `sample-api` (Sample Tasks): a page that calls `fetch("/api/...")`, answered by its own native service (`service/`, an axum router on `arcore-spoke-service`). This is the shape ArcoreEstate will take.

Each spoke has a `manifest.json` validated by `arcore-protocol`. Its `package_digest` is a placeholder until packages are built and signed. Spokes call the runtime only through `/__arcore/sdk.js`, which the Hub serves into every spoke window, or through their own service routes.
