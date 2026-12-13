#!/usr/bin/env bash
# Release this repository from the machine in front of you, without CI.
#
#   ./create-release.sh --version 0.4.0+7 --asset macos=dist/thing-macos.zip
#   ./create-release.sh --bump patch --asset macos=dist/thing-macos.zip
#   ./create-release.sh --dry-run
#   ./create-release.sh --self-test
#
# What it writes
# --------------
#   releases/<version>/            one folder per release: the assets, their
#                                  .sha256 files, notes.md and updates.json
#   releases/updates.json          every release of this app, newest first
#
# That tree is the upload: the version folder becomes a bucket prefix and the
# root manifest is the index a client reads first. tool/updates_manifest.py
# owns the manifest shape and is shared by every Meliora repository, so the
# desktop and these apps cannot drift apart.
#
# Versions look like `1.2.3+9`: the marketing version is the folder, the build
# number stays in the manifest. `--bump` moves the marketing version and always
# increments the build number; `--version` takes exactly what it names.
#
# Exit codes: 0 done, 1 a build or manifest step failed, 2 usage error,
# 64 unknown flag.
set -euo pipefail

REPO_DIR="$(cd "$(dirname "$0")" && pwd)"
cd "$REPO_DIR"

PROG="create-release.sh"
APP_ID="meliora-whisper"
APP_NAME="Meliora Whisper"
VERSION_FILE="Cargo.toml"
BUILD_CMD="bash build.sh"
DIST_DIR="dist"
BASE_URL="${RELEASES_BASE_URL:-https://assets.meliora-wispr.unravler.eu.org}"
CHANNEL="${RELEASES_CHANNEL:-stable}"

die() { printf '%s: %s\n' "$PROG" "$1" >&2; exit "${2:-1}"; }

usage() {
  cat <<EOF
Usage: ./create-release.sh [options]

Writes releases/<version>/ with this release's assets and manifest, then
releases/updates.json with the history.

Options:
  --version <v>        The version to release, e.g. 1.2.3 or 1.2.3+9.
  --bump <kind>        patch (default when --version is absent), minor, major.
  --asset <p=path>     One file to publish, repeated: --asset macos=dist/x.zip
                       Without it, every file in $DIST_DIR/ is taken.
  --notes <file>       Release notes copied into the folder as notes.md.
  --channel <name>     stable (default), beta, nightly.
  --base-url <url>     Public host the files will be served from.
  --no-build           Skip the build step.
  --dry-run            Print the plan; build, copy and tag nothing.
  --tag                Create and push the git tag v<version>.
  --self-test          Check version maths and the manifest writer; no network.
  -h, --help           This help.
EOF
}

last_tag() { git tag --sort=-v:refname --list 'v*' 2>/dev/null | head -1 || true; }

manifest_version() {
  case "$VERSION_FILE" in
    Cargo.toml) awk -F'"' '/^version[[:space:]]*=/{print $2; exit}' Cargo.toml ;;
    package.json) sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' package.json | head -1 ;;
    *) return 0 ;;
  esac
}

bump_version() {
  local kind="$1" current="$2" marketing build major minor patch
  marketing="${current%%+*}"; build=""
  case "$current" in *+*) build="${current##*+}" ;; esac
  IFS=. read -r major minor patch <<<"$marketing"
  major="${major:-0}"; minor="${minor:-0}"; patch="${patch:-0}"
  case "$kind" in
    patch) patch=$((patch + 1)) ;;
    minor) minor=$((minor + 1)); patch=0 ;;
    major) major=$((major + 1)); minor=0; patch=0 ;;
    *) die "--bump must be patch, minor or major (got '$kind')." 64 ;;
  esac
  build="${build:-0}"
  printf '%s.%s.%s+%s' "$major" "$minor" "$patch" "$((build + 1))"
}

VERSION=""; BUMP=""; ASSETS=(); NOTES=""; NO_BUILD=0; DRY_RUN=0; MAKE_TAG=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    -h|--help) usage; exit 0 ;;
    --version) VERSION="${2-}"; shift 2 ;;
    --version=*) VERSION="${1#*=}"; shift ;;
    --bump) BUMP="${2-}"; shift 2 ;;
    --bump=*) BUMP="${1#*=}"; shift ;;
    --asset) ASSETS+=("${2-}"); shift 2 ;;
    --asset=*) ASSETS+=("${1#*=}"); shift ;;
    --notes) NOTES="${2-}"; shift 2 ;;
    --notes=*) NOTES="${1#*=}"; shift ;;
    --channel) CHANNEL="${2-}"; shift 2 ;;
    --base-url) BASE_URL="${2-}"; shift 2 ;;
    --no-build) NO_BUILD=1; shift ;;
    --dry-run) DRY_RUN=1; shift ;;
    --tag) MAKE_TAG=1; shift ;;
    --self-test)
      python3 tool/updates_manifest.py --self-test
      [ "$(bump_version patch 1.2.3+4)" = "1.2.4+5" ] || die "patch bump is wrong" 1
      [ "$(bump_version minor 1.2.3+4)" = "1.3.0+5" ] || die "minor bump is wrong" 1
      [ "$(bump_version major 1.2.3)" = "2.0.0+1" ] || die "major bump is wrong" 1
      printf '%s: self-test passed\n' "$PROG"
      exit 0
      ;;
    *) die "unknown option '$1' (try --help)." 64 ;;
  esac
