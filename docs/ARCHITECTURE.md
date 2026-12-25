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
- `src-tauri/src/scribe_live/` owns ElevenLabs and Soniox streaming for standalone dictation. The shortcut listener confirms a continuous plain Fn push-to-talk hold before its operation can send audio. The recorder supplies audio by sample position, and the dictation action owns cancellation, final speech checks, history, and paste.
- `tray.rs` caches icons and shares the Cancel menu across recording and transcription. Accepted Stop wakes the incremental worker in `managers/transcription.rs`. Reusing a single completed 10-second opening still requires 15 seconds of total audio. A shorter tail can lose or duplicate words.

## Main Window And Tray

- Both the AppKit status button and Tauri tray view call `toggle_tray_window`. A primary click closes a focused window visible on the clicked display’s active Space or restores it. On macOS, match the pointer against the full screen frame and center the window in the visible frame only when changing displays. The main window uses `MoveToActiveSpace` and checks `isOnActiveSpace` before toggling. Leave the macOS status item’s menu detached. Only secondary clicks open the cached menu, including Cancel during recording or transcription.
- `App.tsx` owns navigation. Tray clicks, Open Uttr and ordinary focus changes preserve the current view. The webview ignores the legacy `show-settings` event. On launch, restore the sidebar ID from `uttr.sidebar.section` in local storage. Show Record for a new profile, an unavailable page or a live recording at startup. History stores its tab separately.
- On macOS, a hidden, minimized or fully covered main window waits for a fresh frame before fading in. `MainWindowReady` acknowledges the current open request after the page mounts and paints. Closing cancels the request. A nonzero alpha keeps WebKit rendering. A missing response falls back after six seconds during startup or 900 ms once the page is ready.
- Escape in the main webview, the native close button and the tray toggle share `CloseRequested`. On macOS, `macos_window.rs` fades the window out before hiding it. A new show request cancels the pending close. Closing exits Uttr if the tray is disabled. Quit in the tray menu requests exit code 0.
- The macOS main window overlays its native title bar. `DesktopTitleBar.tsx` leaves room for the red close button and marks the full title bar as draggable. Only the main window has permission to initiate a drag.
- The tray menu shows the configured `copy_last_transcript` shortcut. The menu and global shortcut paste into the focused app. An empty or audio-only entry leaves the clipboard alone.

## Startup And Speech Routing

- The main window shares one initial settings read across input and language setup. Key status reads run independently. Separate panels request only the app language, and the sound picker checks custom sounds when mounted.
- `useInputStartup.ts` uses the shared settings store and checks macOS Accessibility and Microphone permissions before completing onboarding. `commands::initialize_input` rechecks both grants and onboarding before starting keyboard automation, shortcuts and the audio recovery monitor once. Missing or uncertain grants bring up recovery even on hidden launches. Each permission button requests its native prompt once. Subsequent attempts open the corresponding Privacy & Security pane while checks continue.
- `managers/transcription/groq_health.rs` tracks primary direct Groq requests for plain standalone dictation. The press fixes the route. Count at most one outcome per admitted operation, even across chunks, retries and local recovery. Two consecutive network, timeout or 5xx failures start a 30-second cooldown. A direct success or other direct error breaks the streak. Ignore cancelled and silent input.
- Standalone direct Groq dictation waits for Stop before uploading until Groq reports a daily request limit above 100. Larger budgets permit the configured incremental mode. A single HTTP 429 blocks repeat uploads in the same operation and starts a cooldown from the response's `Retry-After` in seconds (30 seconds if missing). Prepare quiet audio once so fallback receives the same gain as the original request.
- During cooldown, new eligible presses use a compatible downloaded model when available. Automatic language selection requires known detection support. A local route sends no speech probe. Expiry clears the cooldown. A model, language or key change or relaunch also clears the observed daily limit. Meetings, nested dictation, translation, Ask Selection, files, proxy, OpenAI and live transcription models stay outside this policy.
- Temporary local recognition leaves the saved model and text cleanup unchanged. Configured cloud cleanup may still receive text and app context.

- Soniox uses a single authenticated WebSocket for an admitted dictation. Stream 16 kHz mono PCM by sample offset, send the remaining samples on release, then send an empty text frame. Only paste final tokens after a finished response. Soniox errors keep the selected model and do not trigger another cloud upload.

### Local dictation on Apple Silicon

