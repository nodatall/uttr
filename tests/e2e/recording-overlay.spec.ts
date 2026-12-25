import { expect, test, type Page } from "@playwright/test";
import { expectBundledFont } from "./fixtures/local-fonts";

test.use({ deviceScaleFactor: 2 });

async function emitOverlayEvent(page: Page, event: string, payload?: unknown) {
  await page.evaluate(
    ({ event, payload }) => {
      (window as any).__emitOverlayEvent(event, payload);
    },
    { event, payload },
  );
}

async function showRecordingBar(page: Page) {
  await page.setViewportSize({ width: 172, height: 42 });
  await emitOverlayEvent(page, "show-overlay", "recording");
  const canvas = page.locator("canvas");
  await expect(canvas).toHaveCount(1);
  // A pending resize from the fixture's larger viewport replaces the canvas.
  // Wait for the 172px bar at 2x before sending speech.
  await expect(canvas).toHaveAttribute("width", "344");
  return canvas;
}

function waveformFrame(page: Page) {
  return page.locator("canvas").evaluate((canvas: HTMLCanvasElement) => {
    return canvas.toDataURL();
  });
}

function waveformInk(page: Page) {
  return page.locator("canvas").evaluate((canvas: HTMLCanvasElement) => {
    const pixels = canvas
      .getContext("2d")!
      .getImageData(0, 0, canvas.width, canvas.height).data;
    let ink = 0;
    for (let i = 3; i < pixels.length; i += 4) {
      ink += pixels[i];
    }
    return ink;
  });
}

async function visibleWaveformRows(page: Page, path: string) {
  const screenshot = await page.screenshot({ path });
  return page.evaluate(async (png) => {
    const image = new Image();
    image.src = `data:image/png;base64,${png}`;
    await image.decode();

    const canvas = document.createElement("canvas");
    canvas.width = image.width;
    canvas.height = image.height;
    const context = canvas.getContext("2d")!;
    context.drawImage(image, 0, 0);
    const center = context.getImageData(
      Math.floor(canvas.width / 2),
      0,
      1,
      canvas.height,
    ).data;
    const background = center[Math.floor(canvas.height / 4) * 4];
    let visibleRows = 0;
    for (let row = 0; row < canvas.height; row++) {
      if (center[row * 4] - background >= 48) {
        visibleRows++;
      }
    }
    return visibleRows;
  }, screenshot.toString("base64"));
}

test.beforeEach(async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 100 });
  await page.addInitScript(() => {
    const callbacks = new Map<number, (value: unknown) => void>();
    const listeners = new Map<number, { event: string; handler: number }>();
    let nextId = 1;
    const host = window as any;
    host.__emitOverlayEvent = (event: string, payload: unknown) => {
      listeners.forEach((listener, id) => {
        if (listener.event === event) {
          callbacks.get(listener.handler)?.({ event, id, payload });
        }
      });
    };
    host.__overlayListeners = listeners;
    host.__paintedPresentations = [];
    host.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
      unregisterListener: (_event: string, id: number) => listeners.delete(id),
    };
    host.__TAURI_INTERNALS__ = {
      metadata: {
        currentWindow: { label: "recording_overlay" },
        currentWebview: { label: "recording_overlay" },
      },
      transformCallback: (callback: (value: unknown) => void) => {
        const id = nextId++;
        callbacks.set(id, callback);
        return id;
      },
      unregisterCallback: (id: number) => callbacks.delete(id),
      invoke: async (command: string, args: any) => {
        if (
          command === "plugin:event|emit_to" &&
          args.target.label === "recording_overlay"
        ) {
          if (args.event === "overlay-painted") {
            host.__paintedPresentations.push(args.payload);
          } else if (args.event === "overlay-recover") {
            host.__emitOverlayEvent("show-overlay", {
              state: "recording",
              presentation: 3,
            });
          }
        }
        if (command === "plugin:event|listen") {
          if (
            args.event === "mic-level" &&
            args.target?.label !== "recording_overlay"
          ) {
            throw new Error("Overlay levels must target the recording window");
          }
          const id = nextId++;
          listeners.set(id, { event: args.event, handler: args.handler });
          return id;
        }
        if (command === "plugin:event|unlisten") {
          listeners.delete(args.eventId);
        }
        if (command === "get_app_language") return "en";
        return null;
      },
    };
    // Keep waveform geometry reproducible while exercising the real renderer.
    Math.random = () => 0.6;
  });
  await page.goto("/src/overlay/index.html");
  await page.waitForFunction(
    () => (window as any).__overlayListeners.size === 4,
  );
  await expect(page.locator(".recording-overlay")).toHaveCSS("opacity", "0");
});

