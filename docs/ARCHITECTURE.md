# Uttr Architecture

This document records the repo boundaries that are easy to blur during desktop feature work. See [Performance measurements](PERFORMANCE.md) for workloads, timings and limits.

## Desktop Capture Flow

- `src-tauri/src/shortcut/` owns shortcut registration, settings commands, and routing shortcut events into actions.
- `src-tauri/src/transcription_coordinator.rs` owns push-to-talk versus toggle lifecycle for transcription bindings.
- `src-tauri/src/actions.rs` owns recording start/stop decisions, transcription finalization, post-processing, Ask Selection LLM requests, history writes, tray state, and high-level UI events.
- `src-tauri/src/app_context.rs` owns nearby macOS app context capture. It may provide app, window, and selected text context, but it should not decide product behavior.
- `src-tauri/src/clipboard.rs` owns normal dictation paste/copy behavior. Ask Selection should not use this paste path because it displays answers instead of replacing text.
- `src-tauri/src/managers/full_system_audio.rs` owns native meeting source capture. Live meetings use timestamped source blocks for both playback and transcription, including the last drain at Stop.
- During full-system meeting capture, `src-tauri/src/transcription_coordinator.rs` may run normal dictation as a nested quick action. `src-tauri/src/managers/audio.rs` owns microphone borrow, sample boundary, and restore behavior; full-system session lifecycle stays owned by `src-tauri/src/managers/full_system_audio.rs`.
- `src-tauri/src/scribe_live/` owns ElevenLabs streaming for standalone dictation. The shortcut listener confirms a continuous plain Fn push-to-talk hold before its operation can send audio. The recorder supplies audio by sample position, and the dictation action owns cancellation, final speech checks, history, and paste.
- `tray.rs` caches icons and shares the Cancel menu across recording and transcription. Accepted Stop wakes the incremental worker in `managers/transcription.rs`. Reusing a single completed 10-second opening still requires 15 seconds of total audio. A shorter tail can lose or duplicate words.

## Startup And Speech Routing

- The main window shares one initial settings read across input and language setup. Key status reads run independently. Separate panels request only the app language, and the sound picker checks custom sounds when mounted.
- `useInputStartup.ts` uses the shared settings store and checks macOS Accessibility and Microphone permissions before completing onboarding. `commands::initialize_input` rechecks both grants and onboarding before starting keyboard automation, shortcuts and the audio recovery monitor once. Missing or uncertain grants bring up recovery even on hidden launches.
- `managers/transcription/groq_health.rs` tracks primary direct Groq requests for plain standalone dictation. The press fixes the route. Count at most one outcome per admitted operation, even across chunks, retries and local recovery. Two consecutive network, timeout or 5xx failures start a 30-second cooldown. A direct success or other direct error breaks the streak. Ignore cancelled and silent input.
- During cooldown, new eligible presses use a compatible downloaded model when available. Automatic language selection requires known detection support. A local route sends no speech probe. Expiry, a model, language or key change, or relaunch clears the state. Meetings, nested dictation, translation, Ask Selection, files, proxy, OpenAI and Scribe stay outside this policy.
- Temporary local recognition leaves the saved model and text cleanup unchanged. Configured cloud cleanup may still receive text and app context.

## Meeting Recordings

- `HomeWorkspace.tsx` passes one display ID through `commands/audio.rs` and the coordinator for a single Start. Shortcuts carry no display ID. `src-tauri/swift/meeting_displays.swift` owns previews and the temporary monitor outline.
- `src-tauri/swift/meeting_screen.swift` captures one whole display with ScreenCaptureKit. It writes fragmented H.264 video, samples the pointer and prepares JPEGs on a separate queue. A static screen holds its last frame. A known interruption leaves a blank interval. Losing a display never switches capture to another monitor.
- `actions.rs` drains capture into a bounded queue. A worker writes the private 16 kHz mono mix and separate speech queues through `actions/meeting_audio.rs`. `actions/meeting_speech.rs` detects phrases per source. Mixing uses the screen's monotonic clock, preserving silence and excluding borrowed microphone audio. A storage error or backlog overflow stops capture and preserves available files.
- `src-tauri/src/meeting_feed.rs` owns the [local meeting feed](MEETING_FEED.md). Its bounded queue lets capture continue when the writer falls behind. Readers only access files.
- The first Stop fixes the cutoff even if quick dictation delays shutdown. After screen callbacks finish and the timed audio tail drains, the worker syncs the WAV. `MeetingPublication` can publish once there is valid video, transcript text or nonempty audio with a speech failure or timeout. Otherwise the WAV stays private until speech settles. Discard unqualified audio-only sessions.
- `managers/history/meetings.rs` journals a qualified draft and hard-links the WAV into recordings. A single SQLite transaction moves the draft into History. Playback can start then. Each speech track settles its original request before its queued tail. The feed closes after speech drains.
- Once meeting speech and any nested dictation finish, the coordinator returns to idle and emits `meeting-released` for that operation ID. A failed History refresh cannot block release.
- A `MeetingJob` scopes late writes to the same row ID, filename and source. Summary and video may finish during another meeting. Swift validates and moves the temporary MP4 into place. Rust removes `screen.mov` only after committing successful export status. Deletion cancels and waits for writers before removing the matching media and row.
- On restart, recover only journaled drafts with matching WAVs. Recognize a finished MP4 and mark unresolved pending parts interrupted. Never replay provider requests. Leave unjournaled audio private for manual recovery.

