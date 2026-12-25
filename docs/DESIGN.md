---
name: Uttr Design System
version: 2
description: Desktop tokens for Uttr after setup, with interaction guidelines for onboarding and overlays.
tokens:
  colors:
    background: "#171819"
    surface: "#1d1e20"
    control: "#27292b"
    field: "#161719"
    border: "#323436"
    text: "#edf0f3"
    text_soft: "#d5dbe1"
    text_muted: "#b1b7be"
    iris: "#a09aff"
    aqua: "#52e9f2"
    accent: "linear-gradient(110deg, #a09aff 4%, #52e9f2 96%)"
    warning: "#f4c46f"
    danger: "#ff948e"
  typography:
    sans: "Inter, system-ui, sans-serif"
    mono: "JetBrains Mono, Fira Code, SFMono-Regular, monospace"
    root_size: "15px"
    body_size: "14px"
    body_line_height: "20px"
    weights:
      regular: 400
      medium: 500
      semibold: 600
      bold: 700
  spacing:
    xs: "4px"
    sm: "8px"
    md: "12px"
    lg: "16px"
    xl: "24px"
    xxl: "32px"
  radius:
    control: "5px"
    field: "4px"
    panel: "6px"
    pill: "999px"
  elevation:
    flat: "none"
    raised: "0 14px 40px rgba(0, 0, 0, 0.28)"
components:
  button:
    radius: "{tokens.radius.control}"
    background: "transparent"
    border: "{tokens.colors.accent}"
  toggle:
    track_on: "{tokens.colors.accent}"
    track_off: "{tokens.colors.border}"
  input:
    radius: "{tokens.radius.field}"
    background: "{tokens.colors.field}"
    border: "{tokens.colors.border}"
---

# Overview

Uttr is a compact desktop utility for dictation and transcription. The app should feel quiet, fast, and native to macOS without becoming a generic web dashboard.

The default product surfaces are practical tools: settings, onboarding, model/API configuration, history, file transcription, recording overlays, and the future session workspace. Build the actual workflow first. Do not introduce marketing-style hero sections, decorative layout, or explanatory empty states unless the surface is the public marketing site.

Use this file as the shared design source of truth. It should stay broad enough to guide new screens and specific enough to stop agents from inventing new palettes, spacing systems, or component styles.

# Colors

Scope the desktop palette to `.desktop-window` in the workspace and permission recovery. Model setup, the recording overlay and floating panels keep their own colors and typography.

Use graphite for the canvas, lighter surfaces for rows and the control color for selections. Separate sections with fine gray rules. Reserve the iris-to-aqua gradient for action outlines, enabled switches, active badges and the meeting waveform. Use muted text for captions and metadata. Preserve distinct warning and destructive states.

# Typography

Use locally bundled Inter in the desktop window, model setup, recording bar and Ask Selection panel. Keep startup independent of remote stylesheets and fonts. Reserve JetBrains Mono for code, paths, logs and other fixed-width technical text.

- Set page titles at 16px. Settings, Models, API Keys and History use the selected sidebar label instead of a page title.
- Use 14px body text and model names with a 20px line height.
- Use 13px settings and provider labels, with 12px controls and supporting text.
- Keep overlay labels at 12–15px, medium or semibold depending on state.

Do not scale text with viewport width. Keep letter spacing normal except for small uppercase labels.

# Layout

Desktop app screens use a sidebar plus a main working area when navigation is needed. The main area should be dense, scannable, and built for repeated use.

- App surfaces fill the viewport.
- At 920 × 760, use a 54px title bar above a 213px sidebar and an independently scrolling content panel. Move navigation above the content on narrow screens.
- Rows and controls align on a clear horizontal grid.
- Group related settings in one container with internal dividers instead of separate floating cards.
- For tool surfaces and future session windows, prefer full-height work areas over decorative page sections.
- Keep compact overlays independent from full-window session workflows.

Use stable dimensions for fixed-format controls such as icon buttons, shortcut pills, toggles, progress states, and recording overlays so dynamic state changes do not resize the layout.

