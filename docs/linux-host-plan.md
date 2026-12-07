# Linux host plan

A host for Linux (GNOME on Wayland) that the unmodified Sill app for iPhone and iPad, as the App
Store ships it, pairs with and streams from, as it does with Sill for Mac. It lives in
`LinuxHost/` of this fork, written in Rust, beside the Swift Mac host it mirrors. Started
2026-12-06 on branch `linux-host`; the work log is `docs/steps/2026-12-06-linux-host.md`.

## 1. Goal and the bar

- **The device does not change.** Sill for iPhone and iPad from the App Store connects to a Linux
  machine exactly as it connects to a Mac: Bonjour at home, an address through the user's own VPN
  (Tailscale) away, pairing by QR code or 12-digit code, then windows, the Desktop, input,
  thumbnails, the app drawer, settings, sound and clipboard. Everything the Linux host says must
  be something a 1.0 device already decodes (docs/COMPATIBILITY.md is the contract).
- **Close to Mac parity**, phased (§6). What cannot map (the Mac's menu bar, Spaces, macOS-only
  settings) is left out the way an older Mac host leaves it out: the protocol already lets a host
  not send those kinds, and devices cope.
- **Good code for an open-source fork**: one place per rule, documented types that cite the Swift
  they mirror, known-answer tests taken from `Tests/checks`, `cargo clippy -D warnings` clean, no
  `unsafe` outside the narrow FFI the system APIs need.

Non-goals: changing the iOS client; X11 sessions (GNOME 50 has none); KDE/wlroots (a later
backend can implement the same traits, §3.3); running without a logged-in GNOME session in v1.

## 2. Why this is feasible (and what was checked)

- The wire is small and fully specified in `Sources/StreamProtocol/` (about 4,000 lines of Swift,
  most of it comments): a 14-byte header (kind u8, timestamp f64 BE, length u32 BE), JSON payloads
  from Swift's default `JSONEncoder`, HEVC as hvcC-style length-prefixed NAL units plus a
  parameter-set message.
- Trust is standard crypto: TLS 1.3 only, self-signed P-256 certificates on both sides, each side
  pinning the other's SHA-256 SPKI fingerprint; pairing proofs are PBKDF2-HMAC-SHA256 and
  HMAC-SHA256 with published test vectors (Tests/checks/protocol/main.swift §PairingProof).
- GNOME's own remote-desktop daemon uses two private Mutter D-Bus APIs that give a session process,
  without a portal prompt, everything the Mac host gets from ScreenCaptureKit and CGEvent:
  `org.gnome.Mutter.ScreenCast` (record a window, a monitor, or a **virtual monitor** of any size)
  and `org.gnome.Mutter.RemoteDesktop` (absolute pointer, buttons, smooth scroll, keysyms and
  keycodes, touch, clipboard). Frames arrive as PipeWire streams.
- HEVC encoders through GStreamer: NVENC (`nvh265enc`) on NVIDIA, VA-API (`vah265enc`) on Intel
  and AMD, and `x265enc` as the software fallback.

## 3. Architecture

### 3.1 Crates

```
LinuxHost/
  Cargo.toml                 workspace
  crates/
    sill-protocol/           the wire: pure Rust, no I/O. Mirrors Sources/StreamProtocol/.
    sill-host/               the host library and the `sill-linux` binary.
  gnome-extension/           sill-linux@sill: window list and window commands over D-Bus.
  packaging/                 systemd user unit, .desktop, install script.
```

- **sill-protocol** is the contract and is tested hardest: framing, every kind and payload,
  identities (SPKI, Mac ID, base64url, the self-signed certificate), pairing (code, proofs,
  recognition tag, pair link), version parsing, device gate. Every type's doc comment names the
  Swift type it mirrors so a reviewer can diff them. JSON goes through serde with field names and
  enum shapes matched to Swift's synthesized `Codable` (§4.2).
- **sill-host** owns everything with I/O: identity store, TLS doors, Bonjour (Avahi over D-Bus),
  the session state machine, capture, encode, input, windows, apps, audio, clipboard, settings.

### 3.2 Runtime shape

