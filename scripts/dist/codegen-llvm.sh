#!/bin/sh
# Pack the codegen-llvm component, a release asset of its own (the
# toolchain archive carries no LLVM):
#
#   <out>/nabic-codegen-llvm-<version>-<triple>.tar.xz   (Windows: .zip)
#     nabic-codegen-llvm-<version>-<triple>/
#       bin/nabic-codegen-llvm                (Windows: .exe)
#       LICENSE-LLVM.txt LICENSE-MIT LICENSE-APACHE
#
# plus its .sha256. `nabi component add codegen-llvm` unpacks bin/ into
# the toolchain's bin/, beside nabic.
#
#   scripts/dist/codegen-llvm.sh <out> <version> <triple> <exe>
#
# dist/native.sh runs it with the component it built and checked
# (NABI_LLVM_PREFIX), before packing the toolchain; entries as
# scripts/dist/archive.sh writes them (SOURCE_DATE_EPOCH).
set -eu

[ $# -eq 4 ] || {
  echo "usage: scripts/dist/codegen-llvm.sh <out> <version> <triple> <exe>" >&2
  exit 2
}
out=$1 version=$2 triple=$3 exe=$4
cd "$(dirname "$0")/../.."

# It is the LLVM build, not the stub a missing LLVM leaves.
llvm=$(sed -n 's/^\([0-9][0-9.]*\) .*/\1/p' llvm-version)
"$exe" --version | grep -qx "llvm: $llvm" || {
  echo "dist/codegen-llvm.sh: $exe is not built with LLVM $llvm (its --version):" >&2
  "$exe" --version >&2 || true
  exit 1
}

# The notice names the LLVM that ships.
grep -q "^LLVM $llvm (LLVM Project)\$" THIRD-PARTY-NOTICES || {
  echo "dist/codegen-llvm.sh: THIRD-PARTY-NOTICES has no \"LLVM $llvm (LLVM Project)\" entry (llvm-version)" >&2
  exit 1
}

name=nabic-codegen-llvm-$version-$triple
stage=$out/$name
rm -rf "$stage" "$out/$name".*
mkdir -p "$stage/bin"
cp "$exe" "$stage/bin/"
cp cc/nabicc_pp/include/LICENSE-LLVM.txt LICENSE-MIT LICENSE-APACHE "$stage/"
scripts/dist/archive.sh "$out" "$name"
case $exe in
  *.exe) ext=zip ;;
  *)
    ext=tar.xz
    rm "$out/$name.tar.gz"
    ;;
esac
sum=$(command -v sha256sum || echo "shasum -a 256")
(cd "$out" && $sum "$name.$ext" > "$name.$ext.sha256")
rm -rf "$stage"
echo "$out/$name.$ext"
