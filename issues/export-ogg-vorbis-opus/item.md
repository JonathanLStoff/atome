---
created: 2026-12-28
updated: 2026-12-28
type: feature
status: open
priority: normal
blocked_by: ['@export-wav-aiff']
---

# Write Ogg Vorbis and Opus files

**TLDR:** Save audio as small, free formats.

## Scope

- [ ] Ogg Vorbis and Opus writers with a quality setting
- [ ] Tags

## Facts

- Opus reading already uses libopus through a Symphonia adapter.
- SYRUP needs this in `compressed-audio-formats`.

## Design questions

❓ **Q1** - **C encoders**: Should both use the reference C encoders behind their own features?

➡️ Yes. They sound best, and only programs that write these files need a C compiler.

## Decided

- 2026-12-28, Q1: yes, the recommended answer, chosen by the agent under the owner's standing approval.
