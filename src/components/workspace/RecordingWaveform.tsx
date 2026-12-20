import { useEffect, useRef, useState } from "react";
import { emit, listen } from "@tauri-apps/api/event";

// Keep the idle silhouette and its small end caps at every volume.
const idle = [
  3, 4, 6, 4, 9, 12, 5, 14, 10, 22, 12, 19, 11, 8, 14, 9, 20, 29, 17, 36, 23,
  30, 12, 16, 9, 16, 31, 12, 24, 43, 30, 59, 44, 26, 49, 34, 17, 32, 12, 21, 10,
  14, 26, 19, 37, 45, 24, 30, 15, 24, 18, 12, 8, 17, 9, 12, 7, 9, 5, 8, 4, 5, 3,
];

const pathFor = (bars: number[]) =>
  bars.map((h, i) => `M${2 + i * 4} ${48 - h / 2}v${h}`).join(" ");
const idlePath = pathFor(idle);
const middle = (idle.length - 1) / 2;

export function RecordingWaveform({ recording }: { recording: boolean }) {
  const path = useRef<SVGPathElement>(null);
  const heights = useRef(idle.slice());
  const [animate, setAnimate] = useState(false);
  useEffect(() => {
    const reduced = matchMedia("(prefers-reduced-motion: reduce)");
    const update = () => setAnimate(!document.hidden && !reduced.matches);
    update();
    document.addEventListener("visibilitychange", update);
    reduced.addEventListener("change", update);
    return () => {
      document.removeEventListener("visibilitychange", update);
      reduced.removeEventListener("change", update);
    };
  }, []);

  useEffect(() => {
    const element = path.current;
    if (!element) return;
    if (!animate) {
      heights.current = idle.slice();
      element.setAttribute("d", idlePath);
      return;
    }
    const bars = heights.current;
    const envelope = bars.slice();
    let samples: number[] = [];
    let peak = 0;
    let phase = 0;
    let received = 0;
    let lastFrame = 0;
    let frame = 0;
    let disposed = false;
    let stopListening: (() => void) | undefined;

    // Native events can arrive faster than display frames. Paint just the latest
    // spectrum and decay to silence if the mic is borrowed for quick dictation.
    const draw = (now: number) => {
      frame = 0;
      const delta = lastFrame ? Math.min(34, now - lastFrame) : 16;
      lastFrame = now;
      const level = now - received < 120 ? peak : 0;
      let moving = false;
      // Follow syllables quickly and ease through pauses like the Fn pill.
      // A second pass softens sharp peaks without changing the level scale.
      const attack = 1 - Math.exp(-delta / 62);
      const release = 1 - Math.exp(-delta / 109);
      const glide = 1 - Math.exp(-delta / 65);
      // Speech moves two crests at different rates so they can meet or
      // separate. Freeze their positions as the bars settle during pauses.
      phase += delta * level * 0.004;
      const primary = 0.58 * Math.sin(phase);
      const secondary = 0.6 * Math.cos(phase * 1.4);
      const strength = 0.72 + 0.22 * Math.cos(phase * 0.75);
      const volume = Math.sqrt(level);
      for (let i = 3; i < bars.length - 3; i++) {
        const x = (i - middle) / (middle - 2);
        const taper = Math.min(1, (1 - Math.abs(x)) * 2.75);
        const crest = Math.max(
          Math.exp(-15 * (x - primary) ** 2),
          strength * Math.exp(-18 * (x - secondary) ** 2),
        );
        // Interleave the 16 bands so neighboring bars react to different tones.
        const band = level ? samples[(i * 7) % samples.length] : 0;
        const detail =
          (0.65 + 0.35 * band) * (0.78 + 0.22 * Math.cos(2.4 * i + phase));
        const target = recording
          ? 2 + taper * (1 + volume * detail * (12 + 78 * crest))
          : idle[i];
        const diff = target - envelope[i];
        envelope[i] += diff * (diff > 0 ? attack : release);
        if (Math.abs(diff) < 0.1 && Math.abs(target - bars[i]) < 0.1) {
          bars[i] = envelope[i] = target;
        } else {
          bars[i] += (envelope[i] - bars[i]) * glide;
          moving = true;
        }
      }
      const next = pathFor(bars.map((h) => Math.round(h * 4) / 4));
      if (next !== element.getAttribute("d")) element.setAttribute("d", next);
      if (moving || level > 0) frame = requestAnimationFrame(draw);
    };

    frame = requestAnimationFrame(draw);
    if (!recording) return () => cancelAnimationFrame(frame);
    void listen<number[]>(
      "mic-level",
      ({ payload }) => {
        if (disposed) return;
        samples = payload;
        peak = Math.max(0, ...samples);
        received = performance.now();
        if (!frame) {
          lastFrame = 0;
          frame = requestAnimationFrame(draw);
        }
      },
      { target: "main" },
    ).then((unlisten) => {
      if (disposed) {
        unlisten();
        return;
      }
      stopListening = unlisten;
      void emit("meeting-wave-active", true);
    });
    return () => {
      disposed = true;
      cancelAnimationFrame(frame);
      if (stopListening) {
        void emit("meeting-wave-active", false);
        stopListening();
      }
    };
  }, [recording, animate]);

  return (
    <div
      className="record-wave"
      data-testid="meeting-audio-wave"
      aria-hidden="true"
    >
      <svg viewBox="0 0 252 96" preserveAspectRatio="none">
        <defs>
          <linearGradient id="meeting-wave">
            <stop stopColor="var(--iris)" stopOpacity="0.23" />
            <stop offset="28%" stopColor="var(--iris)" />
            <stop offset="52%" stopColor="var(--color-logo-primary)" />
            <stop offset="75%" stopColor="var(--aqua)" />
            <stop offset="100%" stopColor="var(--aqua)" stopOpacity="0.2" />
          </linearGradient>
        </defs>
        <path
          ref={path}
          d={idlePath}
          stroke="url(#meeting-wave)"
          strokeWidth="2.55"
          strokeLinecap="round"
          vectorEffect="non-scaling-stroke"
        />
      </svg>
    </div>
  );
}
