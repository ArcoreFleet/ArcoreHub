# ArcoreHub licensing overview

ArcoreHub is developed and maintained by **Arecore LLC**. It is source-available under the **Elastic License 2.0 (ELv2)**.

ELv2 is not an OSI-approved open-source license. This page is a summary to help you find your way; the `LICENSE` file is the full text and it governs.

## What you can do without asking

- **Run it for yourself or your organization.** Build and use ArcoreHub and its spoke runtime, commercially or not, at no cost.
- **Modify and integrate it.** Change the source and write your own spokes.
- **Redistribute it.** Share copies or modified versions, provided recipients get a copy of the license, modified copies carry a prominent notice that you changed them, and Arecore LLC's licensing and copyright notices stay intact.

## What the license does not allow

- **No hosted or managed service for third parties.** You may not offer ArcoreHub to others as a hosted or managed service that gives them access to a substantial set of its features.
- **No circumventing license key functionality.** You may not move, change, disable or circumvent license key functionality in the software, or remove or obscure features protected by it.
- **No removing notices.** You may not alter, remove or obscure licensing, copyright or other notices of Arecore LLC.

The license grants no trademark rights. The Arcore and ArcoreHub names may not be used to brand a redistributed or modified version beyond what applicable law allows.

## Spoke limit

The public source is configured to load at most **five spokes**; a sixth is rejected when the runtime starts (`SPOKE_LIMIT` in `crates/hub-runtime/src/catalog.rs`). Builds for larger deployments are available from Arecore LLC under a commercial license.

## Relationship to ArcoreFleet

**ArcoreFleet**, the server-side portal and authority, is distributed from its own repository under its own terms. A Hub verifies the configuration its authority signs; see `docs/SECURITY.md`.

## Third-party components

Dependencies and separately identified third-party material keep their original licenses.

## Commercial licensing

For more than five spokes, for hosting ArcoreHub for clients, or for other terms the public license does not give you, contact **Arecore LLC** for a commercial license.
