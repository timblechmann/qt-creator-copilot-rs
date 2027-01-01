#!/usr/bin/env python3
"""Add a release to the entry of the plugin in the extension registry.

Usage:
  update_registry.py --registry DIR --plugin-json CopilotRs.json
                     --archives DIR --tag v0.2.0
                     [--repo timblechmann/qt-creator-copilot-rs]

The registry is a checkout of qt-creator/extension-registry. The archives are
the five release files CopilotRs-<qtc-version>-<Platform>-<arch>.7z produced by
the GitHub workflow, and the json is the workflow's CopilotRs-<qtc-version>.json
artifact. Without --archives only the metadata is written.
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
    ("macOS-universal", "macOS", "arm64"),
]


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--registry", required=True, type=Path,
                    help="checkout of the extension registry")
    ap.add_argument("--plugin-json", required=True, help="generated CopilotRs.json")
    ap.add_argument("--archives", help="directory with the release .7z files")
    ap.add_argument("--tag", help="release tag, e.g. v0.2.0")
    ap.add_argument("--repo", default="timblechmann/qt-creator-copilot-rs")
    args = ap.parse_args()
    if bool(args.archives) != bool(args.tag):
        ap.error("--archives and --tag are used together")
    if not (args.registry / "registry").is_dir():
        raise SystemExit(f"{args.registry} is not a checkout of the registry")

    # The registry rejects keys which its schema does not know, like DisplayName.
    schema = args.registry / "schema" / "plugin-meta-data.schema.ref.json"
    known = json.loads(schema.read_text())["properties"]
    metadata = json.loads(Path(args.plugin_json).read_text())
    metadata = {key: value for key, value in metadata.items() if key in known}
    # Qt Creator takes the lines of a license as a list, the registry does not.
    if isinstance(metadata["License"], list):
        metadata["License"] = "\n".join(metadata["License"])
    version = metadata["Version"]
    sources = release_sources(args, version) if args.archives else []

    plugin = f"{metadata['VendorId']}.{metadata['Id']}"
    out = args.registry / "registry" / plugin / "extension.json"
    # Keep the versions which were published before.
    versions = json.loads(out.read_text())["versions"] if out.exists() else {}
    versions[version] = {"sources": sources, "metadata": metadata}

    extension = {
        "$schema": "../../schema/extension.schema.json",
        "info": {
            "id": metadata["Id"],
            "vendor_id": metadata["VendorId"],
            "display_name": metadata["Name"],
            "display_vendor": metadata["Vendor"],
            "license": "open-source",
        },
        "latest": max(versions, key=lambda v: [int(n) for n in v.split(".")]),
        "versions": versions,
    }

    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(extension, indent=4) + "\n")
    print(f"wrote {out}")
    return 0


def release_sources(args: argparse.Namespace, version: str) -> list:
    if args.tag != f"v{version}":
        raise SystemExit(f"tag {args.tag} does not match plugin version {version}")

    archives = Path(args.archives)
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
    return sources


if __name__ == "__main__":
    raise SystemExit(main())