- New Apple Silicon installs on macOS 14 or later default to Cohere Transcribe 2. After granting permissions, confirm the download, choose the smaller Parakeet V3, or use Groq in the cloud. A ready Cohere installation needs no download. Existing selections and other platforms retain their previous behavior.
- On supported Macs, Models is available without an API key. Cohere Transcribe 2 Nano is an optional smaller download with its own weights and runtime. Downloading there preserves the active choice until the user selects another model. Switching to Cohere warms the offline MLX worker, which receives 16 kHz mono PCM over private pipes and stops on unload or timeout. Existing text post-processing settings still apply.
- The installer pins the MLX community 8-bit weights, standalone CPython and macOS arm64 wheels in `src-tauri/src/managers/cohere/assets.json`. It resumes partial files, verifies SHA-256 before extracting or executing anything, then installs from the verified local wheels without a package index. The completed directory moves into Uttr’s models folder in one rename. Only Uttr-managed installations can be removed in Models. Existing `scripts/setup-cohere-local.py` environments still work.
- Parakeet V3 and Cohere warm at load. After five idle minutes, pressing the standalone dictation shortcut starts one background pass on synthetic silence if the engine is free. The shortcut and microphone start do not wait for inference.
- With incremental transcription enabled, the recorder gives Parakeet V3 or Cohere a window as soon as it has ten seconds of retained audio past the last cut. Stop cancels pending reads. Only cloud chunking polls and waits for a pause or two more seconds. Local dictation looks for a quiet cut, rereads 1.5 seconds for context, and checks for matching words before joining. A short recording, uncertain join or failed chunk uses the complete local recording. Translation and meeting dictation keep their existing paths.
- The recorder retains quiet speech immediately. When voice detection resumes, it recovers only previously skipped frames. The overlap between recognition windows never enters History.
- Push-to-talk dictation dismisses the bar on key-up, independently of audio capture. Delayed transcription and cleanup states cannot reopen it. No-input feedback can still show its own alert.
- For plain push-to-talk Fn on Parakeet V3 or Cohere, the first poll after 40 ms may finish a release when the latest 30 ms of contiguous microphone audio after key-up is fresh and quiet. The final decoder input receives 60 ms of silence. History and speech detection use the captured audio. Other releases retain the 100 ms delay. The 200 ms tap guard still uses the original key edges.

## Meeting Recordings

- The Record page and recording shortcut share `FullSystemTranscribeAction::start_recording`. A new capture checks platform support and Screen Recording access after entitlement checks and before opening either audio source. The monitor picker also needs that access for previews. A denied request leaves recording idle until the user retries. Opening Settings and configuring a shortcut never request capture access. Old `record_full_system_audio` preferences are ignored.

- `HomeWorkspace.tsx` passes one display ID through `commands/audio.rs` and the coordinator for a single Start. Shortcuts carry no display ID. `src-tauri/swift/meeting_displays.swift` owns previews and the temporary monitor outline.
- `src-tauri/swift/meeting_screen.swift` captures one whole display with ScreenCaptureKit. It writes fragmented H.264 video, samples the pointer and prepares JPEGs on a separate queue. A static screen holds its last frame. A known interruption leaves a blank interval. Losing a display never switches capture to another monitor.
- `src-tauri/swift/full_system_audio.swift` captures system audio. It looks up applications including hidden windows so it can exclude eqMac's processed playback while retaining the original apps' audio.
- `actions.rs` drains capture into a bounded queue. A worker writes the private 16 kHz mono recovery mix, an anonymous microphone track and separate speech queues through `actions/meeting_audio.rs`. Mixing uses the screen's monotonic clock, preserving silence and excluding borrowed microphone audio. A storage error or backlog overflow stops capture and preserves available files.
- `actions/meeting_speech.rs` measures voiced frames per source. At Stop, the WAV writer subtracts the microphone track from the unclipped mix to recover system audio. It applies a fixed gain per source targeting −22 dBFS at the 67th percentile of voiced frame RMS, caps boost at 24 dB and softens peaks. Sources with less than 300 ms of qualifying speech retain unity gain. Speech queues keep the original samples. The screen export uses the same WAV as History.
- `src-tauri/src/meeting_feed.rs` owns the [local meeting feed](MEETING_FEED.md). Its bounded queue lets capture continue when the writer falls behind. Readers only access files.
- The first Stop fixes the cutoff even if quick dictation delays shutdown. After screen callbacks finish and the timed audio tail drains, the worker syncs the WAV. `MeetingPublication` can publish once there is valid video, transcript text or nonempty audio with a speech failure or timeout. Otherwise the WAV stays private until speech settles. Discard unqualified audio-only sessions.
- `managers/history/meetings.rs` journals a qualified draft and hard-links the WAV into recordings. A single SQLite transaction moves the draft into History. Playback can start then. Each speech track settles its original request before its queued tail. The feed closes after speech drains.
- Saving a Surplus Intelligence key makes DeepSeek V4 Flash available under Language models. Enabling Codex checks for a ChatGPT login and makes GPT-6 Luna available. Both use one selection stored under the original key, `surplus_meeting_titles`. Only an explicit selection enables one background request for a title and three-sentence summary per newly finalized recording with a successful, nonempty transcript. Clicking the active card again, disabling the selected Codex provider or changing the selected Surplus key stops future requests. Never switch providers automatically. It sends up to 3,600 transcript characters sampled from the beginning, middle and end. No audio, video, timestamps from History or file paths are attached. The language model setting is independent of dictation. The transcript remains available if generation fails. Deletion cancels pending work and manual renames take precedence over generated titles.
- The Codex path checks ChatGPT sign-in again before sending the excerpt to OpenAI via standard input. It consumes Codex usage. Run the CLI in an empty temporary directory with an ephemeral session, read-only sandbox, user config and tools disabled, and a fixed JSON schema. Validate the answer with the same title and three-sentence limits as Surplus. A timeout or failed login leaves the transcript intact.
- Once meeting speech and any nested dictation finish, the coordinator returns to idle and emits `meeting-released` for that operation ID. A failed History refresh cannot block release.
- A `MeetingJob` scopes late writes to the same row ID, filename and source. Video may finish during another meeting. Swift validates and moves the temporary MP4 into place. Rust removes `screen.mov` only after committing successful export status. Deletion cancels and waits for writers before removing the matching media and row.
- On restart, recover only journaled drafts with matching WAVs. Recognize a finished MP4 and mark unresolved pending parts interrupted. Never replay provider requests. Leave unjournaled audio private for manual recovery.

