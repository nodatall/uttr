# Screen recording and live meeting feed

## Goal

Uttr records meeting audio and optionally one whole monitor. A separate agent watches one local folder for speech and matching screen images, then decides when to act.

Implementation notes: [implementation-notes-live-screen-recording.md](implementation-notes-live-screen-recording.md)

Visual mockup: [ui-mockup-live-screen-recording.html](ui-mockup-live-screen-recording.html)

## 1. Choose a screen and start a meeting

- [x] Add **Record screen** to Meetings on macOS 15 or later, off by default. Turning it on selects a sole monitor or immediately shows previews of all monitors. Hovering or focusing a preview outlines that physical monitor in green until the pointer or focus leaves.
- [x] Show the selected name and, with multiple monitors, **Change…**. Canceling the first choice leaves video off. Canceling a change keeps the previous choice. Show the existing permission message if macOS denies access.
- [x] Record only the monitor selected for this **Start**. Shortcuts stay audio-only. If the monitor disappears before Start, offer another choice or audio only. If it disconnects during recording, continue with available audio.
- [x] Automatically create a folder for every meeting. **Copy feed folder** copies its full path while recording. Document how an agent follows `events.jsonl`, opens images and resumes after disconnecting.
- [x] Publish microphone and system transcripts as each phrase finishes, independently of summaries. Keep the selected meeting model and include partial text where supported. Mark times as approximate when only the audio interval is known.
- [x] Match screen images and cursor positions to speech on one timeline. Keep recent images through transcription delays. Slow readers and feed errors must leave recording uninterrupted.

## 2. Prove the handoff before building History

- [x] Give the folder to an external agent working on a test page with two similar buttons. With a real mic and monitor, point at one, pause midway through “Let’s remove this button,” then move the cursor away. Verify the agent waits for the whole thought and removes the right button on the visible page during the meeting.
- [x] With local Parakeet loaded, target a readable final transcript and matching image within three seconds of speech ending in at least 19 of 20 trials. Count missing or mismatched results as failures. Time the visible page change separately. Fix handoff failures before building History.

## 3. Save and verify the recording

- [x] Save one continuous local video with meeting audio, even during silence or transcription failure. Preserve playable media after interruptions or save errors.
- [x] Let a transcript click jump to the matching audio and video. With local Parakeet, verify all three align within one second at the start, middle and end of a 45-minute recording.
- [x] Delete media and feed together when a recording is deleted. Clean up unused feed folders when a meeting is discarded.
- [x] Test the picker with three monitors and one. Verify the green outline disappears and stays out of recordings. Check cancellation, permission denial, shortcuts and disconnection.
- [x] Verify simultaneous readers and reconnects. Run the repo checks and update the architecture and design notes.

Deliver implementation instruction:
When asked to implement this doc, load the `$deliver` skill, use this file as the approved execution plan, scan every checkbox, and continue through final review, archive movement, commit, and finalization before the final handoff.
