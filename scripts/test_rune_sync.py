"""Unit tests for scripts/rune_sync.py."""

from __future__ import annotations

import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import rune_sync  # noqa: E402

OLD_SHA = "959f2f0f07448ce17909e0764108e4d03262babb"
NEW_SHA = "27bcea61ac3f48b1849bfa29d8a92614f6358a14"

SAMPLE_CARGO = f"""
[workspace.dependencies]
rune = {{ git = "https://github.com/anomalyco/rune", rev = "{OLD_SHA}", default-features = false, features = ["headless"] }}
"""


class RuneSyncTests(unittest.TestCase):
    def test_reads_and_bumps_real_workspace_cargo_toml(self) -> None:
        cargo = pathlib.Path(__file__).resolve().parent.parent / "Cargo.toml"
        pinned = rune_sync.read_pinned_rev(cargo.read_text(encoding="utf-8"))
        self.assertRegex(pinned, r"^[0-9a-f]{40}$")

    def test_bump_rewrites_rune_pin(self) -> None:
        updated, prev = rune_sync.bump_cargo_toml(SAMPLE_CARGO, NEW_SHA)
        self.assertEqual(prev, OLD_SHA)
        self.assertEqual(rune_sync.read_pinned_rev(updated), NEW_SHA)
        self.assertNotIn(OLD_SHA, updated)

    def test_invalid_target_sha_raises(self) -> None:
        with self.assertRaises(ValueError):
            rune_sync.bump_cargo_toml(SAMPLE_CARGO, "not-a-sha")

    def test_missing_pin_raises(self) -> None:
        with self.assertRaises(ValueError):
            rune_sync.read_pinned_rev('[workspace.dependencies]\nserde = "1"\n')

    def test_binary_search_finds_exact_first_bad_commit(self) -> None:
        commits = [
            {"sha": f"{i:040x}", "author": "dev", "subject": f"commit {i}"}
            for i in range(1, 21)
        ]
        bad_index = 11

        def predicate(sha: str) -> tuple[bool, str]:
            idx = int(sha, 16) - 1
            if idx < bad_index:
                return True, ""
            return False, f"overflow at {idx}"

        culprit, steps, tail, exact = rune_sync.binary_search_first_bad(
            commits, predicate, max_steps=8
        )
        self.assertTrue(exact)
        self.assertIsNotNone(culprit)
        self.assertEqual(culprit["sha"], commits[bad_index]["sha"])
        self.assertLessEqual(steps, 6)
        self.assertIn("overflow at", tail)

    def test_render_issue_markdown_includes_marker_culprit_and_logs(self) -> None:
        title, body = rune_sync.render_issue_markdown(
            pinned=OLD_SHA,
            target=NEW_SHA,
            run_url="https://github.com/cyber-fishing/sakana/actions/runs/1",
            prepare_result="success",
            linux_result="failure",
            macos_result="success",
            bisect_data={
                "exact": True,
                "steps_tested": 4,
                "range_len": 12,
                "check_cmd": "cargo test --locked --workspace",
                "culprit": {
                    "sha": NEW_SHA,
                    "author": "bot",
                    "subject": "fix(layout): adjust flex shrink",
                },
                "failure_tail": "child escapes parent box",
            },
            failure_logs={"canary-linux": "layout audit failed"},
        )
        self.assertIn(NEW_SHA[:8], title)
        self.assertIn(f"<!-- rune-canary-sha:{NEW_SHA} -->", body)
        self.assertIn("fix(layout): adjust flex shrink", body)
        self.assertIn("layout audit failed", body)


if __name__ == "__main__":
    unittest.main()
