#!/usr/bin/env python3
"""Write a release into a `releases/` tree and keep its manifest honest.

What a release looks like on disk
--------------------------------
    releases/
      updates.json                     every app, every release, newest first
      v1.0.38/
        updates.json                   the same manifest for this release only
        melioradesktop-1.0.38-33-macos.zip
        melioradesktop-1.0.38-33-macos.zip.sha256
        notes.md

The per-version folder is what gets uploaded: a bucket prefix per release means
an upload that fails halfway can be retried without touching a published one,
and a reader can pull a single version without parsing the whole index.

Why both manifests
------------------
The root file answers "what is the newest build"; the version file answers "what
was in this one" and travels with the assets it describes. They are generated
from the same scan, so they cannot disagree.

Usage
-----
    python3 tool/updates_manifest.py \
        --app meliora-desktop --app-name "Meliora Desktop" \
        --version 1.0.38+33 --channel stable \
        --asset macos=build/release/melioradesktop-1.0.38-33-macos.zip \
        --asset windows-x64=build/release/melioradesktop-1.0.38-33-windows-x64.zip \
        --notes-file build/release/release-notes-1.0.38-33.md \
        --base-url https://assets.meliora-wispr.unravler.eu.org

    python3 tool/updates_manifest.py --self-test     # no files touched

The `url` of each file is the version folder under `--base-url`, because that is
where the upload puts it: `https://cdn/v1.0.38/<file>`. `path` is the same file
relative to the bucket root.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path

SCHEMA = "meliora-updates/v1"
INDEX_NAME = "updates.json"


# --------------------------------------------------------------------------
# Versions
# --------------------------------------------------------------------------


def folder_name(version: str) -> str:
    """`1.0.38+33` is the version; `v1.0.38` is the folder.

    A build number is not a release: a rebuild of the same marketing version
    lands in the same folder, which is what makes an interrupted upload
    resumable. The `+33` stays in the manifest, where a reader needs it.
    """
    marketing = version.split("+", 1)[0].strip()
    return f"v{marketing.lstrip('v')}"


def version_key(version: str) -> tuple:
    """Sort key that puts `1.0.9` below `1.0.10`, and build numbers in order."""
    marketing, _, build = version.partition("+")
    parts = []
    for piece in marketing.lstrip("v").split("."):
        try:
            parts.append(int(piece))
        except ValueError:
            parts.append(0)
    numbers = int(build) if build.isdigit() else 0
    return (*parts, numbers)


# --------------------------------------------------------------------------
# Files
# --------------------------------------------------------------------------


def sha256_of(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def sign_file(path: Path, app: str, version: str, platform: str, digest: str) -> str:
    """The publisher's signature over one release file, or "" when unsigned.

    The signature is made by `tool/release-sign` (Go; Python has no Ed25519 in
    its standard library), whose path is `MELIORA_RELEASE_SIGNER` and whose key
    is `MELIORA_RELEASE_SIGNING_KEY`. It binds app, version, platform and digest,
    and is kept beside the file as `<name>.sig` so a later scan of the tree
    carries it forward instead of dropping it. A release made without a signer is
    published unsigned and says so: installed apps that require a signature will
    refuse it.
    """
    signer = os.environ.get("MELIORA_RELEASE_SIGNER", "")
    sig_path = path.with_name(path.name + ".sig")
    if signer:
        result = subprocess.run(
            [signer, "sign", "-app", app, "-version", version, "-platform", platform, "-sha256", digest],
            capture_output=True,
            text=True,
        )
        if result.returncode != 0:
            raise SystemExit(f"updates_manifest.py: signing {path.name} failed: {result.stderr.strip()}")
        signature = result.stdout.strip()
        sig_path.write_text(signature + "\n")
        return signature
    if sig_path.is_file():
        return sig_path.read_text().strip()
    print(
        f"updates_manifest.py: WARNING {path.name} is UNSIGNED "
        "(set MELIORA_RELEASE_SIGNER and MELIORA_RELEASE_SIGNING_KEY); "
        "apps that require signed updates will refuse it",
        file=sys.stderr,
    )
    return ""


def file_entry(path: Path, platform: str, base_url: str, version: str, app: str = "") -> dict:
    entry = {
        "platform": platform,
        "name": path.name,
        "path": f"{folder_name(version)}/{path.name}",
        "size": path.stat().st_size,
        "sha256": sha256_of(path),
        "url": f"{base_url.rstrip('/')}/{folder_name(version)}/{path.name}",
    }
    signature = sign_file(path, app, version, platform, entry["sha256"]) if app else ""
    if signature:
        entry["signature"] = signature
    return entry


# --------------------------------------------------------------------------
# Manifest
# --------------------------------------------------------------------------


def scan_release(folder: Path, base_url: str) -> dict | None:
    """Read one version folder back as a release entry.

    A folder written by this tool carries its own `updates.json`; the scan uses
    it so notes and publish times survive, and falls back to the files on disk
    for a folder built by hand.
    """
    assets = sorted(
        path
        for path in folder.iterdir()
        if path.is_file() and path.suffix not in {".json", ".md", ".sha256", ".sig"}
    )
    if not assets:
        return None

    manifest_path = folder / INDEX_NAME
    recorded: dict = {}
    if manifest_path.is_file():
        try:
            manifest = json.loads(manifest_path.read_text())
            apps = manifest.get("apps", {})
            for app in apps.values():
                for release in app.get("releases", []):
                    recorded = release
        except (json.JSONDecodeError, OSError):
            recorded = {}

    files = []
    for asset in assets:
        platform = recorded.get("_platforms", {}).get(asset.name)
        if not platform:
            # `melioradesktop-1.0.38-33-windows-x64.zip` → `windows-x64`. The
            # fallback only shapes a name; the manifest records the truth.
            stem = asset.name.rsplit(".", 1)[0]
            platform = stem.split("-", 4)[-1] if "-" in stem else "unknown"
        entry_file = {
            "platform": platform,
            "name": asset.name,
            "path": f"{folder.name}/{asset.name}",
            "size": asset.stat().st_size,
            "sha256": sha256_of(asset),
            "url": f"{base_url.rstrip('/')}/{folder.name}/{asset.name}",
        }
        sig_file = asset.with_name(asset.name + ".sig")
        if sig_file.is_file():
            entry_file["signature"] = sig_file.read_text().strip()
        files.append(entry_file)

    version = recorded.get("version") or folder.name.lstrip("v")
    published = recorded.get("published_at") or datetime.fromtimestamp(
        max(asset.stat().st_mtime for asset in assets), tz=timezone.utc
    ).strftime("%Y-%m-%dT%H:%M:%SZ")

    entry = {
        "version": version,
        "tag": recorded.get("tag") or f"v{version}",
        "published_at": published,
        "files": files,
    }
    if recorded.get("release_url"):
        entry["release_url"] = recorded["release_url"]
    if recorded.get("notes"):
        entry["notes"] = recorded["notes"]
    return entry


def build_manifest(
    releases_dir: Path,
    app: str,
    app_name: str,
    channel: str,
    base_url: str,
) -> dict:
    releases = []
    for folder in sorted(releases_dir.iterdir()):
        if not folder.is_dir():
            continue
        entry = scan_release(folder, base_url)
        if entry is not None:
            releases.append(entry)
    releases.sort(key=lambda item: version_key(item["version"]), reverse=True)

    app_entry = {
        "name": app_name,
        "channel": channel,
        "releases": releases,
        "latest": releases[0]["version"] if releases else "",
    }
    return {
        "schema": SCHEMA,
        "apps": {app: app_entry},
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    }


def write_json(path: Path, payload: dict) -> None:
    path.write_text(json.dumps(payload, indent=2, ensure_ascii=False) + "\n")


# --------------------------------------------------------------------------
# Main
# --------------------------------------------------------------------------


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Write a release folder and its manifests.")
    parser.add_argument("--releases-dir", default="releases")
    parser.add_argument("--app", required=False)
    parser.add_argument("--app-name", required=False)
    parser.add_argument("--version", required=False)
    parser.add_argument("--tag", default="")
    parser.add_argument("--channel", default="stable")
    parser.add_argument("--base-url", default="")
    parser.add_argument("--asset", action="append", default=[], metavar="PLATFORM=PATH")
    parser.add_argument("--notes-file", default="")
    parser.add_argument("--release-url", default="")
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args(argv)

    if args.self_test:
        return self_test()

    if not (args.app and args.app_name and args.version):
        parser.error("--app, --app-name and --version are required")

    releases_dir = Path(args.releases_dir)
    releases_dir.mkdir(parents=True, exist_ok=True)
    target = releases_dir / folder_name(args.version)
    target.mkdir(parents=True, exist_ok=True)

    platforms: dict[str, str] = {}
    for spec in args.asset:
        platform, _, raw = spec.partition("=")
        if not (platform and raw):
            parser.error(f"--asset expects platform=path, got {spec!r}")
        source = Path(raw)
        if not source.is_file():
            print(f"updates_manifest.py: {raw} does not exist", file=sys.stderr)
            return 1
        shutil.copy2(source, target / source.name)
        # The checksum travels with the file it describes: the release folder is
        # what gets uploaded, so a sidecar left in the build directory is lost.
        sidecar = source.with_name(source.name + ".sha256")
        if sidecar.is_file():
            shutil.copy2(sidecar, target / sidecar.name)
        platforms[source.name] = platform.strip()

    if args.notes_file:
        notes = Path(args.notes_file)
        if not notes.is_file():
            print(f"updates_manifest.py: {args.notes_file} does not exist", file=sys.stderr)
            return 1
        shutil.copy2(notes, target / "notes.md")

    # The version folder's own manifest, written before the root one so a scan
    # of the tree sees this release's notes and platforms rather than guesses.
    entry = {
        "version": args.version,
        "tag": args.tag or f"v{args.version}",
        "published_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "files": [
            file_entry(target / name, platform, args.base_url, args.version, args.app)
            for name, platform in platforms.items()
        ],
        "_platforms": platforms,
    }
    if args.release_url:
        entry["release_url"] = args.release_url
    if args.notes_file:
        entry["notes"] = (target / "notes.md").read_text()

    write_json(
        target / INDEX_NAME,
        {
            "schema": SCHEMA,
            "apps": {
                args.app: {
                    "name": args.app_name,
                    "channel": args.channel,
                    "releases": [{k: v for k, v in entry.items() if k != "_platforms"}],
                    "latest": args.version,
                }
            },
            "generated_at": entry["published_at"],
        },
    )

    manifest = build_manifest(releases_dir, args.app, args.app_name, args.channel, args.base_url)
    write_json(releases_dir / INDEX_NAME, manifest)

    print(f"updates_manifest.py: wrote {target}/ and {releases_dir / INDEX_NAME}")
    for item in manifest["apps"][args.app]["releases"]:
        marker = "*" if item["version"] == args.version else " "
        print(f"  {marker} {item['version']}  {len(item['files'])} file(s)")
    return 0


# --------------------------------------------------------------------------
# Self test
# --------------------------------------------------------------------------


def self_test() -> int:
    failures = 0

    def check(name: str, expected, actual) -> None:
        nonlocal failures
        if expected == actual:
            print(f"ok   {name}")
        else:
            print(f"FAIL {name}\n     expected: {expected}\n     actual:   {actual}")
            failures += 1

    check("the folder drops the build number", "v1.0.38", folder_name("1.0.38+33"))
    check("a v-prefixed version does not double it", "v2.1.0", folder_name("v2.1.0"))
    check("1.0.10 sorts above 1.0.9", True, version_key("1.0.10") > version_key("1.0.9"))

    with tempfile.TemporaryDirectory() as raw:
        root = Path(raw)
        asset = root / "meliora-brain-0.4.0-macos.zip"
        asset.write_bytes(b"payload")
        notes = root / "notes.md"
        notes.write_text("## Notes\n\nSomething changed.\n")
        releases = root / "releases"

        argv = [
            "--releases-dir", str(releases),
            "--app", "meliora-brain", "--app-name", "Meliora Brain",
            "--version", "0.4.0+7", "--tag", "v0.4.0+7",
            "--asset", f"macos={asset}", "--notes-file", str(notes),
            "--base-url", "https://cdn.example.org",
        ]
        code = main(argv)
        check("writing a release succeeds", 0, code)

        index = json.loads((releases / INDEX_NAME).read_text())
        app = index["apps"]["meliora-brain"]
        check("schema is the shared one", SCHEMA, index["schema"])
        check("latest names this release", "0.4.0+7", app["latest"])
        check("the version folder exists", True, (releases / "v0.4.0").is_dir())

        files = app["releases"][0]["files"]
        check("one file recorded", 1, len(files))
        check("url points into the version folder", True, files[0]["url"].endswith("/v0.4.0/meliora-brain-0.4.0-macos.zip"))
        check("path is relative to the bucket", "v0.4.0/meliora-brain-0.4.0-macos.zip", files[0]["path"])
        check("digest is the file's own", sha256_of(asset), files[0]["sha256"])
        check("notes travel with the release", True, "Something changed" in app["releases"][0]["notes"])

        # A second release in the same tree must sit above the first and keep
        # the first one's entry: the index is the history, not the last write.
        asset2 = root / "meliora-brain-0.5.0-macos.zip"
        asset2.write_bytes(b"payload2")
        main([
            "--releases-dir", str(releases),
            "--app", "meliora-brain", "--app-name", "Meliora Brain",
            "--version", "0.5.0+1", "--asset", f"macos={asset2}",
            "--base-url", "https://cdn.example.org",
        ])
        index2 = json.loads((releases / INDEX_NAME).read_text())
        versions = [item["version"] for item in index2["apps"]["meliora-brain"]["releases"]]
        check("history keeps both releases, newest first", ["0.5.0+1", "0.4.0+7"], versions)

    if failures:
        print(f"updates_manifest.py: {failures} self-test(s) failed", file=sys.stderr)
        return 1
    print("updates_manifest.py: self-test passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
