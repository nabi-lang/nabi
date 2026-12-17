#!/bin/sh
# Build the program for wasm32-unknown-unknown and put what a page
# serves in target/web: index.html, the module, its JS glue and the
# toolchain's nabi.mjs. Serve it over http (modules do not load from
# file://): python3 -m http.server -d target/web
set -eu

cd "$(dirname "$0")/.."
nabi build -q --release --target wasm32-unknown-unknown
# The toolchain's own binary, not the ~/.nabi/bin proxy.
bin=$(nabi --version --verbose | sed -n 's/^binary: *//p')
host=$(dirname "$(dirname "$bin")")/lib/nabi/targets/wasm32-unknown-unknown
out=target/wasm32-unknown-unknown/release
rm -rf target/web
mkdir -p target/web
cp web/index.html "$host/nabi.mjs" "$out/webgpu-triangle.wasm" "$out/webgpu-triangle.glue.mjs" target/web/
cp -R "$out/js" target/web/js
echo "target/web: serve it, e.g. python3 -m http.server -d target/web"
