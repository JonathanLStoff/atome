---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: testing
priority: normal
---

# Mixer: NaN aux-send weights reach output; unchecked schedule index can panic the audio thread

## Description

Severity: normal (NaN to float output; audio-thread panic on bad caller index). Found 2026-12-28 by audit (mixer scout), code-read, confidence medium.

1. NaN/inf aux-send weight reaches output unchecked. src/output/mixer.rs:551-567 and :662-669. apply_aux sanitizes the send gain (:560) and apply_levels sanitizes pan (:528), but the per-channel weight in aux.map is never checked. commit_voices multiplies each sample by weight (:667 S::from_f32(sample*weight)) into aux_mix, summed into mix (:736-738). set_send(voice,send,vec![(0,0,f32::NAN)],1.0,over,false) -> every sample of that voice on ch0 becomes NaN in a float output (integer output hides it via the cast). Fix: sanitize weight like gain/pan.

2. Unchecked schedule index panics the audio thread. src/output/mixer.rs:590-598,:609 and src/output/scheduler.rs:94,:156. index+samples.len() (scheduler) and end=start+(samples.len()-skip) (mixer.rs:591) are unchecked. An index near usize::MAX wraps to a small end, passes the MAX_SCHEDULE_AHEAD check (:592), mix.resize(end) runs small, then mix[start..end] (:609) has start>end -> panic (debug+release). Only the unvoiced path slices. Trigger: a video engine computes index=(pts-offset) as usize with a negative value. Fix: checked_add / reject out-of-range index.

3. (lower) Master effect with a different channel count rounds frames wrong (mixer.rs:780-790,:969-971): set_master takes channel count from the caller unchecked vs the output channel count; a 6ch output with set_master(limiter,2) rounds partial frames and every later sample lands on the wrong channel. 4. (low) Unchecked frames*channels in scheduler duration helpers (scheduler.rs:198,:229,:241; mixer.rs:142) — debug panic / release wrap on huge durations. 5. (low) mixer.rs:953 .expect on thread spawn aborts on resource exhaustion.

## Design questions
None: untrusted/caller sample weights must be sanitized before reaching the device, and a schedule index must be range-checked before indexing the mix buffer; standard audio-thread safety, no product choice.

## Comments

### 2026-12-29T02:51:54Z · @claude

1) src/output/mixer.rs apply_aux: non-finite aux map weights become 0. 2) mixer.rs apply: end uses checked_add and the command is counted as dropped on overflow or past MAX_SCHEDULE_AHEAD; src/output/scheduler.rs schedule and schedule_wait return ErrorKind::InvalidInput when index + len overflows. 4) frames*channels in scheduler uses saturating_mul; ramp start+len in mixer uses saturating_add. NOT done: 3) master effect channel count mismatch (the mixer does not know the output channel count; set_master takes it from the caller) and 5) the expect on mixer thread spawn (fixing changes the public signature of MixerHandle::spawn). Checked: cargo check --features plugins,import (and default features) passes on Windows on a copy with src/import/edits.rs at its committed state; in the working tree the check is blocked by an unrelated compile error in src/import/edits.rs:128 (mp4-edit-list change, not touched). --all-features cannot run here (ASIO SDK missing). No tests written or run; not run against real plugins or files.
