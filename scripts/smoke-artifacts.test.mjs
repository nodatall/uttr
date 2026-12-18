import assert from "node:assert/strict";
import {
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
