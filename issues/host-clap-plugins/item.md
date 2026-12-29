---
created: 2026-12-28
updated: 2026-12-28
type: feature
status: open
priority: high
blocked_by: ['@test-arm64-and-x86']
---

# Host CLAP plugins

**TLDR:** Load CLAP plugins, as atome already does for VST3 and AU.

## Scope

- [ ] Scan, load, process, parameters, state, latency and editor window
- [ ] A plugin that crashes during a scan is skipped

## Facts

- VST3, AU and AUv3 hosting exist in `src/plugins`.
- SYRUP needs this in `host-clap-lv2`, and its test plugin can be used to check it.

## Design questions

❓ **Q1** - **CLAP bindings**: Should this use the `clap-sys` crate?

➡️ Yes. SYRUP exports through the same crate.

## Decided

- 2026-12-28, Q1: yes, the recommended answer, chosen by the agent under the owner's standing approval.
