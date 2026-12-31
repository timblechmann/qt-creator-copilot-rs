#!/usr/bin/env python3
"""Fill registry/timblechmann.copilotrs/extension.json from a release.

Usage:
  update_registry.py --plugin-json CopilotRs.json --archives DIR --tag v0.1.0
                     [--repo timblechmann/qt-creator-copilot-rs]

The archives are the five release files
CopilotRs-<qtc-version>-<Platform>-<arch>.7z produced by the GitHub workflow.
"""

import argparse
import hashlib
import json
from pathlib import Path

PLATFORMS = [
    ("Windows-x64", "Windows", "x86_64"),
    ("Windows-arm64", "Windows", "arm64"),
    ("Linux-x64", "Linux", "x86_64"),
    ("Linux-arm64", "Linux", "arm64"),
    ("macOS-universal", "macOS", "x86_64"),
]


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--plugin-json", required=True, help="generated CopilotRs.json")
    ap.add_argument("--archives", required=True, help="directory with the release .7z files")
    ap.add_argument("--tag", required=True, help="release tag, e.g. v0.1.0")
    ap.add_argument("--repo", default="timblechmann/qt-creator-copilot-rs")
    args = ap.parse_args()

    archives = Path(args.archives)
    metadata = json.loads(Path(args.plugin_json).read_text())
    version = metadata["Version"]
    if args.tag != f"v{version}":
        raise SystemExit(f"tag {args.tag} does not match plugin version {version}")

    # build_plugin.py zips the install tree; find the Qt Creator version in
    # the archive names.
    sample = sorted(archives.glob("CopilotRs-*.7z"))
    if not sample:
        raise SystemExit(f"no CopilotRs-*.7z archives in {archives}")
    qtc_version = sample[0].name.split("-")[1]

    sources = []
    for suffix, os_name, arch in PLATFORMS:
        name = f"CopilotRs-{qtc_version}-{suffix}.7z"
        path = archives / name
        if not path.is_file():
            raise SystemExit(f"missing archive {path}")
        sources.append({
            "url": f"https://github.com/{args.repo}/releases/download/{args.tag}/{name}",
            "sha256": sha256(path),
            "platform": {"name": os_name, "architecture": arch},
        })

    extension = {
        "$schema": "../../schema/extension.schema.json",
        "info": {
            "id": metadata["Id"],
            "vendor_id": metadata["VendorId"],
            "display_name": metadata["Name"],
            "display_vendor": metadata["Vendor"],
            "license": "open-source",
        },
        "latest": version,
        "versions": {
            version: {
                "sources": sources,
                "metadata": metadata,
            }
        },
    }

    out = Path(__file__).resolve().parent.parent / "registry" / "timblechmann.copilotrs" / "extension.json"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(extension, indent=4) + "\n")
    print(f"wrote {out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
