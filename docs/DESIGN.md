---
name: Uttr Design System
version: 1
description: Shared visual rules for Uttr's desktop app, overlay, onboarding, and session workspace.
tokens:
  colors:
    background: "#0d1117"
    background_deep: "#060a12"
    surface: "#050a12"
    surface_soft: "rgba(255, 255, 255, 0.04)"
    surface_strong: "rgba(255, 255, 255, 0.08)"
    border: "rgba(255, 255, 255, 0.08)"
    border_strong: "rgba(255, 255, 255, 0.12)"
    text: "#e6edf3"
    text_muted: "#93a0b3"
    primary: "#67d7a3"
    primary_strong: "#1d9b64"
    warning: "#f4c46f"
    danger: "#faa2ca"
  typography:
    sans: "Space Grotesk, Avenir Next, Segoe UI, sans-serif"
    mono: "JetBrains Mono, Fira Code, SFMono-Regular, monospace"
    root_size: "15px"
    body_line_height: "24px"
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
    control: "12px"
    group: "18px"
    panel: "20px"
    pill: "999px"
  elevation:
    flat: "none"
    raised: "0 14px 40px rgba(0, 0, 0, 0.28)"
    glow_primary: "0 0 0 1px rgba(103, 215, 163, 0.28), 0 12px 28px rgba(29, 155, 100, 0.18)"
components:
  button:
    radius: "{tokens.radius.control}"
    background: "{tokens.surface_soft}"
    border: "{tokens.colors.border}"
  toggle:
    track_on: "{tokens.colors.primary_strong}"
    track_off: "rgba(255, 255, 255, 0.09)"
  input:
    radius: "{tokens.radius.control}"
    background: "{tokens.surface_soft}"
    border: "{tokens.colors.border_strong}"
---

# Overview

Uttr is a compact desktop utility for dictation and transcription. The app should feel quiet, fast, and native to macOS without becoming a generic web dashboard.

The default product surfaces are practical tools: settings, onboarding, model/API configuration, history, file transcription, recording overlays, and the future session workspace. Build the actual workflow first. Do not introduce marketing-style hero sections, decorative layout, or explanatory empty states unless the surface is the public marketing site.

Use this file as the shared design source of truth. It should stay broad enough to guide new screens and specific enough to stop agents from inventing new palettes, spacing systems, or component styles.

# Colors

Uttr uses a dark neutral base with restrained green accents.

- `background` is the app base: `#0d1117`.
- `background_deep` is used for darker panels and window edges: `#060a12`.
- `surface` and `surface_soft` are for settings groups, menus, inputs, and cards.
- `text` is the default foreground: `#e6edf3`.
- `text_muted` is for secondary copy, inactive nav, captions, and metadata: `#93a0b3`.
- `primary` is the bright Uttr accent: `#67d7a3`.
- `primary_strong` is the active/control green: `#1d9b64`.
- `warning` is reserved for locked, caution, or billing-related states.
- `danger` is reserved for destructive or stop-recording states.

Keep green as an accent, not a full-page theme. Avoid one-hue screens. Use neutral dark surfaces first, then green only to signal active, enabled, selected, or primary actions.

# Typography

Use `Space Grotesk` for app UI and `JetBrains Mono` only for code-like values, paths, logs, and fixed-width technical text.

- Body text: `15px`, regular, `24px` line height.
- Compact row labels: `14px` to `15px`, medium.
- Section labels: `11px`, uppercase, `0.18em` letter spacing, muted.
- Page titles: `24px` to `28px`, semibold.
- Overlay labels: `12px` to `15px`, medium or semibold depending on state.

Do not scale text with viewport width. Keep letter spacing normal except for small uppercase labels.

# Layout

Desktop app screens use a sidebar plus a main working area when navigation is needed. The main area should be dense, scannable, and built for repeated use.

- App surfaces fill the viewport.
- Settings-style pages use a persistent left rail and a scrollable content panel.
- Rows and controls align on a clear horizontal grid.
- Group related settings in one container with internal dividers instead of separate floating cards.
- For tool surfaces and future session windows, prefer full-height work areas over decorative page sections.
- Keep compact overlays independent from full-window session workflows.

Use stable dimensions for fixed-format controls such as icon buttons, shortcut pills, toggles, progress states, and recording overlays so dynamic state changes do not resize the layout.

# Elevation and Depth

Depth should be subtle. Use borders, soft transparency, and small shadows to separate panels from the dark background.