## Meeting transcripts

Keep the old live summary pipeline disabled. Only the selected recap request sets the summary to pending when saving the final transcript. Store the generated title and summary together, tagging the result with `surplus-recording-recap-v1` or `codex-recording-recap-v1` in `post_process_prompt` to distinguish it from legacy notes and speech failure notices. History previews fall back to raw speech. Never regenerate on reopen or recovery.

## History And File Imports

- `managers/history.rs` orders both lists by descending timestamp, then ascending ID. A partial index serves the newest 20 dictations including starred rows, with full processed text or the raw fallback. Meetings use a timestamp and ID cursor, 20 previews per page and up to 400 characters each. Fetch full details by ID on open or copy. Automatic cleanup excludes meetings.
- Meeting row and detail copy use full raw text. Verify the row identity before copying. The History row gets the video path from `get_history_entry`, which uses the same media checks as playback and skips the timing feed. Missing raw text or a stale row must leave the clipboard untouched.
- `useSavedMeeting.ts` refreshes the selected row and playback on matching History updates and rejects stale reads. `HomeWorkspace.tsx` mounts the player before the remaining transcript groups. `activeTurns.ts` indexes overlapping turns so playback and seeks update only changed highlights.
- `audio_toolkit/audio/import.rs` decodes file transcription input through one resampler into an anonymous temporary file. Validate the 512 MiB and two-hour limits before upload. `commands/transcription.rs` reads one route-sized range at a time and stitches in order. Exclude the two-second overlap before rounding each chunk's unique seconds up for billing. Closing the file releases staging on success, cancellation or error. File history keeps text and the source path.
- Disk use grows with duration even when PCM memory is bounded. A 16 kHz mono float stream takes 230.4 MB per hour. Imports can stage 460.8 MB. Meetings need room for both speech backlogs, up to 460.8 MB per hour for the mix and temporary microphone track, a 115.2 MB per hour WAV and any screen capture and export files.

## Overlay And Floating Panels

- `src-tauri/src/overlay.rs` owns native always-on-top windows, screen positioning, monitor clamping, show/hide events, and mic-level forwarding. Gate level calculation on active waveforms and send each update once to its window, the overlay for dictation or the main window for meetings. Preserve microphone pre-roll independently.
- `src/overlay/` owns the compact recording bar and the separate non-focusing local speech notice. Both stay non-interactive.
- `src/ask-selection/` owns the interactive Ask Selection panel. It listens for `ask-selection-state`, renders thinking/result/error states after recording, handles the current-session follow-up chat UI, closes on `Esc` or the close button, and copies assistant answers on click.

## Settings And Labels

- `src-tauri/src/settings.rs` remains the source for persisted shortcut ids and default binding metadata.
- The `edit_mode` setting key and shortcut id are compatibility names. User-facing labels should say Ask Selection.
- `src/components/settings/` owns the settings UI for enabling Ask Selection and editing its shortcut.
- Scribe or Soniox selection applies to standalone microphone dictation. The saved compatible model serves meeting, file, Ask Selection, and translation requests.

## Dependency Direction

- Backend actions may call overlay/window helpers, history, transcription, summary providers, and clipboard utilities.
- Frontend panel code should not know about recording internals. It receives state payloads from Rust and sends only local UI actions such as close, copy, and current-session follow-up messages. Ask Selection may include selected text in its local webview state for display and current-session follow-ups; diagnostics and logs must remain content-free.
- For microphone dictation, an ElevenLabs or OpenAI failure can trigger one Groq pass over the retained recording. The retry uses the same speech checks, cancellation, history, and paste path as the original attempt. A successful retry may replace the failed model if it is still selected.
- Normal dictation and meeting recording should not depend on Ask Selection UI code.
- Meeting raw transcript labeling is source-based. `Me` maps to local microphone audio, and `Them` maps to captured system audio; individual remote-speaker diarization is a separate feature.
