# Security remediation checklist

Review date: 2026-11-15. Reviewed public revision: ff4c4bb.

- [x] Pin the three CI actions (checkout, setup-node, rust-cache) and the
  publication workflow actions to verified full commit SHAs.
- [x] Validate the workflow edits and sanitized public snapshot.
- [ ] Publish the reviewed source and rescan the public repository.
- [x] Record that Gitleaks 8.30.1 found no secrets in the reviewed source tree.
  This does not certify all Git history or deployed binaries.
- [x] Confirm production fails closed: no production trust root and no production
  spokes are loaded. Preserve these gates during remediation.
- [ ] Complete production enrollment, signed packages, execution grants and
  negative security tests before enabling production spokes. Track implementation
  in IMPLEMENTATION_CHECKLIST.md; the scanner grade is not a release gate.

Fleet remediation is tracked in its docs/SECURITY_REMEDIATION.md. Source changes,
public publication and live deployment are separate verification steps.

Validation: actionlint and publication deny/require checks passed. No Hub runtime
code changed. Source fixes are tracked on chore/public-publish; public publication remains pending.
