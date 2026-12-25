#!/bin/sh
# The corpora on a machine too slow to build Rust on, natively:
#
#   scripts/test/hardware.sh pack <triple> <archive>   on linux-x64
#   scripts/test/hardware.sh run <archive> [<filter>...]   on the machine
#
# `pack` cross-builds nabic, its test binary and the target's libraries;
# `run` unpacks them into its own checkout of the same commit, where that
# nabic builds each case and the machine runs it, with no emulator. The
# paths baked into the test binary are pack's, so `run` links pack's
# workspace path to this one where they differ (sudo). The rest is the
# harness's: NABI_TEST_OPT, NABI_TEST_SHARD, NABI_TEST_FILTER.
#
# `pack` needs the target's cross gcc (gcc-riscv64-linux-gnu), `run` cc.
set -eu
cd "$(dirname "$0")/../.."

usage() {
  echo "usage: scripts/test/hardware.sh pack <triple> <archive> | run <archive> [<filter>...]" >&2
  exit 2
}

pack() {
  t=$1 out=$2
  arch=${t%%-*}
  case $arch in
    riscv64gc) gcc=riscv64-linux-gnu-gcc ;;
    *) gcc=$arch-linux-gnu-gcc ;;
  esac
  command -v "$gcc" > /dev/null || {
    echo "error: no $gcc to link $t with" >&2
    exit 1
  }
  rustup target add "$t"
  targets/build.sh "$t"
  cargo build -p nabir --target "$t" # what the harness links
  # Line tables would triple the archive.
  linker=CARGO_TARGET_$(printf '%s' "$t" | tr 'a-z-' 'A-Z_')_LINKER
  exe=$(env "$linker=$gcc" CARGO_PROFILE_DEV_DEBUG=0 \
    cargo test -p nabic --test main --no-run --target "$t" --message-format=json |
    python3 -c '
import json, sys
for l in sys.stdin:
    m = json.loads(l)
    if m.get("executable") and m["target"]["name"] == "main" and m["profile"]["test"]:
        print(m["executable"])
')
  [ -f "$exe" ] || {
    echo "error: cargo built no nabic test binary for $t" >&2
    exit 1
  }
  dir=$(mktemp -d)
  trap 'rm -rf "$dir"' EXIT
  mkdir -p "$dir/target/$t/debug" "$dir/target/$t/lib/nabi/targets"
  pwd -P > "$dir/target/$t/workspace"
  cp "$exe" "$dir/target/$t/debug/nabic-tests"
  cp "target/$t/debug/nabic" "target/$t/debug/libnabir.a" "$dir/target/$t/debug/"
  cp -R "target/lib/nabi/targets/$t" "$dir/target/$t/lib/nabi/targets/"
  tar -czf "$out" -C "$dir" target
  ls -l "$out"
}

run() {
  archive=$1
  shift
  [ $# -gt 0 ] || set -- integration:: differential:: native::abi:: native::ffi:: native::plugin::
  t=$(tar -tzf "$archive" | sed -n 's|^target/\([^/]*\)/workspace$|\1|p')
  machine=$(uname -m)
  case $t in
    riscv64gc-*) want=riscv64 ;;
    powerpc64le-*) want=ppc64le ;;
    *) want=${t%%-*} ;;
  esac
  [ "$machine" = "$want" ] || {
    echo "error: $archive is for $t, this machine is $machine" >&2
    exit 1
  }
  tar -xzf "$archive"
  baked=$(cat "target/$t/workspace")
  if [ "$(pwd -P)" != "$(cd "$baked" 2> /dev/null && pwd -P)" ]; then
    sudo mkdir -p "$(dirname "$baked")"
    sudo ln -sfn "$(pwd -P)" "$baked"
  fi
  export NABI_TEST_TARGET="$t" NABI_TEST_PREBUILT=1 NABI_TEST_CC="${NABI_TEST_CC:-cc}"
  export NABI_TEST_EXE="$baked/target/$t/debug/nabic-tests"
  cd "$baked/compiler/nabic"
  ../../scripts/test/filter.sh -- "$@"
}

[ $# -ge 2 ] || usage
cmd=$1
shift
case $cmd in
  pack)
    [ $# -eq 2 ] || usage
    pack "$@"
    ;;
  run) run "$@" ;;
  *) usage ;;
esac
