#!/bin/sh
# Build the language server for the browser:
#
#   dist/nabils-<version>-wasm32.tar.gz (and .sha256)
#     nabils-<version>-wasm32/
#       nabils.wasm   nabils (lsp/nabils_wasm) for wasm32-wasip1, with the
#                     library sources inside
#       nabils.mjs    the module's host: a file system in memory, and the
#                     JS API (lsp/nabils_wasm/README.md)
#       README.md LICENSE-MIT LICENSE-APACHE THIRD-PARTY-NOTICES licenses/
#
#   scripts/dist/nabils-wasm.sh [--out <dir>] [--no-test]
#
# Needs the pinned Rust toolchain (the wasm32-wasip1 target is added),
# gzip, xz and node 18+ for the smoke test (lsp/nabils_wasm/smoke.mjs),
# which --no-test skips. wasm-opt (binaryen), when on PATH, shrinks the
# module further. The archive is reproducible as dist/archive.sh makes it
# (SOURCE_DATE_EPOCH, default `git log -1 --format=%ct`).
set -eu
cd "$(dirname "$0")/../.."

out=dist
test=1
while [ $# -gt 0 ]; do
  case $1 in
    --out)
      out=$2
      shift
      ;;
    --no-test) test="" ;;
    *)
      echo "usage: scripts/dist/nabils-wasm.sh [--out <dir>] [--no-test]" >&2
      exit 2
      ;;
  esac
  shift
done
mkdir -p "$out"
out=$(cd "$out" && pwd)

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
name=nabils-$version-wasm32
stage=$out/$name
target=${CARGO_TARGET_DIR:-target}
: "${SOURCE_DATE_EPOCH:=$(git log -1 --format=%ct)}"
export SOURCE_DATE_EPOCH

rustup target add wasm32-wasip1 > /dev/null
cargo build -p nabils_wasm --target wasm32-wasip1 --profile wasm
built=$target/wasm32-wasip1/wasm/nabils_wasm.wasm

rm -rf "$stage" "$out/$name".tar.*
mkdir -p "$stage/licenses"
if command -v wasm-opt > /dev/null 2>&1; then
  # What rustc's wasm32 targets turn on, and wasi-libc's bulk memory: the
  # stripped module names no features for wasm-opt to detect.
  wasm-opt -Os --enable-bulk-memory --enable-sign-ext --enable-mutable-globals \
    --enable-nontrapping-float-to-int --enable-multivalue --enable-reference-types \
    "$built" -o "$stage/nabils.wasm"
else
  echo "dist/nabils-wasm.sh: no wasm-opt on PATH; the module is as rustc wrote it" >&2
  cp "$built" "$stage/nabils.wasm"
fi
cp lsp/nabils_wasm/nabils.mjs "$stage/"
cp lsp/nabils_wasm/README.md "$stage/README.md"
cp LICENSE-MIT LICENSE-APACHE THIRD-PARTY-NOTICES cc/nabicc_pp/include/LICENSE-LLVM.txt "$stage/"
cp licenses/rust.txt licenses/builtins.txt licenses/unicode.txt licenses/wasi.txt "$stage/licenses/"

if [ -n "$test" ]; then
  node lsp/nabils_wasm/smoke.mjs "$stage/nabils.wasm"
fi

raw=$(wc -c < "$stage/nabils.wasm" | tr -d ' ')
gz=$(gzip -9 -n < "$stage/nabils.wasm" | wc -c | tr -d ' ')
br=""
if command -v brotli > /dev/null 2>&1; then
  br=", brotli $(brotli -c -q 11 "$stage/nabils.wasm" | wc -c | tr -d ' ') bytes"
fi
echo "nabils.wasm: $raw bytes, gzip $gz bytes$br"

scripts/dist/archive.sh "$out" "$name"
rm -f "$out/$name.tar.xz"
sum=$(command -v sha256sum || echo "shasum -a 256")
(cd "$out" && $sum "$name.tar.gz" > "$name.tar.gz.sha256")
rm -rf "${out:?}/$name"
echo "$out/$name.tar.gz"
