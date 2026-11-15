# ArcoreHub

ArcoreHub, the Windows application users launch to select and use their spoke applications.

Status: development implementation; production authorization, package activation and recovery UI remain in progress.

- [Hub application architecture](docs/ARCHITECTURE.md)
- [Security and server trust](docs/SECURITY.md)
- [Implementation roadmap](docs/ROADMAP.md)
- [Implementation checklist](docs/IMPLEMENTATION_CHECKLIST.md)
- [Safe updates, optional encryption and release channels](docs/SAFE_UPDATES.md)


The Hub includes an internal per-user runtime for storage, updates, and background work. Users launch one application: ArcoreHub. Remote jobs, AI-driven execution, and a machine-wide service remain optional extensions pending scope decisions.



## Public source snapshot

This repository starts with fresh history and excludes local demos and private deployment artifacts. It is a development preview, not a production-ready installer. Production builds reject authority profiles until production trust roots are provisioned and do not load unsigned development apps. Customer sign-in, signed package activation and per-launch authorization remain in progress.

## License

Copyright (c) 2026 Arecore LLC.

This project is source-available under the [Elastic License 2.0 (ELv2)](LICENSE).

- **Allowed:** build, modify and run ArcoreHub for your own business or personal use, commercial or not, at no cost, and redistribute it under the same license with its notices intact.
- **Not allowed:** offering the software to third parties as a hosted or managed service, circumventing license key functionality, or removing licensing and copyright notices.
- **Spoke limit:** the public source loads at most five spokes. Contact Arecore LLC for larger deployments.

ELv2 is not an OSI-approved open-source license. See [LICENSING.md](LICENSING.md) for a summary; the full [LICENSE](LICENSE) governs.
