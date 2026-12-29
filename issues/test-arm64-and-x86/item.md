---
created: 2026-12-28
updated: 2026-12-28
type: feature
status: open
priority: high
---

# Build and test atome on ARM64 and x86 for every platform

**TLDR:** Makes sure atome works on both processor types everywhere.

## Scope

- [ ] CI on pull requests for Windows, macOS and Linux, each on ARM64 and x86-64
- [ ] iOS, Android and 32-bit Windows builds on pushes to `main`
- [ ] Every feature combination that applies to the platform

## Facts

- `.github/workflows/` holds only `publish.yml`, so nothing runs before a release.
- `docker/run.sh` already covers Debian, Ubuntu, Fedora, Alpine, Windows under Wine and Android.

## Design questions

❓ **Q1** - **Oldest Rust version**: Should atome state Rust 1.85 as its oldest version, which means moving `ringbuf` from 0.5 back to 0.4?

➡️ Yes. SYRUP promises 1.85, and `ringbuf` 0.5 does not build on it.

## Decided

- 2026-12-28, Q1: yes, the recommended answer, chosen by the agent under the owner's standing approval.
