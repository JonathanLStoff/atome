---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: open
priority: high
---

# One infinite sample breaks the limiter or compressor for good and the output goes silent

# One infinite sample breaks the limiter or compressor for good and the output goes silent

## Description

Found by a code read on 2026-12-28 (full scan of OrbitX and its owned crates); not reproduced. Paths are in this crate unless they start with OrbitX.

`src/plugins/atome.rs:1012-1030` (limiter), `:928-952` (compressor), `:503-505` (`to_db`); shared entry `src/plugins/mod.rs:800` (`apply_internal`).

A `+/-inf` sample gives `to_db(inf) = inf`, so `wanted = -inf` and `reduction_db = -inf`. On the next normal frame the release step computes `-inf + release * (x - -inf)`, which is NaN. After that `wanted < NaN` is always false, `reduction_db` stays NaN and every later sample is multiplied by NaN.

How OrbitX reaches it:
- OrbitX `src-tauri/src/playback/preview.rs:226-246` sends decoded samples to the scheduler with no finite check (cues are filtered after their chain, `playback.rs:3030-3032`; previews are not).
- OrbitX `src-tauri/src/master.rs:38-39` runs the limiter (on by default; float PCM is decoded verbatim per OrbitX ticket `master-output-has`).
- The guard at `master.rs:44-48` turns every NaN into 0, so previewing one damaged float WAV containing an inf silences that whole output, including a running show, until the limiter is rebuilt.
- A cue with a compressor or limiter goes silent for the rest of its play if its file contains an inf.

Expected: one bad sample costs one sample.
Smallest fix, in `apply_internal` (covers the limiter, which is itself a `Plugin`):
`let mut scratch: Vec<f32> = buffer.iter().map(|s| s.to_f32()).map(|s| if s.is_finite() { s } else { 0.0 }).collect();`
This also stops NaN/inf sticking in filter, delay, flanger, reverb, phaser and de-esser state. It does not stop a huge finite sample (about 1e38) overflowing inside a boosting filter.

Note: OrbitX's Cargo.toml asks for atome 0.8.22 with no `[patch]` or path; whether the published crate matches this tree was not checked.

Related OrbitX tickets: `eq-gate-no` (same fix point, its Q1 option b), `master-output-has`, `effect-output-finite`.

## Design questions

❓ **Q1** - **Sanitize once in `apply_internal`**, instead of per effect?
➡️ Yes: one place covers every effect and answers `eq-gate-no` Q1 too.