test("the warming label uses bundled Inter", async ({ page }) => {
  await emitOverlayEvent(page, "show-overlay", "warming");
  await expectBundledFont(page.locator(".overlay-status-title"));
});

function sampleFade(page: Page, state: "recording" | "fn-preview" | "hide") {
  return page.locator(".recording-overlay").evaluate(async (element, state) => {
    // Pause at the midpoint before a slow test runner can miss the short fade.
    await new Promise<void>((resolve) => {
      const observer = new MutationObserver(() => {
        observer.disconnect();
        resolve();
      });
      observer.observe(element, { attributeFilter: ["class"] });
      (window as any).__emitOverlayEvent(
        state === "hide" ? "hide-overlay" : "show-overlay",
        state === "hide" ? true : state,
      );
    });
    const [fade] = element.getAnimations();
    const duration = Number(fade?.effect?.getTiming().duration ?? 0);
    if (fade) {
      fade.pause();
      fade.currentTime = duration / 2;
    }
    return {
      duration,
      delay: fade?.effect?.getTiming().delay ?? 0,
      opacity: getComputedStyle(element).opacity,
    };
  }, state);
}

for (const state of ["fn-preview", "recording"] as const) {
  test(`${state} fades in once as recording starts`, async ({
    page,
  }, testInfo) => {
    await page.setViewportSize({ width: 172, height: 42 });
    await page.addStyleTag({
      content: "html { background: #16181e !important; }",
    });
    const overlay = page.locator(".recording-overlay");
    const { duration, opacity } = await sampleFade(page, state);
    expect(duration).toBe(90);
    expect(Number(opacity)).toBeGreaterThan(0);
    expect(Number(opacity)).toBeLessThan(1);
    await page.screenshot({ path: testInfo.outputPath("mid-fade.png") });

    await emitOverlayEvent(page, "show-overlay", "recording");
    await expect(overlay).not.toHaveClass(/fn-preview/);
    await expect(overlay).toHaveCSS("opacity", opacity);
    await overlay.evaluate((element) => element.getAnimations()[0].play());
    await expect(overlay).toHaveCSS("opacity", "1");
    await page.screenshot({ path: testInfo.outputPath("recording-start.png") });
  });
}

test("macOS reveals only the fresh frame and keeps it through Fn confirmation", async ({
  page,
}) => {
  await page.clock.install();
  await page.clock.pauseAt(new Date(Date.now() + 1000));
  const painted = () =>
    page.evaluate(() => (window as any).__paintedPresentations);
  const show = (state: string, presentation: number) =>
    emitOverlayEvent(page, "show-overlay", { state, presentation });
  const overlay = page.locator(".recording-overlay");

  await show("fn-preview", 1);
  await expect(overlay).toHaveClass(/fn-preview/);
  await page.clock.runFor(16);
  expect(await painted()).toEqual([]);
  await emitOverlayEvent(page, "hide-overlay");
  await expect(overlay).not.toHaveClass(/fade-in/);

  await show("fn-preview", 2);
  await expect(overlay).toHaveClass(/fade-in/);
  await page.clock.runFor(16);
  expect(await painted()).toEqual([]);
  await show("recording", 2);
  await expect(overlay).not.toHaveClass(/fn-preview/);
  await page.clock.runFor(16);
  expect(await painted()).toEqual([2]);
  await show("recording", 2);
  await page.clock.runFor(100);
  expect(await painted()).toEqual([2]);
});

test("release fades immediately and late levels cannot reopen the pill", async ({
  page,
}, testInfo) => {
  await page.setViewportSize({ width: 172, height: 42 });
  await page.addStyleTag({
    content: "html { background: #16181e !important; }",
  });
  const overlay = page.locator(".recording-overlay");
  await emitOverlayEvent(page, "show-overlay", "recording");
  await expect(overlay).toHaveCSS("opacity", "1");
  await emitOverlayEvent(page, "mic-level", Array(16).fill(0.08));
  await expect.poll(() => waveformInk(page)).toBeGreaterThan(100000);
  const { duration, delay, opacity } = await sampleFade(page, "hide");
  expect(delay).toBe(0);
  expect(duration).toBe(135);
  expect(Number(opacity)).toBeGreaterThan(0);
  expect(Number(opacity)).toBeLessThan(1);
  const frozen = await waveformInk(page);
  expect(frozen).toBeGreaterThan(0);
  await emitOverlayEvent(page, "mic-level", Array(16).fill(0.08));
  await expect(overlay).not.toHaveClass(/fade-in/);
  await page.screenshot({ path: testInfo.outputPath("release.png") });
  expect(await waveformInk(page)).toBe(frozen);
  await overlay.evaluate((element) => element.getAnimations()[0].play());
  await expect(overlay).toHaveCSS("opacity", "0");
  await emitOverlayEvent(page, "show-overlay", {
    state: "no_input",
    presentation: 2,
  });
  await expect(overlay.locator(".overlay-alert-title")).toBeVisible();
  await expect(overlay).toHaveCSS("opacity", "1");
});

