# Faster dictation, startup and meetings in Uttr

Get correct text into the target app sooner, spend less CPU while idle and let people replay saved meetings while summaries and video finish.

Implementation notes: [implementation-notes-uttr-performance.md](implementation-notes-uttr-performance.md)

Visual mockup: [ui-mockup-uttr-performance.html](ui-mockup-uttr-performance.html)

## 1. Measure the wait

- [x] Before edits, time launch to usable Fn, press to feedback, release to correct visible text and Stop to playback. Include failures and dictation during meetings. Record idle CPU, navigation time, playback stalls and audio memory.
- [x] Compare warm Parakeet, Groq Turbo and standalone Scribe on matching public or generated clips. Use local substitutes unless a live test is separately authorized. Label simulated and unmeasured results.

## 2. Shorten dictation and startup

- [x] Reuse tray icons and menus so stopping capture never waits for a rebuild. Keep Cancel available and paste accepted speech exactly once.
- [x] Wake waiting transcription workers when Stop is confirmed. Reduce repeated recognition around 10–15 seconds without delaying longer speech or losing the last words.
- [x] For plain dictation outside meetings, count direct Groq network errors, timeouts and server failures. After two consecutive affected dictations, route new dictations to a compatible downloaded speech model for 30 seconds. Show the switch even when hidden. Keep text cleanup and the saved model unchanged. Resume Groq automatically.
- [x] Stop idle waveform work. Send each level once per active waveform. Check that first words come through, meeting levels move and the overlay fades.
- [x] Reduce idle shortcut polling only if tap, chord, silence and rapid re-press tests pass. Keep the 100 ms Fn release delay.
- [x] Share startup settings and defer unused work without slowing the first shortcut. For missing or uncertain permissions, show recovery even on hidden launches and wait for confirmation before enabling input.

## 3. Open History and play recordings smoothly

- [x] Give History and the player shared states for saved audio, pending work and errors.
- [x] Add a local index to fetch the newest 20 dictations, including starred ones. Verify order and full copy with 2,000 newer meetings.
- [x] Load meeting previews in batches and details on demand. Keep all meetings reachable and check focus, playback, copy and deletion.
- [x] Update transcript highlights only when active phrases change. Check overlapping speakers, backward seeks and rapid navigation.

## 4. Keep long recordings manageable

- [x] Write private, recoverable audio as it arrives. Bound memory during a two-hour meeting with stalled transcription. Keep both audio sources in sync with video through silence and the first Stop. Exclude private quick dictation. Test interruptions and disk failure.
- [x] Offer playback as soon as saved audio qualifies for History under existing rules. Finish speech, summaries and video in the background without interrupting playback.
- [x] Keep one entry through restart and prevent deleted recordings from returning. Never automatically repeat paid requests after restart.
- [x] Allow a new meeting once capture and speech processing are free. Check that finishing the previous export leaves it undisturbed.
- [x] Summarize new speech in time order with a short overlap and the last valid summary. Skip unchanged requests. Retain the current method wherever tests cannot confirm early facts and late corrections survive.
- [x] Import files in bounded blocks. Preserve the 512 MiB and two-hour limits, overlap, billing, word order, cancellation and file history.

## 5. Verify the gains

- [x] Repeat each measurement on the same Mac after its change. Target cold launch to usable Fn under 500 ms, feedback under 30 ms and warm short local dictation under 250 ms median and 500 ms at the 95th percentile. Report cloud and fallback times separately.
- [ ] Aim for navigation under 50 ms and smooth 60 fps playback.
- [ ] Have the test press Play as soon as available. Aim for playback to advance within one second of Stop when the meeting already qualifies for History and quick dictation is inactive. Report the full wait in every case.
- [ ] Keep measured reductions in work or waiting without sacrificing quality or reliability. Stop tuning when gains fall within measurement noise.
- [ ] Run repository checks, inspect native and browser flows, capture visual evidence and update the guides. Report missed targets and leave unverified results open.

Deliver implementation instruction:
Load `$deliver` and check pending decisions and required reviews. Once implementation is authorized for this revision, complete every checkbox, final review, local commits and finalization using the selected archive or cleanup mode.
