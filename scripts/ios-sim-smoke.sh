#!/usr/bin/env bash
# Boots an iPhone simulator, runs the demo app, and checks it's alive, the GPU came up and the map drew its tiles.
# Writes ios-demo.png (screenshot) and ios-demo.log (the engine's log) in the current folder. macOS only.
#   scripts/ios-sim-smoke.sh path/to/LevelDemo.app [seconds]
set -euo pipefail
APP="$1"
WAIT="${2:-25}"
BUNDLE=com.monogon.level.demo

# The newest iOS runtime's first iPhone.
UDID=$(xcrun simctl list devices available -j | python3 -c '
import json, sys
devices = json.load(sys.stdin)["devices"]
for runtime in sorted((r for r in devices if "iOS" in r), reverse=True):
    for device in devices[runtime]:
        if device["name"].startswith("iPhone"):
            print(device["udid"]); sys.exit(0)
sys.exit("no iPhone simulator")')
echo "Simulator $UDID"
xcrun simctl boot "$UDID" 2>/dev/null || true
xcrun simctl bootstatus "$UDID" -b
xcrun simctl install "$UDID" "$APP"
xcrun simctl launch "$UDID" "$BUNDLE"
sleep "$WAIT"
xcrun simctl io "$UDID" screenshot ios-demo.png
xcrun simctl spawn "$UDID" log show --last 5m --style compact --info --debug \
  --predicate 'subsystem == "com.monogon.level"' > ios-demo.log || true
cat ios-demo.log

status=0
# Not `launchctl list | grep -q`: grep stops at the first match, launchctl dies of SIGPIPE, and pipefail turns a
# running app into a failure.
services=$(xcrun simctl spawn "$UDID" launchctl list)
if ! grep -q "$BUNDLE" <<<"$services"; then
  echo "::error::the demo app is not running (crashed?)"; status=1
fi
if ! grep -q "GPU ready" ios-demo.log; then
  echo "::error::the engine never reported GPU ready"; status=1
fi
# Every tile in view loaded, was built and drawn: the whole pipeline works on iOS.
if ! grep -q "First complete frame" ios-demo.log; then
  echo "::error::the map never finished drawing its tiles"; status=1
fi
exit $status
