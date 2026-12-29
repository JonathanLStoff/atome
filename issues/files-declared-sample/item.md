---
created: 2026-12-28
updated: 2026-12-28
type: improvement
status: open
priority: normal
---

# A file's declared sample rate sizes effect buffers and filters unchecked

# A file's declared sample rate sizes effect buffers and filters unchecked

## Description

Found by a code read on 2026-12-28 (full scan of OrbitX and its owned crates); not reproduced. Paths are in this crate unless they start with OrbitX.

`src/plugins/atome.rs:1298-1306` with `:1330-1335` (delay), `:1409-1412` (chorus), `:1514-1516` (flanger), `:1646-1652`, `:1715-1719` (reverb), `:444-448` (`angles`), `:1895` (phaser).

OrbitX `play_audio` passes the stream's rate straight to `strip_chain` (`src-tauri/src/playback.rs:2612`, `:2616`). `audio/resample.rs:112` clamps its own copy; the effects get the raw value.
- **Huge rate:** with a declared rate near u32::MAX the delay line is about 8.6e9 floats per channel. A failed `vec!` allocation aborts the process; the `catch_unwind` around the cue (`playback.rs:1560`) cannot catch that. A shared show with such a file plus a Delay would do it.
- **Tiny rate:** `clamp(20.0, rate * 0.45)` in the phaser panics below about 44 Hz; `clamp(1.0, nyquist * 0.99)` in `angles` panics at 2 Hz or below. These are caught and only end the cue.

Smallest fix: in the `constructors!` macro (`:2043`) use `<$effect>::new(sample_rate.clamp(1_000, 768_000))`, the limits `resample.rs` uses.

Not checked: whether the WAV demuxer rejects such rates first. Related OrbitX tickets: `audio-resample-huge`, `resampler-unbounded-table`.

## Design questions

❓ **Q1** - **Clamp in the crate now**, instead of refusing the file?
➡️ Yes: refusing at import can follow `audio-resample-huge` Q1.
