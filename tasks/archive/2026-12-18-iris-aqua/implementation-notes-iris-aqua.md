# Desktop implementation notes

The approved six-screen reference, `~/.codex/visualizations/2026/12/16/01a27d53-fe3e-7e33-90da-d4e24c3930bf/uttr-iris-aqua.html`, was checked locally on December 18, 2026. Use the archived visual sample for the main layout. The full preview uses the real React screens with sample state. Only ship real controls, native window chrome and app data.

- Use Inter with #171819 canvas, #1d1e20 surfaces, #27292b selected rows and #323436 dividers. Use #edf0f3 text and #b1b7be secondary text. The 110° gradient runs from #a09aff to #52e9f2. Fill status badges and enabled switches. Outline primary actions. Keep focus visible on buttons and use a caret without a glow in text inputs.
- Reference desktop size is 920 × 760 with a 54px title bar, 213px sidebar, 16px titles and 14px model names. Settings and provider labels are 13px, supporting text and controls 12px, API Keys title 14px. Keep smaller windows usable.
- The tray menu in src-tauri/src/lib.rs already invokes copy and exit. Retain its secondary actions, including Cancel. Use the configured copy binding. Preserve existing quit and window-close behavior.
- HistorySettings.tsx currently prefers post-processed meeting text. Match HomeWorkspace.tsx raw transcript copy and tooltip. Preserve row identity checks. Append a blank line and `Video: <local path>` only when playback has saved video. An audio-only meeting needs no suffix.
- Check with sample data, including a long meeting with a summary, missing raw text, and ordinary dictation. Never use sample credentials in the app. Keep existing stored keys and previously starred history.
