import { expect, type Locator } from "@playwright/test";

export async function expectBundledFont(label: Locator) {
  await expect(label).toHaveCSS("font-family", /^Inter,/);
  const loaded = await label.evaluate(async () => {
    await document.fonts.ready;
    return Array.from(document.fonts).some(
      (face) => face.family === "Inter" && face.status === "loaded",
    );
  });
  expect(loaded).toBe(true);

  const page = label.page();
  const origin = new URL(page.url()).origin;
  const remote = (await page.requests())
    .filter((request) =>
      ["font", "stylesheet"].includes(request.resourceType()),
    )
    .map((request) => request.url())
    .filter((url) => new URL(url).origin !== origin);
  expect(remote).toEqual([]);
}
