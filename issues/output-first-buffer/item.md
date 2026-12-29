---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: open
priority: low
---

# Output: first buffer before its gain, clock jump ahead, and sample index wrap on 32-bit

# Output: first buffer before its gain, clock jump ahead, and sample index wrap on 32-bit

## Description

Found by a code read on 2026-12-28 (full scan of OrbitX and its owned crates); not reproduced. Paths starting with OrbitX are in the app; others are in this repository.

1. **A voice's first buffer can play before its gain, pan or bus is applied.** `src/output/mixer.rs:837-874`: `tick` takes aux, gains, levels and sends first, then drains the sample commands. If the feeder calls `send`/`set_gain` and schedules in between, up to one buffer goes out at gain 1.0. Low likelihood; `priority::raise()` does nothing outside Windows (`priority.rs:30-31`), so other platforms are more exposed. Fix: move the command drain (`:869-877`) above the cancel loop at `:827`.
2. **`PlayClock::position()` can jump up to one buffer ahead, then freeze.** `src/output/clock.rs:105-129` against `:207-218`: `advance` stores `called_at` last, so a reader in between combines the old `called_at` with the new `frames_before`; `furthest.fetch_max` keeps the bad value until real time catches up (10.7 ms at 512 frames). OrbitX's `VideoClock` follows it. Fix: an even/odd sequence counter around `advance` and `extend` with a bounded retry in `position()` and `frames()`. This corrects item 5 of `output-reopen-after`, which says `position()` is guarded.
3. **The sample index wraps on 32-bit Android.** `mixer.rs:361`, `:808` (`cursor: usize`), `:583`, `:694`. OrbitX ships armv7. The interleaved index overflows after 12.4 h at 48 kHz stereo, 3.1 h at 192 kHz stereo or 48 kHz 8 channels. At the wrap, blocks look late and are dropped, a finishing cue can lose its tail, and a voice can stay in the map. On mobile, `doze` closes the engine after 60 s idle, which resets the cursor. Fix: `u64` for `MixCommand::index`, `cursor`, `start` and `seen` (public API change).

## Design questions

❓ **Q1** - **Index width (item 3)**: change to `u64` with the next breaking release, not now?
➡️ Yes: it needs 12 hours without an idle minute on a 32-bit phone.
