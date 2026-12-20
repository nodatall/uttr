"""Run with python3 -I scripts/test_clean_debug_cache.py."""

import fcntl
import os
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch

prune = runpy.run_path(str(Path(__file__).with_name("clean-debug-cache.py")))["prune"]


class CacheTest(unittest.TestCase):
    def setUp(self):
        env = patch.dict(os.environ, CARGO_TARGET_DIR="", CARGO_BUILD_BUILD_DIR="")
        env.start()
        self.addCleanup(env.stop)
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.debug = self.root / "src-tauri/target/debug"
        self.deps = self.debug / "deps"
        self.deps.mkdir(parents=True)
        (self.deps / "artifact").write_bytes(os.urandom(8192))
        (self.debug / ".cargo-lock").touch()
        (self.debug / "uttr").touch()
        self.tag = self.debug.parent / "CACHEDIR.TAG"
        self.tag.write_text("Signature: 8a477f597d28d172789f06886806bc55")

    def test_threshold_and_scope(self):
        prune(self.root)
        self.assertTrue(self.deps.is_dir())
        for name in (".fingerprint", "incremental", "build", "bundle", "../release"):
            (self.debug / name).mkdir()
        prune(self.root, limit_kib=1)
        self.assertEqual(sorted(os.listdir(self.debug)), [".cargo-lock", "bundle", "uttr"])
        self.assertTrue((self.debug.parent / "release").is_dir())

    def test_one_gb_incremental_cleanup_preserves_dependencies(self):
        incremental = self.debug / "incremental"
        incremental.mkdir()
        for kib in (976562, 976563):
            with patch("subprocess.check_output", return_value=f"{kib} incremental\n8 deps\n"):
                prune(self.root)
            self.assertEqual(incremental.exists(), kib == 976562)
            self.assertTrue((self.deps / "artifact").is_file())
            self.assertTrue((self.debug / "uttr").is_file())

    def test_skip_active_build(self):
        with (self.debug / ".cargo-lock").open("r+") as handle:
            fcntl.flock(handle, fcntl.LOCK_EX)
            prune(self.root, limit_kib=1)
            self.assertTrue(self.deps.is_dir())

    def test_skip_custom_unmarked_and_linked_targets(self):
        with patch.dict(os.environ, CARGO_TARGET_DIR="custom"):
            prune(self.root, limit_kib=1)
        self.assertTrue(self.deps.is_dir())
        (self.debug / "build").symlink_to(self.root)
        prune(self.root, limit_kib=1)
        self.assertTrue(self.deps.is_dir())
        (self.debug / "build").unlink()
        self.tag.unlink()
        prune(self.root, limit_kib=1)
        self.assertTrue(self.deps.is_dir())


if __name__ == "__main__":
    unittest.main()
