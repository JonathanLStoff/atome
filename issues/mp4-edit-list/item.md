---
created: 2026-12-28
updated: 2026-12-28
type: bug
status: testing
priority: high
---

# MP4 edit-list empty edit: unbounded silence allocation crashes decode

## Description

Severity: high (crash on hostile/weird input). Found 2026-12-28 by audit (Opus decode hunt), confirmed in code.

src/import/edits.rs:117-131. In start(), an edit-list (elst) entry whose media_time is negative is treated as an empty edit: u64::try_from(from) fails, so silence += length (edits.rs:126) where length is the attacker-controlled segment_duration field (up to 2^64). Unlike its sibling lead, which is clamped to LONGEST_LEAD, silence had no cap. A following entry with non-negative from returns Start{ silence }. The one-shot decode() (src/import/audio.rs:651-664) then calls begin(.., count(silence)) with count(seconds)=(seconds*rate).round() as usize * channels, and swap splices repeat_n(SILENCE, silence) in one allocation -> tens-of-TB alloc -> capacity-overflow panic or handle_alloc_error abort.

Repro: a tiny .m4a/.mp4 whose audio track carries an elst with an empty edit (media_time=-1) and segment_duration ~1e10 at timescale 1, followed by a normal edit entry.

FIXED 2026-12-28: edits.rs now caps accumulated silence with saturating_add(length).min(movie_scale * LONGEST_SILENCE_SECONDS=600). Legit files (<600s leading silence) are unaffected; hostile values are bounded to ~600s. cargo check --lib (atome) = exit 0.

## Design questions
None: an untrusted length field must be bounded before it sizes an allocation; the 600s cap mirrors the existing LONGEST_LEAD bound on the sibling field, no product choice.
