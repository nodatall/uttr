#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

cd "${ROOT_DIR}"

if [[ "${1:-}" == "--help" || "${1:-}" == "-h" ]]; then
  cat <<'EOF'
Usage: bun run release:local

Runs the background transcription and headless browser tests, then triggers:
  gh workflow run release.yml --ref main

The smoke test needs an installed local Cohere model on Apple Silicon.
It uses generated speech and Rust tests. It never starts desktop automation.
EOF
  exit 0
fi

current_branch="$(git branch --show-current)"
if [[ "${current_branch}" != "main" ]]; then
  echo "Error: release:local must be run from main. Current branch: ${current_branch:-detached HEAD}" >&2
  exit 1
fi

if [[ -n "$(git status --porcelain=v1)" ]]; then
  echo "Error: working tree must be clean before triggering a release." >&2
  git status --short >&2
  exit 1
fi

git fetch origin main

local_main="$(git rev-parse main)"
remote_main="$(git rev-parse origin/main)"
if [[ "${local_main}" != "${remote_main}" ]]; then
  echo "Error: local main does not match origin/main. Push or pull before releasing." >&2
  echo "main:        ${local_main}" >&2
  echo "origin/main: ${remote_main}" >&2
  exit 1
fi

node <<'NODE'
const fs = require("fs");

const packageVersion = JSON.parse(fs.readFileSync("package.json", "utf8")).version;
const tauriVersion = JSON.parse(fs.readFileSync("src-tauri/tauri.conf.json", "utf8")).version;
const cargoToml = fs.readFileSync("src-tauri/Cargo.toml", "utf8");
const cargoLock = fs.readFileSync("src-tauri/Cargo.lock", "utf8");
const cargoVersion = cargoToml.match(/^version = "([^"]+)"/m)?.[1];
const lockVersion = cargoLock.match(/^name = "handy"\nversion = "([^"]+)"/m)?.[1];

const versions = {
  "package.json": packageVersion,
  "src-tauri/tauri.conf.json": tauriVersion,
  "src-tauri/Cargo.toml": cargoVersion,
  "src-tauri/Cargo.lock handy package": lockVersion,
};

const missing = Object.entries(versions).filter(([, value]) => !value);
if (missing.length > 0) {
  console.error(`Error: could not read version from ${missing.map(([name]) => name).join(", ")}`);
  process.exit(1);
}

const unique = new Set(Object.values(versions));
if (unique.size !== 1) {
  console.error("Error: release version files are out of sync:");
  for (const [name, value] of Object.entries(versions)) {
    console.error(`  ${name}: ${value}`);
  }
  process.exit(1);
}

console.log(`Release version: ${packageVersion}`);
NODE

bun run test:e2e:release-transcribe
bun run test:playwright --workers=3 --reporter=line --output=test-results/release-local

git fetch origin main
post_smoke_main="$(git rev-parse main)"
post_smoke_remote_main="$(git rev-parse origin/main)"
if [[ "${post_smoke_main}" != "${local_main}" || "${post_smoke_remote_main}" != "${remote_main}" ]]; then
  echo "Error: main changed while the release smoke test was running. Rerun release:local against the exact commit to release." >&2
  echo "before smoke main:        ${local_main}" >&2
  echo "before smoke origin/main: ${remote_main}" >&2
  echo "after smoke main:         ${post_smoke_main}" >&2
  echo "after smoke origin/main:  ${post_smoke_remote_main}" >&2
  exit 1
fi

if ! command -v gh >/dev/null 2>&1; then
  echo "Error: gh is not installed or not on PATH." >&2
  exit 1
fi

gh auth status >/dev/null
gh workflow run release.yml --ref main
