---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: testing
priority: low
---

# AAC channel-count change at same rate can panic mid-decode

## Description

Severity: low (crash, low reachability). Found 2026-12-28 by audit (Opus decode hunt), code-read only, confidence low.

src/import/aac.rs:1064-1075. The OS AAC backend can renegotiate output (Windows MF_E_TRANSFORM_STREAM_CHANGE, aac.rs:658-662), updating channels. In decode_ref the buffer is rebuilt only when capacity < frames || spec().rate() != rate (aac.rs:1069); params.channels is refreshed only when the rate differs (:1064-1067). A channel-count change at the SAME rate with sufficient capacity does not rebuild, then render_uninit(Some(frames)) + copy_from_slice_interleaved(pcm[..frames*channels_new]) feeds a slice whose length does not match the buffer's old channel count -> likely length-assert panic.

Repro: an AAC stream (in MP4/MKV) whose OS decoder first reports a placeholder channel count then settles on a different one at the same sample rate. Not confirmed against symphonia's exact assert.

Suggested fix: also rebuild/refresh when buffer.spec().channels().count() != channels.

## Design questions
None: the rebuild condition should key on channel count as well as rate; straightforward correctness, no product choice.

## Comments

### 2026-12-29T02:51:54Z · @claude

src/import/aac.rs decode_ref: the buffer is rebuilt and params.channels refreshed when the decoder's channel count differs from the buffer's, not only when the rate differs. Checked: cargo check --features plugins,import (and default features) passes on Windows on a copy with src/import/edits.rs at its committed state; in the working tree the check is blocked by an unrelated compile error in src/import/edits.rs:128 (mp4-edit-list change, not touched). --all-features cannot run here (ASIO SDK missing). No tests written or run; not run against real plugins or files. The symphonia length assert was not confirmed by a run.
