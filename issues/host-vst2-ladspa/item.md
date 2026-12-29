---
created: 2026-12-28
updated: 2026-12-28
type: feature
status: open
priority: low
blocked_by: ['@host-clap-plugins']
---

# Host VST2 and LADSPA plugins

**TLDR:** Load two old plugin formats.

## Scope

- [ ] VST2 with an SDK path that the user supplies
- [ ] LADSPA with an optional include path

## Facts

- The `vst` feature holds only documentation today.
- SYRUP needs this in `host-legacy-formats`.

## Design questions

❓ **Q1** - **Off by default**: Should both stay out of the `plugins` feature?

➡️ Yes. VST2 needs a license that most users do not have.

## Decided

- 2026-12-28, Q1: yes, the recommended answer, chosen by the agent under the owner's standing approval.
