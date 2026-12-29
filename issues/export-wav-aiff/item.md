---
created: 2026-12-28
updated: 2026-12-28
type: feature
status: open
priority: high
---

# Write WAV and AIFF files

**TLDR:** Save audio as the two most common uncompressed files.

## Scope

- [ ] WAV in 16, 24 and 32-bit integer and 32-bit float
- [ ] AIFF in the same integer sizes
- [ ] Block by block, in the way `FlacWriter` works

## Facts

- `export` writes only FLAC today.
- SYRUP needs this in `wav-aiff-formats`.

## Design questions

❓ **Q1** - **Files over 4 GB**: Should WAV files switch to RF64 once they pass 4 GB?

➡️ Yes. A plain WAV header cannot hold a larger size.

---

❓ **Q2** - **Extra dependency**: Should the writers be written in atome without a new dependency?

➡️ Yes. Both headers are small and fixed.

## Decided

- 2026-12-28, Q1: yes, the recommended answer, chosen by the agent under the owner's standing approval.
- 2026-12-28, Q2: yes, the recommended answer, chosen by the agent under the owner's standing approval.