# Elevation and Depth

Depth should be subtle. Use borders, soft transparency, and small shadows to separate panels from the dark background.

- Default app surfaces are mostly flat.
- Raised panels can use `tokens.elevation.raised`.
- Distinguish selected rows with a lighter surface and clear text. Avoid glows.
- Avoid decorative gradient blobs, floating orbs, bokeh, or purely atmospheric backgrounds.
- Keep backdrop blur off the nearly opaque app shell. Reserve it for surfaces such as modal backdrops.

# Shapes

Uttr uses modest rounded corners.

- Use 4px corners for fields, 5px for controls and badges and 6px for panels.
- Round switch tracks and thumbs fully.

Do not nest cards inside cards. A settings group may contain rows; a modal may contain controls; repeated items may be cards. Page sections should not become card stacks.

# Components

## Navigation

Open **Record** on first launch. Restore the last sidebar page across launches, falling back to **Record** if that page is unavailable. Reopening a hidden window preserves the current view and scroll position.

A primary tray click restores the window when it is hidden, minimized, in the background or on another Space or display. On macOS, open on the active Space of the clicked display. Center the window when changing displays and preserve its position on the same display. A second click closes the window when it is focused on that Space. A secondary click opens the menu. Escape closes the window after any open dialog, dropdown or shortcut editor has handled Escape first.

On macOS, keep only the red close button. Show the restored page and scroll position on the first visible frame. Fade the main window in and out over 120 ms. Reopening during a fade-out cancels the pending close. Skip animations for Reduce Motion and avoid replaying the fade on ordinary focus changes.

Reserve space for the native close button on macOS. Show the Uttr icon and name on the left and keep the full title bar draggable. Keep the copy shortcut and Quit in the tray menu.

Keep the macOS tray icon still when idle. During recording and transcription, alternate a soft highlight between the left and right sides of the icon every 0.9 seconds. Keep each state's color and skip the pulse for Reduce Motion.

Put **Record** first in the sidebar, followed by **Settings**, **Models**, **API Keys**, **Files** and **History**. Use a gray selection with an accented icon for the current sidebar page. Keep subscription controls, updates and version information at the bottom.

If macOS input permissions are missing, show both grant states even on a hidden launch. Recheck while the user grants access. If checks time out or startup fails, show a retry action. Wait for confirmed access before enabling shortcuts.

## Settings Groups

List **Dictation Shortcut** and **Recording Shortcut** together at the top. Recording has no enable switch. Only an explicit start or screen selection may request screen recording access. Keep the dictation limit and auto-delete controls under **Dictations**.

Show one dismissible amber warning below the affected shortcut. Name the Uttr action that owns a duplicate and link to its shortcut when available. Keep the existing shortcut on a conflict or registration failure, including resets. An enabled macOS shortcut gets an advisory after saving. Allow possible third-party overlaps unless registration fails.

Settings groups are single rounded containers with internal row dividers. Each row has label content on the left and the control on the right. Descriptions should be short and only visible when they help the user decide.

On supported Apple Silicon Macs, show Cohere first with the download size and a primary action during setup. Offer Parakeet and cloud dictation as alternatives. Reuse the model card for progress and cancellation.

In Models, group compact single-line rows under **Local Models**, **Available to Download** and **Cloud Models**. Mark the active choice once on its row. Under **Language models**, show DeepSeek V4 Flash with a saved Surplus key and GPT-6 Luna when Codex is enabled. Put the Codex CLI toggle under **Language models** in API Keys, or in Settings when API Keys is hidden. Enabling a provider leaves the active model unchanged. Use the same Active badge and let users click the active row again to turn it off independently of transcription. Keep downloads accessible without an API key. Show progress while a local engine loads. Mark cloud choices active immediately and restore the saved choice with an error if saving fails.

Keep provider names and links on API Keys. Use an in-field key label with **Save key** beside the empty field and **Clear key** beside the masked saved value. Keep Models and API Keys accessible after clearing a live model’s key.

## Buttons

