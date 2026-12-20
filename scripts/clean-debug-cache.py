"""Bound Uttr's local Cargo cache before a build, leaving runnable output intact."""

import fcntl
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys


def prune(root, limit_kib=20 * 1024 * 1024):
    if os.getenv("CARGO_TARGET_DIR") or os.getenv("CARGO_BUILD_BUILD_DIR"):
        return
    target = root / "src-tauri" / "target"
    debug = target / "debug"
    lock = debug / ".cargo-lock"
    tag = target / "CACHEDIR.TAG"
    if (
        not lock.is_file()
        or debug.resolve() != debug
        or debug.is_mount()
        or tag.is_symlink()
    ):
        return
    if not tag.is_file() or not tag.read_bytes().startswith(
        b"Signature: 8a477f597d28d172789f06886806bc55"
    ):
        return

    # Cooperate with Cargo, including a concurrent cargo test outside our wrapper.
    # Keep the lock inode and top-level binaries, resources and bundles in place.
    with os.fdopen(os.open(lock, os.O_RDWR | os.O_NOFOLLOW), "r+b") as handle:
        info = os.fstat(handle.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            return
        try:
            fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return

        caches = [debug / name for name in (".fingerprint", "incremental", "deps", "build")]
        if any(p.is_symlink() or p.is_mount() for p in caches):
            return
        paths = [p for p in caches if p.is_dir()]
        if not paths:
            return
        sizes = subprocess.check_output(["du", "-sk", *paths], text=True)
        sizes_kib = dict(zip(paths, (int(line.split()[0]) for line in sizes.splitlines())))
        total_kib = sum(sizes_kib.values())
        incremental = debug / "incremental"
        incremental_bytes = sizes_kib.get(incremental, 0) * 1024
        if total_kib >= limit_kib:
            print(f"Uttr: clearing {total_kib / 1024**2:.1f} GiB of debug cache before rebuilding.")
        elif incremental_bytes >= 1_000_000_000:
            print(f"Uttr: clearing {incremental_bytes / 1e9:.2f} GB of incremental cache.")
            paths = [incremental]
        else:
            return
        for folder in paths:
            shutil.rmtree(folder)


if __name__ == "__main__":
    try:
        prune(Path(__file__).resolve().parents[1])
    except (OSError, subprocess.CalledProcessError) as error:
        print(f"Uttr debug cache cleanup skipped: {error}", file=sys.stderr)
