# The image dist/musl.sh runs dist/native.sh in: Alpine (musl), so nabi, nabic,
# nabicc, nabils and libnabir.a are built against musl and the archive is fully
# static. Packages come from the pinned base image's release; Rust is the
# pinned toolchain, installed by dist/musl.sh through rustup-init.
# dist/musl.sh passes the base it pulled (dist/image.sh).
ARG BASE=docker.io/library/alpine:3.21@sha256:ee16d92f96db08d9d2d07da48555a27f3a69d8f0759021dbc601195ed0d2b5bd
FROM $BASE

ARG RUSTUP=1.28.2
ARG RUSTUP_SHA256_X86_64=e6599a1c7be58a2d8eaca66a80e0dc006d87bbcf780a58b7343d6e14c1605cb2
ARG RUSTUP_SHA256_AARCH64=a97c8f56d7462908695348dd8c71ea6740c138ce303715793a690503a94fc9a9

# cargo: gcc and musl-dev (build-base), the linker rustc drives.
# targets/build.sh: curl, xz, python3. dist/native.sh: git, tar, and
# strip (binutils, in build-base); GNU coreutils' touch and date, gzip
# (-n) for the reproducible archives.
RUN apk add --no-cache \
	build-base curl xz python3 git bash tar coreutils gzip ca-certificates

RUN set -e; \
	case $(uname -m) in \
	x86_64) r=$RUSTUP_SHA256_X86_64 ;; \
	aarch64) r=$RUSTUP_SHA256_AARCH64 ;; \
	esac; \
	curl -fsSL -o /usr/local/bin/rustup-init \
		"https://static.rust-lang.org/rustup/archive/$RUSTUP/$(uname -m)-unknown-linux-musl/rustup-init"; \
	echo "$r  /usr/local/bin/rustup-init" | sha256sum -c -; \
	chmod +x /usr/local/bin/rustup-init
