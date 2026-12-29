---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: testing
priority: low
---

# Built-in effects: gate never opens at hold 0, new channels are silent, NaN parameters pass the check

# Built-in effects: gate never opens at hold 0, new channels are silent, NaN parameters pass the check

## Description

Found by a code read on 2026-12-28 (full scan of OrbitX and its owned crates); not reproduced. Paths are in this crate unless they start with OrbitX.

None of these is reachable from OrbitX today; they affect direct users of the crate.

1. **The gate never opens when `hold_ms` is 0.** `src/plugins/atome.rs:1095`, `:1103-1111`; the range at `:1047` allows 0.0. "Open" is defined only as `holding > 0`, so a signal over the threshold sets `holding = 0` and everything is cut to `floor_db`. Fix: `let over = to_db(peak) >= self.params.threshold_db; if over { self.holding = hold_frames; } else { self.holding = self.holding.saturating_sub(1); } let open = over || self.holding > 0;`. OrbitX maps `gate` to its own `gate.rs`.
2. **Channels added after the first block are silent in filter and EQ.** `atome.rs:311-316` (`PerChannel::get`), `:728-743`, `:812-821`, `:1337-1343`: new slots start as all-zero biquads and coefficients are computed only when `applied != Some(params)`. Fix: compare `Some((params, channels))`. OrbitX uses a fixed channel count per chain.
3. **`ParamSpec::check` accepts NaN.** `src/plugins/params.rs:312`: both comparisons are false for NaN. Fix: `if !(self.min..=self.max).contains(&number)`. OrbitX blocks NaN itself (`src-tauri/src/plugins.rs:517`).

Not rated: `apply_internal` allocates a buffer every block (`mod.rs:800`); no flush-to-zero for denormals was found.

## Design questions

None: three missing guards.

## Comments

### 2026-12-29T02:51:54Z · @claude

src/plugins/atome.rs: gate is open while over threshold or holding (opens at hold_ms 0); filter, EQ and delay damping recompute coefficients when the channel count changes (applied keyed on params plus channels). src/plugins/params.rs: ParamSpec::check refuses NaN via range contains. Checked: cargo check --features plugins,import (and default features) passes on Windows on a copy with src/import/edits.rs at its committed state; in the working tree the check is blocked by an unrelated compile error in src/import/edits.rs:128 (mp4-edit-list change, not touched). --all-features cannot run here (ASIO SDK missing). No tests written or run; not run against real plugins or files.
