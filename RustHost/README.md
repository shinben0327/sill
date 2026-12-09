# Sill Linux host

A host for **GNOME on Wayland** that the Sill app for iPhone and iPad connects to as it connects
to Sill for Mac: find it at home or through your own VPN, pair it with a QR code or a 12-digit
code, then stream the desktop or single windows and use them from the device.

> **Unofficial.** This Linux host is a community port and is not made, endorsed or supported by
> the makers of Sill. Report its problems here, not to Sill's support. The iOS app is used as
> released, unmodified.

> **The Windows host** (`crates/sill-windows`) shares this directory's core: building, installing
> and checking it are in [docs/windows-setup.md](../docs/windows-setup.md).

> Status: early development, used daily on one machine. Pairing, streaming the monitor or a
> single window (sized to the device and put back afterwards), input (pointer, scrolling, keys,
> typed text, held keys repeating), the pointer drawn on the device with its shape, trackpad
> gestures, a window's buttons, thumbnails, the installed apps with their icons, host settings,
> the clipboard, Remote Access (through Tailscale or another VPN) and the locked screen work.
> More than one monitor, the Virtual Desktop and sound (an optional build feature) work too. Not
> yet: the app menus. The design and its checklist are in [docs/linux-host-plan.md](../docs/linux-host-plan.md); the findings along
> the way in [docs/steps/2026-12-06-linux-host.md](../docs/steps/2026-12-06-linux-host.md).

## Quick start

```
# 1. Build dependencies (Ubuntu/Debian; see Requirements for Fedora and Arch)
sudo apt install build-essential pkg-config libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
    gstreamer1.0-pipewire gstreamer1.0-plugins-bad avahi-daemon

# 2. Build and install `sill-linux` into ~/.cargo/bin (on your PATH with rustup); add
#    `--features sound` to send the computer's sound too (see Sound, below)
cargo install --locked --path crates/sill-linux

# 3. Set it up as an app: the GNOME Shell extension (windows, gestures, the top-bar icon), a
#    systemd user unit that runs the host, and "Sill Linux host" in the app grid
sill-linux install            # then log out and back in once, for the extension

# 4. Check that this desktop can be streamed, then start the host
sill-linux check-video
sill-linux open               # or `sill-linux run --pair` to run it in this terminal
```

The host then runs in the background, and its icon in the top bar is its menu, as Sill's menu
bar item is on a Mac: who is connected and what streams, **Pair iPhone or iPad…** (a window
with the code and the QR code), frame rate, quality, resolution, Prioritize Speed, Remote
Access, paired devices, Launch at Login, the log and Quit. With no host running it offers to
start it.

If `sill-linux install` says GNOME has every user extension switched off (the Extensions app's
main switch), turn it on there or run `gsettings set org.gnome.shell disable-user-extensions
false`: without the extension devices get the Desktop and the apps, but no windows, gestures or
top-bar menu.

Pairing shows a 12-digit code and a QR code (in the top-bar menu's window, or in the terminal
with `run --pair`), and a notification shows the code. In Sill on the iPhone or iPad, this computer appears under the
computers nearby; tap it and type the code, or scan the QR code with Add a Mac. Later pairings:
`sill-linux pair` while the host runs. `sill-linux devices` lists paired devices and
`sill-linux remove <name>` unpairs one. Without installing, `cargo run --release -- <command>`
does the same from this directory.

### Run it at login

