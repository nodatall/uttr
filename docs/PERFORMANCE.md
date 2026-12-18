# Uttr performance measurements

History opened sooner and saved audio began playing while the summary finished. Cold launch missed its target. These results do not support a 100× speedup for the app.

Measurements used one Apple silicon Mac and isolated profiles in December 2026. Unless noted, pairs are median / nearest-rank p95 milliseconds over 20 warm runs per build and workload, with `4eb7c00` as the baseline. Match settings and fixtures across builds. Keep cold starts, failures and provider routes separate.

## Startup and dictation

The first visible release launch took 932 → 910 ms to register shortcuts, one process per build. Registration alone exceeded the 500 ms usable Fn target. For hidden launches with warm filesystem caches, wait for Fn registration, the release timer and frontend readiness. Alternating fresh processes gave 421 / 483 → 429 / 563 ms. Some ran during compilation. On-demand idle CPU was 0.0 / 0.1% on both builds. No reliable launch or idle CPU gain emerged.

For dispatch, inject public 3 s and 9 s LibriSpeech clips into isolated release builds with Parakeet TDT v3 INT8 warm, cleanup and incremental recognition off. Toggle with SIGUSR2 and suppress insertion in both builds. Exclude one warmup per group. The repeat at `111eaf9` ran alongside other tests.

| Signal to log marker   | Clip | Before          | After           |
| ---------------------- | ---- | --------------- | --------------- |
| Start to overlay shown | 3 s  | 24.10 / 24.42   | 3.34 / 3.67     |
| Start to overlay shown | 9 s  | 26.76 / 36.72   | 3.44 / 4.69     |
| Stop to paste dispatch | 3 s  | 93.49 / 98.97   | 91.28 / 96.55   |
| Stop to paste dispatch | 9 s  | 194.05 / 202.52 | 183.84 / 190.39 |

The median delay before capture shutdown fell from 15 and 20.5 ms to below 1 ms. Dispatch gains varied across runs. These signals bypass physical Fn and its 100 ms release delay. A target window lost focus during repeated insertion testing. Press to visible feedback under 30 ms and release to correct visible text under 250 / 500 ms remain unverified, including during meetings.

Isolated engine inference took 70 / 73.7 ms and 169.8 / 182.2 ms respectively, plus 685 ms for a separate cold load. Normalized exact matches were 20/20 and 0/20 due to a repeatable final substitution on the longer clip. Groq Turbo and Scribe used fixed loopback replies. Live latency, accuracy and fallback time remain unknown.

## History and playback

Seed 2,000 newer meetings and 25 dictations with tied timestamps and stars. Run the production frontend in Chromium at 1280 × 800 with mocked Tauri commands. Time clicks to the first usable row or, for Meetings, the History button. For playback, observe DOM changes, request Play immediately and measure from Stop to the first advancing media time.

| Chromium at `e8a23e7`        | Before        | After       |
| ---------------------------- | ------------- | ----------- |
| Transcriptions               | 31.3 / 33.2   | 33.4 / 34.7 |
| Meetings                     | 33.4 / 33.5   | 33.4 / 34.1 |
| Meeting History              | 546.6 / 583.9 | 33.5 / 34.6 |
| Stop to audio Play request   | 98.1 / 101    | 16.9 / 17.4 |
| Stop to audio advance        | 129.8 / 134   | 42.3 / 50.3 |
| Stop to silent video advance | 15.1 / 18.1   | 16.7 / 17.6 |

All 20 final runs passed with immediate simulated publication. Space 2,400 alternating 3.4 s turns three seconds apart. Sample animation frames for 1.55 s after playback starts. Median frame rate reached 60 fps, with 19/1,870 intervals over 25 ms versus 115/1,881 before.

Separately, compare optimized SQLite reads through JSON encoding against `7da54ab`. Median time fell from 8.694 to 0.057 ms for dictations and 7.491 to 0.131 ms for meetings. These figures exclude IPC and rendering.

In native release WebKit, inject a 300 s mono 16 kHz tone at 440 Hz, one settled transcript and a fixed 1.2 s summary delay. The original Stop action reached advancing playback in 1,597.5 / 1,755 ms. The repeat through the coordinator at `053f477` reached the review control in 112 / 124 ms, Play in 118 / 130 ms and advancement in **401 / 575 ms**, within the one-second target. All 21 recordings including warmup had distinct rows and tone near both ends. Playback was muted. Live capture, screen export, uncertain retention and concurrent quick dictation can change the wait.

## Meeting audio checks

For a macOS regression check, route playback through eqMac and hide its window. Use two simultaneous 16 kHz mono system audio captures with `onScreenWindowsOnly: false`. Exclude `com.bitgapp.eqmac` in only one. Play the same quiet broadband signal once from a separate process. Cross-correlate each capture with the original signal. Find the strongest delayed match 10–150 ms after the direct sound in the control, then measure both captures at that delay. Verify that the direct sound remains at the same level.

Two December 18 checks used a 1.5 s signal. The direct sound changed by less than 0.01 dB in both runs. With the window hidden, limiting app discovery to on-screen windows missed eqMac and left a strong duplicate.

| Delay    | Duplicate relative to direct sound | With eqMac excluded |
| -------- | ---------------------------------: | ------------------: |
| 27.06 ms |                           −4.69 dB |           −47.08 dB |
| 29.94 ms |                           −3.78 dB |           −43.79 dB |

For level balance, run `cargo test --manifest-path src-tauri/Cargo.toml --lib playback_`. A separate check passed identical synthetic speech at −42.78 and −21.78 dBFS through the bundled Silero detector and the WAV writer. The saved turns measured −24.29 and −23.79 dBFS with the original one-second pause intact.

## Audio memory

Measure peak resident MB with macOS `/usr/bin/time -l` on a fresh debug Rust test process per duration. Feed two 16 kHz sources in 100 ms blocks, stalling speech for the final 20 minutes or the entire shorter run. Import sparse mono 16 kHz WAVs separately.

| Workload                     | 5 min       | 45 min       | 120 min      |
| ---------------------------- | ----------- | ------------ | ------------ |
| Meeting audio before → after | 76.9 → 23.1 | 348.3 → 25.4 | 635.2 → 24.2 |
| Import decode before → after | 36.7 → 17.4 | 190.3 → 17.5 | 478.3 → 17.5 |

Reading overlapping two-hour input ranges raised import peaks to 77 MB direct and 277 MB proxy before encoding or upload. These accelerated tests exclude whole-app memory and real-time drift. Budget disk space for [staging and export](ARCHITECTURE.md).

Run `cargo test --manifest-path src-tauri/Cargo.toml --lib` and `bun run test:playwright tests/e2e/full-system-audio.spec.ts` for behavior checks. The timing experiments require separate instrumentation.
