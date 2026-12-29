---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: testing
priority: normal
---

# Anything a plugin prints to stdout still ends that plugin

# Anything a plugin prints to stdout still ends that plugin

## Description

Found by a code read on 2026-12-28 (full scan of OrbitX and its owned crates); not reproduced. Paths starting with OrbitX are in the app; others are in this repository.

`src/plugins/remote.rs:283`, `:301-303`. OrbitX's macOS helper does the same (OrbitX `src-tauri/src/plugin_window.rs:836`; the Linux one was not checked).

The reply channel is the helper's real stdout, which the plugin shares. OrbitX `atome-plugin-host` (testing) names stray stdout as the cause, but the shipped fix only caps the frame size: printable text in the header's top length byte reads as more than 64 MiB, `read_frame` errors and `Remote::call` sets `dead`.

Trigger: a plugin prints a license banner or debug line on load or while playing. The cue loses its effect, or the plugin never loads.

Smallest fix: at the start of `host_main`, before any plugin loads, duplicate the stdout handle, send replies through a `File` made from the duplicate, and point process stdout at stderr or NUL (Unix `dup(1)` then `dup2(2, 1)`; Windows `DuplicateHandle`, then `SetStdHandle` and the C runtime's `_dup2`). Export it so OrbitX's own hosts can use it.

## Design questions

None: moves the protocol off the shared stream.

## Comments

### 2026-12-29T02:51:53Z · @claude

src/plugins/remote.rs: new pub fn take_stdout() duplicates stdout into a File and points process stdout at stderr (Unix dup2(2,1); Windows _dup2(2,1) plus SetStdHandle). host_main calls it before any plugin loads and writes replies through a BufWriter on that File. CHANGELOG Done line added. Checked: cargo check --features plugins,import (and default features) passes on Windows on a copy with src/import/edits.rs at its committed state; in the working tree the check is blocked by an unrelated compile error in src/import/edits.rs:128 (mp4-edit-list change, not touched). --all-features cannot run here (ASIO SDK missing). No tests written or run; not run against real plugins or files. The Unix branch was not compiled (Windows machine): read twice. OrbitX's own macOS helper (src-tauri/src/plugin_window.rs) still writes to real stdout and needs to call atome::plugins::remote::take_stdout: app-side follow-up, not done here. If stderr is closed in the helper, the redirect fails silently and stdout stays shared.
