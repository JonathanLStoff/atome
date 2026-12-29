---
created: 2026-12-28
updated: 2026-12-28
type: feature
status: open
priority: low
blocked_by: ['@test-arm64-and-x86']
---

# Add the optional DirectSound backend

**TLDR:** Sound on very old Windows setups.

## Scope

- [ ] `legacy-directsound` feature with output and input

## Facts

- SYRUP needs this in `atome-windows-audio`.

## Design questions

❓ **Q1** - **Off by default**: Should DirectSound stay off unless the feature is turned on?

➡️ Yes. Current Windows versions run it on top of WASAPI, which adds delay.

## Decided

- 2026-12-28, Q1: yes, the recommended answer, chosen by the agent under the owner's standing approval.
