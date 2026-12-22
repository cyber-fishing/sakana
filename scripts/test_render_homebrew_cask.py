"""Unit tests for scripts/render_homebrew_cask.py."""

from __future__ import annotations

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import render_homebrew_cask  # noqa: E402


class RenderHomebrewCaskTests(unittest.TestCase):
    def test_renders_valid_arm64_cask_from_sha256sums(self) -> None:
        sha_dmg = "a" * 64
        sha_zip = "b" * 64
        with tempfile.TemporaryDirectory() as tmp:
            sums = pathlib.Path(tmp) / "SHA256SUMS.txt"
            sums.write_text(
                f"{sha_dmg}  sakana-v0.10.1-macos-arm64.dmg\n"
                f"{sha_zip}  sakana-v0.10.1-macos-arm64.app.zip\n",
                encoding="ascii",
            )
            sha = render_homebrew_cask.read_checksum(
                sums, "sakana-v0.10.1-macos-arm64.dmg"
            )
            rb = render_homebrew_cask.render_cask("0.10.1", sha)
            self.assertIn('cask "sakana" do', rb)
            self.assertIn('version "0.10.1"', rb)
            self.assertIn(sha_dmg, rb)
            self.assertIn("strategy :github_latest", rb)
            self.assertIn("depends_on arch: :arm64", rb)
            self.assertIn("depends_on macos: :ventura", rb)
            self.assertIn('app "sakana.app"', rb)
            self.assertIn("postflight_steps do", rb)
            self.assertIn('run "/usr/bin/xattr"', rb)
            self.assertIn('"{{appdir}}/sakana.app"', rb)
            self.assertIn("must_succeed: false", rb)
            self.assertIn('uninstall quit: "com.cyber-fishing.sakana"', rb)
            self.assertIn("~/Library/Preferences/com.cyber-fishing.sakana.plist", rb)
            # Ensure none of the deprecated Homebrew 7.x stanzas or auto_updates skip creep in.
            self.assertNotIn("verified:", rb)
            self.assertNotIn('">= :ventura"', rb)
            self.assertNotIn("postflight do", rb)
            self.assertNotIn("system_command", rb)
            self.assertNotIn("auto_updates true", rb)

    def test_rejects_missing_dmg_entry(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            sums = pathlib.Path(tmp) / "SHA256SUMS.txt"
            sums.write_text(
                f"{'a' * 64}  sakana-v0.10.1-macos-arm64.app.zip\n", encoding="ascii"
            )
            with self.assertRaises(ValueError):
                render_homebrew_cask.read_checksum(
                    sums, "sakana-v0.10.1-macos-arm64.dmg"
                )


if __name__ == "__main__":
    unittest.main()
