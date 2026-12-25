#!/usr/bin/env python3
"""Prints the latest.json that the in-app updater reads, for the files in dist/."""
import json
from datetime import datetime, timezone
from pathlib import Path

REPO = "https://github.com/bearlikelion/ItchiAss"
FILES = {
    "linux-x86_64": "ItchiAssets.AppImage",
    "linux-x86_64-deb": "ItchiAssets.deb",
    "windows-x86_64": "ItchiAssets.exe",
    "darwin-aarch64": "ItchiAssets_Mac.app.tar.gz",
    "darwin-x86_64": "ItchiAssets_Mac.app.tar.gz",
}

version = json.loads(Path("src-tauri/tauri.conf.json").read_text())["version"]
print(json.dumps({
    "version": version,
    "notes": Path(f"patchnotes/v{version}.md").read_text(),
    "pub_date": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    "platforms": {
        platform: {
            "url": f"{REPO}/releases/download/v{version}/{name}",
            "signature": Path(f"dist/{name}.sig").read_text(),
        }
        for platform, name in FILES.items()
    },
}, indent=2))
