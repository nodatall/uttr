import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import {
  copyFile,
  mkdtemp,
  mkdir,
  realpath,
  readdir,
  rm,
  writeFile,
  readFile,
  symlink,
} from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { createSmokeRun, finishSmokeRun } from "./smoke-artifacts.mjs";

async function scratch(t) {
  const base = await realpath(
    await mkdtemp(path.join(os.tmpdir(), "uttr-smoke-")),
  );
  t.after(() => rm(base, { recursive: true, force: true }));
  return path.join(base, "runs");
}

test("drop the isolated home without following model links, but keep diagnostics", async (t) => {
  const root = await scratch(t);
  const run = await createSmokeRun(root, false);
  const model = path.join(root, "model");
  await writeFile(model, "original");
  const logs = path.join(run, "home/Library/Logs/com.pais.uttr");
  await mkdir(logs, { recursive: true });
  await writeFile(path.join(logs, "uttr.log"), "log");
  await symlink(model, path.join(run, "home/model"));
  await writeFile(path.join(run, "screen.png"), "evidence");
  await finishSmokeRun(run, { keep: false, saveEvidence: true });
  assert.equal(await readFile(model, "utf8"), "original");
  assert.deepEqual((await readdir(run)).sort(), [
    ".smoke-owner",
    "screen.png",
    "uttr.log",
  ]);
});

test("rotate completed runs only; leave active, explicitly kept and unrelated paths alone", async (t) => {
  const root = await scratch(t);
  const kept = await createSmokeRun(root, true);
  await finishSmokeRun(kept, { keep: true, saveEvidence: false });
  const dates = Array.from(
    { length: 6 },
    (_, i) => `2020-01-0${i + 1}T00-00-00-000Z`,
  );
  for (const [i, date] of dates.entries()) {
    const dir = path.join(root, date);
    await mkdir(dir);
    await writeFile(
      path.join(dir, ".smoke-owner"),
      i < 4 ? "finished" : i === 4 ? String(process.pid) : "999999",
    );
  }
  const other = path.join(root, "other");
  await mkdir(other);
  await writeFile(path.join(other, ".smoke-owner"), "finished");
  const link = "2019-01-01T00-00-00-000Z";
  await symlink(other, path.join(root, link), "dir");
  const preflight = await createSmokeRun(root, false);
  await finishSmokeRun(preflight, { keep: false, saveEvidence: false });
  assert.deepEqual(
    (await readdir(root)).sort(),
    [path.basename(kept), ...dates.slice(1, 5), "other", link].sort(),
  );
});

test("refuse a symlinked evidence root", async (t) => {
  const root = await scratch(t);
  await symlink(path.dirname(root), root, "dir");
  await assert.rejects(createSmokeRun(root, false), /redirected/);
});

test(
  "default speech checks never reach the desktop, even on failure",
  {
    skip: process.platform !== "darwin",
  },
  async (t) => {
    const root = await scratch(t);
    const scripts = path.join(root, "scripts");
    const model = path.join(
      root,
      "Library/Application Support/com.pais.uttr/models/cohere-transcribe-2.0-8bit-mlx",
    );
    for (const dir of [
      scripts,
      path.join(root, "src-tauri"),
      path.join(model, "python/bin"),
      path.join(model, "weights"),
    ]) {
      await mkdir(dir, { recursive: true });
    }
    for (const file of [
      "release-transcribe-smoke.mjs",
      "smoke-artifacts.mjs",
    ]) {
      await copyFile(new URL(file, import.meta.url), path.join(scripts, file));
    }
    const executable = (file, body) =>
      writeFile(file, "#!/bin/sh\n" + body + "\n", { mode: 0o755 });
    // A private PATH prevents the test itself from reaching any desktop tool.
    const log = path.join(root, "calls");
    for (const tool of [
      "osascript",
      "open",
      "swift",
      "screencapture",
      "bun",
      "say",
      "afconvert",
      "cargo",
    ]) {
      await executable(
        path.join(scripts, tool),
        `echo ${tool} >> "$CALLS"
      case "${tool}" in
        say|afconvert) exit 0 ;;
        cargo) echo 'test result: ok. 40 passed' ;;
        *) exit 99 ;;
      esac`,
      );
    }
    await executable(
      path.join(model, "python/bin/python3.11"),
      `
    test -z "$GROQ_API_KEY" && test "$HF_HUB_OFFLINE" = 1 || exit 98
    if test "$2" = "-B"; then printf 'data'
    else echo '{"ready":true}'; echo '{"text":"Release smoke test."}'; fi`,
    );
    await writeFile(path.join(model, "weights/model.safetensors"), "fixture");
    const run = (...args) =>
      spawnSync(
        process.execPath,
        [path.join(scripts, "release-transcribe-smoke.mjs"), ...args],
        {
          env: {
            PATH: scripts,
            HOME: root,
            CALLS: log,
            GROQ_API_KEY: "synthetic",
          },
          encoding: "utf8",
          timeout: 10000,
        },
      );
    const success = run();
    assert.equal(success.status, 0, success.stderr);
    assert.match(success.stdout, /Background smoke passed/);
    const mismatch = run("--tokens", "missing");
    assert.equal(mismatch.status, 1);
    assert.match(mismatch.stderr, /expected words/);
    assert.equal(run("--preflight-only").status, 0);
    await rm(path.join(model, "weights/model.safetensors"));
    const unavailable = run();
    assert.equal(unavailable.status, 1);
    assert.match(unavailable.stderr, /needs Cohere/);
    assert.deepEqual((await readFile(log, "utf8")).trim().split("\n"), [
      "say",
      "afconvert",
      "cargo",
      "say",
      "afconvert",
      "say",
      "afconvert",
    ]);
  },
);
