#!/usr/bin/env bash
# Builds one platform into dist/. Usage: container.sh linux|windows
# Runs inside that stage of packaging/Dockerfile, started by release.sh.
set -Eeuo pipefail

export PATH="$CARGO_HOME/bin:$PATH"
if ! command -v rustup >/dev/null; then
  curl -sSf https://sh.rustup.rs \
    | sh -s -- -y --profile minimal --no-modify-path
fi
rustup update stable --no-self-update

build() {
  bun tauri build --config src-tauri/tauri.updater.conf.json "$@"
}

# Copies the built file $2 and its signature to dist/$1.
collect() {
  if (( $# != 2 )); then
    printf 'expected one file for %s, got %d\n' "$1" "$(( $# - 1 ))" >&2
    exit 1
  fi
  cp "$2" "dist/$1"
  cp "$2.sig" "dist/$1.sig"
}

case "$1" in
  linux)
    bun run check
    (cd src-tauri && cargo test)

    bundle="$CARGO_TARGET_DIR/release/bundle"
    rm -rf "$bundle"
    build --bundles appimage,deb
    collect ItchiAssets.AppImage "$bundle"/appimage/*.AppImage
    collect ItchiAssets.deb "$bundle"/deb/*.deb
    ;;
  windows)
    rustup target add x86_64-pc-windows-gnu
    (cd src-tauri && cargo fetch --locked)
    # unrar_sys leaves out its Windows-only parts unless it builds on Windows.
    isnt="$CARGO_TARGET_DIR/isnt"
    mkdir -p "$CARGO_TARGET_DIR"
    x86_64-w64-mingw32-g++ -O2 -DRARDLL -c -o "$isnt.o" \
      "$CARGO_HOME"/registry/src/*/unrar_sys-*/vendor/unrar/isnt.cpp
    x86_64-w64-mingw32-ar rcs "$isnt.a" "$isnt.o"
    flags="-Clink-arg=$isnt.a -Clink-arg=-lpowrprof"
    flags+=" -Clink-arg=-lmingw32 -Clink-arg=-lkernel32"
    export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS="$flags"

    bundle="$CARGO_TARGET_DIR/x86_64-pc-windows-gnu/release/bundle"
    rm -rf "$bundle"
    build --target x86_64-pc-windows-gnu --bundles nsis
    collect ItchiAssets.exe "$bundle"/nsis/*.exe
    ;;
esac
