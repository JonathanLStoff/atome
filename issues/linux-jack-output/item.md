---
created: 2026-12-28
updated: 2026-12-28
type: feature
status: open
priority: normal
blocked_by: ['@test-arm64-and-x86']
---

# Add JACK as an optional Linux backend

**TLDR:** Lets Linux users route sound through JACK.

## Scope

- [ ] Optional `jack` feature for output and input
- [ ] Checked through PipeWire

## Facts

- SYRUP needs this in `atome-linux-audio`.

## Design questions

❓ **Q1** - **Loading JACK**: Should JACK be loaded while running, so that a program still starts when it is not installed?

➡️ Yes. One build then works on every distribution.

## Decided

- 2026-12-28, Q1: yes, the recommended answer, chosen by the agent under the owner's standing approval.
