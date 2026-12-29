---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: open
priority: normal
---

# Import: MP4 box walk overflow, AAC priming replayed in Matroska loops, raw AAC stops at a refused frame

# Import: MP4 box walk overflow, AAC priming replayed in Matroska loops, raw AAC stops at a refused frame

## Description

Found by a code read on 2026-12-28 (full scan of OrbitX and its owned crates); not reproduced. Paths starting with OrbitX are in the app; others are in this repository.

1. **MP4 box walk overflows on 64-bit box sizes.** `src/import/mod.rs:1032-1057` (`offset + size` at `:1045`, `offset += size` at `:1057`); same pattern in the ASF walk at `:899-920`. A size-1 box takes its size from an unchecked u64. With no `overflow-checks` in release the sum wraps and `offset` can move backwards; `MAX_CHUNKS` (4096) limits each level, but recursion to depth 8 multiplies it, so the import or tag read effectively never ends (debug builds panic). Reached through `find_type` from `to_flac_into`, `import::stream`, `waveform::from_file`; not from `stream_reader`. The import cancel flag cannot interrupt it. Fix: `let Some(next) = offset.checked_add(size) else { break };` in both walks (`src/import/edits.rs:76` already does this).
2. **AAC in Matroska plays its encoder priming again after a seek to 0.** `src/import/audio.rs:889-893`, `:824-830`, `:923-946`; correct at open, `:787-797`. `seek` never uses `early`; the first packet's negative time is clamped to 0, so its priming is played. `Section::wrap` calls `seek(0)` on every pass of an untrimmed loop: about 21-23 ms of priming at each wrap. Only MKV cues played in place. Medium confidence: measure a looped AAC .mkv first (OrbitX `aac-sound-late` checked "after five seeks" without saying if 0 was one).
3. **Raw `.aac` stops at the first refused frame.** `src/import/aac.rs:1147-1162`, `:1165-1182`, `:1207-1217`, `:1232-1241`. (a) `decode_next` returns `Err` when the OS decoder refuses one frame, ending the cue; the same AAC in MP4 or MKV skips the packet. (b) `next_frame` returns `None` when the sync word is missing, so junk mid-file ends the sound with no error. (c) if the decoder later outputs fewer channels, `frames` becomes 0 and `while self.frame < frame` in `seek` never advances (low likelihood). Fix: skip a refused frame; `if frames == 0 { self.taken = self.pending.len(); continue; }`.

## Design questions

❓ **Q1** - **Lost ADTS sync (item 3b)**: scan forward to the next valid header, requiring a second valid header at the computed length?
➡️ Yes: one bad block should not end the sound, and the second header keeps junk from being decoded.
