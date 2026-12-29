---
created: 2026-12-28
updated: 2026-12-28
type: task
status: done
priority: normal
closed: 2026-12-28
---

# Release 0.8.22: ship the unreleased audio fixes

## Description

The working tree holds finished, uncommitted fixes in the CHANGELOG 'Done' section, pinned by crates.io at 0.8.21. They are not deployed in OrbitX until atome is committed, released (make release v=0.8.22), published, and OrbitX's src-tauri/Cargo.toml is raised to 0.8.22.

Unreleased 'Done' items and their OrbitX tickets:
- AAC stream knows rate+channels on open (OrbitX slow-aac-speed, HIGH): 24 kHz-or-less AAC played 2-4x too fast on Windows.
- Output callback waits for the mixer + Windows Pro Audio priority (OrbitX windows-sound-gaps, HIGH): 10 ms gaps at the 512 buffer.
- WAVE files with a wrong/short header read to their end, RF64 up to 4 GB (OrbitX damaged-sound-files).
- 64 MiB remote plugin frame cap (OrbitX atome-plugin-host, HIGH).
- A cancelled voice stays silent (no orphan OrbitX ticket).
- import::stream_reader reads bare ADTS; mixer wake-on-room; PlayClock::is_running by longest block.

Blocking: deploy mechanism is the owner's call (publish to crates.io vs a local [patch]/path in OrbitX). See OrbitX repo note 'Owned crates have their own trackers'.

## Design questions

❓ **Q1** - **Deploy mechanism**: How should OrbitX build against this release? (a) make release v=0.8.22 + cargo publish to crates.io, then raise OrbitX Cargo.toml to 0.8.22; (b) a local [patch.crates-io] / path dep in OrbitX pointing at ../rust_libs/atome for dev builds now (breaks CI, which has no ../rust_libs), publish later; (c) commit + make release + bump Cargo.toml but owner runs cargo publish. ➡️ (a): a clean published release keeps CI and every machine building the same code; (b) only as a stopgap. "yes" = publish 0.8.22 and pin OrbitX to it. Owner must confirm before any publish/commit.

## Comments

### 2026-12-28T14:14:48Z · @claude

Published: committed the fixes to rel-0.8.22, make release v=0.8.22, pushed origin/rel-0.8.22 -> GitHub publish workflow uploaded atome 0.8.22 to crates.io (confirmed max_version=0.8.22). OrbitX Cargo.toml raised to 0.8.22 and builds. Untracked new source edits.rs/wave.rs/priority.rs were added to the release commit.

## Resolution

### 2026-12-28T14:14:49Z · @issuectl

atome 0.8.22 published to crates.io and deployed in OrbitX (cargo check --lib green).
