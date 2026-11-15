# ArcoreHub security and server trust

Status: proposed implementation design, 2026-11-12. Controls are not implemented yet.

## Required invariant

Only the configured application authority may authorize a spoke to execute within the official ArcoreHub runtime. The runtime must authenticate that authority and independently validate each execution decision. A matching URL, valid TLS certificate, downloaded package, publisher signature, user entitlement, or local launch request alone is insufficient.

The user selects an app in ArcoreHub. The configured server authorizes the exact executable content and permissions. This does not enable unsolicited remote launches: remote initiation is a separate optional capability requiring local policy and authorization.

## Trust bootstrap and server configuration

Treat the configured server as an authority consisting of an immutable authority ID, environment/tenant scope, canonical HTTPS origin, and trusted signing-root metadata. Do not treat it as an editable URL alone.

- Ship initial public trust roots in an authenticated installer (the default: see [distribution](#distribution-github-installer-plus-server-issued-authority-profile)), or provision them through an independently authenticated administrator enrollment package. Never learn the first trusted key from an unauthenticated response from the server being verified.
- Use one active authority per Hub profile for v1. Namespace packages, grants, device enrollment, and state by authority and account.
- Validate signed authority configuration before use. It includes allowed control-plane origins, metadata keys/delegations, download locations, protocol minimums, and TLS public-key pins where applicable.
- Spokes, deep links, package manifests, environment variables, and ordinary IPC requests cannot replace authority configuration or disable validation.
- Changing to another authority requires an explicit trusted settings/enrollment flow and authenticated provisioning of its roots. Do not reuse old grants, tokens, or device identity automatically.
- Persist versioned trust metadata and reject rollback. Protect state with Windows ACLs and user-bound credential protection, while recognizing that these do not defeat a compromised user account or administrator.
- Production builds have no ignore-certificate, arbitrary-package, or unsigned-spoke switch. Development builds use separate identities, roots, data directories, and visible development branding.
- The isolated development authority (checklist SRV-01) lets the first milestone exercise this gate before the production service exists. Production builds must reject development roots, and development builds must reject production roots, so neither can be repointed at the other through configuration.

## Authority deployment and endpoint configuration

Current deployment (decided 2026-11-12): the project owner operates the single authority on a self-managed k3s cluster, and it is the only control-plane interface for v1. In the future the same architecture may be deployed to clients who run their own authority; design for that now without building it yet.

The authority's *identity* (authority ID plus trusted roots/pins) is separate from its *network location*. The endpoint is configurable as either a DNS hostname or an IP address (IPv4/IPv6) with an optional port:

- The endpoint is part of the signed authority configuration and the enrollment package, so an operator can move the cluster or change its address without rebuilding ArcoreHub. Changing the endpoint is an authenticated configuration update signed by the authority's roots, or a fresh trusted enrollment. A local settings field that accepts an unsigned host is not acceptable.
- Trust never comes from the address. A changed or spoofed host/IP connecting with the wrong key fails pin and signature checks exactly as DNS spoofing does.
- IP endpoints require a server certificate with a matching IP subject alternative name; hostname endpoints require a matching DNS SAN. Do not disable hostname/IP verification to make bare IPs work. A private CA owned by the authority (for example cert-manager in the cluster) is acceptable when its root or the server SPKI is pinned through enrollment.
- Private/LAN addresses are permitted for the authority endpoint only when listed explicitly in signed configuration. This is an exception to the spoke network rule (SEC-05) that denies private destinations, and it never extends to spokes.
- Package download locations (CDN, object storage, or the same cluster) are listed separately and carry no control-plane authority.

## Distribution: GitHub installer plus server-issued authority profile

Preferred distribution (revised 2026-11-12): customers never handle keys, roots, pins, or server addresses. The application and the server configuration come from two separate sources, each verified independently.

**Installer from GitHub Releases.** One generic installer is built by GitHub Actions and published as a release asset. Because the source repository is private, publish it from a separate **public release-only repository**, [`ArcoreHub-releases`](https://github.com/ArcoreFleet/ArcoreHub-releases) (created 2026-11-12), which contains signed binaries and notes but no source. Run the release workflow in that public repository, checking out the private source with a read-only deploy key. GitHub artifact attestations on private repositories require Enterprise Cloud, and building there also makes `gh attestation verify --repo ArcoreFleet/ArcoreHub-releases` work for customers. Protect the release workflow with a required-reviewer environment and tag protection.

- Authenticode-sign the installer during the release workflow using Azure Trusted Signing (chosen 2026-11-12) through short-lived OIDC federation. No signing key or certificate file is stored in GitHub secrets or the repository.
- Publish GitHub artifact attestations (build provenance) and SHA-256 digests with each release.
- Embed the owner's **root public key** and bootstrap metadata in the build. The root *private* key stays offline (threshold/hardware-protected) and is never in GitHub Actions.
- GitHub is a trusted build and distribution channel, not the trust anchor. Windows verifies Authenticode, and the Hub verifies everything else against its embedded root. A compromised release repository without the signing identity cannot ship a trusted Hub.

**Authority profile from the server.** After signing in to the authority's portal, the customer downloads a small signed profile file (proposed `.arcoreprofile`, opened by double-click through a Hub file association, or imported in the Hub):

- Contents (all public): authority ID, tenant, endpoint(s) as hostname or IP plus port, TLS pins, authority signing-root metadata, protocol minimums, and download locations.
- Signed by the authority's root, which for the owner's authority is the root embedded in the installer. The Hub rejects a profile that does not chain to its embedded root (or to a root it delegates; see client authorities below).
- **Never contains a private key.** The device key is generated on first run in Windows key storage (non-exportable where available) and never leaves the device.
- **Contains no long-lived secret by default.** Account binding happens by signing in on first run: the Hub opens the system browser to the authority (OAuth authorization code with PKCE) and then enrolls the device key with proof of possession. A file left in Downloads therefore grants nothing by itself.
- Optional pre-provisioning token for admin or unattended installs only: single use, account-bound, short expiry (proposed at most 24 hours, to validate), revocable, and never logged in full.

**First run:** install from GitHub → open the profile → Hub verifies the profile signature and pins → user signs in through the browser → Hub creates the device key and enrolls → spokes appear. Later endpoint, pin, or key changes arrive only as signed configuration updates from the authority.

Rules:

- A profile can introduce only an authority whose root chains to the embedded root. A phishing profile signed by anyone else is rejected with a clear error.
- Opening a profile while enrolled to a different authority requires explicit confirmation and follows the authority-change rules (no reuse of grants or device identity).
- Hub self-updates come from the same GitHub release channel and are verified like any executable content (Authenticode plus release metadata under the owner's roots).
- The cluster holds no code-signing or root keys; it signs profiles and configuration with an authority-configuration key delegated by the root, which the root can revoke.

Path to self-managed client authorities:

- Each client deployment is a distinct authority profile with its own authority ID, offline root, release/launch/device keys, TLS pins, and data namespace. No key material is shared with the owner's authority.
- A client authority is introduced only through an authenticated enrollment package, as described above. v1 still allows one active authority per Hub profile.
- To keep the GitHub installer generic, the owner's root signs a delegation for each client authority's root at onboarding. The client's portal then issues profiles exactly as above, and customers install the same GitHub release. The tradeoff: the owner can revoke or supersede a client authority. Clients needing full independence would need their root admitted another way, such as an admin-deployed profile through Intune/GPO, or a separate build (open decision).
- Release approval for client authorities, meaning which upstream releases a client may re-approve, is a future decision; until then only the owner's authority exists.
- Keep authority server components deployable as standard containers/manifests so the same stack can later be installed on a client's cluster.

### Where the authority runs (decided 2026-11-13)

The owner's authority is built into **ArcoreFleet**, beside the portal that already signs users in:

- **Portal (`portal/hubauthority`, behind Cloudflare Access).** Holds the delegated configuration key (`HUB_CONFIG_KEY`) and the root-signed delegation. Admins publish configuration versions from `/hub/`; each publish signs the next version. Signed-in users download their `.arcoreprofile` there.
- **Control plane (`hub-authority` deployment).** The same image, serving only `/healthz` and `/v1/config` under gunicorn, which terminates TLS with the pinned key. It reads already-signed versions from the portal database and holds no signing key.
- **Why the control plane is separate:** the portal's public hostname goes through Cloudflare. Cloudflare terminates TLS with its own rotating certificates, which a Hub cannot pin, and Cloudflare Access would stop the Hub. For development, the control plane is reachable only on the tailnet (`authority.example.com:30443`).
- **Open decision:** how customers outside the tailnet reach a pinnable control plane in production. Options include TLS passthrough on a dedicated public name, or a separate ingress point the authority controls.

Key handling: `arcore-trust` (`crates/trust-cli`) generates keys, signs delegations and creates the control-plane certificate and pin. The development root's private key lives on the owner's machine (`%USERPROFILE%\.arcore\dev-authority`), never in a repository or the cluster. The cluster receives only the configuration key, the delegation, and the TLS key.

## Transport and man-in-the-middle protection

Require TLS 1.2 or newer, preferring TLS 1.3, with full certificate-chain, hostname, validity, and explicit revocation policy validation. Never ignore certificate errors or downgrade to HTTP.

For the Arcore-managed control plane, require configured TLS public-key (SPKI) pins in addition to normal certificate validation. Provide current and backup pins and authenticated rotation before certificate changes. Certificate renewal using the same key must not require disabling validation. Custom authorities need a separately authenticated pin/root enrollment process.

Pins should target keys that the authority controls at its TLS termination point. A load balancer is part of that authority's trusted infrastructure. A new pin must be authorized by an already trusted signing root or authenticated recovery provisioning; do not accept a replacement solely because a connection failed.

Canonicalize scheme, hostname, and port using a URL parser. Require exact configured control origins; reject userinfo, HTTP downgrade, wildcard trust, and cross-origin control/auth redirects. DNS and hosts-file changes cannot establish trust. CDN origins may deliver bytes only under signed metadata rules; never forward control-plane credentials to them accidentally.

A corporate TLS interception proxy should fail control-plane pinning by default. If a managed deployment requires different trust, provision a distinct reviewed authority profile; do not offer a click-through bypass. Application signatures remain mandatory even with pinned TLS.

Use a maintained TLS/HTTP library and verify its actual Windows backend behavior, proxy behavior, revocation policy, redirect handling, and pin checks in integration tests. Do not assume defaults provide all of these controls.

## Separate package integrity from execution authorization

Use maintained TUF-compatible metadata verification for package distribution where practical. Trusted root, targets/delegations, snapshot, and timestamp metadata provide distinct roles, versions, expiry, and consistency checks. Do not label an ad hoc signed catalog as full TUF protection.

Separate keys and roles:

| Role | Allowed authority |
|---|---|
| Offline/threshold root | Delegate and rotate trusted roles and authority configuration |
| Release targets signer | Approve exact package digests and release metadata |
| Online launch signer | Grant execution of an approved target to an enrolled device/account |
| Authority configuration key (on cluster, root-delegated) | Sign profiles, endpoint and pin updates; cannot sign binaries, release targets, or roots |
| Windows code-signing identity (cloud HSM via CI) | Authenticode-sign Hub installers and binaries; no authority over spokes or configuration |
| Device key | Authenticate that Hub installation to the server |
| CDN | Serve bytes; no authority to publish or launch apps |

ArcoreHub and runtime binary updates are executable content too. They require Authenticode-signed binaries plus release metadata approved under the same trusted roots. A spoke-launch grant never authorizes a Hub update, and a Hub update cannot alter trust roots except through the root role's rotation rules.

The online launch signer cannot add arbitrary release targets. A third-party publisher signature may prove provenance, but the configured authority must approve that publisher's exact target before it can run. Signing keys should be isolated by role and environment; use managed key protection and auditable release approval.

## Launch authorization contract

Require a server-signed execution grant using a standard, strictly validated signature format and maintained library. Fix allowed algorithms and token type; reject unknown critical fields, algorithm confusion, arbitrary token-supplied key URLs, and unknown signers. Resolve keys only through trusted delegation metadata.

Bind each grant to:

- Configured authority ID and issuer, environment/tenant, and runtime audience.
- Account ID and enrolled device public-key identifier.
- App ID, exact version, package content digest, and manifest/capability digest.
- Action (for example launch), maximum capabilities, policy generation, and minimum runtime/protocol version.
- Issue time, not-before time, expiry, unique grant ID, and runtime-generated launch challenge.

Do not authorize a version string without its content digest. A grant for one app, account, device, action, or environment cannot authorize another.

Recommended v1 policy: require fresh online authorization for each new launch, with a proposed two-minute, single-use launch grant. These durations are proposed constants to validate, not existing behavior. Persist grant consumption and use a bounded replay cache; issue another grant after a crash instead of reusing a consumed grant. Freshness rests primarily on the runtime-generated challenge, not the device clock: a grant is accepted only for an outstanding challenge, and time fields are checked with a small documented skew tolerance. A large skew between server and device time is reported as an actionable error, not silently accepted.

A launch grant authorizes creation of a session, not unlimited execution. Proposed default: a session authorization lease up to five minutes, refreshed while online. Check it on privileged calls and background-job dispatch. On revocation or lease expiry, deny new privileged operations, suspend/terminate the spoke session, and safely stop or checkpoint owned work under a documented bounded cleanup policy. No indefinite execution on a stale lease. Background jobs are bound by the same lease, so a job outlasting a network drop must checkpoint and suspend until reauthorized ([Architecture: jobs](ARCHITECTURE.md#jobs-and-execution)). Renewal grace for brief network interruptions must be explicitly bounded, not open-ended.

Offline launch is disabled in this baseline. If required later, the authority must explicitly issue a separate reusable, device-bound offline grant with a maximum duration, permitted apps/digests/capabilities, and clear expiry rules. Offline revocation cannot be immediate. Detect clock rollback and suspicious restored trust state; require online revalidation when freshness cannot be established. A hostile administrator can defeat purely local clock/state controls.

## Runtime enforcement sequence

1. Load and validate trusted authority configuration and current trust metadata.
2. Establish the authenticated control-plane connection and prove enrolled device identity.
3. Obtain fresh, consistent release metadata and a launch grant for the selected app and a fresh runtime challenge.
4. Verify release approval, exact content digest, manifest, grant signature, issuer/audience, device/account binding, time, policy generation, action, and compatibility.
5. Intersect server-authorized capabilities with manifest requests, user grants, organization policy, and entitlement. Deny undeclared privileges.
6. Verify the bytes actually served/executed, including cached content. Prevent substitution between verification and use with protected content-addressed storage and immutable validated snapshots/handles. Reject links and reparse-point escapes.
7. Consume the launch grant atomically and create an opaque runtime session bound to the broker's trusted WebView identity. Keep grants and device keys out of JavaScript.
8. Recheck session authorization, caller identity, and operation scope on every privileged request and background-job dispatch.

Never execute migration code, native workers, install hooks, or spoke entry points before the relevant authorization and release checks pass. Treat installation/migration as distinct authorized actions if they can execute code or mutate user data. Cached packages, resumes after restart, and rollback releases must use the same gate.

Executable content includes imported JavaScript, WebAssembly, native binaries, and dynamically loaded modules. Disallow remote executable code and mutable CDN scripts in privileged spokes; approved APIs return data. Manifest-authorized network fetch is not permission to execute returned code. Require release approval for executable dependencies and updates.

## Device authentication and local IPC

Choose a supported device proof-of-possession mechanism, such as mutual TLS or OAuth DPoP, rather than relying on a transferable bearer token. DPoP/mTLS proves the client; it does not replace server authentication or package authorization. Validate request binding, nonces, replay windows, and key possession using the selected standard.

Store private device keys with Windows-backed protection; prefer non-exportable hardware-backed keys where available and specify recovery behavior. Do not put shared application-server secrets in the distributed binary.

App database encryption is optional, separately from mandatory credential protection. Encrypted app setup requires a saved and verified recovery key plus explicit acknowledgment of loss and device-migration consequences. DPAPI alone is not the portable recovery mechanism. See [safe updates and recovery](SAFE_UPDATES.md). Recovery keys must never enter spoke pages, profiles, logs or release metadata; portable backups contain only authenticated wrapped database keys. Existing encrypted databases must never fall back to plaintext when a key is missing or decryption fails.

Named pipes require explicit ACLs, remote-client rejection, peer/session verification, anti-squatting measures, bounded messages, and authenticated broker sessions. Same-user ACLs alone do not identify the legitimate Hub process. Use an authenticated bootstrap channel and short-lived process/session-bound credentials; isolate credentials from spoke code. Define and test this handshake before implementation.

Spoke native services (see [Architecture](ARCHITECTURE.md#spoke-native-services)) add one more local channel per service. The runtime creates a fresh pipe with a random name as its first and only instance, with a current-user DACL and remote clients rejected. It starts the program suspended inside a kill-on-close Job Object and resumes it only after assignment, then accepts only the connection whose client process id equals that child. The service in turn checks that the pipe's owner is the runtime binary in the same session. A service is reachable only through the runtime: there is no localhost port, so other programs and browser pages cannot call it. Until restricted workers exist (JOB-06), a service runs with the user's rights. `native.service` consent must say so, and it is the same-user boundary described under threats, not a sandbox.

Tauri's `freezePrototype` hardening is off. It freezes `Object.prototype` in every window, spokes included, which breaks ordinary libraries that assign properties such as `toString` (the JavaScript "override mistake"); ArcoreEstate's React build fails to start under it. Its purpose is to keep page scripts from polluting prototypes that the IPC layer relies on. Here that buys little: authorization never depends on page-side JavaScript, spoke identity comes from the native window label, a spoke window holds only `spoke_call`, and the Hub window loads only bundled first-party code under a strict CSP.

A local caller, browser page, deep link, or another spoke cannot create a runtime session by supplying an app ID or a copied grant. No unauthenticated localhost launch endpoint. Even an authenticated broker cannot bypass server execution authorization.

## Threats and expected behavior

| Threat | Required response |
|---|---|
| DNS spoofing or hostile Wi-Fi | TLS identity/pin checks fail; no launch |
| Trusted local interception certificate | Pin mismatch blocks control-plane connection |
| Valid certificate for a different hostname | Exact authority origin/hostname checks reject it |
| Compromised CDN or altered cached package | Release metadata and actual-byte digest checks reject it |
| Package signed by an unrelated publisher | Configured authority approval is absent; reject |
| Old signed catalog or grant replay | Metadata freshness/version checks and grant challenge/consumption reject it |
| Token copied to another device/account | Device proof and grant binding reject it |
| Malicious spoke or injected JavaScript | Broker identity and capability/session checks constrain requests |
| Spoke page tries another spoke's service | Routes come from the window's native registration; the runtime rechecks the app, its `native.service` grant and the declared route, and refuses dot segments and encoded slashes |
| Spoke service tries to loosen its window | The Hub drops service `Set-Cookie`, CSP, CORS and framing headers and sets its own |
| Agent or prompt-injected tool call tries to change data | Write tools need a per-tool grant. Granted writes must be reversible (undo token or pre-call snapshot) and are logged; unreversible writes need per-call approval in the portal |
| Local program impersonates the MCP bridge | `arcore-hub-mcp.exe` connects to the runtime like the Hub: same-session, install-directory peer checks; it gets MCP operations only, never broker operations |
| Process races to answer a service pipe | Random single-instance name, current-user DACL, and child process-id match; anything else is dropped and the child killed |
| Server settings replaced locally | Signed configuration and trusted re-enrollment requirements reject the change within the stated local threat boundary |
| Online launch key compromised | Attacker remains constrained to approved release targets and configured policy; revoke signer and stop new grants |
| Release and launch authority compromised | Malicious approved code may be authorized; use key separation, threshold root/release approval, monitoring, and emergency revocation |
| Malware running as the same Windows user | ACLs and user-bound credential protection do not stop it from reading spoke data or using (though not exporting) a non-exportable device key while the user is signed in. Limit exposure with short leases, server-side anomaly detection, and device revocation; do not claim local isolation from same-user code |
| Root/admin compromise or modified runtime binary | Local enforcement cannot be guaranteed; retain independent server-side protection of cloud data |
| Modified installer on GitHub or a mirror | Authenticode and attestation checks fail; signing identity is not stored in the repository |
| Phishing profile pointing at a hostile server | Profile does not chain to the embedded root; import refused |
| Copied profile file | Contains no secret; the attacker still needs the victim's account sign-in |
| Stolen pre-provisioning token | Single use, short expiry, account-bound, revocable; device appears in the account for review |
| Compromised cluster | Can sign configuration with its delegated key until revoked, but cannot sign Hub binaries, release targets, or a new root |
| Server unreachable | No new launches by default; bounded existing-session lease and safe cleanup rules apply |

## Security test gate

Before production spokes or any network-delivered executable content are enabled, automate negative tests for every threat row where feasible. Include invalid/expired/wrong-host certificates, trusted interception roots with wrong pins, origin redirects, DNS substitution, wrong authority/publisher, expired grants, duplicate grants, device/account mismatch, clock rollback, cached-content substitution, stale metadata, pin/key rotation, revoked sessions, pipe spoofing, migration bypass, and dynamic-code loading.

Exercise a legitimate root/key/pin rotation and an authenticated emergency recovery path; security controls that only work until the first certificate renewal are incomplete. Record audit events with authority, app digest, device pseudonymous ID, grant/session ID, policy version, outcome, and denial reason, without recording tokens or private keys.

## Open decisions

- Exact production endpoint (hostname or IP), certificate strategy (public CA versus pinned private CA), and tenant model. Operator and enrollment owner: the project owner (decided).
- Self-hosted client authorities: designed for, not built in v1 (decided); their release-approval relationship to the owner's authority is open.
- Confirmation of online-only launch versus explicitly bounded offline authorization.
- Final grant/session durations and safe shutdown policy for each job type.
- Device proof mechanism and supported key-storage hardware/fallbacks.
- Signing operations, threshold policy, pin rotation, incident response, and recovery ownership.
- Authority availability target, since an outage blocks every new launch (SRV-06).
- Clock-skew tolerance and renewal grace for brief network interruptions.
- Azure Trusted Signing account setup and identity validation (service chosen; eligibility for the individual or organization still to confirm).
- Whether future client authorities accept owner-root delegation or need admin-deployed independent roots.

## References

Consulted 2026-11-12:

- [TUF security threats](https://theupdateframework.io/docs/security/).
- [TUF specification](https://theupdateframework.github.io/specification/latest/).
- [Microsoft server certificate validation](https://learn.microsoft.com/en-us/windows/win32/secauthn/manually-validating-schannel-credentials).
- [Microsoft WinHTTP guidance](https://learn.microsoft.com/en-us/windows/win32/winhttp/about-winhttp).
- [RFC 9449: OAuth DPoP](https://www.rfc-editor.org/rfc/rfc9449.html).

This document specifies proposed controls, not a claim that the current planning repository is secure or that all attacks can be prevented.