test("a fresh press during fade-out restores a clean waveform", async ({
  page,
}) => {
  const overlay = page.locator(".recording-overlay");
  await emitOverlayEvent(page, "show-overlay", "recording");
  await expect(overlay).toHaveCSS("opacity", "1");
  await emitOverlayEvent(page, "mic-level", Array(16).fill(0.08));
  await expect.poll(() => waveformInk(page)).toBeGreaterThan(0);
  await sampleFade(page, "hide");
  await emitOverlayEvent(page, "show-overlay", "fn-preview");
  await expect(overlay).toHaveCSS("opacity", "1");
  expect(await waveformInk(page)).toBe(0);
});

test("reduced motion skips the recording fade", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  expect(await sampleFade(page, "fn-preview")).toEqual({
    duration: 0,
    delay: 0,
    opacity: "1",
  });
  await emitOverlayEvent(page, "show-overlay", "recording");
  await expect(page.locator(".recording-overlay")).not.toHaveClass(
    /fn-preview/,
  );
  expect(await sampleFade(page, "hide")).toEqual({
    duration: 0,
    delay: 0,
    opacity: "0",
  });
});

test("a targeted level recovers a missed recording show", async ({ page }) => {
  await emitOverlayEvent(page, "mic-level", Array(16).fill(0.08));
  await expect(page.locator(".recording-overlay")).toHaveCSS("opacity", "1");
  await expect.poll(() => waveformInk(page)).toBeGreaterThan(0);
  expect(
    await page.evaluate(() => (window as any).__paintedPresentations),
  ).toEqual([3]);
});

test("background mic levels cannot start the fade in a hidden window", async ({
  page,
}) => {
  await page.evaluate(() => {
    Object.defineProperty(document, "hidden", { value: true });
  });
  await emitOverlayEvent(page, "mic-level", Array(16).fill(0.08));
  await expect(page.locator("canvas")).toHaveCount(0);
  await expect(page.locator(".recording-overlay")).toHaveCSS("opacity", "0");
});

test("Fn down shows a still waveform that moves with speech", async ({
  page,
}, testInfo) => {
  await page.setViewportSize({ width: 172, height: 42 });
  await page.addStyleTag({
    content: "html { background: #16181e !important; }",
  });
  const overlay = page.locator(".recording-overlay");
  await emitOverlayEvent(page, "show-overlay", "fn-preview");
  await expect(overlay).toHaveCSS("opacity", "1");
  const silentFrame = await waveformFrame(page);
  await emitOverlayEvent(page, "mic-level", Array(16).fill(0.08));
  expect(
    await visibleWaveformRows(page, testInfo.outputPath("fn-preview.png")),
  ).toBeGreaterThanOrEqual(3);
  expect(await waveformFrame(page)).toBe(silentFrame);

  // A different shortcut dismisses the preview before capture has started.
  await emitOverlayEvent(page, "hide-overlay");
  await expect(overlay).toHaveCSS("opacity", "0");
  await emitOverlayEvent(page, "mic-level", Array(16).fill(0.08));
  await expect(overlay).toHaveCSS("opacity", "0");

  // Confirming capture keeps the still waveform until speech arrives.
  await emitOverlayEvent(page, "show-overlay", "fn-preview");
  await emitOverlayEvent(page, "show-overlay", "recording");
  const silence = Array(16).fill(0);
  await emitOverlayEvent(page, "mic-level", silence);
  expect(await waveformFrame(page)).toBe(silentFrame);

  await emitOverlayEvent(page, "mic-level", Array(16).fill(0.08));
  await expect.poll(() => waveformFrame(page)).not.toBe(silentFrame);
  const speakingFrame = await waveformFrame(page);
  await expect.poll(() => waveformFrame(page)).not.toBe(speakingFrame);
  await expect
    .poll(async () => {
      await emitOverlayEvent(page, "mic-level", silence);
      return waveformFrame(page);
    })
    .toBe(silentFrame);
  await expect(overlay).toHaveCSS("opacity", "1");
  expect(
    await visibleWaveformRows(page, testInfo.outputPath("speech-pause.png")),
  ).toBeGreaterThanOrEqual(3);
  await emitOverlayEvent(page, "mic-level", Array(16).fill(0.08));
  await expect.poll(() => waveformFrame(page)).not.toBe(silentFrame);
});

