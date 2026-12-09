#!/usr/bin/env bash
# Builds and tests the host on another Ubuntu release, in a Docker container: the release's own
# GNOME Shell, Mutter, PipeWire and GStreamer, a private headless shell (scripts/headless-test.sh)
# inside it, nothing on your screen and nothing of your session shared.
#
#   scripts/container-test.sh 24.04           # build, cargo test, then the desktop tests
#   scripts/container-test.sh 26.04 CMD...    # any command in the container (at RustHost/)
#   scripts/container-test.sh 24.04 shell     # an interactive shell there
#
# The image (sill-rusthost-test:<release>) is built on first use and when this script changes.
# Build output goes to target/container-<release>/ and crates to ~/.cache/sill-container/, so
# runs after the first are quick. Runs as you, so what it writes is yours.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)

release=${1:-}
case "$release" in
  24.04 | 26.04) shift ;;
  *) echo "usage: $0 24.04|26.04 [CMD...|shell]" >&2; exit 2 ;;
esac

# The image's recipe; its hash names the image's revision, so a change here rebuilds it.
dockerfile=$(cat <<'DOCKERFILE'
ARG RELEASE
FROM ubuntu:${RELEASE}
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates curl git build-essential pkg-config cmake clang \
      dbus dbus-bin libglib2.0-bin \
      gnome-shell mutter libgl1-mesa-dri \
      pipewire pipewire-pulse wireplumber \
      libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
      gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad \
      gstreamer1.0-plugins-ugly gstreamer1.0-pipewire gstreamer1.0-tools \
      python3-gi gir1.2-gtk-4.0 \
    && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/usr/local/rustup PATH=/usr/local/cargo/bin:$PATH
ARG RUST_VERSION
RUN curl -sSf https://sh.rustup.rs | CARGO_HOME=/usr/local/cargo sh -s -- -y --profile minimal \
      --default-toolchain "$RUST_VERSION" \
      --component clippy,rustfmt --no-modify-path \
    && chmod -R a+rX /usr/local/rustup /usr/local/cargo
DOCKERFILE
)
# Rust as on this machine, so both lint alike.
rust_version=$(rustc --version | cut -d' ' -f2)
revision=$(printf '%s %s' "$dockerfile" "$rust_version" | sha256sum | cut -c1-12)
image="sill-rusthost-test:$release-$revision"
if ! docker image inspect "$image" >/dev/null 2>&1; then
  echo "building $image (once)…" >&2
  printf '%s\n' "$dockerfile" | docker build --build-arg RELEASE="$release" --build-arg RUST_VERSION="$rust_version" -t "$image" -
fi

cache="${XDG_CACHE_HOME:-$HOME/.cache}/sill-container/cargo-$release"
mkdir -p "$cache"

# Inside: a runtime directory, PipeWire (Mutter streams through it; its sound server stands in
# for the speakers), then the command.
inside=$(cat <<'INSIDE'
set -euo pipefail
export XDG_RUNTIME_DIR=$(mktemp -d) HOME=$(mktemp -d)
chmod 700 "$XDG_RUNTIME_DIR"
# A stand-in system bus with nothing on it: GNOME Shell 46 gives up without one (it asks logind,
# and carries on when no one answers).
DBUS_SYSTEM_BUS_ADDRESS=$(dbus-daemon --session --fork --print-address --address="unix:path=$XDG_RUNTIME_DIR/system_bus")
export DBUS_SYSTEM_BUS_ADDRESS
dbus-run-session -- bash -c '
  set -euo pipefail
  pipewire >/dev/null 2>&1 & sleep 0.5
  wireplumber >/dev/null 2>&1 & pipewire-pulse >/dev/null 2>&1 & sleep 0.5
  echo "$(gnome-shell --version), $(rustc --version)" >&2
  if [[ $# -eq 0 ]]; then
    cargo build --workspace --all-targets
    cargo test --workspace
    scripts/headless-test.sh
  elif [[ $1 == shell ]]; then
    bash
  else
    "$@"
  fi
' bash "$@"
INSIDE
)

tty=()
[[ -t 0 && -t 1 ]] && tty=(-it)
# The image's users, and you among them: D-Bus will not start for a user ID it cannot look up,
# and the image knows only 1000 (its `ubuntu`).
passwd="$cache/passwd"
docker run --rm "$image" cat /etc/passwd >"$passwd"
grep -q "^[^:]*:[^:]*:$(id -u):" "$passwd" || echo "sill:x:$(id -u):$(id -g)::/tmp:/bin/bash" >>"$passwd"
exec docker run --rm "${tty[@]}" \
  --user "$(id -u):$(id -g)" --cap-add SYS_NICE \
  -v "$passwd:/etc/passwd:ro" \
  -v "$(dirname "$root"):/src" -w /src/RustHost \
  -v "$cache:/cargo" -e CARGO_HOME=/cargo \
  -e CARGO_TARGET_DIR="/src/RustHost/target/container-$release" \
  -e RUST_BACKTRACE=1 \
  "$image" bash -c "$inside" bash "$@"
