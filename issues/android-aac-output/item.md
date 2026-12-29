---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: open
priority: normal
---

# Android AAC: output slice built from unchecked MediaCodec offset+size

## Description

aac.rs:849 (Android MediaCodec decode path): std::slice::from_raw_parts(buffer.add(info.offset.max(0) as usize), info.size.max(0) as usize). info.offset/info.size come from AMediaCodec_dequeueOutputBuffer and are NOT clamped against the buffer length that AMediaCodec_getOutputBuffer wrote (its size out-param). If a device's MediaCodec ever reports offset+size exceeding the returned buffer, this builds an out-of-bounds slice (UB) in an unsafe block. The INPUT side already guards (size < packet.len() near line 880); the output side does not. Android-only; values are OS-produced so low probability, but it is unchecked unsafe FFI. Found by OrbitX pass-14 media-decoder hunter. Cannot compile-check the Android target on the Windows QA host.

## Design questions

❓ **Q1** - **How to handle a MediaCodec buffer whose reported offset+size exceeds the written length**: (a) clamp size to the reported buffer length (use the overlapping bytes, matches the input-side guard); (b) skip/drop that output frame entirely and continue; (c) treat it as a decode error and stop.
➡️ (a): clamp offset+size into the buffer bounds before building the slice, mirroring the existing input-side `size < packet.len()` check. Simplest, keeps playback going, removes the UB. "yes" = clamp.
