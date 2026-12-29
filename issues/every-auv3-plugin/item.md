---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: testing
priority: normal
---

# Every AUv3 plugin is listed but can never load

# Every AUv3 plugin is listed but can never load

## Description

Found by a code read on 2026-12-28 (full scan of OrbitX and its owned crates); not reproduced. Paths starting with OrbitX are in the app; others are in this repository.

`src/plugins/au.rs:42-59`, `src/plugins/au_host.rs:161-169`, `src/plugins/scan.rs:184-191`.

`scan::au()` returns v2 and v3 units, v3 tagged `PluginFormat::Au3`. OrbitX `src-tauri/src/external.rs:126` discards the tag and stores `format: "au"`; `au::load` searches `AuScanner::scan()`, which skips every component with `IsV3AudioUnit`, so the result is `PluginNotFound`. OrbitX desktop builds enable `au3` through the `plugins` feature.

Trigger: on macOS add any app-extension Audio Unit from the effect list. The row is created, then reports failed or crashed on every play.

Smallest fix: in `au::load`, when the id is not found among v2 units and `au3` is enabled, also search `Au3Scanner::new().scan()`. `AuPlugin::load_from` already handles v3, so saved rows start working with no app change. The docs in `au3.rs:19-27` and `au3_scan.rs:25-32` still say async loading is not implemented.

## Design questions

None: a missing lookup.

## Comments

### 2026-12-29T02:51:54Z · @claude

src/plugins/au.rs: au::load now falls back to au3::load (Au3Scanner) when the id is not among v2 units and the au3 feature is on, so rows saved with format au load a v3 unit. Apple-only code: NOT compiled on this Windows machine, read twice. The stale docs in au3.rs:19-27 and au3_scan.rs:25-32 (async loading 'not implemented') were left as they are. Not run against a real AUv3. CHANGELOG Done line added.
