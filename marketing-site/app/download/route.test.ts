import { describe, expect, test } from "bun:test";
import { GET, getDirectMacAppDownloadUrl, selectMacDmgAsset } from "./route";

describe("macOS download asset selection", () => {
  test("ignores non-uploaded and non-DMG assets", () => {
    expect(
      selectMacDmgAsset(
        [
          {
            name: "Uttr_1.2.3_aarch64.dmg",
            state: "new",
            browser_download_url: "https://example.com/Uttr.dmg",
          },
          {
            name: "Uttr_1.2.3_aarch64.AppImage",
            state: "uploaded",
            browser_download_url: "https://example.com/Uttr.AppImage",
          },
        ],
        "aarch64",
      ),
    ).toBeNull();
  });

  test("falls back to a direct app download instead of the release list", async () => {
    const originalFetch = globalThis.fetch;
    const originalConsoleError = console.error;
    globalThis.fetch = (async () =>
      new Response("unavailable", {
        status: 503,
        statusText: "Service Unavailable",
      })) as typeof fetch;
    console.error = () => {};

    try {
      const response = await GET(
        new Request("https://uttr.test/download?arch=intel"),
      );

      expect(response.status).toBe(302);
      expect(response.headers.get("location")).toBe(
        getDirectMacAppDownloadUrl("x64"),
      );
    } finally {
      globalThis.fetch = originalFetch;
      console.error = originalConsoleError;
    }
  });
});

describe("Mac download redirects", () => {
  const assets = ["x64", "aarch64"].map((arch) => ({
    name: "Uttr_1.2.3_" + arch + ".dmg",
    state: "uploaded",
    browser_download_url: "https://example.com/" + arch + ".dmg",
  }));

  test("never substitutes a different Mac build", () => {
    expect(selectMacDmgAsset([assets[0]], "aarch64")).toBeNull();
    expect(selectMacDmgAsset([assets[1]], "x64")).toBeNull();
  });

  test("offers both versions without reliable Mac hints", async () => {
    for (const [arch, platform] of [
      ["", ""],
      ["unknown", "macOS"],
      ["x86", "Windows"],
    ]) {
      const response = await GET(
        new Request("https://uttr.test/download", {
          headers: {
            "user-agent": "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)",
            "sec-ch-ua-arch": arch,
            "sec-ch-ua-platform": platform,
          },
        }),
      );
      expect(response.headers.get("location")).toBe("/download/mac");
      expect(response.headers.get("cache-control")).toContain("no-store");
    }
  });

  test("explicit choices override browser hints and redirects cannot be shared", async () => {
    const originalFetch = globalThis.fetch;
    globalThis.fetch = (async () => Response.json({ assets })) as typeof fetch;
    try {
      for (const [query, hint, expected] of [
        ["", '"x86"', "x64"],
        ["", '"arm"', "aarch64"],
        ["?arch=intel", '"arm"', "x64"],
        ["?arch=apple-silicon", '"x86"', "aarch64"],
      ]) {
        const response = await GET(
          new Request("https://uttr.test/download" + query, {
            headers: {
              "sec-ch-ua-arch": hint,
              "sec-ch-ua-platform": '"macOS"',
            },
          }),
        );
        expect(response.headers.get("location")).toBe(
          "https://example.com/" + expected + ".dmg",
        );
        expect(response.headers.get("cache-control")).toContain("no-store");
        expect(response.headers.get("vary")).toContain("Sec-CH-UA-Arch");
      }
    } finally {
      globalThis.fetch = originalFetch;
    }
  });
});
