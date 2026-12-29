---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: open
priority: high
---

# On Windows an open native menu or file dialog in a plugin's window stops that plugin's audio

# On Windows an open native menu or file dialog in a plugin's window stops that plugin's audio

## Description

Found by a code read on 2026-12-28 (full scan of OrbitX and its owned crates); not reproduced. Paths starting with OrbitX are in the app; others are in this repository.

`src/plugins/remote.rs:286-308` (`host_main` loop), `:378-403` (`pump_messages`).

One thread both dispatches window messages and answers PROCESS requests.
- `DispatchMessageW` does not return while a plugin runs a nested modal loop (`TrackPopupMenu`, `GetOpenFileName`, `MessageBox`). No request is served until the user dismisses it.
- `while PeekMessageW(..) != 0` has no limit; a view that keeps itself invalidated can keep the loop from reaching `recv_timeout`.

Trigger: a cue is playing through a VST3 with its window open and the user opens a native preset menu in it. OrbitX keeps only 150 ms of audio ahead while a window is open (OrbitX `src-tauri/src/playback.rs:48`, `:2741-2744`), so sound drops out until the menu closes.

Order matters: `remote-call-process` (here) and OrbitX `stop-hung-external` propose a read timeout (100 ms to 2 s). With this fault unfixed, that timeout would report "Crashed" and kill a healthy helper whenever a menu stays open. Fix this before or with the timeout.

Smallest fix: a message-only window on the helper's main thread; the stdin reader thread `PostMessage`s to it after each `requests.send`; requests are drained in its window procedure with a re-entry guard (as OrbitX's macOS helper does with `Runner::serving`). Stopgap for the unbounded half: cap the pump at about 64 messages per pass.

## Design questions

❓ **Q1** - **Serve PROCESS from inside the nested loop on the UI thread**, not from a second audio thread?
➡️ Yes: it keeps today's single-thread access to `Plugin`.