test("recording bounds the number of waveform samples per frame", async ({
  page,
}) => {
  const bar = await showRecordingBar(page);
  const { points, width } = await bar.evaluate((canvas: HTMLCanvasElement) => {
    const context = canvas.getContext("2d")!;
    const lineTo = context.lineTo;
    let points = 0;
    context.lineTo = (x, y) => {
      points++;
      lineTo.call(context, x, y);
    };
    // The first speech event draws one frame synchronously.
    (window as any).__emitOverlayEvent("mic-level", Array(16).fill(0.08));
    context.lineTo = lineTo;
    return { points, width: canvas.clientWidth };
  });

  // Each of the three colors has two edges. Keep 1–2 samples per CSS pixel.
  const edges = 3 * 2;
  expect(points).toBeGreaterThanOrEqual(edges * width);
  expect(points).toBeLessThanOrEqual(edges * width * 2);
});

test("the recording waveform eases into a pause and resumes with speech", async ({
  page,
}, testInfo) => {
  await page.addStyleTag({
    content: "html { background: #16181e !important; }",
  });
  await showRecordingBar(page);
  // Only runFor should advance the wave between ink samples.
  await page.clock.install({ time: 0 });
  await page.clock.pauseAt(10_000);
  const speech = Array(16).fill(0.08);
  const silence = Array(16).fill(0);
  await emitOverlayEvent(page, "mic-level", speech);
  await page.clock.runFor(380);
  await emitOverlayEvent(page, "mic-level", silence);
  await page.clock.runFor(270);
  const speakingInk = await waveformInk(page);
  expect(speakingInk).toBeGreaterThan(0);
  await emitOverlayEvent(page, "mic-level", silence);
  expect(await waveformInk(page)).toBeGreaterThan(0);

  await page.clock.runFor(80);
  // The native show retry during a pause must preserve the decay.
  await emitOverlayEvent(page, "show-overlay", "recording");
  await page.clock.runFor(120);
  const quietingInk = await waveformInk(page);
  expect(quietingInk).toBeGreaterThan(0);
  expect(quietingInk).toBeLessThan(speakingInk);
  await page.screenshot({ path: testInfo.outputPath("waveform-settling.png") });

  await page.clock.runFor(500);
  await emitOverlayEvent(page, "mic-level", silence);
  expect(await waveformInk(page)).toBe(0);
  expect(
    await visibleWaveformRows(
      page,
      testInfo.outputPath("waveform-resting.png"),
    ),
  ).toBeGreaterThanOrEqual(3);

  await emitOverlayEvent(page, "mic-level", speech);
  await page.clock.runFor(120);
  expect(await waveformInk(page)).toBeGreaterThan(0);
});

test("native show retries preserve the active speech waveform", async ({
  page,
}) => {
  // Observe the real renderer's amplitude API without replacing its animation.
  await page.evaluate(async () => {
    const moduleUrl = performance
      .getEntriesByType("resource")
      .map((entry) => entry.name)
      .find((name) => name.includes("/siriwave.js"))!;
    const { default: SiriWave } = await import(/* @vite-ignore */ moduleUrl);
    const setAmplitude = SiriWave.prototype.setAmplitude;
    SiriWave.prototype.setAmplitude = function (amplitude: number) {
      (window as any).__waveAmplitude = amplitude;
      return setAmplitude.call(this, amplitude);
    };
  });
  await emitOverlayEvent(page, "show-overlay", "recording");
  const silentFrame = await waveformFrame(page);
  await emitOverlayEvent(page, "mic-level", Array(16).fill(0.08));
  const speakingAmplitude = await page.evaluate(
    () => (window as any).__waveAmplitude,
  );
  expect(speakingAmplitude).toBeGreaterThan(1);
  for (const retryDelay of [90, 180]) {
    await page.waitForTimeout(retryDelay);
    await emitOverlayEvent(page, "show-overlay", "recording");
    expect(await page.evaluate(() => (window as any).__waveAmplitude)).toBe(
      speakingAmplitude,
    );
  }
  // A genuinely new recording must still reset the previous speech activity.
  await emitOverlayEvent(page, "hide-overlay");
  await emitOverlayEvent(page, "show-overlay", "recording");
  expect(await waveformFrame(page)).toBe(silentFrame);
  await emitOverlayEvent(page, "show-overlay", "transcribing");
  await expect(page.locator(".overlay-spinner")).toBeVisible();
});
