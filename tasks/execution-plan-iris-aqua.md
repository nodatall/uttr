# Uttr desktop refresh

Apply the approved Iris → aqua design to the main desktop window while keeping existing recordings, settings and dictation intact.

Models sample: [ui-mockup-iris-aqua.html](ui-mockup-iris-aqua.html) · [Implementation notes](implementation-notes-iris-aqua.md)

## Steps

### 1. History

- [x] Remove the star from both history lists and the latest-20 note from Transcriptions. Verify Copy and Delete remain accessible.
- [x] Make meeting History copy the full raw transcript and saved video path just like meeting detail. Match the tooltip and clipboard for a long, summarized meeting with video and an audio-only meeting. Check that both still open. Missing raw text should report failure without changing the clipboard. Keep ordinary dictation copy unchanged.

### 2. Main window

- [ ] Apply the graphite palette, compact typography, sidebar and outlined actions across all six pages. Keep updates at bottom left. Match the meeting waveform and equal-height Start and Record/History controls. Remove the Latest file tag.
- [ ] Use single-line model rows with Local Models, Available to Download and Cloud Models. Keep the active badge and actions. Remove descriptions, performance tags, language details and filter, and the duplicate active summary.
- [ ] Use compact Settings controls and gray number fields. Keep provider titles and links, put key labels inside inputs and swap Save key for Clear key beside masked saved keys. Check both states.

### 3. Desktop controls and checks

- [ ] Open Uttr directly on primary tray click. Show Copy latest transcript with its configured shortcut and Quit at top right. Verify the actions and retain access to secondary tray commands.
- [ ] Compare the six rendered screens with the approved preview. Run frontend, Rust and native build checks and exercise the desktop flow with isolated data where available. Update the design and architecture guides.

Deliver implementation instruction:
Load `$deliver` and check pending decisions and required reviews. Once implementation is authorized for this revision, complete every checkbox, final review, local commits and finalization using the selected archive or cleanup mode.
