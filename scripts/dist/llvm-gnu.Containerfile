# The image dist/llvm.sh --in gnu builds LLVM in, and what links it: the
# Debian 11 of dist/gnu.Containerfile (glibc 2.31), with g++ (its static
# libstdc++, so the component needs no newer one), Ninja and CMake from
# Kitware's release (Debian's 3.18 is older than LLVM's 3.20). Rust comes
# from rust-toolchain.toml through rustup-init, as there.
# dist/llvm.sh passes the base it pulled (dist/image.sh).
ARG BASE=docker.io/library/debian:bullseye@sha256:6f519a81440354a85eb592c5f32109ab80605f6b892455983a6f618bf87fabe9
FROM $BASE

ARG SNAPSHOT=20260901T000000Z
ARG CMAKE=4.5.2
ARG CMAKE_SHA256_X86_64=0a00a79ae6bf9f829d9b88a9b1a770db7a5d6fc188cc18cdec698916ec9c257a
ARG CMAKE_SHA256_AARCH64=293b43e1be5c99147cdbe5eac3b217991df9da70657f45f04bf017d809faf553
ARG RUSTUP=1.28.2
ARG RUSTUP_SHA256_X86_64=20a06e644b0d9bd2fbdbfd52d42540bdde820ea7df86e92e533c073da0cdd43c
ARG RUSTUP_SHA256_AARCH64=e3853c5a252fca15252d07cb23a1bdd9377a8c6f3efa01531109281ae47f841c

RUN s="deb [check-valid-until=no] http://snapshot.debian.org/archive" && \
	printf '%s\n' "$s/debian/$SNAPSHOT bullseye main" "$s/debian/$SNAPSHOT bullseye-updates main" \
		"$s/debian-security/$SNAPSHOT bullseye-security main" >/etc/apt/sources.list && \
	printf '%s\n' 'Acquire::Retries "10";' 'Acquire::http::Timeout "120";' >/etc/apt/apt.conf.d/80retries && \
	apt-get update && \
	DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
		ca-certificates curl binutils gcc g++ libc6-dev xz-utils python3 git ninja-build && \
	rm -rf /var/lib/apt/lists/*

RUN set -e; \
	case $(uname -m) in \
	x86_64) c=$CMAKE_SHA256_X86_64 r=$RUSTUP_SHA256_X86_64 ;; \
	aarch64) c=$CMAKE_SHA256_AARCH64 r=$RUSTUP_SHA256_AARCH64 ;; \
	esac; \
	curl -fsSL -o /tmp/cmake.tar.gz \
		"https://github.com/Kitware/CMake/releases/download/v$CMAKE/cmake-$CMAKE-linux-$(uname -m).tar.gz"; \
	echo "$c  /tmp/cmake.tar.gz" | sha256sum -c -; \
	tar -C /usr/local --strip-components=1 -xzf /tmp/cmake.tar.gz; \
	rm /tmp/cmake.tar.gz; \
	curl -fsSL -o /usr/local/bin/rustup-init \
		"https://static.rust-lang.org/rustup/archive/$RUSTUP/$(uname -m)-unknown-linux-gnu/rustup-init"; \
	echo "$r  /usr/local/bin/rustup-init" | sha256sum -c -; \
	chmod +x /usr/local/bin/rustup-init
