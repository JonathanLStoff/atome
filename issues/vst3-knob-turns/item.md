---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: open
priority: high
---

# VST3 knob turns made while the cue is not playing are missing from the saved state

# VST3 knob turns made while the cue is not playing are missing from the saved state

## Description

Found by a code read on 2026-12-28 (full scan of OrbitX and its owned crates); not reproduced. Paths starting with OrbitX are in the app; others are in this repository.

`src/plugins/vst3_host.rs:899-913` (`save_state`), `:915-933` (`load_state`), `:1601-1621` (`Host::edit` / `take_changes`), `:1662-1665` (`performEdit`), `:1253-1255` (the only place edits are drained). `src/plugins/host.rs:313-317`: a zero-frame block returns early.

An edit from the plugin's window goes only into `host.edits`; the processor component gets it at the next `process`. `save_state` calls `IComponent::getState` without delivering those edits first.

Trigger A (save): open the plugin window with the cue stopped, turn knobs, close the window. OrbitX `src-tauri/src/plugin_window.rs:371-379` calls `external::current_state` (`external.rs:548`), the component returns its old state, and OrbitX writes that to the row. The session sounds right (queued edits arrive on the next play); after save and reopen the edits are gone. `keep_open_states` (`plugin_window.rs:394`) has the same hole.

Trigger B (restore): edits are pending and the row's state is changed (undo). `external.rs:495-502` calls `set_state`; `load_state` does not clear `host.edits`, so the next block re-applies the undone values.

Affects plugins that keep separate processor and controller state (the VST3 SDK model).

Smallest fix: in `save_state`, if active and `take_changes()` is `Some`, call `process` once with `numSamples = 0`, `numInputs = 0`, `numOutputs = 0` and `inputParameterChanges` set (the SDK's parameter flush), then `getState`. In `load_state`, clear `host.edits` before `setState`.

Related, separate: `save_state` never calls `IEditController::getState`, so controller-only settings are not saved; adding it changes the saved byte format.

## Design questions

❓ **Q1** - **Flush with a zero-sample block**, not one silent block?
➡️ Yes: a silent block would advance tails and could disturb a playing cue.

❓ **Q2** - **Controller-only state**: a separate ticket with a format version marker, after this one?
➡️ Yes: it changes saved data.
