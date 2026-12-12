#!/bin/sh
# Photographs each pill state with headless Chrome and compares it with the
# committed image. `--update` re-snaps. Needs Google Chrome on this Mac.
set -eu
cd "$(dirname "$0")"
CHROME="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
mkdir -p goldens
status=0
for state in listening processing preparing waiting error; do
  out="goldens/pill-$state.png"
  tmp="$(mktemp -t pill).png"
  "$CHROME" --headless=new --disable-gpu --hide-scrollbars --force-device-scale-factor=2 \
    --window-size=460,150 --virtual-time-budget=2500 --allow-file-access-from-files \
    --screenshot="$tmp" "file://$PWD/harness.html?state=$state" >/dev/null 2>&1
  if [ "${1:-}" = "--update" ] || [ ! -f "$out" ]; then
    cp "$tmp" "$out"; echo "snapped $out"
  elif cmp -s "$tmp" "$out"; then
    echo "ok      $out"
  else
    echo "CHANGED $out (new picture at $tmp)"; status=1
  fi
done
exit $status
