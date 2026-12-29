---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: testing
priority: low
---

# Plugin hosting: helper left running, oversize state, arm64 folder, AU re-init and InitDll result

# Plugin hosting: helper left running, oversize state, arm64 folder, AU re-init and InitDll result

## Description

Found by a code read on 2026-12-28 (full scan of OrbitX and its owned crates); not reproduced. Paths starting with OrbitX are in the app; others are in this repository.

1. **Helper left running.** `src/plugins/remote.rs:273-282`: if OrbitX exits while the helper's main thread is stuck in a plugin, only the reader thread sees stdin close and it just returns. Fix: after end of input wait about 2 s, then `std::process::exit(0)`.
2. **Large states.** `write_frame` (`remote.rs:54-59`) does not check the 64 MiB limit `read_frame` enforces, so a plugin with a larger state is marked dead when asked for it. Fix: check in the writer and return an ordinary error.
3. **Windows on ARM.** `src/plugins/vst3_host.rs:424` builds `aarch64-win`, but the VST3 bundle folder is `arm64-win`. No Windows ARM target exists in OrbitX's release workflow today.
4. **AU re-activation failure (macOS).** `src/plugins/au_host.rs:1289-1342`: if `AudioUnitInitialize` fails during a reset, the new callback boxes are freed while the unit still holds their addresses. Fix: store both boxes on `self` before calling it.
5. **`InitDll` returning false (Windows).** `vst3_host.rs:479-482` carries on with a module that said it failed to start. Fix: return a load error.

## Design questions

None: five missing checks.

## Comments

### 2026-12-29T02:51:54Z · @claude

1) remote.rs host_main reader thread: after end of input (or a bad frame) it waits 2 s then std::process::exit(0). 2) remote.rs: Remote::call refuses a request over 64 MiB without marking the helper dead; host_main answers a reply over 64 MiB with an ordinary error frame. 3) vst3_host.rs: Windows bundle folder is arm64-win on aarch64. 4) au_host.rs activate: the render-context and host-transport boxes are stored on self before AudioUnitInitialize (macOS only, NOT compiled here, read twice). 5) vst3_host.rs: InitDll returning false is a LoadFailed error. Checked: cargo check --features plugins,import (and default features) passes on Windows on a copy with src/import/edits.rs at its committed state; in the working tree the check is blocked by an unrelated compile error in src/import/edits.rs:128 (mp4-edit-list change, not touched). --all-features cannot run here (ASIO SDK missing). No tests written or run; not run against real plugins or files. No Windows ARM build was checked.
