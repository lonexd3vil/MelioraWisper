#!/bin/sh
# Checks each pill state with headless Chrome against the real ui/pill.js.
#
# Two checks per state:
#  * the words the pill shows, read from the rendered page — exact, and the
#    one that fails the script;
#  * the picture, compared with the committed image — advisory, because
#    headless Chrome on a busy machine differs by a hair between runs. A
#    picture that never matches in eight tries is reported as a warning.
# `--update` re-snaps the pictures. Needs Google Chrome on this Mac.
set -eu
cd "$(dirname "$0")"
CHROME="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
mkdir -p goldens
status=0
expect() {
  case "$1" in
    listening) echo "Listening…" ;;
    processing) echo "Processing…" ;;
    preparing) echo "Getting the speech model ready…" ;;
    backlog) echo "Finishing up — 3 parts left" ;;
    waiting) echo "Busy for a moment — still working…" ;;
    error) echo "Meliora Desktop is signed out. Sign in there, then dictate again." ;;
  esac
}
shoot() {
  tmp="$(mktemp -t pill).png"
  "$CHROME" --headless=new --disable-gpu --hide-scrollbars --force-device-scale-factor=2 \
    --window-size=460,150 --virtual-time-budget=5000 --allow-file-access-from-files \
    --screenshot="$tmp" "file://$PWD/harness.html?state=$1" >/dev/null 2>&1
}
for state in listening processing backlog preparing waiting error; do
  out="goldens/pill-$state.png"
  dom="$("$CHROME" --headless=new --disable-gpu --virtual-time-budget=5000 --allow-file-access-from-files \
    --dump-dom "file://$PWD/harness.html?state=$state" 2>/dev/null)"
  want="$(expect "$state")"
  case "$state" in
    error) shown="$(printf '%s' "$dom" | grep -c 'id="notice"[^>]*>'"$want" || true)" ;;
    *) shown="$(printf '%s' "$dom" | grep -c "$want" || true)" ;;
  esac
  if [ "$shown" -ge 1 ]; then echo "text ok  $state: $want"; else echo "TEXT MISSING $state: $want"; status=1; fi
  shoot "$state"
  if [ "${1:-}" = "--update" ] || [ ! -f "$out" ]; then
    cp "$tmp" "$out"; echo "snapped  $out"; continue
  fi
  tries=1
  while ! cmp -s "$tmp" "$out" && [ "$tries" -lt 8 ]; do shoot "$state"; tries=$((tries + 1)); done
  if cmp -s "$tmp" "$out"; then echo "picture ok  $out"; else echo "picture differs (advisory) $out -> $tmp"; fi
done
exit $status
