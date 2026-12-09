#!/usr/bin/env bash
# Type-checks and lints the host for Windows from Linux, in a Docker container with MinGW-w64 (the
# C compiler the TLS library needs) and Rust's x86_64-pc-windows-gnu target: no Windows, nothing
# installed on this machine. Runs the Windows crate's tests that need no Windows too, here.
#
#   scripts/windows-check.sh            # cargo check and clippy for Windows (the whole workspace
#                                       # but sill-linux), then the pure tests
#   scripts/windows-check.sh CMD...     # any command in the container (at RustHost/)
#
# Without the `sound` feature: the FDK AAC library does not compile with MinGW (its fMax/fMin
# overloads clash there); on Windows, MSVC builds it.
#
# GStreamer's -sys crates find GStreamer through pkg-config, which has no Windows GStreamer here;
# for a check nothing is linked, so they are told the libraries' names instead.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)

dockerfile=$(cat <<'DOCKERFILE'
FROM ubuntu:26.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates curl build-essential pkg-config cmake nasm mingw-w64 \
    && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/usr/local/rustup PATH=/usr/local/cargo/bin:$PATH
ARG RUST_VERSION
RUN curl -sSf https://sh.rustup.rs | CARGO_HOME=/usr/local/cargo sh -s -- -y --profile minimal \
      --default-toolchain "$RUST_VERSION" \
      --component clippy,rustfmt --target x86_64-pc-windows-gnu --no-modify-path \
    && chmod -R a+rX /usr/local/rustup /usr/local/cargo
DOCKERFILE
)
# Rust as on this machine, so both lint alike.
rust_version=$(rustc --version | cut -d' ' -f2)
revision=$(printf '%s %s' "$dockerfile" "$rust_version" | sha256sum | cut -c1-12)
image="sill-rusthost-windows-check:$revision"
if ! docker image inspect "$image" >/dev/null 2>&1; then
  echo "building $image (once)…" >&2
  printf '%s\n' "$dockerfile" | docker build --build-arg RUST_VERSION="$rust_version" -t "$image" -
fi

cache="${XDG_CACHE_HOME:-$HOME/.cache}/sill-container/cargo-windows"
mkdir -p "$cache"

# Each GStreamer library the -sys crates ask for, named without pkg-config.
gst=()
for lib in gstreamer-1.0 gstreamer-base-1.0 gstreamer-app-1.0 gstreamer-video-1.0 glib-2.0 gobject-2.0 gio-2.0; do
  var=$(echo "$lib" | tr 'a-z.-' 'A-Z__')
  gst+=(-e "SYSTEM_DEPS_${var}_NO_PKG_CONFIG=1" -e "SYSTEM_DEPS_${var}_LIB=${lib}")
done

inside=$(cat <<'INSIDE'
set -euo pipefail
target=x86_64-pc-windows-gnu
packages="--workspace --exclude sill-linux"
if [[ $# -eq 0 ]]; then
  cargo check --target $target $packages --all-targets
  cargo clippy --target $target $packages --all-targets -- -D warnings
  if cargo metadata --no-deps --format-version 1 | grep -q '"name":"sill-windows"'; then
    cargo test -p sill-windows
  fi
else
  "$@"
fi
INSIDE
)

tty=()
[[ -t 0 && -t 1 ]] && tty=(-it)
exec docker run --rm "${tty[@]}" \
  --user "$(id -u):$(id -g)" \
  -v "$(dirname "$root"):/src" -w /src/RustHost \
  -v "$cache:/cargo" -e CARGO_HOME=/cargo \
  -e CARGO_TARGET_DIR=/src/RustHost/target/windows-check \
  "${gst[@]}" \
  "$image" bash -c "$inside" bash "$@"
