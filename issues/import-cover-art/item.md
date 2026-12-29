---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: open
priority: normal
---

# Import: cover-art size not capped before copy; unchecked AAC duration/frame-count math

## Description

Severity: normal-low, filed in atome (OrbitX imports untrusted audio). Found by OrbitX QA scout; MP3/Ogg/FLAC paths and import/section.rs not read, so sweep is partial.

1. (normal, med) src/import/audio.rs:366-408 probe_cover_art runs symphonia with MetadataOptions::default() then visual.data.to_vec() (:390,:405) with NO atome-side size check. A malformed ID3 APIC / MP4 covr with a huge declared size (e.g. 4 GB) is most likely allocated INSIDE symphonia during probe, before atome sees it; atome then copies it again. Fix must cap the picture size before/during probe (MetadataOptions limit, or reject visual.data.len() over a cap) - capping after to_vec is too late.

2. (low, high) src/import/aac.rs:1142: units*1024*u64::from(stream.rate)/... is an unchecked multiply; units scans every ADTS frame (:1137), rate up to 2^24. Overflows at ~1e9 frames (multi-GB file): debug panic / release wrong total. Fix: checked_mul or u128 (as frames_at already does).

3. (low, high) src/import/audio.rs:323-327 frames_at computes in u128 then casts as u64 at :327; a result over u64::MAX wraps silently -> wrong total_frames (drives duration + stop point). Fix: u64::try_from(...).ok(), caller treats None as unknown.

4. (low, med) src/import/audio.rs:502 and src/import/aac.rs:375 truncate a usize channel count to u16; only a hostile decoder reporting >65535 channels reaches it. Fix: u16::try_from with an error.

Cleared: wave.rs:47-64 (subtractions guarded by exactly reads, align>=1), edits.rs:60-80 (checked_add + MOST_BOXES), import/mod.rs descriptor/EBML (checked_add, bounded get), import/mod.rs:307-313 (frames/duration guard zero ch/rate), drain MAX_DRAIN_RESERVE saturating_mul, seek rate max(1) + try_from_secs_f64.

## Design questions

❓ **Q1** - **Cap cover-art before allocation (finding 1)**: Stop a huge tag-declared picture size from allocating. Options: (a) set a MetadataOptions limit so symphonia itself bounds the visual size during probe; (b) if symphonia exposes no such limit, skip reading visuals in probe and read the picture separately with an atome size cap, rejecting over N MB. ➡️ (a) if available, else (b): the cap must apply before/at the probe allocation, not after to_vec. Pick a sane cap (e.g. 32 MB cover art). "yes" = cap cover-art at/ before probe.

❓ **Q2** - **Checked duration/frame math (findings 2,3,4)**: Make the AAC duration multiply, the frames_at cast, and the channel-count conversion overflow-safe. Options: (a) checked_mul/u128 for the duration, u64::try_from for frames_at (None = unknown), u16::try_from for channels (error on overflow). ➡️ (a): a multi-GB or hostile file should yield a clean error or 'unknown', never a panic or a wrapped wrong value. "yes" = checked math + try_from everywhere here.
