---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: open
priority: normal
---

# Output: reopen after close() always fails; new(None) panics with no default device; buffer_size not validated; ring not resized to device period

## Description

Severity: normal (device re-open broken; headless panic; relates to android-sound-plays half-speed). Found 2026-12-28 by audit (output scout), code-read, confidence high on 1 and 2.

1. close() then build_stream() always fails despite the doc. src/output/mod.rs:361-366,:476-480. build_stream take()s self.consumer into the audio closure; close() drops the stream (and the consumer) but nothing restores a consumer, so the next build_stream hits consumer.take()==None and returns UnsupportedOperation 'stream already built'. The doc at :476 says reuse works. Scenario: a show closes its output to change device, then reopens -> reopen fails every time. Fix: restore/recreate the consumer on close or in build_stream.

2. new(None) panics with no default device. src/output/mod.rs:168 device.unwrap_or_else(|| default_device().expect(...)) aborts; the fn returns Self not Result. A headless machine/VM calling OutputClass::new(None,..) panics. Fix: return Result / surface an error.

3. buffer_size not validated. src/output/mod.rs:142,:145. frames as u32 with no check: Some(0)->Fixed(0), Some(-1)->Fixed(4294967295); :145 clamps the ring to max(1)=1 frame. A settings file with -1 makes every callback underrun. Fix: validate buffer_size (reject <=0, clamp to sane max) before Fixed().

4. (half-speed mechanism) Ring not resized to the device period. src/output/mod.rs:145,:157,:275-278,:390. With buffer_size None the ring holds DEFAULT_BUFFER_FRAMES=1024 but the device picks its own period; if the period >1024 the ring can never hold a full callback and the second half depends on the mixer refilling within half a period (:390), else silence. Nothing resizes the ring after build_stream reads the device period. This is the android-sound-plays symptom at larger device periods; the shipped 0.8.22 refill-wait change mitigates but does not resize. Consider resizing the ring to >= device period.

5. (medium) PlayClock::frames() torn read. src/output/clock.rs:135-138 vs advance :207-211 swaps period before adding old period to frames_before; a reader between the two sees new period + old frames_before -> total briefly steps backward. Video scheduling uses frames(). position() is guarded via furthest; frames() is not.

## Design questions
Q1 - Ring sizing when the device period exceeds DEFAULT_BUFFER_FRAMES: (a) resize the ring to at least one device period after build_stream reads it (removes the silence-on-large-period path entirely); (b) keep the current refill-wait mitigation only; (c) both.
-> (c): resize the ring to cover the device period AND keep the refill wait. 'yes' = adopt (c). Open for owner/maintainer (audio-architecture decision; ties to android-sound-plays and ADR-0002).
