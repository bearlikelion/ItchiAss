# Developing ItchiAss(ets)

Tauri 2 app with a Rust backend in `src-tauri/` and a SvelteKit frontend in `src/`.

## Running

1. `bun install`
2. `bun run tauri dev`

The itch.io OAuth app's redirect URI is `http://127.0.0.1/callback`, and any loopback port is accepted.
Set `ITCHIASS_CLIENT_ID` at build time to use a different OAuth app.

Run the backend tests with `cargo test` inside `src-tauri/`, and type check the frontend with `bun run check`.

## How downloads are stored

Downloads land in `<folder>/<creator>/<title>/`, or `<folder>/<title>/` with the creator setting off.
`.itchiass.json` in the download folder records which version of each file you have, which is what update checks compare against.
Its paths are relative to the download folder, and entries whose files are gone count as not downloaded.
Zip, tar.gz, 7z and rar archives are extracted into a folder named after the archive.

## How skipping works

`src-tauri/src/filter.rs` holds the rules for what belongs to Unity, Unreal or Godot, and both downloads and Clean up use them.
A file is skipped by its type, such as `.unitypackage` or `.uasset`.
An archive or folder is skipped by its name, but only when it names nothing else you keep, so `Pack_Unity` is skipped and `Pack_Unity_FBX` is not.
Items itch.io classifies as games are never filtered, and neither is anything inside a built app or a file ticked by hand under **Files**.
Clean up only looks at files recorded in `.itchiass.json`.

## Linux icon in dev

Wayland takes window icons from an installed desktop entry, so `bun run tauri dev` shows a generic icon until you install one:

```sh
install -Dm644 app-icon/icon.png ~/.local/share/icons/hicolor/1024x1024/apps/dev.mark.itchiass.png
install -Dm644 app-icon/dev.mark.itchiass.desktop ~/.local/share/applications/dev.mark.itchiass.desktop
```

## Building locally

`bun run appimage` builds a Linux AppImage and copies it to `ItchiAssets.AppImage` in the project folder.
If linuxdeploy fails on strip, run it as `NO_STRIP=true bun run appimage`.

## Releasing

1. Bump `version` in `src-tauri/tauri.conf.json`, `src-tauri/Cargo.toml` and `package.json`.
2. Write `patchnotes/v<version>.md`, which becomes the release text.
3. Commit both to `main`, tag that commit `v<version>` (for example `v0.2.0`) and push the tag.

`.github/workflows/release.yml` then builds everything on the build server and publishes a GitHub release.
It stops early if the tag isn't on `main`, doesn't match the version in `tauri.conf.json` or has no patch notes, and nothing is published unless every platform builds.
Running the workflow by hand from the Actions tab builds the same files without publishing them.

All of the building is in `packaging/release.sh`:

- Linux and Windows each build in their own container from `packaging/Dockerfile`, Windows with MinGW.
- Mac builds with osxcross into one app for both Apple Silicon and Intel.

Release files are named `ItchiAssets.exe`, `ItchiAssets_Mac.zip`, `ItchiAssets.AppImage` and `ItchiAssets.deb`, which keeps the README download links stable.
The in-app updater reads `latest.json` from the newest release of `bearlikelion/ItchiAss`.

One-time setup:

1. The updater signing key lives at `~/.tauri/itchiassets.key`, with its public half in `tauri.conf.json`. Keep a backup, since losing it means installed copies can never update again.
2. Add the repository secret `TAURI_SIGNING_PRIVATE_KEY` (the contents of that key file). The key has no password.
3. The build server needs a GitHub runner for this repository, which the `github_runner` Ansible role sets up.

macOS and Windows builds are unsigned, so both warn on first launch until signing certificates are added to the workflow.