The top-bar menu's **Launch at Login** enables the unit (`systemctl --user enable
sill-linux.service`); `journalctl --user -u sill-linux -f` shows its log. `sill-linux uninstall`
removes the unit and the app grid entry. `packaging/sill-linux.service` is the same unit for
packagers (it expects the binary in `~/.cargo/bin`).

### Things to try from the device

- The window list and its thumbnails; tap a window to stream it (sized to the device's screen,
  put back when it stops), or the Desktop button for the whole monitor.
- With two monitors or the Virtual Desktop on (the top-bar menu), tap the Desktop button while
  the Desktop streams: it steps to the next monitor, then the Virtual Desktop, then back.
- Tap, drag, two-finger scroll, the keyboard (⌘ is Control by default), held keys repeating.
- Three- and four-finger gestures: the overview, workspaces, the app grid (see below).
- A window's long-press menu: close, minimize, full screen.
- The Apps drawer: open apps, and All apps to launch one; its first window streams.
- Settings: quality, sharpness, frame rate, Prioritize speed, the Virtual Desktop, Send Audio
  (with a build that has sound).
- Copy on one side, paste on the other (Share Clipboard on the device).
- Lock the computer: the picture says it is locked; unlock it and the window comes back.
- Away from home over Tailscale, once `sill-linux remote on` (see Remote Access).

## Layout

| Path | What |
|---|---|
| `crates/sill-protocol/` | The wire in pure Rust (no I/O): framing, payloads, identities, pairing. Mirrors `Sources/StreamProtocol/` and carries its known-answer tests. |
| `crates/sill-core/` | The host without an operating system: trust, doors, sessions, the coordinator, settings, the Mac's rules, and the traits a platform implements. |
| `crates/sill-media/` | Encoding through GStreamer: the HEVC pipeline and AAC-ELD sound (feature `sound`). |
| `crates/sill-linux/` | The GNOME platform (Mutter, the extension's client, Avahi, D-Bus control, systemd) and the `sill-linux` binary. |
| `gnome-extension/` | The GNOME Shell extension: windows, the pointer, gestures ([its README](gnome-extension/README.md)). |
| `scripts/` | The headless GNOME test harness and its probe window. |
| `packaging/` | A systemd user unit. |

## Requirements

- GNOME 46 to 50 on Wayland (Mutter's ScreenCast and RemoteDesktop D-Bus APIs), PipeWire and
  Avahi. Developed on Ubuntu 26.04 with GNOME 50, tested on Ubuntu 24.04's GNOME 46 in a
  container (`scripts/container-test.sh`); other desktops are not supported.
- Rust 1.85 or newer, a C compiler, `pkg-config` and the GStreamer development files (the TLS
  library, aws-lc-rs, builds C code; on some platforms it also wants `cmake`).
- GStreamer 1.24+ with `pipewiresrc` and an HEVC encoder: `nvh265enc` on NVIDIA or `vah265enc`
  on Intel/AMD (plugins-bad), or `x265enc` in software (plugins-ugly). Encoders are GStreamer
  plugins loaded at run time; `x265enc` is GPL, and NVENC needs NVIDIA's driver. The host binary
  stays Apache-2.0 either way.
- The GNOME Shell extension, for windows, the pointer's shape and gestures: `sill-linux extension
  install`, then log out and in once (again after an update that raises its version). Without it
  devices see the Desktop and no windows, and the pointer is drawn into the picture.

| | Build | Run |
|---|---|---|
| Ubuntu, Debian | `build-essential pkg-config libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev` | `gstreamer1.0-pipewire gstreamer1.0-plugins-bad` (`gstreamer1.0-plugins-ugly` for x265), `avahi-daemon` |
| Fedora | `gcc pkgconf-pkg-config gstreamer1-devel gstreamer1-plugins-base-devel` | `pipewire-gstreamer gstreamer1-plugins-bad-free` (x265 from RPM Fusion), `avahi` |
| Arch | `base-devel gstreamer gst-plugins-base` | `gst-plugin-pipewire gst-plugins-bad` (`gst-plugins-ugly` for x265), `avahi` |

### Network

Devices find the host with Bonjour (mDNS, UDP 5353) and connect to its home port, which is any
free port unless `sill-linux run --port <n>` fixes one; Remote Access listens on TCP 7455. With a
firewall on (Ubuntu's `ufw` is off by default), allow them, for example:

```
sudo ufw allow 5353/udp
sudo ufw allow 7454/tcp      # and run the host with --port 7454
sudo ufw allow 7455/tcp      # only for Remote Access, best only on the VPN's interface
```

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
scripts/container-test.sh 24.04              # build and every test on another Ubuntu, in Docker
```

`scripts/headless-test.sh` starts `gnome-shell --headless` with a 1280×800 virtual monitor on a
private session bus, opens a GTK window that logs what reaches it (`scripts/input-probe.py`), and
runs the `--ignored` tests against it, with this checkout's GNOME Shell extension installed in
its private settings: nothing shows on your screen, your mouse and keyboard are not touched, and
your own extensions and settings are left alone.

`scripts/container-test.sh 24.04|26.04` does the build, `cargo test` and the headless tests in a
Docker container of that Ubuntu release, with its own GNOME Shell, Mutter, PipeWire and
GStreamer: how GNOME versions other than this machine's are tested. The image is built on first
use (a few minutes); output goes to `target/container-<release>/`.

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
virtual_desktop = false    # the Desktop's last stop: a monitor made at the device's size

[stream]
max_fps = 60               # 60 or 120; held to the fastest device and the monitor's refresh rate
bitrate = 15000000         # bits per second at 60 fps (120 fps gets twice as many)
capture_scale = 2.0        # 2: the screen's own pixels ("Retina"); 1: one per logical pixel ("Standard")
prioritize_speed = false   # the encoder's fastest preset
send_audio = false         # Send Audio: the computer's sound on devices (a build with sound)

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

