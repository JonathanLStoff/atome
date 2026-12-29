---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: open
priority: normal
---

# A level change during a fade-out cancels the stop

# A level change during a fade-out cancels the stop

## Description

Found by a code read on 2026-12-28 (full scan of OrbitX and its owned crates); not reproduced. Paths starting with OrbitX are in the app; others are in this repository.

`src/output/mixer.rs:533-548`: `apply_gain` replaces the whole `Ramp`, including `then_cancel: true`.

Sequence: `fade_out(v)` starts; before it ends `set_gain(v, level, ...)` arrives and writes `then_cancel: false`. The voice ramps back up and is never canceled; everything it had queued plays out.

Reach in OrbitX: Stop is safe (setters check `adjustable()`). Pause is not: it fades with `PAUSE_FADE` (20 ms, OrbitX `src-tauri/src/playback.rs:2833`) and does not set stop, and `set_volume`, `set_gain` and `reduck` (`:1889-1935`, `:2030-2045`) still reach that voice. Moving a fader, or a ducking cue starting or ending, inside those 20 ms leaves the paused cue audible for up to the queued lead (2 s default, 10 s max).

Smallest fix, top of `apply_gain`: `if !change.then_cancel && self.gains.get(&change.voice).is_some_and(|r| r.then_cancel) { return; }`. A second, shorter `fade_out` still overrides, which OrbitX `stop-cannot-silence` relies on.

Not checked: whether vtome relies on `set_gain` rescuing a fading voice. Correction for OrbitX `cancel-superseded-voices`: a completed fade does cancel the voice inside atome (`mixer.rs:748-751`).

## Design questions

❓ **Q1** - **A fade-out is final**: later level changes are ignored?
➡️ Yes: it is documented as a stop.