done

# ---- version -------------------------------------------------------------

if [ -z "$VERSION" ]; then
  current="$(manifest_version)"
  if [ -z "$BUMP" ]; then
    if [ -n "$current" ]; then BUMP="patch"; else
      die "this repository has no version file; pass --version (e.g. --version 0.4.0+1)." 2
    fi
  fi
  [ -n "$current" ] || die "--bump needs a version file ($VERSION_FILE) to read; pass --version instead." 2
  VERSION="$(bump_version "$BUMP" "$current")"
fi

case "$VERSION" in
  *+*) ;;
  *) VERSION="$VERSION+1" ;;
esac
TAG="v$VERSION"
FOLDER="v${VERSION%%+*}"

# ---- assets --------------------------------------------------------------

if [ "$NO_BUILD" -eq 0 ] && [ -n "$BUILD_CMD" ]; then
  if [ "$DRY_RUN" -eq 1 ]; then
    printf '%s: would run: %s\n' "$PROG" "$BUILD_CMD"
  else
    bash -c "$BUILD_CMD"
  fi
fi

if [ "${#ASSETS[@]}" -eq 0 ] && [ -d "$DIST_DIR" ]; then
  while IFS= read -r file; do
    [ -n "$file" ] || continue
    case "$file" in *.sha256|*.json|*.md) continue ;; esac
    platform="$(basename "$file" | sed -E 's/.*-(macos|windows-x64|windows-arm64|linux-x64|linux-arm64)[-.].*/\1/')"
    ASSETS+=("${platform}=${file}")
  done <<<"$(find "$DIST_DIR" -maxdepth 1 -type f | sort)"
fi
[ "$DRY_RUN" -eq 1 ] || [ "${#ASSETS[@]}" -gt 0 ] || die "nothing to publish: pass --asset platform=path, or build into $DIST_DIR/." 2

printf '%s: releasing %s (%s) as %s\n' "$PROG" "$VERSION" "$APP_NAME" "$TAG"
if [ "$DRY_RUN" -eq 1 ]; then
  printf '%s: dry run — nothing copied, no tag, no manifest.\n' "$PROG"
  exit 0
fi
for asset in "${ASSETS[@]}"; do
  path="${asset#*=}"
  [ -f "$path" ] || die "asset $path does not exist." 2
  if command -v shasum >/dev/null 2>&1; then
    (cd "$(dirname "$path")" && shasum -a 256 "$(basename "$path")") > "$path.sha256"
  elif command -v sha256sum >/dev/null 2>&1; then
    (cd "$(dirname "$path")" && sha256sum "$(basename "$path")") > "$path.sha256"
  fi
  printf '  %s\n' "$asset"
done

# ---- the releases tree ---------------------------------------------------

args=(--releases-dir releases --app "$APP_ID" --app-name "$APP_NAME"
      --version "$VERSION" --tag "$TAG" --channel "$CHANNEL" --base-url "$(case "$BASE_URL" in *://*) printf %s "$BASE_URL" ;; *) printf https://%s "$BASE_URL" ;; esac)")
for asset in "${ASSETS[@]}"; do args+=(--asset "$asset"); done
# Notes are never left out: without --notes the release gets the commits since
# the previous tag and the SHA-256 of every file, the shape Meliora Desktop's
# releases carry.
if [ -z "$NOTES" ]; then
  mkdir -p "$DIST_DIR"
  NOTES="$DIST_DIR/release-notes-${VERSION%%+*}.md"
  {
    printf '## What changed in %s\n\n' "${VERSION%%+*}"
    PREV="$(git describe --tags --abbrev=0 --match 'v*' 2>/dev/null || true)"
    if [ -n "$PREV" ] && [ "$PREV" != "$TAG" ]; then RANGE="$PREV..HEAD"; else RANGE="-20"; fi
    git log --no-merges --pretty='- %h %s' $RANGE 2>/dev/null || true
    printf '\n## Build files\n\nBuilt locally on %s. Version `%s`.\n\n| File | SHA-256 |\n| --- | --- |\n' "$(uname -sm)" "$VERSION"
    for asset in "${ASSETS[@]}"; do
      path="${asset#*=}"
      printf '| `%s` | `%s` |\n' "$(basename "$path")" "$(cut -d' ' -f1 "$path.sha256" 2>/dev/null)"
    done
  } > "$NOTES"
fi
args+=(--notes-file "$NOTES")

python3 tool/updates_manifest.py "${args[@]}"

if [ "$MAKE_TAG" -eq 1 ]; then
  git rev-parse -q --verify "refs/tags/$TAG" >/dev/null 2>&1 && die "tag $TAG already exists." 2
  git tag -a "$TAG" -m "$APP_NAME $VERSION"
  git push origin "$TAG"
  printf '%s: tagged %s.\n' "$PROG" "$TAG"
fi

printf '\n%s: upload these to the releases bucket:\n' "$PROG"
printf '  releases/updates.json\n  releases/%s/  (assets, .sha256, notes.md, updates.json)\n' "$FOLDER"