While the screen is locked, devices see nothing of this session: the window list loses its
windows (the app's drawer says the computer is locked), a streamed window gives way to the
Desktop, which shows a dark picture saying the computer is locked (or that another user is on
its screen), and thumbnails, icons, the app list, the clipboard, the pointer, gestures and app
launches stop. About two seconds after the unlock everything comes back, and the window that
streamed at the lock streams again.

Unlike a Mac, the lock screen itself cannot be shown or typed at from a device: GNOME Shell
stops every screen capture and remote input session while it is locked (only a headless GNOME
Shell is spared), so unlock it at the computer.

The host reads logind (`LockedHint`, and whether its session has the seat) and GNOME Shell's
screen shield; one that cannot be read counts as locked. `SILL_TEST_LOCKED_FILE=<path>` (`1`
locked, `2` another user) locks the host for a test without locking the desktop; it can never
unlock it.

A new bitrate is changed while the stream runs; a new frame rate, sharpness or speed starts the
stream again (a fraction of a second), as on the Mac. The software encoder (x265) runs at most
60 fps at Standard sharpness.

`SILL_LINUX_ENCODER=nvenc|vaapi|x265` forces a video encoder; `RUST_LOG=sill_core=debug,sill_linux=debug` logs more.

For tests only: `SILL_TEST_LOCKED_FILE` (above), and in debug builds `SILL_TEST_ASK_AS_DEVICE`,
which judges pairing asks from this machine as a device's (as `SILL_TEST_ASK_AS_DEVICE` on the
Mac).

### Sound

Built with `--features sound`, the host sends what the computer's speakers play (PipeWire's
monitor of the default output) to devices whose Send Audio is on, as AAC-ELD, the only codec the
iOS app plays. Turn Send Audio on in the top-bar menu or a device's Settings; each device's Mute is
its own. It needs a C++ compiler (the encoder is built from source) and PipeWire's PulseAudio
service (`pipewire-pulse`, standard on GNOME).

The encoder is the Fraunhofer FDK AAC library (through the `fdk-aac` crate, which builds it from
its bundled source). That library is under the
[Software License for The Fraunhofer FDK AAC Codec Library](https://github.com/mstorsjo/fdk-aac/blob/master/NOTICE),
not Apache-2.0: it may be redistributed, but it grants no patent license for AAC, and some
distributions class it as non-free. That is why the feature is off by default: build it for
yourself, and think twice before distributing binaries built with it.

## Security

- Every session is TLS 1.3 with both keys pinned. At home only paired devices get a session
  unless `require_pairing = false`; from away (Remote Access) only paired devices, always.
- Pairing needs the code shown on this computer (typed, or in the QR code), within five minutes
  and five tries. A device asking to pair from the network only makes the host show its code.
- A paired device can see the screen, type and click, use the clipboard (if shared), launch apps
  and close, minimize or arrange windows: what a person at the computer can do in this session.
  `sill-linux remove` revokes one.
- The host's D-Bus control (`sill-linux pair`, `remote`, `cancel`) is on the session bus, so
  only your own processes reach it. The identity and pairing keys are in
  `$XDG_CONFIG_HOME/sill-linux/` with mode 0600 and are never logged.

## Known limitations

- The lock screen cannot be shown on or unlocked from a device (GNOME stops screen capture and
  remote input while locked); unlock at the computer.
- The app menus are not there yet. Sound is the whole desktop's, never a single app's.
- GNOME shows its screen-sharing indicator while a device streams or shares the clipboard.
- Another user's session (fast user switching) is never shown, as on a Mac by default.

## Troubleshooting

- **`sill-linux: command not found`**: install it (`cargo install --locked --path
  crates/sill-linux`, into `~/.cargo/bin`), or use `cargo run --release -- <command>` here.
- **The device doesn't list the computer**: check `avahi-daemon` runs and the firewall (above);
  both must be on the same network, or use Remote Access.
- **No windows on the device, only the Desktop**: the extension isn't active; run
  `sill-linux extension status`, and log out and in after installing it.
- **A black or frozen picture**: `sill-linux check-video` says which encoder runs and why;
  `SILL_LINUX_ENCODER=x265` forces the software one. `RUST_LOG=sill_core=debug,sill_linux=debug` logs more.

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

Apache-2.0, as the rest of the repository. This directory is a derived work of
[Sill](https://github.com/Saffsanity/sill) (the wire format and policies mirror its Swift
sources); see the repository's LICENSE. The GNOME Shell extension (`gnome-extension/`) is under
Apache-2.0 OR GPL-2.0-or-later, for GNOME's sake (its README says why). A build with the `sound`
feature also contains the Fraunhofer FDK AAC library, under its own license (see Sound).
