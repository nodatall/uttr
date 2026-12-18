# Build Instructions

This guide covers how to set up the development environment and build Handy from source across different platforms.

## Prerequisites

### All Platforms

- [Rust](https://rustup.rs/) (latest stable)
- [Bun](https://bun.sh/) package manager
- [Tauri Prerequisites](https://tauri.app/start/prerequisites/)

### Platform-Specific Requirements

#### macOS

- Xcode Command Line Tools
- Install with: `xcode-select --install`

#### Windows

- Microsoft C++ Build Tools
- Visual Studio 2019/2022 with C++ development tools
- Or Visual Studio Build Tools 2019/2022

#### Linux

- Build essentials
- ALSA development libraries
- Install with:

  ```bash
  # Ubuntu/Debian
  sudo apt update
  sudo apt install build-essential libasound2-dev pkg-config libssl-dev libvulkan-dev vulkan-tools glslc libgtk-3-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libgtk-layer-shell0 libgtk-layer-shell-dev patchelf cmake

  # Fedora/RHEL
  sudo dnf groupinstall "Development Tools"
  sudo dnf install alsa-lib-devel pkgconf openssl-devel vulkan-devel \
    gtk3-devel webkit2gtk4.1-devel libappindicator-gtk3-devel librsvg2-devel \
    gtk-layer-shell gtk-layer-shell-devel \
    cmake

  # Arch Linux
  sudo pacman -S base-devel alsa-lib pkgconf openssl vulkan-devel \
    gtk3 webkit2gtk-4.1 libappindicator-gtk3 librsvg gtk-layer-shell \
    cmake
  ```

## Setup Instructions

### 1. Clone the Repository

```bash
git clone git@github.com:cjpais/Handy.git
cd Handy
```

### 2. Install Dependencies

```bash
bun install
```

### 3. Start Dev Server

```bash
bun tauri dev
```

### Local disk use

With Python 3 on macOS or Linux, the local Tauri dev and build scripts and
`bun run ci:local` check the default Rust debug cache before starting Cargo.
At 20 GiB they clear generated dependencies, incremental files, fingerprints
and build intermediates. The next compile takes longer. The check skips busy
Cargo builds and custom target paths. It leaves executables, bundles and
release builds in place. Direct Cargo commands do not run this check.

### Background transcription checks

Run `bun run test:e2e:release-transcribe` while Uttr is open. The default
check renders a phrase to a file, runs Uttr's installed Cohere Transcribe 2
worker offline, checks the words and exercises Rust tests for dictation,
overlay, history, tray and clipboard behavior. It needs Apple Silicon, a
local Cohere installation and cached Cargo dependencies. It leaves the
running app, microphone, keyboard, clipboard and desktop alone. Use
`bun run test:playwright` for rendered UI checks with synthetic data.

Local CI and `release:local` run both checks on macOS. Missing
models and failed checks never trigger desktop automation. For local CI
without Cohere, `--skip-transcribe` skips the speech check. The release
command requires the check to pass.

Real OS shortcuts, cross-app paste, window focus and permissions need a
dedicated test desktop or explicit consent for that session. Only there,
run `bun run test:e2e:release-transcribe -- --interactive` or use
`ci:local --full-native-transcribe`. This starts Uttr, opens TextEdit,
types through global shortcuts and captures the desktop. It can use a
configured cloud provider. Use `UTTR_RELEASE_SMOKE_MODEL_DIR` to select
local Parakeet. The `--no-screenshots` option still allows focus and input.

The interactive test removes its isolated home after each run.
It retains the latest three runs with screenshots or failures, including their
logs, under `agent-scratch/release-transcribe-smoke`. The next smoke run
removes abandoned profiles. Pass `--keep-artifacts` to retain a specific
scrubbed run outside rotation. This can include large model files.
