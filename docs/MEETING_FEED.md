# Follow a meeting locally

Start a meeting and choose **Copy feed folder** beside **Live summary**. Give that path to a reader with local file access. The folder can contain private speech and screenshots. Uttr creates a separate folder per meeting. Shortcut starts are audio only.

Open `events.jsonl` in that folder. Each complete UTF-8 line is one event. Every reader can follow the file independently. Keep the last processed `id` for this folder and skip through it when reconnecting. An unfinished line may still be growing.

This Python example takes the copied path and an optional last ID. It reads JPEGs when they become available. Save your checkpoint outside the meeting folder after handling each event.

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
            if image.parent == folder and image.suffix == ".jpg":
                try:
                    jpeg = image.read_bytes()
                    print(event["capture_ms"], len(jpeg), "bytes")
                except FileNotFoundError:
                    print("Expired image", event["id"])
        if event["type"] == "transcript" and event["final"]:
            print(event["start_ms"], event["source"], event["text"])
        last = event["id"]
```

## Matching speech to the screen

- `session_start` gives the format `version` and optional `display_id`. IDs count up from 1 in publication order. All times are milliseconds from one monotonic meeting start. `published_ms` measures publication delay when compared with capture times.
- A `transcript` has `segment_id`, `source` (`microphone` or `system_audio`), `text`, `start_ms`, `end_ms`, `approximate` and `final`. Replace revisions with the same segment ID. Some models only emit finals. Approximate times cover the audio interval. A final segment can still end midway through a request.
- `screen_start` marks the first real frame. Use `frame.capture_ms` and the relative JPEG `path`. A still screen can reuse its most recent frame. The latest 400 images or 96 MiB are retained, whichever limit comes first. `expired` names a removed path.
- `cursor` gives `capture_ms` and normalized `x`, `y` from the upper left. Both coordinates are null off the selected display or when unavailable. For “this button,” look at the cursor and frame around the words, even if the pointer has moved by publication time.
- `gap` reports interrupted capture, a failed image or dropped events. `screen_end` gives the stop time in `capture_ms` and a reason. Audio can continue. Avoid guessing across gaps, missing images or ambiguous targets. Wait for the whole request and ask for clarification when needed.
- `session_end` closes a healthy feed after final results drain. A discarded meeting can disappear. Handle a missing folder or interrupted writer with a timeout.
