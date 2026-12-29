---
created: 2026-12-28
updated: 2026-12-28
type: feature
status: open
priority: normal
blocked_by: ['@host-clap-plugins']
---

# Host LV2 plugins

**TLDR:** Load LV2 plugins, mostly used on Linux.

## Scope

- [ ] Read TTL manifests, load, process, parameters, state and editor window

## Facts

- SYRUP needs this in `host-clap-lv2`.

## Design questions

❓ **Q1** - **Reading manifests**: Should the manifests be read in Rust instead of through the `lilv` C library?

➡️ Yes. Windows and macOS builds then need nothing extra.

## Decided

- 2026-12-28, Q1: yes, the recommended answer, chosen by the agent under the owner's standing approval.
