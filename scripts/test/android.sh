#!/bin/sh
# A headless Android emulator (KVM) that runs x86_64-linux-android
# executables for the corpora, through targets/android/adb.sh:
#
#   scripts/test/android.sh up      install what it needs, boot it
#   scripts/test/android.sh down    stop it
#
#   scripts/test/android.sh up
#   NABI_TEST_TARGET=x86_64-linux-android \
#     NABI_TEST_RUNNER="$PWD/targets/android/adb.sh emulator-5560" \
#     cargo test -p nabic --test main -- integration::
#
# The SDK is ANDROID_HOME (cmdline-tools/latest in it; sdkmanager installs
# platform-tools, the emulator and the system image when missing). The
# image is the default (AOSP, no Google APIs) one of API NABI_ANDROID_API
# (default 29, the lowest nabi supports) for the host's arch. The AVD and
# the emulator's log live in NABI_ANDROID_DIR (default
# <cache>/android-emu); its console port is NABI_ANDROID_PORT (default
# 5560, adb serial emulator-<port>). Needs /dev/kvm on Linux.
set -eu

cache=${NABI_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/nabi}
dir=${NABI_ANDROID_DIR:-$cache/android-emu}
port=${NABI_ANDROID_PORT:-5560}
api=${NABI_ANDROID_API:-29}
sdk=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}
serial=emulator-$port
adb=$sdk/platform-tools/adb

die() {
  echo "test/android.sh: $*" >&2
  exit 1
}

booted() {
  [ "$("$adb" -s "$serial" shell getprop sys.boot_completed 2> /dev/null | tr -d '\r')" = 1 ]
}

up() {
  [ -n "$sdk" ] || die "set ANDROID_HOME to the Android SDK"
  if [ -x "$adb" ] && booted; then
    return 0
  fi
  mkdir -p "$dir/nabi.avd"
  case $(uname -m) in
    x86_64 | amd64) abi=x86_64 ;;
    arm64 | aarch64) abi=arm64-v8a ;;
    *) die "no emulator image for $(uname -m)" ;;
  esac
  img="system-images;android-$api;default;$abi"
  if [ ! -d "$sdk/system-images/android-$api/default/$abi" ] || [ ! -x "$sdk/emulator/emulator" ] ||
    [ ! -x "$adb" ]; then
    sm=$sdk/cmdline-tools/latest/bin/sdkmanager
    [ -x "$sm" ] || die "no sdkmanager in $sdk/cmdline-tools/latest"
    yes | "$sm" --licenses > /dev/null 2>&1 || :
    "$sm" --install platform-tools emulator "$img" > "$dir/sdkmanager.log" 2>&1 ||
      die "sdkmanager failed: $(tail -5 "$dir/sdkmanager.log")"
  fi
  # The AVD by hand: avdmanager wants a JDK, the emulator only this.
  cat > "$dir/nabi.ini" << EOF
avd.ini.encoding=UTF-8
path=$dir/nabi.avd
target=android-$api
EOF
  cat > "$dir/nabi.avd/config.ini" << EOF
abi.type=$abi
hw.cpu.arch=$(echo "$abi" | sed 's/-v8a//')
hw.cpu.ncore=${NABI_ANDROID_CORES:-2}
hw.ramSize=${NABI_ANDROID_RAM:-3072}
disk.dataPartition.size=4G
image.sysdir.1=system-images/android-$api/default/$abi/
hw.gpu.enabled=no
hw.audioInput=no
hw.audioOutput=no
EOF
  "$adb" start-server > /dev/null 2>&1
  ANDROID_AVD_HOME=$dir ANDROID_SDK_ROOT=$sdk nohup "$sdk/emulator/emulator" -avd nabi \
    -no-window -no-audio -no-boot-anim -gpu swiftshader_indirect -no-snapshot -no-metrics \
    -port "$port" > "$dir/emulator.log" 2>&1 &
  echo $! > "$dir/emulator.pid"
  # A cold boot of API 29 takes about a minute on KVM; give it five.
  i=0
  until booted; do
    i=$((i + 1))
    if [ $i -gt 100 ] || ! kill -0 "$(cat "$dir/emulator.pid")" 2> /dev/null; then
      tail -30 "$dir/emulator.log" >&2
      die "the emulator did not boot ($dir/emulator.log)"
    fi
    sleep 3
  done
  echo "$serial"
}

down() {
  "$adb" -s "$serial" emu kill > /dev/null 2>&1 || :
  if [ -f "$dir/emulator.pid" ]; then
    pid=$(cat "$dir/emulator.pid")
    i=0
    while kill -0 "$pid" 2> /dev/null && [ $i -lt 20 ]; do
      i=$((i + 1))
      sleep 1
    done
    kill "$pid" 2> /dev/null || :
    rm -f "$dir/emulator.pid"
  fi
}

case ${1:-} in
  up) up ;;
  down) down ;;
  *)
    echo "usage: scripts/test/android.sh up|down" >&2
    exit 2
    ;;
esac
