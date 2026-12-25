#!/usr/bin/env bash
# Builds everything a release ships into dist/. Runs on the build server, see
# DEVELOPING.md. Needs docker, bun, rustup's Mac targets, osxcross and
# TAURI_SIGNING_PRIVATE_KEY.
set -Eeuo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
: "${TAURI_SIGNING_PRIVATE_KEY:?needed to sign updates}"
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD="${TAURI_SIGNING_PRIVATE_KEY_PASSWORD:-}"
cache="${CACHE:-/build/ci-cache/itchiass}"

rm -rf dist
mkdir -p dist "$cache/home"
bun install --frozen-lockfile

for platform in linux windows; do
  docker build -q -t "itchiass-$platform" --target "$platform" packaging
  docker run --rm --user "$(id -u):$(id -g)" \
    -v "$PWD:$PWD" -w "$PWD" -v "$cache:/cache" \
    -e HOME=/cache/home -e RUSTUP_HOME=/cache/rustup \
    -e CARGO_HOME=/cache/cargo -e CARGO_TARGET_DIR="/cache/target-$platform" \
    -e APPIMAGE_EXTRACT_AND_RUN=1 -e TAURI_SIGNING_PRIVATE_KEY \
    -e TAURI_SIGNING_PRIVATE_KEY_PASSWORD \
    "itchiass-$platform" packaging/container.sh "$platform"
done

CARGO_TARGET_DIR="$cache/target-macos" packaging/macos.sh
packaging/latest-json.py > dist/latest.json
# The updater reads signatures from latest.json, so they aren't shipped.
rm dist/*.sig
ls -l dist