Use icon buttons for icon-native actions such as stop, pause, reset, delete, copy, and refresh. Use text buttons for commands that need words, such as "Save key" or "Check for updates".

Outline primary actions with the accent gradient. Use danger colors for destructive or stop actions. Keep keyboard focus visible and reduce contrast for disabled controls.

## Inputs and Dropdowns

Use dark fields with subtle borders and a clear caret without a glow. Use gray control surfaces for number inputs and dropdowns. Keep placeholders muted and links clearly interactive.

## Toggles

Use toggles for binary settings. Fill enabled tracks with the accent gradient and disabled tracks with the divider gray.

## Pills

Fill active status badges with the gradient and dark text. Use neutral badges for model type. Omit redundant tags such as a latest-file label.

## Recording Overlay

The recording overlay should feel immediate and lightweight. It may use the app font and accent colors, but it must not look like a settings card. Warm, recording, transcribing, and processing states should be visually distinct without adding heavy borders.

Start the recording bar's 90 ms fade-in as soon as the shortcut is pressed. Skip the fade for reduced motion. Moving from Fn preview to recording and receiving repeated native show events must keep the bar visible without restarting the fade or interrupting the waveform.

On push-to-talk release, start a 135 ms fade-out immediately. Skip it for reduced motion. Keep the bar hidden while dictation and cleanup finish, but still show actionable alerts.

Animate only active waveforms. Clear stale levels between recordings and keep the meeting waveform independent of quick dictation.

When a temporary Groq fallback starts local recognition, show a separate notice without taking focus, even if the app and recording bar are hidden. Explain the provider's rate limit or the 30-second connection delay and that text cleanup is unchanged. Show the rate limit notice once per cooldown. Keep the selected model visible in settings.

When Groq recovers a failed cloud dictation, paste the recovered text before showing a native alert. Name the original provider, explain the failure, and tell the user which model transcribed the recording and whether their selection was saved. If the retry fails, show both failures in the alert.

When local fallback produces no usable text for detected speech, explain the failure in a native alert. Offer playback only when History retained the recording. Mark audio-only dictations as failed and keep Play, Save and Delete available. Disable copying and skip Copy Last for these entries.

Full-system meeting recording uses the session/settings surface for status and should not show the compact bottom recording overlay while passively recording. If normal dictation runs during a meeting, show the compact overlay only for that nested dictation/transcribing flow, then return to the meeting state with the bottom overlay hidden.

## Ask Selection Panel

Ask Selection uses the compact bottom recording overlay while the user is speaking, then hides that bottom overlay when the interactive floating chat panel opens for thinking, answers, errors, and follow-up chat. The panel should use the settings-style dark translucent surface, subtle border, compact top-right close button, and the shared rose loader for thinking/loading. Do not show a title in the panel, explanatory copy hints, placeholder text, or a visible send button. Assistant answers can be clicked to copy while keeping the answer visible and showing only a small `Copied` status in the header. Follow-up messages send with Enter; Shift+Enter inserts a newline.

Position the Ask Selection panel near the cursor or selection. Prefer below-right by default, but when the cursor is in the bottom 30% of the usable screen area, open the panel above the cursor so it does not cover the lower selection area.

## Session Workspace

Show raw speech during capture. When a recording language model is active, show a pending indicator while the title and three-sentence summary are generated after recording. Place the editable title, fixed date and summary in a card above the transcript on Record and in History detail. Keep the Copy button on the transcript only. Use the summary in the History list when available, otherwise show a transcript excerpt.

Keep the transcript, Copy action and inline player available throughout generation. Prefer saved video when available and fall back to audio.

Show one **Transcript** in Record and History. Timed phrases seek the recording. Show words without timestamps inline and keep older unlabeled transcripts readable as plain text. Use `Me` for local microphone audio and `Them` for captured system audio.

