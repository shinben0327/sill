# Sill Linux host

A host for **GNOME on Wayland** that the Sill app for iPhone and iPad connects to as it connects
to Sill for Mac: find it at home or through your own VPN, pair it with a QR code or a 12-digit
code, then stream the desktop or single windows and use them from the device.

> Status: early development. Pairing, sessions, streaming the primary monitor or a single window
> (sized to the device and put back afterwards), input (pointer, scrolling, keys, typed text), a
> window's buttons, thumbnails, and the installed apps with their icons work; the parity
> features (clipboard, sound, the Virtual Desktop, more than one monitor) are being built
> milestone by milestone. See [docs/linux-host-plan.md](../docs/linux-host-plan.md) for the plan and the
> checklist, and [docs/steps/2026-12-06-linux-host.md](../docs/steps/2026-12-06-linux-host.md)
> for the work log.

## Layout

| Path | What |
|---|---|
| `crates/sill-protocol/` | The wire in pure Rust (no I/O): framing, payloads, identities, pairing. Mirrors `Sources/StreamProtocol/` and carries its known-answer tests. |
| `crates/sill-host/` | The host library and the `sill-linux` binary. |
| `gnome-extension/` | The GNOME Shell extension that lists and arranges windows ([its README](gnome-extension/README.md)). |
| `scripts/` | The headless GNOME test harness and its probe window. |

## Requirements

- Ubuntu 26.04 or another distribution with GNOME 50+ on Wayland (Mutter's ScreenCast and
  RemoteDesktop D-Bus APIs), PipeWire and Avahi.
- Rust 1.85 or newer.
- For video: GStreamer 1.24+ with `pipewiresrc` (gstreamer1.0-pipewire) and an HEVC encoder:
  `nvh265enc` on NVIDIA or `vah265enc` on Intel/AMD (gstreamer1.0-plugins-bad), or `x265enc` in
  software (gstreamer1.0-plugins-ugly). To build: `libgstreamer1.0-dev
  libgstreamer-plugins-base1.0-dev`.
- For windows: the GNOME Shell extension, `sill-linux extension install`, then log out and in
  once. Without it devices see the Desktop and no windows.

## Build, test, run

```
cargo build --release
cargo test                                   # unit tests, including the upstream vectors
cargo clippy --all-targets -- -D warnings    # must be clean
cargo fmt --check
./target/release/sill-linux
```

Check that this desktop streams before pairing anything:

```
sill-linux check-video                       # the primary monitor, 3 s
sill-linux check-video --virtual-size 1180x820 --dump /tmp/v.h265   # a virtual monitor; play the file
sill-linux check-video --window 2613515280   # one window, by the ID `sill-linux extension status` lists
sill-linux apps --icons /tmp/icons           # the apps devices see in "All apps", and their icons
SILL_LINUX_ENCODER=x265 sill-linux check-video   # force an encoder: nvenc, vaapi or x265
cargo test -- --ignored                      # the whole path through a session (needs GNOME)
scripts/headless-test.sh                     # the same, plus input, in a private headless GNOME Shell
```

`scripts/headless-test.sh` starts `gnome-shell --headless` with a 1280×800 virtual monitor on a
private session bus, opens a GTK window that logs what reaches it (`scripts/input-probe.py`), and
runs the `--ignored` tests against it, with this checkout's GNOME Shell extension installed in
its private settings: nothing shows on your screen, your mouse and keyboard are not touched, and
your own extensions and settings are left alone.

## Configuration

`$XDG_CONFIG_HOME/sill-linux/config.toml` (usually `~/.config/sill-linux/config.toml`). Every key
is optional; the device's Settings panel changes the `[stream]` values and they are saved here.

```toml
name = "Desk"              # the name devices show (default: the machine's hostname)
require_pairing = true     # only paired devices get a session at home
remote_access = false      # serve paired devices on VPN addresses (Tailscale, WireGuard)
remote_port = 7455
internet = false           # also let the remote door take internet addresses

[stream]
max_fps = 60
bitrate = 15000000         # bits per second at 60 fps

[input]
command_key = "control"    # a device's ⌘: "control" (⌘C copies) or "super"
```

`SILL_LINUX_ENCODER=nvenc|vaapi|x265` forces a video encoder; `RUST_LOG=sill_host=debug` logs more.

## Rules for this directory

- The device is never changed: everything sent must be something the released iOS app decodes.
  docs/COMPATIBILITY.md binds this code as it binds the Swift host.
- Each type in `sill-protocol` names the Swift type it mirrors; a change upstream is ported with
  its test vector.
- Latency beats quality: drop frames before queueing them.
- No `unsafe` (the workspace denies it); the system is reached over D-Bus and GStreamer's safe
  bindings.
- Secrets (the identity key, the recognition key) live in `$XDG_CONFIG_HOME/sill-linux/`, mode
  0600, and are never logged.

## License

Apache-2.0, as the rest of the repository.
