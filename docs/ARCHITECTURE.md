# Uttr Architecture

This document records the repo boundaries that are easy to blur during desktop feature work.

## Desktop Capture Flow

- `src-tauri/src/shortcut/` owns shortcut registration, settings commands, and routing shortcut events into actions.
- `src-tauri/src/transcription_coordinator.rs` owns push-to-talk versus toggle lifecycle for transcription bindings.
- `src-tauri/src/actions.rs` owns recording start/stop decisions, transcription finalization, post-processing, Ask Selection LLM requests, history writes, tray state, and high-level UI events.
- `src-tauri/src/app_context.rs` owns nearby macOS app context capture. It may provide app, window, and selected text context, but it should not decide product behavior.
- `src-tauri/src/clipboard.rs` owns normal dictation paste/copy behavior. Ask Selection should not use this paste path because it displays answers instead of replacing text.
- `src-tauri/src/managers/full_system_audio.rs` owns full-system meeting source capture. It may return mixed audio for saved playback and source-specific buffers for meeting transcript labeling.
- During full-system meeting capture, `src-tauri/src/transcription_coordinator.rs` may run normal dictation as a nested quick action. `src-tauri/src/managers/audio.rs` owns microphone borrow, sample boundary, and restore behavior; full-system session lifecycle stays owned by `src-tauri/src/managers/full_system_audio.rs`.
- `src-tauri/src/scribe_live/` owns ElevenLabs streaming for standalone dictation. The shortcut listener confirms a continuous plain Fn push-to-talk hold before its operation can send audio. The recorder supplies audio by sample position, and the dictation action owns cancellation, final speech checks, history, and paste.

## Meeting Recordings

- `HomeWorkspace.tsx` passes one display ID through `commands/audio.rs` and the coordinator for a single Start. Shortcuts carry no display ID. `src-tauri/swift/meeting_displays.swift` owns previews and the temporary monitor outline.
- `src-tauri/swift/meeting_screen.swift` captures one whole display with ScreenCaptureKit. It writes fragmented H.264 video, samples the pointer and prepares JPEGs on a separate queue. A static screen holds its last frame. A known interruption leaves a blank interval. Losing a display never switches capture to another monitor.
- `managers/full_system_audio.rs` aligns microphone and system audio to the same monotonic clock as the screen, preserving silence and gaps during quick dictation. `actions/meeting_speech.rs` detects phrases per source. `actions.rs` publishes results independently of summaries.
- `src-tauri/src/meeting_feed.rs` owns the [local meeting feed](MEETING_FEED.md). Its bounded queue lets capture continue when the writer falls behind. Readers only access files.
- On Stop, `actions.rs` ends capture, drains pending speech and closes the feed before saving. Valid video survives silence or transcription failure. `managers/history.rs` saves the mixed WAV, requests MP4 export and manages retention of the WAV and matching meeting folder together.

## Overlay And Floating Panels

- `src-tauri/src/overlay.rs` owns native always-on-top windows, screen positioning, monitor clamping, show/hide events, and mic-level forwarding.
- `src/overlay/` owns the compact recording overlay only. It should stay non-interactive and focused on recording, transcribing, processing, warning, and mic-level states.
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