Use **Record** in the sidebar as the page label. Put **Start** above the iris-to-aqua bars, centered together in the recording panel. During capture, the button widens in place, fades to red and shows **Stop** with the elapsed time on its right. Follow individual syllables with a quick rise and a softer fall, keeping the motion slightly gentler than the dictation bar. Let speech move the peaks across the bars, sometimes raising both sides while the center dips. Keep the three bars at either end at their idle heights. Skip motion for Reduce Motion. Keep the screen switch visible and locked during capture. Show live text below the controls once speech arrives, then make room for playback on completion.

**History** lists **Recordings** first and **Dictations** second. It starts on **Dictations** and remembers the last manually selected tab across visits and restarts.

Copy the full raw meeting transcript from History and meeting detail, even when a summary exists. When playback includes saved video, append a blank line and `Video: <local path>` and mention the path in the Copy tooltip. For a silent video, offer **Copy video path** in the detail view. History copy still requires raw text.

Show a small video icon beside the meeting date when a video is saved. Open saved meetings within History. Place an icon-only back arrow immediately to the right of the Recordings heading on the same line.

Keep previously starred entries in the latest 20 dictations. Omit star controls in both lists and the count note in Dictations. Keep Copy and Delete accessible. Page through meetings with **Newer recordings** and **Older recordings**. Restore keyboard focus on return or move it to a neighboring entry after deletion.

Use the same progress messages in History and the saved meeting view. Offer playback as soon as audio is saved. Name pending, failed or interrupted work separately for transcription and video. Keep partial text and playable audio available. Enable a new Start when the current operation releases, even if video is still pending.

Keep the open player's source, position and focus through updates. Offer newly finished video on reopen. Highlight all active phrases, including overlaps, and clear highlights in gaps. Keep timed phrases keyboard accessible even in long transcripts. For long recordings without timestamps, show the player and the first speaker turns while the remaining text loads. Keep the entire transcript searchable.

## Meeting Screen Capture

On macOS 15 or later, start each meeting with **Record screen** off. Turning it on selects a sole monitor or opens a preview grid. Hover or keyboard focus outlines the matching physical monitor in green. Clear the outline when the pointer or focus leaves and dismiss all previews before capture.

Show the chosen name and offer **Change…** for multiple monitors. Cancel keeps the previous choice, including audio only. Apply the choice to one **Start**. Shortcut starts always use audio only.

Keep screen status and **Copy feed folder** below the recording panel. If capture pauses, fails or loses its monitor, say what happened and that audio continues. If video fails while the feed still captures screenshots, make clear that screenshots and audio continue. In History, let a click or keyboard selection on a timed phrase seek the recording and play from that point.

# Do's and Don'ts

Do:

- Reuse the tokens in this file before adding new colors, radii, or shadows.
- Match existing app density and control behavior.
- Keep labels short and concrete.
- Use muted secondary text instead of long explanatory paragraphs.
- Make active, disabled, loading, and error states explicit.
- Validate UI changes visually in the app or browser when practical.

Don't:

- Build landing pages inside the desktop app.
- Add decorative hero sections, illustration panels, gradient blobs, or floating card grids.
- Replace grouped settings rows with independent setting cards.
- Overfit this file to one screenshot, viewport, or temporary mockup.
- Use a single dominant hue across an entire screen.
- Add hidden behavior without an obvious visible affordance unless the existing product deliberately keeps it hidden.

# Implementation Notes

- App shell: `src/App.tsx`
- Desktop styling and title bar: `src/Desktop.css`, `src/components/DesktopTitleBar.tsx`
- Global visual tokens and base CSS: `src/App.css`
- Sidebar: `src/components/Sidebar.tsx`
- Settings groups: `src/components/ui/SettingsGroup.tsx`
- Setting rows: `src/components/ui/SettingContainer.tsx`
- Buttons: `src/components/ui/Button.tsx`
- Inputs: `src/components/ui/Input.tsx`
- Toggles: `src/components/ui/ToggleSwitch.tsx`
- Recording overlay: `src/overlay/RecordingOverlay.tsx`
- Overlay styles: `src/overlay/RecordingOverlay.css`

When production UI changes, update this file to describe the durable rule, not the one-off screenshot that prompted the change.
