#!/usr/bin/env bash
# Runs the demo with -probe in the booted simulator (an engine dot and a view marker's ring at one point while the
# map pans by itself), records the screen, and measures that the view marker moves exactly with the map in every
# frame (scripts/marker-sync.py). Run after ios-sim-smoke.sh, which installs the app. Writes ios-sync.mp4. macOS only.
#   scripts/ios-sim-sync.sh
set -euo pipefail
BUNDLE=com.monogon.level.demo

UDID=$(xcrun simctl list devices booted -j | python3 -c '
import json, sys
devices = json.load(sys.stdin)["devices"]
print(next(d["udid"] for runtime in devices.values() for d in runtime))')
xcrun simctl terminate "$UDID" "$BUNDLE" 2>/dev/null || true
xcrun simctl launch "$UDID" "$BUNDLE" -probe
# The probe starts panning after 3 s.
sleep 4
xcrun simctl io "$UDID" recordVideo --codec=h264 --force ios-sync.mp4 &
recorder=$!
sleep 12
kill -INT "$recorder"
wait "$recorder" || true

# Its own environment: the runner's Python is externally managed.
python3 -m venv .sync-venv
.sync-venv/bin/pip install --quiet --disable-pip-version-check numpy opencv-python-headless
.sync-venv/bin/python "$(dirname "$0")/marker-sync.py" ios-sync.mp4
