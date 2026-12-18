import {
  mkdir,
  readFile,
  readdir,
  realpath,
  rename,
  rm,
  writeFile,
} from "node:fs/promises";
import path from "node:path";

const marker = ".smoke-owner";
const runName = /^\d{4}-\d\d-\d\dT\d\d-\d\d-\d\d-\d{3}Z$/;
const retainedRuns = 3;

export async function createSmokeRun(root, keep) {
  await mkdir(root, { recursive: true });
  if ((await realpath(root)) !== root) {
    throw new Error("Smoke evidence directory must not be redirected.");
  }
  await pruneEvidence(root);
  const run = path.join(root, new Date().toISOString().replace(/[:.]/g, "-"));
  await mkdir(run, { mode: 0o700 });
  // Explicitly kept runs and unrelated folders never enter automatic rotation.
  if (!keep) await writeFile(path.join(run, marker), String(process.pid));
  return run;
}

export async function finishSmokeRun(run, { keep, saveEvidence }) {
  if (keep) return;
  if (!saveEvidence) {
    await rm(run, { recursive: true, force: true });
    return;
  }

  // Keep diagnostics alongside the screenshots, without the models and history.
  const log = path.join(
    run,
    "home",
    "Library",
    "Logs",
    "com.pais.uttr",
    "uttr.log",
  );
  await rename(log, path.join(run, "uttr.log")).catch((error) => {
    if (error.code !== "ENOENT") throw error;
  });
  await rm(path.join(run, "home"), { recursive: true, force: true });
  await writeFile(path.join(run, marker), "finished");
  await pruneEvidence(path.dirname(run));
}

async function pruneEvidence(root) {
  const finished = [];
  for (const entry of await readdir(root, { withFileTypes: true })) {
    if (!entry.isDirectory() || !runName.test(entry.name)) continue;
    const run = path.join(root, entry.name);
    const owner = await readFile(path.join(run, marker), "utf8").catch(
      () => "",
    );
    if (owner === "finished") {
      finished.push(run);
    } else if (/^[1-9]\d*$/.test(owner)) {
      // A hard-killed run may still have its temporary profile on disk.
      try {
        process.kill(Number(owner), 0);
      } catch (error) {
        if (error.code === "ESRCH") {
          await rm(run, { recursive: true, force: true });
        }
      }
    }
  }
  for (const run of finished.sort().reverse().slice(retainedRuns)) {
    await rm(run, { recursive: true, force: true });
  }
}
