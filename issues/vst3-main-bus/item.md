---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: open
priority: normal
---

# The VST3 main bus is always described as 2 channels, whatever the plugin's bus really is

# The VST3 main bus is always described as 2 channels, whatever the plugin's bus really is

## Description

Found by a code read on 2026-12-28 (full scan of OrbitX and its owned crates); not reproduced. Paths starting with OrbitX are in the app; others are in this repository.

`src/plugins/vst3_host.rs:941-976`, `:1257-1302`: `setBusArrangements(stereo, stereo)` has its result ignored. The code then reads the real channel counts but keeps only the extra buses (`skip(1)`); `process` always passes two channel pointers for the main bus.

- Main bus stays mono (a mono-only effect refuses stereo): the plugin writes channel 0 only and the right channel is silent. The load probe passes and no error appears.
- Main bus stays wider than 2 (surround or ambisonic-only): a plugin that indexes by its own count reads past the 2-entry pointer array, an out-of-bounds access in the helper (usually a crash there; the main app is isolated).

Smallest fix: store the main bus counts beside `aux_inputs` / `aux_outputs` and size the main pointer arrays from them. Fewer than 2: pass that many and copy output channel 0 to channel 1. More than 2: point the extra channels at `aux_scratch`. Use `checked_mul` for `aux_channels * max_block_size` (`:975`), which takes plugin-reported counts.

## Design questions

❓ **Q1** - **Adapt mono plugins**, instead of refusing them with a message?
➡️ Yes: refusing would remove plugins that work on mono sources.
