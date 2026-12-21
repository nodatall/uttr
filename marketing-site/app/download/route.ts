export const runtime = "nodejs";
export const dynamic = "force-dynamic";

const LATEST_RELEASE_API =
  "https://api.github.com/repos/nodatall/uttr/releases/latest";
const DIRECT_MAC_APP_DOWNLOAD_URLS = {
  aarch64:
    "https://github.com/nodatall/uttr/releases/latest/download/Uttr_aarch64.app.tar.gz",
  x64: "https://github.com/nodatall/uttr/releases/latest/download/Uttr_x64.app.tar.gz",
} satisfies Record<MacArch, string>;

type GitHubReleaseAsset = {
  name?: string;
  state?: string;
  browser_download_url?: string;
};

type GitHubRelease = {
  assets?: GitHubReleaseAsset[];
};

type MacArch = "aarch64" | "x64";

function readRequestedArch(request: Request): MacArch | null {
  const url = new URL(request.url);
  const archParam = url.searchParams.get("arch")?.toLowerCase();

  if (archParam === "x64" || archParam === "x86_64" || archParam === "intel") {
    return "x64";
  }

  if (
    archParam === "arm64" ||
    archParam === "aarch64" ||
    archParam === "apple-silicon"
  ) {
    return "aarch64";
  }

  // The legacy Mac user agent also says "Intel" on Apple Silicon.
  const platform = request.headers
    .get("sec-ch-ua-platform")
    ?.replaceAll('"', "")
    .toLowerCase();
  if (platform && platform !== "macos") return null;

  const clientHintArch = request.headers
    .get("sec-ch-ua-arch")
    ?.replaceAll('"', "")
    .toLowerCase();

  if (clientHintArch === "x86" || clientHintArch === "x86_64") {
    return "x64";
  }

  if (
    clientHintArch === "arm" ||
    clientHintArch === "arm64" ||
    clientHintArch === "aarch64"
  ) {
    return "aarch64";
  }

  return null;
}

export function selectMacDmgAsset(
  assets: GitHubReleaseAsset[] | undefined,
  arch: MacArch,
) {
  const suffix = arch === "x64" ? /_x64\.dmg$/i : /_(aarch64|arm64)\.dmg$/i;
  return (
    assets?.find(
      (asset) =>
        asset.state === "uploaded" &&
        suffix.test(asset.name ?? "") &&
        typeof asset.browser_download_url === "string",
    ) ?? null
  );
}

export function getDirectMacAppDownloadUrl(arch: MacArch) {
  return DIRECT_MAC_APP_DOWNLOAD_URLS[arch];
}

export async function GET(request: Request) {
  const arch = readRequestedArch(request);
  // Cache the release metadata, never a visitor's architecture choice.
  const redirect = (location: string) =>
    new Response(null, {
      status: 302,
      headers: {
        location,
        "cache-control": "private, no-store",
        vary: "Sec-CH-UA-Arch, Sec-CH-UA-Platform",
      },
    });
  if (!arch) return redirect("/download/mac");

  try {
    const response = await fetch(LATEST_RELEASE_API, {
      headers: {
        accept: "application/vnd.github+json",
        "user-agent": "uttr-download-route",
      },
      next: { revalidate: 300 },
    });

    if (response.ok) {
      const release = (await response.json()) as GitHubRelease;
      const asset = selectMacDmgAsset(release.assets, arch);

      if (asset?.browser_download_url) {
        return redirect(asset.browser_download_url);
      }
    }

    console.error("download_asset_lookup_failed", {
      status: response.status,
      statusText: response.statusText,
    });
  } catch (error) {
    console.error("download_asset_lookup_failed", error);
  }

  return redirect(getDirectMacAppDownloadUrl(arch));
}