One tokio runtime. Per connection: a reader task and a writer task joined by a bounded channel
(frames are dropped before they queue, as the Mac host does: latency beats quality). One
`Coordinator` task owns the shared state (catalog of windows, what streams, who is connected) and
talks to the capture/encode pipeline through channels. GStreamer runs its own threads; its
appsink callback hands encoded access units to the coordinator through a one-slot mailbox (the
Mac's `EncoderMailbox`).

### 3.3 System backends behind traits

| Trait (sill-host) | Mac host equivalent | Linux implementation |
|---|---|---|
| `WindowCatalog` | WindowCatalog / CGWindowList | GNOME Shell extension over D-Bus (Wayland gives clients no window list) |
| `Capture` | ScreenCaptureKit | Mutter ScreenCast → PipeWire fd → GStreamer `pipewiresrc` |
| `Encoder` | VideoToolbox HEVC | GStreamer `nvh265enc` (zero-latency, no B-frames), `x265enc` fallback |
| `InputInjector` | CGEvent | Mutter RemoteDesktop session tied to the capture stream |
| `InstalledApps` | NSWorkspace | XDG `.desktop` files + icon theme lookup |
| `Audio` | ScreenCaptureKit audio + AAC-ELD | PipeWire sink monitor → fdk-aac AAC-ELD (GStreamer `fdkaacenc`) |
| `Clipboard` | NSPasteboard | Mutter RemoteDesktop selection API |
| `Discovery` | NWListener Bonjour | Avahi D-Bus (`org.freedesktop.Avahi`) |
| `PairingUi` | Pairing window | terminal QR + code first; GNOME extension panel later |

Each trait has a fake used by tests, so the session machine is tested end to end over loopback TLS
with a Rust test device, no GNOME needed (`SILL_TEST_` hooks mirror the Mac host's where they
apply).

### 3.4 Identity and state on disk

`$XDG_CONFIG_HOME/sill-linux/` (mode 0700): `identity.key` (the P-256 private key, PKCS#8, 0600),
`devices.json` (paired devices: fingerprint, name, model, paired-at), `recognition.key` (32 bytes),
`config.toml` (name, ports, toggles). The certificate is regenerated from the key at start (new
serial and CN each time, same fingerprint), as `SelfSignedCertificate.make` does.

## 4. The wire, as the Linux host must speak it

### 4.1 Doors

- **Home door**: TLS on an ephemeral TCP port, advertised as `_sill._tcp` with TXT `r` (recognition
  tag, fresh nonce every registration) and `p` (`1` require pairing, `0` open). ALPNs offered: `sill/1`
  and `sill-pair/1`, always both.
- **Remote door**: TLS on `remotePort` (default 7455) on the VPN interface addresses (Tailscale's
  100.x and fd7a: ranges) when Remote Access is on; same ALPNs, pairing only by QR or code.
- SNI is always `sill`; the host ignores it. TLS 1.3 only, no tickets or resumption, client
  certificate required; trust decided entirely by the pinned fingerprint (P-256 only).

### 4.2 JSON shapes (Swift `JSONEncoder` defaults)

- Optional fields that are `nil` are left out; unknown fields are ignored by the device.
- Enums with associated values use Swift's synthesized form: `StreamSource.window(7)` is
  `{"window":{"_0":7}}`, `.desktop` is `{"desktop":{}}`. String-raw enums are their raw value.
- Data is never in JSON except as base64 strings the types say (`SignedMacInfo`), and `info` is
  signed over its exact bytes.
- `Double` timestamps: seconds since 1970 (`issuedAt`) or the header's f64.

### 4.3 A session, in order

1. Device dials, TLS with `sill/1`. Host admits a paired key (or any key when pairing is not
   required at home).
2. Device sends kind 23 hello. Host runs the device gate (floor "0" today) and, if refused, sends
   kind 22 `update` and closes.
3. Host sends: kind 18 signed Mac info; kind 2 window list (`macName`, `windows`, `active`,
   `launchID`, `hostVersion`, `protocol`, plus `gestures`/`clipboard`/`keyRepeat` as implemented);
   kind 16 host settings within 2 s of the first list; kind 5 app list; kind 4 icons; kind 3
   thumbnails every second or two.
4. Device sends kind 9 viewport and kind 6 select source. Host starts capture of that source sized
   to the viewport, sends kind 0 parameter sets then kind 1 frames; kind 13 ticks keep Wi-Fi awake.
5. Device sends input (8), pings (10, echoed as 11), stats (12), window commands (15), settings
   changes (17), keyframe requests (44), gestures (28), clipboard (32).
6. Either side closes; a host that closes on purpose sends kind 22 first.

### 4.4 Pairing (`sill-pair/1`)

Exactly one kind 19 from the device, one kind 20 back, then close. Methods `qr` and `code` at both
doors, `ask`/`cancel` at home. Typed path key: PBKDF2-HMAC-SHA256(code digits, "sill-pair-v1" ‖
fp_mac, 600,000, 32). Five wrong tries close the window; a window lasts 5 minutes.

## 5. Decisions

- **Rust**, not Swift-on-Linux: the Mac host is built on Network.framework, ScreenCaptureKit,
  VideoToolbox and Security, none of which exist on Linux, so little would be shared; Rust gives
  rustls with custom verifiers for pinned self-signed keys, zbus for D-Bus, gstreamer-rs, and
  memory safety for a network-facing daemon. The Swift `StreamProtocol` stays the source of truth;
  `sill-protocol` mirrors it and is checked against its vectors.
- **GNOME first** via Mutter's private APIs, the same ones gnome-remote-desktop uses, so no
  permission prompt per session. A portal backend (xdg-desktop-portal ScreenCast/RemoteDesktop)
  can come later for other desktops.
- The Linux host identifies itself honestly: `hostVersion` is the Linux host's own version, and
  `macName` is the machine's name. Where the device says "Mac", that is the device's wording.
- Upstream conventions (CLAUDE.md "Conventions": Swift and Apple frameworks only) govern the Mac
  and iOS code; `LinuxHost/` is its own Rust project with its own rules (LinuxHost/README.md).

## 6. Milestones

Each item lands as its own commit with tests and doc updates. Checked items are done.

### M0 — foundations
- [x] Branch, this plan, the step file
- [x] Cargo workspace, CI-quality lints (fmt, clippy -D warnings), README for LinuxHost
- [x] sill-protocol: framing (header, kinds, caps, reader), ParameterSets, ImageBlob, Annex B conversion
- [x] sill-protocol: Base64URL, SPKI DER/fingerprint, Mac ID, self-signed certificate, signed MacInfo
- [x] sill-protocol: pairing code (Damm), proofs, recognition tag, pair link — with upstream vectors
- [x] sill-protocol: JSON payloads for kinds 2, 5–9, 12, 15–17, 19, 20, 22, 23, 28, 32 with Swift-shaped serde (menus, pointer, audio later)
- [x] sill-protocol: SillVersion (the device gate itself lives in the host)

### M1 — pair and talk (no picture yet)
- [x] Identity store and paired-device store (`store.rs`), `config.toml` (`config.rs`)
- [x] Pinned mutual TLS 1.3 configs (`tls.rs`; rustls + aws-lc-rs, ALPN-aware trust via LazyConfigAcceptor)
- [x] Pairing window and ask rules (`pairing.rs`, pure, ported with their tests)
- [x] Doors: listeners, origin policy, admission by ALPN and key, pairing connections (`door.rs`, `origin.rs`)
- [x] Avahi registration with `r` and `p` (`discovery.rs`)
- [x] Pairing window: code + QR in the terminal and a desktop notification, `qr`/`code`/`ask`/`cancel`, tries and expiry; `sill-linux pair` over D-Bus (`host.rs`, `ui.rs`, `control.rs`)
- [x] Session: hello, catalog (2, 16, 18, 4, 5), ping/pong, ticks, settings changes, frame pacing, goodbye (`session.rs`, `coordinator.rs`)
- [x] Rust test device: pairs (ask → typed code) and runs a session against the host over loopback (`tests/loopback.rs`)
- [x] **iPhone test 1**: the App Store app finds, pairs and shows the window list (2026-12-07)

### M2 — first picture
- [x] Mutter ScreenCast + RemoteDesktop linked session: monitor, window, virtual monitor (`mutter.rs`)
- [x] GStreamer pipeline: pipewiresrc → nvh265enc / vah265enc / x265enc → access units → kinds 0/1 (`capture.rs`, `screen.rs`)
- [x] Keyframe on demand (kind 44, new viewer, re-asked if unanswered), the Mac's frame pacing, running stream in kind 16 (`coordinator.rs`)
- [x] `sill-linux check-video [--dump FILE]`; a fake screen and a real GNOME test through a session (`tests/loopback.rs`)
- [x] The Desktop's stops: every monitor (primary first, then left to right), then the Virtual Desktop sized to the device (`virtual_desktop`, off by default; the top-bar menu's switch); kind 47 steps; the list's `desktopDisplays`, `desktopDisplay`, `desktopDisplayNames`, `desktopVirtual` (`displays.rs`, `mutter::displays`)
- [x] **iPhone test 2**: the Desktop streams (2026-12-07)

### M3 — input
- [x] Mutter RemoteDesktop: pointer, buttons, finger scrolling with its finish, keys, typed text including Unicode (`input.rs`, `keys.rs`)
- [x] Positions as fractions of the stream; ⌘ → Control (`[input] command_key`); keys let go on leaving or a silent link
- [x] `scripts/headless-test.sh`: a private headless GNOME Shell and a GTK probe window; click, text, keys and scrolling checked end to end
- [ ] **iPhone test 3**: use the Desktop from the phone

### M4 — windows
- [x] GNOME Shell extension: list, focus, close, minimize, fullscreen, maximize, move/resize, launch, over D-Bus (`gnome-extension/`, client `shell.rs`; `sill-linux extension install`)
- [x] Window catalog → kind 2 (`desktop.rs`, stable `u32` IDs); per-window capture cropped to the frame, restarted on a resize; kind 15 (close, minimize, full screen); a picked window comes forward
- [x] Thumbnails (kind 3): the Mac's cadence (2 s changed or streamed, 6 s otherwise), 208×132 box, JPEG 60; scaled on the GPU by the extension (`thumbnails.rs`)
- [x] Window sized to the device's panel at its text scale (Mac's WindowSizer), put back when it stops streaming or the host quits, unless someone resized it meanwhile (`fit.rs`)
- [x] App list (kind 5) and 64 px icons (kind 4) from desktop entries and the icon theme (`apps.rs`, SVG through resvg); looked for again when a device joins after a minute
- [x] Launch (kind 7): the app's first new window streams to the device that asked