- Default app surfaces are mostly flat.
- Raised panels can use `tokens.elevation.raised`.
- Active or selected surfaces can use a faint green inset/glow, not a large glow effect.
- Avoid decorative gradient blobs, floating orbs, bokeh, or purely atmospheric backgrounds.
- Keep backdrop blur off the nearly opaque app shell. Reserve it for surfaces such as modal backdrops.

# Shapes

Uttr uses modest rounded corners.

- Controls: `12px`.
- Groups: `18px`.
- Main panels: `20px`.
- Status pills and toggles: fully rounded.
- Cards should generally stay at `8px` radius or less unless matching an existing Uttr settings/overlay container.

Do not nest cards inside cards. A settings group may contain rows; a modal may contain controls; repeated items may be cards. Page sections should not become card stacks.

# Components

## Navigation

The desktop app sidebar is compact and persistent. Inactive items are muted; active items use restrained green background, icon, and dot treatment. Keep labels short and predictable.

If macOS input permissions are missing, show both grant states even on a hidden launch. Recheck while the user grants access. If checks time out or startup fails, show a retry action. Wait for confirmed access before enabling shortcuts.

## Settings Groups

Settings groups are single rounded containers with internal row dividers. Each row has label content on the left and the control on the right. Descriptions should be short and only visible when they help the user decide.

On supported Apple Silicon Macs, show Cohere first with the download size and a primary action during setup. Offer Parakeet and cloud dictation as alternatives. Reuse the model card for progress and cancellation. In Models, keep local downloads accessible without an API key and show the active model separately from the recommended download.

Cloud transcription models use the same selectable cards in the Models screen. Keep variants from the same provider together in a stable order. Mark a cloud choice active immediately. If saving fails, restore the saved choice and show the error. Show switching progress while a local engine loads. Configure provider credentials on the API Keys screen. Live microphone models use the same cloud cards. Keep Models and API Keys accessible if the user clears the active live model’s key.

## Buttons

Use icon buttons for icon-native actions such as stop, pause, reset, delete, copy, and refresh. Use text buttons for commands that need words, such as "Save key" or "Check for updates".

Primary actions use green sparingly. Destructive or stop actions use the danger token family. Disabled buttons should visibly disable pointer interaction and reduce contrast.

## Inputs and Dropdowns

Inputs and dropdowns share the same dark translucent surface, subtle border, and `12px` radius. Placeholder text is muted. Links inside settings should use pointer cursors and clear hover states.

## Toggles

Toggles are for binary settings. On state uses `primary_strong`; off state uses muted translucent white. Do not use a toggle where a command button or segmented control is clearer.

## Pills

Pills are for status, selected model/provider state, and compact metadata. Avoid redundant pills when the section title or card grouping already says the same thing.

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

A full-system session window should prioritize the live summary and meeting/session output. Raw transcript is available on request, not the default focus. Use a full-window working layout, not a boxed mockup inside another box.

Meeting raw transcripts may show compact source labels when source information is available. Use `Me` for local microphone audio and `Them` for captured system audio. Keep older unlabeled transcripts readable as plain text.

When a saved video is available, append its local path to the copied raw transcript and mention the path in the Copy tooltip.

Show a small video icon beside the meeting date when a video is saved. Open saved meetings within History, with a way back to the list. Keep recording controls on Record.

Show the latest 20 dictations including stars. Page through all meetings with **Newer meetings** and **Older meetings**. Copy full text even from a shortened preview. Restore keyboard focus on return or move it to a neighboring entry after deletion.

Use the same progress messages in History and the saved meeting view. Offer playback as soon as audio is saved. Name pending, failed or interrupted work separately for transcription, summary and video. Keep partial text and playable audio available. Enable a new Start when the current operation releases, even if summary or video is still pending.

Keep the open player's source, position and focus through updates. Offer newly finished video on reopen. Highlight all active phrases, including overlaps, and clear highlights in gaps. Keep timed phrases keyboard accessible even in long transcripts.

## Meeting Screen Capture

On macOS 15 or later, start each meeting with **Record screen** off. Turning it on selects a sole monitor or opens a preview grid. Hover or keyboard focus outlines the matching physical monitor in green. Clear the outline when the pointer or focus leaves and dismiss all previews before capture.

Show the chosen name and offer **Change…** for multiple monitors. Cancel keeps the previous choice, including audio only. Apply the choice to one **Start**. Shortcut starts always use audio only.

Keep screen status and **Copy feed folder** beside **Live summary**. If capture pauses, fails or loses its monitor, say what happened and that audio continues. If video fails while the feed still captures screenshots, make clear that screenshots and audio continue. In History, let a click or keyboard selection on a timed phrase seek the recording and play from that point.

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
