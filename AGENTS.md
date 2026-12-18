## General Rules

- Make the smallest change that solves the request.
- Match the surrounding code style.
- Do not refactor or clean up unrelated code.
- Do not revert or overwrite user changes unless explicitly asked.
- Ask only when the answer would change the implementation.
- Prefer existing tests for changed code paths.
- If no test covers the path, run the exact function or code path you changed with realistic inputs.
- Regression fixes should add or update the smallest practical test/check that would have caught the regression.
- Put disposable agent-created probes, scripts, and one-off benchmarks in `/agent-scratch/` unless the repo already has a better temp convention.
- Treat `/agent-scratch/` as disposable and gitignored; promote useful checks into real tests, benchmarks, or docs.
- For UI, layout, styling, or product-surface changes, read `docs/DESIGN.md` before editing when present.
- For a mockup of an existing Uttr screen, inspect the rendered screen first and use it as the starting point. Reuse the app's shell, layout, and components, preferably through the existing preview harness with sample data. Match the screen's spacing, typography, and controls, then compare the mockup against the rendered app before sharing it. For a new screen, start with Uttr's existing shell and design system unless the user asks for a different direction.
- UI-level changes require UI-level verification. Reproduce the affected flow in headless Playwright with the app's test fixtures, inspect the rendered UI and capture browser-only screenshots or traces. Report what was verified and any gaps that require a native desktop.
- After a repeated user-reported UI regression, stop making assumption-based patches. First reproduce or instrument the real UI path, then patch, then verify the same path.
- For backend, integration, runtime, deployment, or agent/tooling changes, capture the current state before editing: relevant routes, config, env var presence, schema/migrations, services, provider state, and validation commands. Prefer structured output such as `--json`, health checks, metadata commands, or diagnostics when available, and do not expose secret values. After the first failed runtime or integration attempt, classify the failure layer before patching again.
- Do not claim success until the relevant check has run or you clearly state what could not be checked.
- Before boundary-affecting work, read `docs/ARCHITECTURE.md` when it exists.

## Verification

- Keep the user's Mac available during development, testing, review and release. Use background checks by default. Do not ask for idle time, take focus, click the tray, launch visible apps, send shortcuts, access the system clipboard, record the desktop or stop the user's running Uttr to test a change. Avoid Tauri auto-restarts in a live dev checkout. When explicitly asked to start a dev session for ongoing dictation, use `bun run tauri:dev -- --no-watch` unless live Rust reloads are requested.
- Reserve interactive desktop automation for an explicit user request for that test in the current task or a dedicated isolated test desktop. Installed permissions and past approvals do not count. If a background check fails or cannot cover native behavior, investigate safely and report the specific gap. Never fall back to foreground automation.
- Frontend changes: run `bun run build`; run `bun run lint` when JS/TS/React files change.
- Rendered UI changes: run `bun run test:playwright` headlessly and mention the screenshot or trace evidence.
- Rust/Tauri changes: run `cd src-tauri && cargo test`, preferably targeted to the changed module first.
- Native macOS behavior changes: run `bun run tauri:build:fast`.
- Transcription, paste, overlay, shortcut, or permissions changes: run `bun run test:e2e:release-transcribe` in its default background mode with generated speech. Pair with the relevant headless Playwright tests. Report OS hotkey delivery, cross-app paste and window focus as unverified unless tested separately on an authorized desktop.
- If the relevant check cannot run, state the exact blocker and do not claim the fix works.
