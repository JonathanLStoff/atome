---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: testing
priority: normal
---

# Seeking to the end of a file fails for many FLACs and MP4s

# Seeking to the end of a file fails for many FLACs and MP4s

## Description

Found by a code read on 2026-12-28 (full scan of OrbitX and its owned crates); not reproduced. Paths starting with OrbitX are in the app; others are in this repository.

`src/import/audio.rs:897-949` (`SymphoniaStream::seek`). `AudioStream::seek` promises "`frame`, or the end for one past it". The code clamps to `total`, then asks Symphonia for the time `total / rate`.
- FLAC: the demuxer accepts `ts == num_frames`, resyncs looking for a frame that does not exist and returns an error.
- MP4: `find_sample_for_timestamp(ts)` returns `None` at the end, which becomes `OutOfRange`.
- It works only when the time conversion rounds down one frame; the test `a_seek_past_the_end_is_the_end` (`tests/seek.rs:73`) passes for that reason.

Reach in OrbitX:
- Pause during an effect tail: `src-tauri/src/playback.rs:2997-3015` counts tail silence in `stream_frames`; pausing then calls `stream.seek(at.min(stream_frames))` at `:2840-2844`, past the file's end. The cue dies with "could not resume".
- Trim start equal to the file length: `Section::new` at `playback.rs:2593` errors with "could not play from its trim" (OrbitX `start-typed-past`).

Smallest fix, right after `frame` is clamped at `:900`: `if AudioStream::<S>::total_frames(self) == Some(frame) { self.pending.clear(); self.taken = 0; self.pending_at = None; self.emitted = frame.saturating_mul(channels); return Ok(frame); }`.

Related small item: `src/import/section.rs:138` `self.at - self.start` underflows when the trim start is past the end (use `saturating_sub`).

## Design questions

None: makes the code meet its own documented contract.

## Comments

### 2026-12-29T02:51:54Z · @claude

src/import/audio.rs SymphoniaStream::seek: a seek to exactly total_frames returns at once with pending cleared and emitted set to the end, so the next read returns 0 (read stops on emitted >= limit) and no container seek is asked. src/import/section.rs: seek result uses saturating_sub. Checked: cargo check --features plugins,import (and default features) passes on Windows on a copy with src/import/edits.rs at its committed state; in the working tree the check is blocked by an unrelated compile error in src/import/edits.rs:128 (mp4-edit-list change, not touched). --all-features cannot run here (ASIO SDK missing). No tests written or run; not run against real plugins or files.
