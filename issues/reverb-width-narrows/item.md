---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: open
priority: normal
---

# Reverb width narrows the dry sound, not just the tail

# Reverb width narrows the dry sound, not just the tail

## Description

Found by a code read on 2026-12-28 (full scan of OrbitX and its owned crates); not reproduced. Paths are in this crate unless they start with OrbitX.

`src/plugins/atome.rs:1756-1765`: line 1756 writes `dry * (1 - mix) + tail * mix` into the frame, and the mid/side width step then runs on that mixed frame.

Trigger: any stereo cue with reverb and `width` below 1. At `width: 0, mix: 0.3` the whole cue becomes mono; even at `mix: 0` width collapses the dry signal.
Expected: the spec text (`:1577`) says "how far apart the channels' tails are"; OrbitX shows the same text (`src-tauri/src/plugins.rs:377`).

Smallest fix: save the dry side before the inner loop and scale only the wet part:
`let dry_side = if channel_count == 2 { (frame[0] - frame[1]) * 0.5 * (1.0 - params.mix) } else { 0.0 };`
and in the width block `let side = dry_side + ((frame[0] - frame[1]) * 0.5 - dry_side) * params.width;`.

## Design questions

❓ **Q1** - **Existing shows with `width < 1` will sound wider after the fix**: accept that?
➡️ Yes: it then matches the label.
