---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: open
priority: high
---

# Remote::call/process has no read timeout: a hung plugin helper blocks the audio callback forever

## Description

src/plugins/remote.rs:159-204, confirmed by code-read via OrbitX QA 2026-12-28. Remote::call (:163) does write_frame(...).and_then(|| read_frame(&mut self.from)) - read_frame is a blocking read on the helper child's stdout with NO timeout. process (:187-204) calls call(PROCESS,..). OrbitX runs process on the AUDIO CALLBACK (orbitx external.rs:519/524) while holding the shared plugin mutex. Trigger: a third-party plugin deadlocks/spins inside process on the helper side and never writes a reply frame. Result: the audio callback never returns, the whole audio engine stalls (silence/xrun), and the held shared mutex blocks every other path that locks it (orbitx external.rs build/instance/forget via POOL). is_dead() uses try_wait so it only notices a child that actually EXITED, not one that hangs. Clean fix (in this crate): give read_frame/call a bounded read timeout (e.g. a few hundred ms during process, longer for LOAD); on timeout mark self.dead=true and return Err so the caller outputs silence and the engine can respawn. The OrbitX side should also switch the audio path to try_lock + silence-on-contention (tracked OrbitX-side). This is the atome half of the cross-cutting plugin-host-hang issue.

## Design questions

❓ **Q1** - **Read-timeout policy for the plugin helper IPC**: add a bounded read timeout to read_frame/Remote::call so a hung helper cannot block the caller forever. What timeout per op? Options: (a) a short per-call timeout on PROCESS (e.g. 100-250 ms, sized so a worst-case block cannot exceed one audio period's tolerance) and a longer one on LOAD/set_state (e.g. 2-5 s); (b) one timeout for all ops; (c) a deadline passed in by the caller.
➡️ (a): PROCESS must fail fast (it is on the realtime thread) while LOAD may legitimately take seconds. On any timeout set self.dead=true and return Err so OrbitX outputs silence and can respawn. 'yes' = (a).

❓ **Q2** - **Partial-frame state after a timeout**: if a PROCESS reply times out but the helper later writes the frame, the stream is desynced. Should a timed-out Remote be treated as permanently dead (requiring respawn), or try to resync by draining?
➡️ Treat it as dead and respawn - draining a desynced length-prefixed stream is error-prone and a hung helper is already suspect. Mark dead, let the host respawn on next use.
