#!/bin/sh
# An iOS simulator device that runs aarch64-apple-ios-sim executables for
# the corpora, through targets/ios/simrun.sh:
#
#   scripts/test/ios-sim.sh up      create and boot it, print its UDID
#   scripts/test/ios-sim.sh down    shut it down and delete it
#
#   udid=$(scripts/test/ios-sim.sh up)
#   NABI_TEST_TARGET=aarch64-apple-ios-sim \
#     NABI_TEST_RUNNER="$PWD/targets/ios/simrun.sh $udid" \
#     cargo test -p nabic --test main -- integration::
#
# The device is named NABI_IOS_SIM_NAME (default nabi-corpus): an iPhone
# of the newest iOS runtime installed, or of NABI_IOS_SIM_RUNTIME (an
# identifier, com.apple.CoreSimulator.SimRuntime.iOS-26-0). `up` reuses
# a device of that name; `down` deletes only it. Needs Xcode with an iOS
# simulator runtime.
set -eu

name=${NABI_IOS_SIM_NAME:-nabi-corpus}

die() {
  echo "test/ios-sim.sh: $*" >&2
  exit 1
}

# The UDID of the device named $name, if one exists.
find_dev() {
  xcrun simctl list devices -j | python3 -c '
import json, sys
for rt, devs in json.load(sys.stdin)["devices"].items():
    for d in devs:
        if d["name"] == sys.argv[1]:
            print(d["udid"])
            sys.exit(0)
' "$name"
}

up() {
  xcrun --find simctl > /dev/null 2>&1 ||
    die "no simctl: install Xcode and its iOS simulator runtime (\`xcodebuild -downloadPlatform iOS\`)"
  udid=$(find_dev)
  if [ -z "$udid" ]; then
    # Runtime and device type: the newest iOS runtime (or the one asked
    # for) and its first iPhone.
    pick=$(xcrun simctl list runtimes -j available | python3 -c '
import json, sys
want = sys.argv[1]
rts = [r for r in json.load(sys.stdin)["runtimes"]
       if r.get("platform") == "iOS" and r.get("isAvailable")
       and (not want or r["identifier"] == want)]
if not rts:
    sys.exit(1)
rt = max(rts, key=lambda r: [int(x) for x in r["version"].split(".")])
phones = [t for t in rt.get("supportedDeviceTypes", []) if t.get("productFamily") == "iPhone"]
if not phones:
    sys.exit(1)
print(rt["identifier"], phones[0]["identifier"])
' "${NABI_IOS_SIM_RUNTIME:-}") || die "no iOS simulator runtime with an iPhone (\`xcrun simctl list runtimes\`)"
    rt=${pick% *}
    ty=${pick#* }
    udid=$(xcrun simctl create "$name" "$ty" "$rt")
  fi
  xcrun simctl boot "$udid" 2> /dev/null || :
  xcrun simctl bootstatus "$udid" -b > /dev/null
  echo "$udid"
}

down() {
  udid=$(find_dev)
  [ -n "$udid" ] || return 0
  xcrun simctl shutdown "$udid" 2> /dev/null || :
  xcrun simctl delete "$udid"
}

case ${1:-} in
  up) up ;;
  down) down ;;
  *)
    echo "usage: scripts/test/ios-sim.sh up|down" >&2
    exit 2
    ;;
esac
