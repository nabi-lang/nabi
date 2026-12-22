#!/bin/sh
# Build the static LLVM that nabic-codegen-llvm links:
#
#   scripts/dist/llvm.sh [--work <dir>] [--archive <file>] [--in gnu|musl|freebsd]
#   scripts/dist/llvm.sh --key
#
# The version and the source archive's SHA-256 are in llvm-version. The
# source comes from the llvm-project release on GitHub, is checked and
# unpacked into <work>/src; the build tree is <work>/build and the
# install prefix <work>/<version>, which the script prints and
# compiler/nabic_codegen_llvm/build.rs finds (NABI_LLVM_PREFIX names
# another). <work> is ${CARGO_TARGET_DIR:-target}/llvm by default. A
# prefix this script built with the same key is kept.
#
# Only what a code generator needs: the libraries of the instruction sets
# nabic targets, their headers and llvm-config. No tools, tests or
# bindings, no zlib, zstd, libxml2, libedit, curl or terminfo, so the
# component needs no library the host may lack; assertions off. Windows
# (Git Bash in a Developer prompt): the DLL C runtime (/MD), the one
# rustc links by default. --archive packs the prefix as a .tar.xz.
#
# --in builds where the host's release archive is built, so what links
# it runs where that archive does: gnu in dist/llvm-gnu.Containerfile
# (glibc 2.31, as dist/gnu.sh), musl in dist/llvm-musl.Containerfile,
# freebsd in the VM of scripts/test/freebsd.sh (as dist/freebsd.sh).
#
# --key prints <version>-<hash>, the hash of llvm-version, this script
# and the Containerfiles: what llvm.yml and the setup-llvm action cache a
# prefix under.
#
# Needs curl, xz, a C++17 compiler, CMake 3.20+ and Ninja (--in: podman
# or docker; freebsd: what scripts/test/freebsd.sh needs). A cold build
# takes about an hour on four cores.
set -eu

cd "$(dirname "$0")/../.."
work=${CARGO_TARGET_DIR:-target}/llvm
archive=""
in=""
usage="usage: scripts/dist/llvm.sh [--work <dir>] [--archive <file>] [--in gnu|musl|freebsd] | --key"
sum=$(command -v sha256sum || echo "shasum -a 256")
key=$(cat llvm-version scripts/dist/llvm.sh scripts/dist/llvm-gnu.Containerfile \
  scripts/dist/llvm-musl.Containerfile | $sum | cut -c1-12)
read -r version sha256 << EOF
$(grep -v '^#' llvm-version)
EOF
key=$version-$key
while [ $# -gt 0 ]; do
  case $1 in
    --work)
      work=$2
      shift
      ;;
    --archive)
      archive=$2
      shift
      ;;
    --in)
      in=$2
      shift
      ;;
    --key)
      echo "$key"
      exit 0
      ;;
    *)
      echo "$usage" >&2
      exit 2
      ;;
  esac
  shift
done
mkdir -p "$work"
work=$(cd "$work" && pwd)
if [ -n "$archive" ]; then
  mkdir -p "$(dirname "$archive")"
  archive=$(cd "$(dirname "$archive")" && pwd)/$(basename "$archive")
fi

case $in in
  "") ;;
  gnu | musl)
    engine=$(command -v podman || command -v docker) || {
      echo "dist/llvm.sh: --in $in needs podman or docker" >&2
      exit 1
    }
    file=scripts/dist/llvm-$in.Containerfile
    tag=nabi-llvm-$in:$($sum "$file" | cut -c1-12)
    # shellcheck source=scripts/dist/image.sh
    . scripts/dist/image.sh
    if ! $engine image inspect "$tag" > /dev/null 2>&1; then
      base=$(pull_image "$(sed -n 's|^ARG BASE=docker\.io/||p' "$file")")
      $engine build --build-arg "BASE=$base" -t "$tag" - < "$file"
    fi
    # As dist/gnu.sh: docker's root is root, so it runs as the caller.
    user=""
    case $engine in */docker) user="--user $(id -u):$(id -g)" ;; esac
    out=""
    [ -z "$archive" ] || out="-v $(dirname "$archive"):/out"
    # shellcheck disable=SC2086
    $engine run --rm $user -v "$PWD:/nabi-checkout:ro" -v "$work:/work" $out \
      -w /nabi-checkout -e HOME=/work/home \
      "$tag" scripts/dist/llvm.sh --work /work ${archive:+--archive "/out/$(basename "$archive")"}
    echo "$work/$version"
    exit 0
    ;;
  freebsd)
    vm=scripts/test/freebsd.sh
    cache=${NABI_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/nabi}
    NABI_FREEBSD_DIR=${NABI_FREEBSD_DIR:-$cache/freebsd-dist}
    NABI_FREEBSD_DISK=${NABI_FREEBSD_DISK:-40G}
    export NABI_FREEBSD_DIR NABI_FREEBSD_DISK
    $vm up
    trap '$vm down' EXIT INT TERM
    $vm ssh 'su root -c "env ASSUME_ALWAYS_YES=yes pkg install -q cmake-core ninja python3 curl"' < /dev/null
    tar -cf - llvm-version scripts/dist/llvm.sh scripts/dist/llvm-gnu.Containerfile \
      scripts/dist/llvm-musl.Containerfile |
      $vm ssh 'set -eu; rm -rf ~/llvm-src; mkdir -p ~/llvm-src; tar -xf - -C ~/llvm-src'
    $vm ssh 'set -eu; cd ~/llvm-src; scripts/dist/llvm.sh --work ~/llvm' < /dev/null
    rm -rf "${work:?}/$version"
    $vm ssh "cd ~/llvm && tar -cf - $version" < /dev/null | tar -xf - -C "$work"
    if [ -n "$archive" ]; then
      tar -C "$work" -cf - "$version" | xz -T0 -6 > "$archive"
    fi
    echo "$work/$version"
    exit 0
    ;;
  *)
    echo "$usage" >&2
    exit 2
    ;;
