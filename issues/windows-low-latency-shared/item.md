---
created: 2026-12-28
updated: 2026-12-28
type: feature
status: open
priority: high
blocked_by: ['@test-arm64-and-x86']
---

# Add low-latency shared and exclusive WASAPI modes

**TLDR:** Lower delay on Windows without special drivers.

## Scope

- [ ] Low-latency shared mode through `IAudioClient3`
- [ ] Exclusive mode
- [ ] Fall back to normal shared mode when a driver refuses

## Facts

- Output and input go through `cpal` 0.18.
- SYRUP needs this in `atome-windows-audio`.

## Design questions

❓ **Q1** - **Where the code goes**: Should these modes be a WASAPI backend inside atome instead of changes to `cpal`?

➡️ Yes. atome can ship it without waiting for another project.

## Decided

- 2026-12-28, Q1: yes, the recommended answer, chosen by the agent under the owner's standing approval.