### M5 — parity features
- [x] Host settings (16/17): quality, sharpness (Standard scales down), frame rate (fastest device, held to the refresh rate), Prioritize speed; Send Audio kept with a note until sound (`quality.rs`)
- [x] Clipboard (32) via Mutter's remote-desktop clipboard, text both ways, the Mac's rules (`clipboard.rs`); closed while the screen is locked
- [x] Sound (43) AAC-ELD from the PipeWire monitor (`sound.rs`): `pulsesrc @DEFAULT_MONITOR@` → 512-frame blocks (gaps start a segment) → the `fdk-aac` crate behind the cargo feature `sound`, off by default (decided 2026-12-07) → one packet a message, stamped with its first decoded sample, the epoch's format first; while Send Audio is on, something streams, the screen is unlocked and a device plays AAC-ELD. Without the feature the devices' Settings say this build has no sound. Checked: unit tests and an ignored loopback test reading the real monitor; not yet heard on an iPhone
- [x] The pointer drawn on devices: left out of the picture, its shape (14) and where it is (26) by the Mac's rules, through extension version 2 (`pointer.rs`); gestures (28) as GNOME's overview, app grid, workspaces and a Show Desktop (`gesture.rs`); held keys repeat (Wayland clients) and stop when a device goes quiet, checked end to end
- [x] Remote door (`remote.rs`): runs while Remote Access is on or a pairing window opened here is up, never another port, retried every 30 s; `remoteOff`/`internetOff`/`busy`; kind 18 with the addresses (`reach.rs`: MagicDNS from tailscaled, VPN, LAN, and with the internet switch the address name, NAT-PMP router address, a stable IPv6), sent again when it changes; `sill-linux remote on|off|internet|address-name` (D-Bus or `config.toml`); the strict address parser (`sill-protocol::address`, the Swift table)
- [x] Locked screen (`lock.rs`, `console.rs`): the Mac's three readings from logind (`Active`, `LockedHint`) and GNOME's screen shield, an unknown counting as locked, the 2 s settle; the list without windows saying `locked`/`offConsole`, a window giving way to the Desktop (a still that says why, `Pipeline::still`: GNOME Shell stops every capture and remote input at its lock screen) and coming back after the unlock; no thumbnails, icons, apps, clipboard, pointer, gestures, launches; no input; the pairing ask answers `locked`; the gate in each session's reader and writer; `SILL_TEST_LOCKED_FILE`

### M6 — ship
- [x] systemd user service, install script, docs for users: `sill-linux install|open|uninstall` (`service.rs`), the top-bar menu (extension version 3, `indicator.js`), LinuxHost/README.md
- [ ] Packaging (deb or a release tarball), CI workflow for LinuxHost

## 7. Open questions

1. Name for the fork's Linux host when published ("Sill for Linux" needs the Sill author's blessing
   since it is their name; otherwise a neutral name with "compatible with Sill").
2. Upstream contribution vs. a standing fork: the code is separate (`LinuxHost/`), so either works.
