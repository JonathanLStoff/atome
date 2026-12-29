---
created: 2026-12-28
updated: 2026-12-28
type: feature
status: open
priority: high
blocked_by: ['@test-arm64-and-x86']
---

# Add duplex input and output with drift correction

**TLDR:** Record on one device and play on another without them drifting apart.

## Scope

- [ ] One stream for input and output on one device
- [ ] Two devices with adaptive resampling
- [ ] Reported total latency

## Facts

- `planning/TODO.md` section 1 lists both as open.
- SYRUP needs this in `duplex-clock-drift`.

## Design questions

❓ **Q1** - **When to resample**: Should resampling run only when the two devices use different clocks?

➡️ Yes. One device then keeps its exact samples.

## Decided

- 2026-12-28, Q1: yes, the recommended answer, chosen by the agent under the owner's standing approval.