## Meeting Summaries

`actions/meeting_summary.rs` orders turns by capture time, microphone first on ties, independently of feed publication. Hold back turns at or after the earliest unfinished audio on either track. Current providers need the entire settled transcript plus the last valid summary. A short overlap can lose an early fact omitted from the summary.

Skip unchanged attempts, including at Stop. A failed or malformed reply preserves the previous summary and leaves the missed speech in the next expanded request if summaries remain enabled. Report an incomplete final update as failed. `summary_client.rs` checks proxy limits before sending. The transcript and previous summary allow 80,000 and 12,000 UTF-16 units respectively, with 512 KiB for the encoded body.

## History And File Imports

- `managers/history.rs` orders both lists by descending timestamp, then ascending ID. A partial index serves the newest 20 dictations including starred rows, with full processed text or the raw fallback. Meetings use a timestamp and ID cursor, 20 previews per page and up to 400 characters each. Fetch full details by ID on open or copy. Automatic cleanup excludes meetings.
- `useSavedMeeting.ts` refreshes the selected row and playback on matching History updates and rejects stale reads. `HomeWorkspace.tsx` mounts the player before the remaining transcript groups. `activeTurns.ts` indexes overlapping turns so playback and seeks update only changed highlights.
- `audio_toolkit/audio/import.rs` decodes file transcription input through one resampler into an anonymous temporary file. Validate the 512 MiB and two-hour limits before upload. `commands/transcription.rs` reads one route-sized range at a time and stitches in order. Exclude the two-second overlap before rounding each chunk's unique seconds up for billing. Closing the file releases staging on success, cancellation or error. File history keeps text and the source path.
- Disk use grows with duration even when PCM memory is bounded. A 16 kHz mono float stream takes 230.4 MB per hour. Imports can stage 460.8 MB. Meetings also need room for both speech backlogs, the mix, a 115.2 MB per hour WAV and any screen capture and export files.

## Overlay And Floating Panels

- `src-tauri/src/overlay.rs` owns native always-on-top windows, screen positioning, monitor clamping, show/hide events, and mic-level forwarding. Gate level calculation on active waveforms and send each update once to its window, the overlay for dictation or the main window for meetings. Preserve microphone pre-roll independently.
- `src/overlay/` owns the compact recording bar and the separate non-focusing local speech notice. Both stay non-interactive.
- `src/ask-selection/` owns the interactive Ask Selection panel. It listens for `ask-selection-state`, renders thinking/result/error states after recording, handles the current-session follow-up chat UI, closes on `Esc` or the close button, and copies assistant answers on click.

## Settings And Labels

- `src-tauri/src/settings.rs` remains the source for persisted shortcut ids and default binding metadata.
- The `edit_mode` setting key and shortcut id are compatibility names. User-facing labels should say Ask Selection.
- `src/components/settings/` owns the settings UI for enabling Ask Selection and editing its shortcut.
- Scribe selection applies to standalone microphone dictation. The saved compatible model serves meeting, file, Ask Selection, and translation requests.

## Dependency Direction

- Backend actions may call overlay/window helpers, history, transcription, summary providers, and clipboard utilities.
- Frontend panel code should not know about recording internals. It receives state payloads from Rust and sends only local UI actions such as close, copy, and current-session follow-up messages. Ask Selection may include selected text in its local webview state for display and current-session follow-ups; diagnostics and logs must remain content-free.
- For microphone dictation, an ElevenLabs or OpenAI failure can trigger one Groq pass over the retained recording. The retry uses the same speech checks, cancellation, history, and paste path as the original attempt. A successful retry may replace the failed model if it is still selected.
- Normal dictation and meeting recording should not depend on Ask Selection UI code.
- Meeting raw transcript labeling is source-based. `Me` maps to local microphone audio, and `Them` maps to captured system audio; individual remote-speaker diarization is a separate feature.
