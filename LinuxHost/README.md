# Sill Linux host

A host for **GNOME on Wayland** that the Sill app for iPhone and iPad connects to as it connects
to Sill for Mac: find it at home or through your own VPN, pair it with a QR code or a 12-digit
code, then stream the desktop or single windows and use them from the device.

> Status: early development. Pairing, sessions, streaming the primary monitor or a single window
> (sized to the device and put back afterwards), input (pointer, scrolling, keys, typed text,
> held keys repeating), the pointer drawn on the device with its shape, trackpad gestures, a
> window's buttons, thumbnails, the installed apps with their icons, host settings, the
> clipboard, Remote Access (through Tailscale or another VPN) and the locked screen work; the
> rest of the parity features (sound, the Virtual Desktop, more than one monitor) are being built
> milestone by milestone. See [docs/linux-host-plan.md](../docs/linux-host-plan.md) for the plan and the
> checklist, and [docs/steps/2026-12-06-linux-host.md](../docs/steps/2026-12-06-linux-host.md)
> for the work log.

## Layout

| Path | What |
|---|---|
| `crates/sill-protocol/` | The wire in pure Rust (no I/O): framing, payloads, identities, pairing. Mirrors `Sources/StreamProtocol/` and carries its known-answer tests. |
| `crates/sill-host/` | The host library and the `sill-linux` binary. |
| `gnome-extension/` | The GNOME Shell extension: windows, the pointer, gestures ([its README](gnome-extension/README.md)). |
| `scripts/` | The headless GNOME test harness and its probe window. |

## Requirements

- Ubuntu 26.04 or another distribution with GNOME 50+ on Wayland (Mutter's ScreenCast and
  RemoteDesktop D-Bus APIs), PipeWire and Avahi.
- Rust 1.85 or newer.
- For video: GStreamer 1.24+ with `pipewiresrc` (gstreamer1.0-pipewire) and an HEVC encoder:
  `nvh265enc` on NVIDIA or `vah265enc` on Intel/AMD (gstreamer1.0-plugins-bad), or `x265enc` in
  software (gstreamer1.0-plugins-ugly). To build: `libgstreamer1.0-dev
  libgstreamer-plugins-base1.0-dev`.
- For windows, the pointer's shape and gestures: the GNOME Shell extension, `sill-linux extension
  install`, then log out and in once (again after an update that raises its version). Without it
  devices see the Desktop and no windows, and the pointer is drawn into the picture.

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
sill-linux check-video --standard --speed    # Standard sharpness, the fastest encoder preset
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
remote_access = false      # paired devices connect from away (`sill-linux remote on`)
remote_port = 7455         # the remote door's port; devices save it
internet = false           # with Remote Access: also take connections from the internet
address_name = ""          # with internet: a name that reaches this machine, maybe with a port
share_clipboard = true     # devices whose Share Clipboard is on get what you copy, and set it

[stream]
max_fps = 60               # 60 or 120; held to the fastest device and the monitor's refresh rate
bitrate = 15000000         # bits per second at 60 fps (120 fps gets twice as many)
capture_scale = 2.0        # 2: the screen's own pixels ("Retina"); 1: one per logical pixel ("Standard")
prioritize_speed = false   # the encoder's fastest preset
send_audio = false         # kept for when sound comes (M5)

[input]
command_key = "control"    # a device's ⌘: "control" (⌘C copies) or "super"
```

While a device shares the clipboard, GNOME shows its remote-desktop indicator in the top bar: the
host keeps a remote-desktop session with no screen open for the clipboard (Mutter's own clipboard
interface; no extension needed). Text only, as on the Mac; what you copy is never logged.

With the extension the pointer is left out of the picture and each device draws it itself, so it
follows a finger with no round trip: its shape (arrow, I-beam, hand…) goes to devices as it
changes, and where it is to every device but the one moving it, as on the Mac. A device's
three- and four-finger gestures open GNOME's own views: swipe up the overview, swipe left and right
the next workspace, pinch the app grid, spread puts the workspace's windows away (pinch brings them
back), swipe down closes what is open. A held key repeats at the desktop's own delay and rate
(Wayland apps repeat it), and stops if the device goes quiet for a second.

### Remote Access

Away from home a device reaches this machine through your own VPN, as it reaches a Mac: install
Tailscale (or WireGuard, ZeroTier…) on both, then

```
sill-linux remote on        # paired devices can connect from away, on port 7455
sill-linux remote           # how it stands, and the addresses devices dial, in order
sill-linux remote off       # devices connected from away are told so and disconnected
```

`remote` works on a running host (over D-Bus) and, when none runs, saves `config.toml`. Devices
learn the addresses from the host (kind 18) while they are at home or connected, and get them
again whenever they change: Tailscale's MagicDNS name (asked of tailscaled, so a machine renamed
in the admin console is right), each VPN address, then the Wi-Fi or Ethernet address. Only paired
devices get a session there; a device pairs through it only with a pairing window you opened
(`sill-linux pair`), which also opens the door for its five minutes while Remote Access is off.

`sill-linux remote internet on` also lets connections from the internet in, for a router that
forwards the remote port; the router's public address is then asked by NAT-PMP (no port is ever
mapped), and `sill-linux remote address-name home.example.net` lists a dynamic DNS name first.
A VPN is the safer way: the remote door still takes only paired keys, but it is then open to
anyone's attempts.

### A locked screen

While the screen is locked, devices see nothing of this session but the lock screen itself, as
with a Mac: the window list loses its windows (the device covers its picture and says why), a
streamed window gives way to the Desktop, and thumbnails, icons, the app list, the clipboard,
the pointer, gestures and app launches stop. Only a paired device types, so that you can type
your password from your phone (whether GNOME's unlock prompt takes it is still to be tried). When another user (or the login screen) has the seat, the
Desktop is a black still and nobody types. About two seconds after the unlock everything comes
back, and the window that streamed at the lock streams again.

The host reads logind (`LockedHint`, and whether its session has the seat) and GNOME Shell's
screen shield; one that cannot be read counts as locked. `SILL_TEST_LOCKED_FILE=<path>` (`1`
locked, `2` another user) locks the host for a test without locking the desktop; it can never
unlock it.

A new bitrate is changed while the stream runs; a new frame rate, sharpness or speed starts the
stream again (a fraction of a second), as on the Mac. The software encoder (x265) runs at most
60 fps at Standard sharpness.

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
