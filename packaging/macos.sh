#!/usr/bin/env bash
# Cross-compiles a universal (Apple Silicon and Intel) Mac app into dist/.
# Tauri can only bundle Mac apps on a Mac, so the bundle is put together here.
# OSXCROSS is osxcross's target folder, with rcodesign in its bin.
set -Eeuo pipefail

osxcross="${OSXCROSS:-/build/osxcross/target}"
eval "$("$osxcross/bin/osxcross-conf")"
export PATH="$osxcross/bin:$PATH"

config=src-tauri/tauri.conf.json
read -r version id < <(python3 -c '
import json, sys
c = json.load(open(sys.argv[1]))
print(c["version"], c["identifier"])' "$config")

binaries=()
for arch in aarch64 x86_64; do
  tool="$arch-apple-$OSXCROSS_TARGET"
  export "CC_${arch}_apple_darwin=$tool-clang"
  export "CXX_${arch}_apple_darwin=$tool-clang++"
  export "AR_${arch}_apple_darwin=$tool-ar"
  export "CARGO_TARGET_${arch^^}_APPLE_DARWIN_LINKER=$tool-clang"
  bun tauri build --no-bundle --target "$arch-apple-darwin"
  binaries+=("$CARGO_TARGET_DIR/$arch-apple-darwin/release/itchiassets")
done

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
contents="$stage/ItchiAssets.app/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources"
lipo -create -output "$contents/MacOS/itchiassets" "${binaries[@]}"
cp src-tauri/icons/icon.icns "$contents/Resources/"
cat > "$contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>ItchiAssets</string>
  <key>CFBundleDisplayName</key><string>ItchiAssets</string>
  <key>CFBundleIdentifier</key><string>$id</string>
  <key>CFBundleExecutable</key><string>itchiassets</string>
  <key>CFBundleIconFile</key><string>icon.icns</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
  <key>LSMinimumSystemVersion</key><string>10.13</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
EOF

# Apple Silicon only runs signed code, and an ad-hoc signature is enough.
rcodesign sign "$stage/ItchiAssets.app"
(cd "$stage" && zip -qry ItchiAssets_Mac.zip ItchiAssets.app)
mv "$stage/ItchiAssets_Mac.zip" dist/
# The updater only takes a tar.gz.
tar -C "$stage" -czf dist/ItchiAssets_Mac.app.tar.gz ItchiAssets.app
bun tauri signer sign dist/ItchiAssets_Mac.app.tar.gz
