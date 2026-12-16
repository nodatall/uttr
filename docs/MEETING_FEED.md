# Follow a meeting locally

In Meetings, turn on **Record screen** before **Start** if you need images. Shortcut starts are audio only. Full-system audio also requires macOS Screen Recording permission. Choose **Copy feed folder** beside **Live summary** during recording.

Share the path only with a trusted reader that has local file access. The folder can contain private speech, screenshots and video. Copying the path does not launch an agent or grant project access. An external reader may send content to its own provider.

For example, give an agent this instruction along with the copied path.

> Watch `events.jsonl` in this folder until `session_end`. For “this button,” check the frame and pointer at the time I spoke. Wait for the complete request. If two buttons still fit, ask me which one I meant.

Open `events.jsonl` in that folder. Each complete UTF-8 line is one event. Every reader can follow the file independently. Keep the last processed `id` for this folder and skip through it when reconnecting. An unfinished line may still be growing.

Save this as `watch.py` and run `python3 watch.py "/copied/path"`. To resume after event 42, run `python3 watch.py "/copied/path" 42`. For an unattended reader, save the last handled ID outside the folder and set an inactivity timeout for interrupted sessions.

```python
import json, pathlib, sys, time

folder = pathlib.Path(sys.argv[1]).resolve()
last = int(sys.argv[2]) if len(sys.argv) > 2 else 0
with (folder / "events.jsonl").open("rb") as stream:
    while True:
        offset = stream.tell()
        line = stream.readline()
        if not line.endswith(b"\n"):
            stream.seek(offset)
            time.sleep(0.1)
            continue
        event = json.loads(line)
        if event["type"] == "session_end":
            break
        if event["id"] <= last:
            continue
        if event["type"] == "frame":
            image = (folder / event["path"]).resolve()
            if image.parent == folder and image.name == f"frame-{event['id']}.jpg":
                try:
                    jpeg = image.read_bytes()
                    print(event["capture_ms"], len(jpeg), "bytes")
                except FileNotFoundError:
                    print("Expired image", event["id"])
        if event["type"] == "transcript" and event["final"]:
            print(event["start_ms"], event["source"], event["text"])
        last = event["id"]
        print("Handled", last, flush=True)
```

## Matching speech to the screen

- `session_start` gives the format `version` and optional `display_id`. IDs count up from 1 in publication order. All times are milliseconds from one monotonic meeting start. `published_ms` measures publication delay when compared with capture times.
- A `transcript` has `segment_id`, `source` (`microphone` or `system_audio`), `text`, `start_ms`, `end_ms`, `approximate` and `final`. Current meeting models emit final phrases only. Replace any revisions with the same segment ID. Local Parakeet supplies segment offsets. Text-only results use the approximate audio interval. A final phrase can still end midway through a request.
- `screen_start` marks the first real frame. Use `frame.capture_ms` and the relative JPEG `path`. A still screen can reuse its most recent frame. The latest 400 images or 96 MiB are retained, whichever limit comes first. `expired` names a removed path.
- `cursor` samples the macOS pointer independently of JPEGs. Match its `capture_ms` to the speech interval. Multiply normalized `x` and `y` by image width and height to locate the pointer from the upper left. Both coordinates are null off the selected display or when unavailable.
- `video_start` marks the first frame accepted by the movie writer. `video_error` signals a writer failure. Both carry `capture_ms`. JPEGs and audio can continue after a video error.
- `gap` reports interrupted capture, a failed image or dropped events. `screen_end` gives the stop time in `capture_ms` and a reason. Audio can continue. Avoid guessing across gaps, missing images or ambiguous targets. Wait for the whole request and ask for clarification when needed.
- The first Stop sets the cutoff for audio and screen capture even if a private quick dictation delays shutdown. Speech captured before Stop can arrive after `screen_end`. A recording may already be playable in History while those phrases arrive.
- `session_end` closes a healthy feed after speech drains. Summary and video export can still be in progress. An interrupted feed may never receive this event.

## Saved files

The feed lives under Uttr’s app data in `recordings/meeting-<uuid>/`. Audio is staged privately outside the feed and can still be saved if the feed fails. After Stop, valid video or a captured transcript qualifies the recording for History. Uttr also keeps nonempty audio when transcription fails or times out. An audio-only session with no transcript and no speech error is discarded along with its feed.

The saved mix is `recordings/meeting-<uuid>.wav`. For video meetings, Uttr combines the WAV with `screen.mov` in the background. Wait for `recording.mp4` inside the feed folder before using the combined movie. Failed export leaves the separate tracks.

After an interruption, Uttr can finish saving a qualified draft from its completed WAV on restart. It marks unfinished work interrupted and never resends speech or summary requests automatically. Earlier interruptions can leave private files outside History. Check the `meeting-stage-<uuid>/` folder shown by Uttr for `audio.wav` or `mixed.f32le`, a headerless 16 kHz mono recording of little-endian 32-bit floats. These files may be incomplete.

Meetings stay in History until manually deleted. Deletion cancels outstanding work and waits for writers before removing the meeting folder and WAV. Readers should handle missing files.
