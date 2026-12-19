#!/usr/bin/env bash
# 下载固定版本的 Sparkle 二进制发行包；哈希锁定，避免供应链漂移。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DEST="${1:-${ROOT}/target/sparkle/2.11.0}"
VERSION="2.11.0"
SHA256="34940e60a4f8a0b1c3bcbb8a6ecc15a0708b55d0b667e9a3bfc732df354bb89e"
ARCHIVE="Sparkle-${VERSION}.tar.xz"
URL="https://github.com/sparkle-project/Sparkle/releases/download/${VERSION}/${ARCHIVE}"

mkdir -p "$DEST"
if [[ ! -f "${DEST}/${ARCHIVE}" ]]; then
  curl --fail --location --retry 3 --output "${DEST}/${ARCHIVE}.download" "$URL"
  mv "${DEST}/${ARCHIVE}.download" "${DEST}/${ARCHIVE}"
fi
printf '%s  %s\n' "$SHA256" "${DEST}/${ARCHIVE}" | shasum -a 256 -c -
if [[ ! -d "${DEST}/Sparkle.framework" ]]; then
  tar -xJf "${DEST}/${ARCHIVE}" -C "$DEST"
fi
test -d "${DEST}/Sparkle.framework/Headers"
test -x "${DEST}/bin/sign_update"
printf '%s\n' "$DEST"
