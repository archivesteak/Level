#!/usr/bin/env bash
# Soak test (docs/PLAN.md §7): drives the demo app on a device or emulator for a while and watches it.
#
#   scripts/soak.sh <adb serial> [minutes, default 30]
#
# Every cycle flies Seattle → Portland and pans about; every fifth cycle the app goes to the background and back,
# where it loses its surface and the system asks for memory back. Each minute it logs the engine's memory (the demo shows it) and the app's PSS, and at the
# end it fails if the app died, Level reported a failure, or memory kept growing.
#
# Use an emulator or a test device, never a phone someone is using: it taps the screen.
set -euo pipefail
export MSYS_NO_PATHCONV=1

serial=${1:?usage: soak.sh <adb serial> [minutes]}
minutes=${2:-30}
app=com.monogon.level.demo
adb=(adb -s "$serial")

size=$("${adb[@]}" shell wm size | grep -oE '[0-9]+x[0-9]+' | tail -1)
w=${size%x*} h=${size#*x}
at() { echo $(($1 * w / 100)) $(($2 * h / 100)); }

# Taps the demo button labelled $1.
tap_button() {
  "${adb[@]}" shell uiautomator dump /sdcard/soak.xml >/dev/null 2>&1
  local bounds
  bounds=$("${adb[@]}" shell cat /sdcard/soak.xml | grep -oE "text=\"$1\"[^>]*bounds=\"\[[0-9]+,[0-9]+\]\[[0-9]+,[0-9]+\]\"" |
    grep -oE '\[[0-9]+,[0-9]+\]\[[0-9]+,[0-9]+\]' | head -1 |
    sed -E 's/\[([0-9]+),([0-9]+)\]\[([0-9]+),([0-9]+)\]/\1 \2 \3 \4/' || true)
  if [ -z "$bounds" ]; then echo "  (button $1 not found)"; return 0; fi
  set -- $bounds
  "${adb[@]}" shell input tap $((($1 + $3) / 2)) $((($2 + $4) / 2))
}

memory() {
  "${adb[@]}" shell uiautomator dump /sdcard/soak.xml >/dev/null 2>&1
  local engine pss
  engine=$("${adb[@]}" shell cat /sdcard/soak.xml | grep -oE 'tiles [0-9]+ MB · geometry [0-9]+ of [0-9]+ MB' | head -1 || true)
  pss=$("${adb[@]}" shell dumpsys meminfo $app | grep -E '^ +TOTAL PSS:|^ +TOTAL ' | head -1 | grep -oE '[0-9]+' | head -1 || true)
  echo "${engine:-?} · pss $((${pss:-0} / 1024)) MB"
}

"${adb[@]}" logcat -c
"${adb[@]}" shell am force-stop $app
"${adb[@]}" shell am start -W -n $app/.MainActivity >/dev/null
pid=$("${adb[@]}" shell pidof $app | tr -d '\r')
sleep 8
echo "soak: $minutes min on $serial, pid $pid"
start=$(date +%s)
end=$((start + minutes * 60))
next_log=$start
cycle=0
pss_log=()
while [ "$(date +%s)" -lt "$end" ]; do
  cycle=$((cycle + 1))
  tap_button Seattle; sleep 6
  tap_button Portland; sleep 6
  for move in "20 70 80 40" "80 40 20 70" "50 30 50 75" "50 75 50 30"; do
    set -- $move
    "${adb[@]}" shell input swipe $(at $1 $2) $(at $3 $4) 250
    sleep 1
  done
  # To the background and back: the app loses its surface and the system asks for memory (TRIM_MEMORY_UI_HIDDEN).
  # (`am send-trim-memory` won't send a level twice to one process.)
  if [ $((cycle % 5)) -eq 0 ]; then
    "${adb[@]}" shell input keyevent KEYCODE_HOME
    sleep 3
    "${adb[@]}" shell am start -n $app/.MainActivity >/dev/null
    sleep 4
  fi
  now=$(date +%s)
  if [ "$now" -ge "$next_log" ]; then
    line=$(memory)
    echo "$(( (now - start) / 60 )) min, cycle $cycle: $line"
    pss_log+=("$(echo "$line" | grep -oE 'pss [0-9]+' | grep -oE '[0-9]+' || echo 0)")
    next_log=$((now + 60))
  fi
  if [ "$("${adb[@]}" shell pidof $app | tr -d '\r' || true)" != "$pid" ]; then
    echo "FAIL: the app died (pid $pid gone) after $cycle cycles"
    "${adb[@]}" logcat -d | grep -E "FATAL|Level|panicked|backtrace" | tail -40
    exit 1
  fi
done

failures=$("${adb[@]}" logcat -d | grep -cE "Level can't render|Level failed|rendering panicked|panicked" || true)
first=${pss_log[1]:-${pss_log[0]}}
last=${pss_log[-1]}
echo "soak done: $cycle cycles, PSS ${first} MB (after a minute) -> ${last} MB, Level failures: $failures"
[ "$failures" -eq 0 ] || { echo "FAIL: Level reported failures"; exit 1; }
# Growth beyond a quarter over the run (after the first minute's warm-up) is a leak worth a look.
[ "$last" -le $((first + first / 4)) ] || { echo "FAIL: memory grew"; exit 1; }
echo "PASS"
