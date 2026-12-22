#!/usr/bin/env python3
"""Render a Homebrew Cask definition (`Casks/sakana.rb`) from release `SHA256SUMS.txt`.

Stdlib-only helper used both locally and by `.github/workflows/release.yml`
to keep `cyber-fishing/homebrew-tap` in sync with GitHub Releases at zero cost.

Usage:
    python3 -I scripts/render_homebrew_cask.py v0.10.1 release-assets/
"""

from __future__ import annotations

import pathlib
import re
import sys

TAG_RE = re.compile(r"^v(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}$")
SHA_LINE_RE = re.compile(r"^([0-9a-f]{64})  (\S+)$")


def read_checksum(path: pathlib.Path, expected_name: str) -> str:
    text = path.read_text(encoding="ascii").strip()
    for line in text.splitlines():
        m = SHA_LINE_RE.match(line.strip())
        if m and m.group(2) == expected_name:
            return m.group(1)
    raise ValueError(f"missing {expected_name!r} entry in {path}")


def render_cask(version: str, sha_arm64: str) -> str:
    return f'''cask "sakana" do
  version "{version}"
  sha256 "{sha_arm64}"

  url "https://github.com/cyber-fishing/sakana/releases/download/v#{{version}}/sakana-v#{{version}}-macos-arm64.dmg"
  name "sakana"
  desc "Lightweight native GPU launcher, clipboard manager, and bookmarks hub for macOS"
  homepage "https://github.com/cyber-fishing/sakana"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on arch: :arm64
  depends_on macos: :ventura

  app "sakana.app"

  postflight_steps do
    # sakana macOS builds currently use local ad-hoc signing (not Apple notarized).
    # Clear quarantine only after Homebrew verifies the pinned SHA-256 above.
    run "/usr/bin/xattr",
        args:         ["-dr", "com.apple.quarantine", "{{{{appdir}}}}/sakana.app"],
        must_succeed: false
  end

  uninstall quit: "com.cyber-fishing.sakana"

  zap trash: [
    "~/Library/Application Support/sakana",
    "~/Library/Caches/com.cyber-fishing.sakana",
    "~/Library/Preferences/com.cyber-fishing.sakana.plist",
  ]
end
'''


def main(argv: list[str]) -> int:
    if len(argv) != 3:
        print("usage: render_homebrew_cask.py <vX.Y.Z> <assets-dir>", file=sys.stderr)
        return 2
    tag = argv[1]
    if not TAG_RE.match(tag):
        print(f"invalid tag: {tag}", file=sys.stderr)
        return 2
    version = tag[1:]
    assets_dir = pathlib.Path(argv[2])
    dmg_name = f"sakana-v{version}-macos-arm64.dmg"
    sha_arm64 = read_checksum(assets_dir / "SHA256SUMS.txt", dmg_name)
    sys.stdout.write(render_cask(version, sha_arm64))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
