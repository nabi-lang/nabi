# The image dist/llvm.sh --in musl builds LLVM in, and what links it: the
# Alpine of dist/musl.Containerfile with g++ (build-base), CMake and Ninja,
# so the component links musl and libstdc++ statically. Rust comes from
# rust-toolchain.toml through rustup-init, as there.
# dist/llvm.sh passes the base it pulled (dist/image.sh).
ARG BASE=docker.io/library/alpine:3.21@sha256:ee16d92f96db08d9d2d07da48555a27f3a69d8f0759021dbc601195ed0d2b5bd
FROM $BASE

ARG RUSTUP=1.28.2
ARG RUSTUP_SHA256_X86_64=e6599a1c7be58a2d8eaca66a80e0dc006d87bbcf780a58b7343d6e14c1605cb2
ARG RUSTUP_SHA256_AARCH64=a97c8f56d7462908695348dd8c71ea6740c138ce303715793a690503a94fc9a9

RUN apk add --no-cache \
	build-base cmake samurai linux-headers curl xz python3 git bash tar coreutils ca-certificates

RUN set -e; \
	case $(uname -m) in \
	x86_64) r=$RUSTUP_SHA256_X86_64 ;; \
	aarch64) r=$RUSTUP_SHA256_AARCH64 ;; \
	esac; \
	curl -fsSL -o /usr/local/bin/rustup-init \
		"https://static.rust-lang.org/rustup/archive/$RUSTUP/$(uname -m)-unknown-linux-musl/rustup-init"; \
	echo "$r  /usr/local/bin/rustup-init" | sha256sum -c -; \
	chmod +x /usr/local/bin/rustup-init