esac

case $(uname -s) in
  MINGW* | MSYS* | CYGWIN*) windows=1 exe=.exe ;;
  *) windows="" exe="" ;;
esac
prefix=$work/$version

if [ "$(cat "$prefix/nabi-llvm-key" 2> /dev/null || true)" != "$key" ]; then
  name=llvm-project-$version.src
  tarball=$work/$name.tar.xz
  if [ ! -d "$work/src/$version" ]; then
    if [ ! -f "$tarball" ]; then
      curl -fsSL --retry 5 -o "$tarball.part" \
        "https://github.com/llvm/llvm-project/releases/download/llvmorg-$version/$name.tar.xz"
      mv "$tarball.part" "$tarball"
    fi
    got=$($sum "$tarball" | cut -d' ' -f1)
    [ "$got" = "$sha256" ] || {
      rm -f "$tarball"
      echo "dist/llvm.sh: $name.tar.xz: SHA-256 $got, llvm-version says $sha256" >&2
      exit 1
    }
    rm -rf "$work/src"
    mkdir -p "$work/src"
    # llvm/ needs cmake/, third-party/ (siphash) and libc/'s shared
    # headers beside it. Not mlgo-utils' three scripts: symlinks to files
    # the archive lists after them, which Git Bash's tar cannot make.
    m=$name/llvm/utils/mlgo-utils
    xz -dc "$tarball" | tar -C "$work/src" --exclude "$m/combine_training_corpus.py" \
      --exclude "$m/extract_ir.py" --exclude "$m/make_corpus.py" -xf - \
      "$name/llvm" "$name/cmake" "$name/third-party" "$name/libc"
    mv "$work/src/$name" "$work/src/$version"
  fi

  # CMake on Windows reads C:/.. paths, not Git Bash's /c/...
  if [ -n "$windows" ]; then
    src=$(cygpath -m "$work/src/$version/llvm") build=$(cygpath -m "$work/build") to=$(cygpath -m "$prefix")
  else
    src=$work/src/$version/llvm build=$work/build to=$prefix
  fi
  set -- \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_INSTALL_PREFIX="$to" \
    -DLLVM_TARGETS_TO_BUILD="X86;AArch64;ARM;RISCV;PowerPC;SystemZ;WebAssembly" \
    -DLLVM_ENABLE_PROJECTS= \
    -DLLVM_ENABLE_RUNTIMES= \
    -DLLVM_BUILD_TOOLS=OFF \
    -DLLVM_BUILD_UTILS=OFF \
    -DLLVM_INCLUDE_TESTS=OFF \
    -DLLVM_INCLUDE_EXAMPLES=OFF \
    -DLLVM_INCLUDE_BENCHMARKS=OFF \
    -DLLVM_INCLUDE_DOCS=OFF \
    -DLLVM_ENABLE_BINDINGS=OFF \
    -DLLVM_ENABLE_ASSERTIONS=OFF \
    -DLLVM_ENABLE_ZLIB=OFF \
    -DLLVM_ENABLE_ZSTD=OFF \
    -DLLVM_ENABLE_LIBXML2=OFF \
    -DLLVM_ENABLE_LIBEDIT=OFF \
    -DLLVM_ENABLE_LIBPFM=OFF \
    -DLLVM_ENABLE_CURL=OFF \
    -DLLVM_ENABLE_HTTPLIB=OFF \
    -DLLVM_ENABLE_Z3_SOLVER=OFF \
    -DLLVM_ENABLE_TERMINFO=OFF \
    -DBUILD_SHARED_LIBS=OFF \
    -DLLVM_BUILD_LLVM_DYLIB=OFF
  if [ -n "$windows" ]; then
    set -- "$@" -DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreadedDLL -DLLVM_ENABLE_DIA_SDK=OFF
  fi
  rm -rf "$prefix"
  cmake -G Ninja -S "$src" -B "$build" "$@"
  cmake --build "$build" --target install
  # LLVM_BUILD_TOOLS=OFF leaves llvm-config out of `install`; build.rs
  # asks it for the libraries. Installed, it reports the prefix it is in.
  cmake --build "$build" --target llvm-config
  mkdir -p "$prefix/bin"
  cp "$work/build/bin/llvm-config$exe" "$prefix/bin/"
  got=$("$prefix/bin/llvm-config$exe" --version)
  [ "$got" = "$version" ] || {
    echo "dist/llvm.sh: the built llvm-config says $got, not $version" >&2
    exit 1
  }
  echo "$key" > "$prefix/nabi-llvm-key"
fi

if [ -n "$archive" ]; then
  tar -C "$work" -cf - "$version" | xz -T0 -6 > "$archive"
fi
echo "$prefix"
