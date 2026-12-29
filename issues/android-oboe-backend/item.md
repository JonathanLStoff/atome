---
created: 2026-12-28
updated: 2026-12-28
type: feature
status: open
priority: normal
blocked_by: ['@test-arm64-and-x86']
---

# Use Oboe on Android with an OpenSL ES fallback

**TLDR:** Reliable low-delay sound on Android.

## Scope

- [ ] Oboe by default, with an optional steadier callback
- [ ] `legacy-opensles` feature

## Facts

- Needs an Android device to check.
- SYRUP needs this in `atome-android-audio`.

## Design questions

❓ **Q1** - **Building Oboe**: Should Oboe be built from its C++ source through the Android NDK?

➡️ Yes. The NDK is already required for Android builds.

## Decided

- 2026-12-28, Q1: yes, the recommended answer, chosen by the agent under the owner's standing approval.
