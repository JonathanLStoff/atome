---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: open
priority: high
---

# Android AAC decode spins forever once MediaCodec is in an error state

# Android AAC decode spins forever once MediaCodec is in an error state

## Description

Found by a code read on 2026-12-28 (full scan of OrbitX and its owned crates); not reproduced. Paths starting with OrbitX are in the app; others are in this repository.

`src/import/aac.rs:867-888`; `drain` at `:828-863` returns nothing on errors.

`decode` loops on `if index < 0 { self.drain(..); continue; }`. A negative index is not only "try again later" (-1): `AMediaCodec_dequeueInputBuffer` also returns negative error codes when the codec has failed, been reclaimed, or its media service died (return codes from knowledge, not checked in docs). `drain` treats every other negative index as "nothing ready", so the loop has no exit and is a busy loop.

Reach: OrbitX `src-tauri/src/playback.rs:2590` (`stream_reader`), waveform and loudness reads, and import through `to_flac_into` (`project/actions.rs:330`, `:396`). The hang is inside `read` or open, so a cue's stop flag is never checked.
Actual: the thread pins a CPU core, and GO, stop or import never finishes.

Smallest fix: count tries; `if index != TRY_AGAIN_LATER || tries > 100 { return Err(format!("MediaCodec would not take a packet ({index})")); }`. `OsAacDecoder` then turns each error into a skipped packet, so the file runs to its end.

## Design questions

❓ **Q1** - **A dead codec skips on to the end of the file for now**, with a visible error as a later step?
➡️ Yes: ending the hang comes first.
