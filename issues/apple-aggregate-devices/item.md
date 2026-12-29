---
created: 2026-12-28
updated: 2026-12-28
type: feature
status: open
priority: normal
blocked_by: ['@test-arm64-and-x86']
---

# Add aggregate devices, channel names and iOS audio sessions

**TLDR:** Better device support on Mac and iPhone.

## Scope

- [ ] Low-latency aggregate devices with drift correction
- [ ] Physical channel names of each sub-device
- [ ] iOS session setup, route changes and interruptions

## Facts

- Needs a Mac and an iPhone to check.
- SYRUP needs this in `atome-apple-audio`.

## Design questions

❓ **Q1** - **Session owner**: Should atome leave the iOS audio session alone when it runs inside a plugin?

➡️ Yes. The host app owns the session there.

## Decided

- 2026-12-28, Q1: yes, the recommended answer, chosen by the agent under the owner's standing approval.
