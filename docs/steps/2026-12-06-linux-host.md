**Linux host: the unmodified Sill app for iPhone and iPad, served by a Rust host on GNOME/Wayland**

Branch `linux-host`, begun 2026-12-06. Plan and milestone checklist: docs/linux-host-plan.md.

## Log

### 2026-12-06
- Read the wire (Sources/StreamProtocol), the compatibility floor and the Mac host's session code;
  wrote docs/linux-host-plan.md. Decided Rust + Mutter's private ScreenCast/RemoteDesktop APIs.
- Development machine: Ubuntu 26.04, GNOME 50 (Wayland only), an NVIDIA GPU, `nvh265enc` and `pipewiresrc`
  present; GStreamer *development* headers are not installed yet (needed from M2:
  `libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev`).

### 2026-12-06 — M1 built (waiting for the iPhone test)
- `sill-host`: store, config, TLS (rustls + aws-lc-rs: the post-quantum hybrid key exchange that
  current iOS offers, X25519 otherwise), origin policy, doors, pairing window, sessions,
  coordinator, Avahi advertising, D-Bus control (`io.github.shinben0327.SillLinux`), terminal QR.
- Ran for real: Avahi registers the host's name as `_sill._tcp`; `busctl --user call … OpenPairing`
  shows a code and QR. `avahi-browse` (avahi-utils) is not installed here.
- rustls's client-certificate verifier cannot see the ALPN, so the door reads the ClientHello
  first (LazyConfigAcceptor) and builds a per-connection config whose verifier knows it.
- `WindowList.launchID` is a per-launch UUID, not the kind 7 answer (first read wrong; fixed).

### 2026-12-06 — M2 built (the Desktop streams; waiting for the iPhone)
- `mutter.rs`: one D-Bus connection holds a linked RemoteDesktop + ScreenCast session (Mutter
  exports session objects to their creator only, which is why `gdbus introspect` from another
  connection showed empty nodes). `RecordMonitor("")` is the primary monitor; `RecordVirtual`
  makes a monitor whose size is what the PipeWire consumer's caps ask for. No permission prompt.
- `capture.rs`: pipewiresrc → leaky queue(1) → nvh265enc (p1, ultra-low-latency, CBR, no
  B-frames, no lookahead, infinite GOP, ~1 frame VBV) → h265parse (config-interval -1) → appsink
  (2 buffers, drop). NVENC takes Mutter's BGRA directly; VA-API and x265 get a videoconvert.
  `SILL_LINUX_ENCODER=nvenc|vaapi|x265` forces one.
- `sill-linux check-video` measured here: monitor 2560×1600 first frame ~200 ms after start,
  virtual 1180×820 ~170 ms; a keyframe request is answered on the next frame. `--dump` rebuilds
  Annex B from kinds 0/1 as a device does; GStreamer's nvh265dec decodes it (Main profile).
- `tests/loopback.rs`: a fake screen checks kind 0 → keyframe → deltas, kind 44, stop on None and
  on the last device leaving; `--ignored` runs the same through Mutter and NVENC.
- Building needs the GStreamer -dev packages (`libgstreamer1.0-dev
  libgstreamer-plugins-base1.0-dev`) for their pkg-config files.

### 2026-12-06 — M3 built (input; waiting for the iPhone)
- `keys.rs` (pure): HID usage → evdev (Linux's own hid-input table); a shortcut's flags become
  modifier keys pressed around the key and released after it (Linux events carry no flags),
  reference-counted with modifier keys a device holds; the Mac's let-go rules; ⌘ → Control by
  default (`[input] command_key = "super"` for the other way).
- `input.rs`: pointer at stream pixels, buttons counted once, finger scrolling with
  `FINISH` at the gesture's end and the device's own momentum not sent (GTK coasts itself:
  measured `KINETIC` after a finish), continuous scrolling outside gestures; a task applies
  actions in order and lets go of a silent device's keys after 1 s (Wayland clients repeat a held
  key until its up). The window list now says `keyRepeat: 1`.
- `scripts/headless-test.sh`: `gnome-shell --headless --virtual-monitor 1280x800` on a bare
  private session bus with a key-file settings backend, plus `scripts/input-probe.py`; nothing
  appears on the developer's screen and their input is untouched. Both GNOME tests pass there.

### 2026-12-06 — M4 started: the window service
- `gnome-extension/sill-linux@shinben0327.github.io`: exports `io.github.shinben0327.SillLinux.Shell1`
  (ListWindows aa{sv} front to back, Activate, Close, Minimize, SetFullscreen, SetMaximized,
  MoveResize, LaunchApp, signal WindowsChanged settled at 100 ms, property Version = 1). Windows
  are named by `Meta.Window.get_id()`, the ID `RecordWindow` takes. Written against Mutter 18's
  typelib (checked with GIRepository: `maximize()`/`unmaximize()` take no flags now).
- `shell.rs`: zbus client, `ShellWindow` parsing, and `install` (files embedded with
  `include_str!`, written to `$XDG_DATA_HOME/gnome-shell/extensions`, enabled; a new extension
  loads at the next login on Wayland).
- Not done yet: running it in the headless shell (`XDG_DATA_HOME` + `enabled-extensions` in the
  harness's key file), the `sill-linux extension install` command, and wiring windows into kind 2.

### 2026-12-07 — M4: windows stream
- The harness installs this checkout's extension (private `XDG_DATA_HOME`, `enabled-extensions` in
  its key file); the extension loaded on the first try and lists the probe window.
- `desktop.rs`: `Desktop` became an async backend (watch a list, act on a window, launch) with
  `GnomeDesktop` over the extension; `Catalog` numbers windows 1, 2, 3… for the wire (Mutter's IDs
  are `u64`), never reusing a number while the host runs.
- The coordinator: kind 2 lists windows; picking one brings it forward and streams it; kind 15
  closes, minimizes or toggles full screen; the streamed window closing stops the stream; kind 7
  launches and streams the app's first new window to the device that asked (30 s).
- Window streams are cropped to the frame and restarted 300 ms after a resize settles; the input
  task maps positions past the crop's origin. `sill-linux check-video --window ID` and
  `sill-linux extension install|status`.
- Tests: a fake desktop end to end (list, pick, command, close, launch), and
  `the_gnome_windows_are_listed_streamed_and_commanded` in the headless shell (list, stream,
  click at a quarter point, full screen off, the stream follows the new size, a click inside the
  cropped frame lands, full screen on). The harness now runs the GNOME tests one at a time.

### 2026-12-07 — M4: the installed apps
- `apps.rs`: desktop entries from `$XDG_DATA_HOME` and `$XDG_DATA_DIRS` (the first file with an ID
  wins, a hidden user copy hides a system app; `NoDisplay`, `Hidden`, `OnlyShowIn`/`NotShowIn`
  against `$XDG_CURRENT_DESKTOP`, `TryExec`; localized `Name`), sorted by name; icons through the
  theme chain (gsettings' theme, its `Inherits`, hicolor, pixmaps), any context folder, the
  smallest PNG of at least 64 px else an SVG, rendered to 64 px PNGs with resvg/tiny-skia (pure
  Rust, no system library). On the development machine: 81 apps, 80 with icons, 110–190 ms.
- The coordinator looks at start and again when a device joins after a minute; new icons and a
  changed list go to every device. `sill-linux apps [--icons DIR]` shows what devices get.

### 2026-12-07 — M4: thumbnails
- The extension's `Thumbnail(id, w, h)` scales the window on the GPU (Cogl offscreen, mipmaps,
  frame cropped by texture coordinates) and returns a small PNG; `thumbnails.rs` keeps the Mac's
  cadence and box and makes the JPEG (jpeg-encoder, pure Rust). A pass runs every 2 s while a
  device is connected, one window after another in a task; a joining device gets every
  thumbnail at once.

### 2026-12-07 — M4 done: windows sized to the device
- `fit.rs` (pure): the panel divided by the viewport's text scale; full screen and no scale leave
  windows alone; the frame before the first fit is kept across refits (a rotation); the size the
  window took is learned from the next lists; at the end the window gets its own size back, its
  old place unless it was moved, maximized again if it was; a window someone resized meanwhile is
  left. The coordinator fits on a pick and on a new viewport, puts back on a switch, on nothing
  streaming, and on quitting (`Event::Shutdown`, awaited, a second per window at most).
- The extension's `MoveResize` keeps the frame on its monitor's work area.
- Tested with a fake desktop (fit, put back on a switch and on quit) and in the headless shell
  (the probe sized to 500×300, then back to 364×85 when nothing streams).

### 2026-12-07 — M5: host settings
- `quality.rs` (pure, the Mac's `streamRate`, `streamBitrate`, `CaptureScale.effective`,
  `restartNeeded`): the frame rate is the settings' cap held to the fastest device's viewport
  `fps` (60 for one that says none, never under 24), then to the monitor's refresh rate (from
  Mutter's current mode) and to 60 in software; the bitrate knob is per 60 fps; Standard on a
  HiDPI source scales it down (`videoscale`, stretched, never letterboxed, after the leaky
  queue); software runs Standard.
- The coordinator re-decides on a settings change, a new viewport and a device leaving: a new
  bitrate is set live (NVENC takes it), anything else restarts the stream once. Input positions
  land in the source's pixels (`Running::input_size`), not the scaled-down ones.
- "Prioritize speed" picks each encoder's fastest preset (NVENC p1, VA-API target-usage 7, x265
  ultrafast); off, a better one with the same zero-delay settings (p3, 4, superfast).
- kind 16 now reports what runs (the held rate, the real bitrate) and an `audioNote`.
- Tested: a fake screen sees the bitrate change live and Standard, then a 120 fps device, restart
  it; in the headless shell set to 125 %, `check-video --standard` sends 1024×640 for 1280×800.

### 2026-12-07 — M5: the clipboard
- `clipboard.rs`: the Mac's `ClipboardPolicy` (subscribe/set/stop, four a second, stop never
  refused, text only, 256 KiB) and a `Hub` that keeps the subscribers; the coordinator only sends
  what it returns. `share_clipboard` in the settings (on by default, as on the Mac) decides the
  window lists' `clipboard: 1`.
- The desktop's side (`GnomeBoard`) is a Mutter remote-desktop session with no screen
  (`mutter::ClipboardSession`), open from the first subscriber to the last: `EnableClipboard`;
  `SelectionOwnerChanged` says a copy (read with `SelectionRead` into a pipe, at most 256 KiB + 1,
  two seconds at most); a device's text is offered with `SetSelection` and handed over on
  `SelectionTransfer` (`SelectionWrite` + `SelectionWriteDone`). Only what is copied while a
  device shares it is sent, as on the Mac.
- Mutter sends `mime-types` as `(as)`, an array inside a tuple, not `as`: decoding it as `as`
  found nothing, and no copy was read. `session-is-owner` marks the session's own text, so it is
  never echoed back.
- Something in the shell reads a new selection at once (a transfer arrives with no app pasting).
- Tested: the hub with a fake board; two devices through the coordinator; and in the headless
  shell two clipboard sessions, one standing in for an app, pass text both ways.
- Known: a device's text and a ⌘V right after it travel on two D-Bus connections, so the paste
  could in principle reach Mutter before the new selection; not seen yet.

### 2026-12-07 — M5: sound, the wire
- `sill-protocol::audio`: kind 43's format (type 1, JSON, the cookie as standard base64) and
  packets (type 2, binary), the codec choice, with Audio.swift's checks ported (the plan's example
  byte for byte, the refusals, 2,000 damaged payloads that never panic and write back the same).
- The encoder is the open question. Devices play AAC-ELD alone, and on Linux only Fraunhofer's
  libfdk-aac makes it: GStreamer's `fdkaacenc` (Ubuntu's multiverse `gstreamer1.0-fdkaac`) or the
  `fdk-aac` crate, which builds the library from its source and has `Mpeg4EnhancedLowDelay`. FFmpeg's
  own AAC encoder and `voaacenc` make AAC-LC only. libfdk-aac's license is free but not
  GPL-compatible, and Debian files it as non-free (patents): for a project meant to be published
  that is the maintainer's call (decided below).

### 2026-12-07 — M5: the pointer, gestures, key repeat
- The pointer as the Mac does it (`pointer.rs`): with the extension, the ScreenCast stream leaves
  it out (`cursor-mode` hidden) and devices draw it. Its shape goes as kind 14 whenever it
  changes (and to a device that joins a stream); where it is goes as kind 26 to every device but
  the one moving it, only when what that device would get changed. `Control` ports
  PointerControl (who moves it: any input hands it to its device, a move of half a pixel or more
  after the 0.25 s settle of a pointer input is the desktop's, a read after a gap starts afresh),
  with its checks and a 2,000-run invariant fuzz; `Feed` keeps each device's `seen` and last
  report; the coordinator samples every 30 ms and at the stream's frame rate while the pointer
  moves over a source some device is sent. The area is the monitor's place from DisplayConfig
  (logical layout: pixels / scale, turned for a quarter-turn transform), or the streamed window's
  frame as the catalog has it now, with `on_screen` (not minimized, active workspace). Without the
  extension, and for a virtual monitor, the pointer is drawn into the frames as before.
- Extension version 2: `Pointer`, `CursorSprite` (PNG through `Shell.Screenshot.composite_to_stream`,
  hotspot and size in logical pixels from `Meta.CursorTracker.get_scale`), `WatchPointer` (per
  caller, dropped when it leaves the bus; the tracker's signals are connected only while someone
  watches) with `PointerMoved` (≤ every 8 ms) and `CursorChanged` (≤ every 50 ms), and `Gesture`.
  `EXTENSION_VERSION` is 2, so a host needs the extension reinstalled and a new login.
- Gestures (`gesture.rs`, the extension's `Gesture`): swipe up the overview, down closes it (GNOME
  has no App Exposé), left and right the neighbouring workspace, pinch the app grid, spread closes
  the grid or minimizes the workspace's windows (spread or pinch brings them back). The extension
  reads what the shell shows, so GestureChords' memory of the view it opened is not needed. Four a
  second per connection, as on the Mac; the window list says `gestures: 1` only for a desktop that
  takes them.
- Key repeat needed no new code: Wayland clients repeat a held key at the desktop's delay and rate
  (the Mac's KeyRepeat does by hand what the compositor does here), and the input task lets a
  silent device's keys go after 1 s. Now checked in the headless shell: B held a second with pings
  repeats, C held by a device that goes quiet stops.
- Tested: the fake desktop through two devices (shape, place, the driver sent nothing, `seen`
  after a hand-over, a gesture); in the headless shell the extension's moves, picture (a 24×24
  pointer, hotspot 11,12, 541 bytes of PNG) and every gesture, and the real window stream sending
  a kind 26.

### 2026-12-07 — M5: Remote Access
- The remote door's life (`remote.rs`, RemoteServer + RemoteAccess): one task listens on the
  remote port while Remote Access is on or a pairing window opened here is up (so a device can
  pair over Tailscale before Remote Access is on), never on another port, retried every 30 s with
  the Mac's log lines. A new port replaces the listener; admitted sessions carry on. Turning
  Remote Access off sends every remote session goodbye `remoteOff` (home ones untouched) and
  closes a window opened here; turning the internet switch off sends `internetOff` to those from
  the internet. At the door a paired key while Remote Access is off gets through TLS to be told
  `remoteOff`, and a ninth remote session `busy` (`door.rs`, `Host::remote_session`).
- The addresses (`reach.rs`, AddressList): Tailscale's MagicDNS name, each tunnel's IPv4 (100.64/10
  only on a tunnel) and stable IPv6, the default route's Wi-Fi or Ethernet IPv4; with the internet
  switch the address name, the router's public IPv4 (NAT-PMP, RFC 6886 §3.2: no mapping) and one
  stable global IPv6. IPv6 flags from `/proc/net/if_inet6` (temporary ones are never listed), the
  primary interface from `/proc/net/route`, container and VM bridges never picked. `via` comes from
  the interface (Linux has no service names): Tailscale, WireGuard (wg0), ZeroTier (zt…), VPN (tun0).
  Kind 18 is built from them while the door is wanted and empty otherwise; netlink (if-addrs'
  notifier, on a thread) wakes the task, which sends kind 18 to every device again when anything
  but the time changed. Pairing links name the first five, as `ParsedAddress.text` writes them.
- `sill-protocol::address`: the strict address parser, with the Swift checks' table case for case
  (and glibc `inet_aton`'s forms, refused as numbers).
- `sill-linux remote [on [--port N]|off|internet on|off|address-name NAME]`: over D-Bus to a running
  host (`RemoteStatus`, `SetRemoteAccess`, `SetInternetAccess`, `SetAddressName`), or saved to
  `config.toml`; then how it stands and the addresses in dial order.
- Tested: the parser table, the address list on the development machine's own interfaces (Wi-Fi with a
  temporary IPv6, Tailscale, a multipass bridge, docker), carrier NAT, the cap, the /proc parsers,
  tailscaled's JSON, NAT-PMP answers; over loopback a device pairs at the remote door through a
  window opened here, the door closes when the window is used, a home session gets kind 18 again
  when Remote Access turns on, a remote session is told `remoteOff` when it turns off, and a paired
  device that dials the door during a window is told `remoteOff`. A real host toggled over D-Bus
  listened on its port, listed the MagicDNS name, the Tailscale addresses and the Wi-Fi.
- Not checked: a real device connecting through Tailscale (iPhone test), and a router that answers
  NAT-PMP (this one does not).

### 2026-12-07 — M5: the locked screen
- `lock.rs` (pure, the Mac's `LockPolicy`): three readings (unlocked, screen locked, off
  console); the witnesses (logind's graphical session for this user, `Active` and `LockedHint`;
  GNOME's `org.gnome.ScreenSaver.GetActive`; the TEST ONLY file), any one saying locked winning
  and one that cannot be read counting as locked; the `Reader` (a lock at once, an unlock after
  2 s of every witness saying so, the first reading as it is); what each reading allows, what is
  withheld, each request's decision at the stricter of its arrival's reading and now, the locked
  list (no windows, clipboard or displays; `locked`, `offConsole`), the placeholder's size,
  `reconciles`, and the `Gate` (an atomic reading, off console until read).
- `console.rs` (the Mac's `SessionLock`): reads every witness afresh within 0.5 s at start, on
  logind's `PropertiesChanged`, the shield's `ActiveChanged`, GNOME Shell coming or going, a
  settle's end, every second while a device is connected (or the test file is named) and every
  30 s otherwise; sets the gate and prints the Mac's lines (worded "this computer's").
- The coordinator: at a lock the list loses its windows, a streamed window gives way to the
  Desktop (the lock screen, its pointer in the picture; off console `Target::Placeholder`, a black
  still from `videotestsrc` through the same encoder, 2 fps, no capture, no input) and is
  remembered; held keys and buttons go up for devices that may not type; a pending launch is
  forgotten; the clipboard hub closes its board. Requests are judged by `lock::decide_at`
  (refusals logged once a minute each). At the unlock the withheld icons and apps go (all of
  them to a device that joined while locked), the list, every thumbnail, then the remembered
  window as a restart (no longer raised: restarts never raise now, which also fixes a resize or a
  new frame rate bringing the window forward), else the Desktop with the pointer apart again.
- Each session's writer drops what `lock::withheld` lists whatever was queued before the
  coordinator heard; its reader stamps each message with the reading at arrival. Frames of a
  picture the reading does not allow are dropped in `captured`. The pairing ask's `unlocked` is
  the gate's (the TODO in `host.rs` is gone).
- Tested: the policy's tables (every witness combination, the settle and the flap, requests at
  each reading, the list's JSON both ways), the hub closing and reopening, and over loopback a
  paired owner and an unpaired guest through a lock with a window streaming, another user taking
  the screen, a device joining meanwhile, and the unlock (the window back, not raised; the late
  device's icons and apps; everyone typing again). The placeholder through NVENC (455-byte
  keyframe) and x265 (3,689 bytes), with a keyframe on request (`tests/placeholder.rs`, ignored:
  it needs an encoder). A real host on scratch state read the development machine's locked screen
  (`LockedHint` true, shield up) and followed the test file to off console and back.
- Not checked: an unlock seen live (the screen was locked by its owner, and is never touched by
  a test), GNOME's unlock prompt taking keys from Mutter's remote-desktop input, a fast user switch
  through GDM, and the iPhone app's cover (iPhone test).

## Learned
- The session writer sends control messages before frames (biased select), so a kind 16 or 2
  made in the same coordinator step as a keyframe reaches the device before the kind 0. Tests
  collect both kinds rather than wait for one after the other.
- Mutter sends a frame only on damage; `keepalive-time=1000` on pipewiresrc repeats the last one
  each second, so a keyframe request on a still screen is answered within a second.
- Mutter's `NotifyKeyboardKeysym` types only keysyms the current layout has; é, emoji and
  Cyrillic vanish silently on a US layout. Ctrl+Shift+U, hex, Space (GTK's and IBus's Unicode
  entry) types them; checked with both input methods.
- Mutter makes a session's virtual keyboard and pointer at their first events and loses events
  that come meanwhile: the first key, a first click, and a click right after the keyboard's first
  event. A Shift tap and a pointer nudge there and back, then 150 ms, fix it.
- Without a pointer motion the window under the pointer has no pointer focus, and scrolls and
  clicks go nowhere.
- A headless shell's Wayland socket appears after its ScreenCast interface; wait for both. With
  the developer's own settings, a fresh shell may open a modal dialog (the welcome tour) that takes focus:
  the harness uses its own settings.
- `notify::is-active` does not always fire for a window active from its first frame; the probe
  says READY on `map` instead.
- Mutter 50 streams a window as a picture of its monitor's size (1280×800 for a 364×85 window)
  with the window's buffer, client-drawn shadows included, at the top left; it offers no other
  size (a capsfilter asking for the window's size fails with "no more input formats"), sends no
  crop metadata, and keeps the size when the window resizes. Pointer positions for the stream
  are in that picture. So the host crops with `videocrop` to the frame (buffer → frame offset from
  the extension) and offsets input; a resize restarts the stream.
- Cogl journals drawing: a texture drawn into through an offscreen framebuffer reads back empty
  (only the clear shows) until `framebuffer.flush()`.
- Frames that arrive before the coordinator has processed "started" are dropped; a keyframe is
  asked for at start, so the first picture is at most one frame later.
- Swift's synthesized Codable writes `StreamSource.window(7)` as `{"window":{"_0":7}}`.
- `JSONEncoder()` leaves nil optionals out; the device ignores unknown keys.
- `SafeText.label` drops U+200D (a format character), so joined emoji split; mirrored as is.
- `Meta.CursorTracker.get_sprite()` is null in a headless shell until the pointer first crosses a
  window (the desktop background never set one there); it is visible all along. The tracker's
  texture pixels times `get_scale()` are logical pixels, as GNOME's screenshot UI uses it.
- Tailscale's MagicDNS name is not always the host name: a machine renamed in the
  Tailscale admin console has a MagicDNS name unlike its host name, so the Mac's guess fails.
  tailscaled's local API (`/run/tailscale/tailscaled.sock`, `GET /localapi/v0/status`, world
  readable for status) gives the real one.
- `position-invalidated` fires on every pointer move in Mutter 50 (`track_position` is gone), so
  the extension throttles it and connects it only while watched.
- GNOME exposes the lock twice: logind's `LockedHint` on the user's graphical session (which
  GNOME Shell sets) and `org.gnome.ScreenSaver.GetActive` (the shield; both read true
  while locked). A process started from a terminal is in no logind session of its own
  (`XDG_SESSION_ID` unset, its scope under user@.service), so the session to read is
  `/org/freedesktop/login1/user/self`'s `Display`, the fallback GNOME Shell uses too. So the
  headless test shell is never locked: its `SetLockedHint` could land on the developer's real session.

### 2026-12-06 — M0 done
- `RustHost/` workspace: `sill-protocol` (framing, video, blobs, messages, identity, pairing,
  version, text) and a stub `sill-host`. 27 tests, among them every pairing/Mac ID/tag/base64url
  vector of Tests/checks/protocol.
- The self-signed certificate checked with OpenSSL: parses as X.509 v3, self-signature verifies,
  and `openssl pkey | sha256` of its key equals our SPKI fingerprint.
- Clippy pedantic on, with `doc_markdown`, `missing_panics_doc`, `unreadable_literal` allowed
  (reasons in RustHost/Cargo.toml).

### 2026-12-07 — Decision: sound's encoder

The maintainer chose the vendored `fdk-aac` crate behind an optional cargo feature (`sound`, off by
default). The default build carries no non-free code; a build with `--features sound` encodes
AAC-ELD for kind 43. Next: implement it after the Desktop's stops, or sooner if the iPhone test
goes well.

### 2026-12-07 — The first iPhone test, and GNOME's lock screen

The App Store app paired and streamed. Locking the screen showed a black picture, and the stream
came back only a while after the unlock. The cause is GNOME Shell's: `main.js`'s `_sessionUpdated`
calls `inhibit_remote_access()` whenever the session mode has no `allowScreencast`, and the
`unlock-dialog` mode has none (GNOME Shell 50; a headless shell is exempt, which is why the
headless tests never saw it). Mutter then closes every ScreenCast and RemoteDesktop session and
refuses new ones until the unlock, so the lock screen can be neither captured nor typed at.

- `lock::LOCK_SCREEN_STREAMS` is now false: at a locked screen the Desktop is the placeholder and
  nobody types. The device covers no picture for a locked screen (a Mac streams its lock
  screen), so the placeholder says it itself: a dark still with "<name> is locked" drawn by
  `textoverlay` (plain if the element is missing), or that another user is on the screen.
- Mutter ends the stream a moment before the witnesses say locked, so the window that streamed
  was lost by the time the lock was seen. A stream's end now asks the console task to look at
  once (`Gate::look_now`), and the window whose stream ended within `ENDED_BY_LOCK` (5 s) of the
  lock comes back after the unlock. The loopback test plays it in that order.

### 2026-12-07 — Handover

This part of the work moves to another working session. It finished:

- `32dd849f`: GNOME's lock screen can't be streamed, so a placeholder says the computer is locked.
  The window that was streaming comes back after the unlock (see the section above).
- `d384295b`: docs and fixtures readied for publishing. The README gained a quick start,
  requirements, network ports, security, limitations and troubleshooting. The systemd user unit is
  in `packaging/`. Fixtures were scrubbed, and `SILL_TEST_ASK_AS_DEVICE` now works in debug builds
  only.

What the first iPhone test asked for, and where each request stands:

- **Apps search doesn't work.** Open. The iOS app filters the drawer itself
  (`AppDrawer.matches`, a case-insensitive substring match on names from kind 2 and kind 5);
  the host sends nothing for a search. `sill-linux apps` lists about 80 apps with good names. It
  needs a description from the maintainer: no results, the field not taking text, or typed keys
  going to the computer instead.
- **Which features to test.** Done: README "Things to try from the device".
- **The lock screen.** Done in `32dd849f`. The lock screen itself can never be shown or typed at
  on GNOME.
- **`sill-linux: command not found`.** Documented: install with `cargo install --locked
  --path crates/sill-host` into `~/.cargo/bin`, or use `cargo run --release -- <command>`. The
  binary hasn't been installed on the maintainer's machine yet.
- **Missing features, compared with the iPhone app's code.** Surveyed; none built yet. Every
  host message kind the app knows (StreamMessage.swift, 0 to 47) is handled except these:
  - Menus (24 `macMenu`, 25 `pressMenuItem`, 27 `fetchMenu`): the streamed app's menu bar.
    GNOME apps rarely have one. Options: GTK's exported GMenuModel (`org.gtk.Menus`, path from
    MetaWindow's `gtk_menubar_object_path`), or a synthesized menu of standard shortcuts
    (Edit: Undo, Cut, Copy, Paste, Select All; File: New Window, Close; Quit).
  - The Desktop's stops (47 `nextDisplay`, list fields `desktopDisplays`, `desktopDisplay`,
    `desktopDisplayNames`, `desktopVirtual`): each monitor, then the Virtual Desktop sized to the
    device. Next on the plan.
  - Sound (43): the vendored `fdk-aac` behind the `sound` feature, as decided.
  - Host setting `opensAppsOnVirtualDesktop` (HostSettings.swift): comes with the Virtual Desktop.
  - The off-console view (`offConsoleView`, docs/off-console-plan.md): not possible on GNOME.
    An inactive session's Mutter loses the display and renders nothing.
  - Worth checking: idle and screen blanking while a device streams. GNOME may blank the
    monitor and stop painting; the Mac's counterpart is DisplayWake.
  - Kinds 29–31, 33–42, 45 and 46 belong to unmerged upstream pull requests; skip them.
- **A separate agent reviewing whether the code is fit to publish.** Done; verdict "ready after
  fixes". Fixed in `d384295b`: the real tailnet, IPs, host name and interface in fixtures and docs;
  the README gaps; the test switch. Still open, and the maintainer must decide:
  - Commit metadata: a real name and personal email on all commits, plus the `Claude-Session`
    trailers. Keep, or rewrite to a noreply address and strip them before the first push.
  - The namespace: the extension UUID `sill-linux@shinben0327.github.io`, the D-Bus names
    `io.github.shinben0327.SillLinux*`, and the URLs in `Cargo.toml` and `metadata.json` claim
    upstream's identity. They should move to the maintainer's own GitHub namespace, which needs
    their handle.
  - The public name ("Sill" is upstream's product name; an unofficial notice is in the README now).
  - The extension's license: there's no SPDX header. Apache-2.0 isn't GPLv2-compatible; GNOME
    extensions are usually GPL-2.0-or-later. A dual "Apache-2.0 OR GPL-2.0-or-later" is suggested.
  - Not yet done: a Linux CI workflow (fmt, clippy, test, `cargo deny`) with a `deny.toml` that
    keeps fdk-aac out of default builds; disabling upstream's macOS workflows in the fork; a NOTICE
    or README line that this is a derived work (README line added); the `cargo doc` warnings (an
    ambiguous `[pointer]` link in lib.rs, `<app>` in main.rs:89); `docs/LAYOUT.md` not listing
    `RustHost/`.

Learned from the iPhone test:

- The App Store app pairs, lists windows and streams against this host unmodified.
- GNOME Shell inhibits remote access at its lock screen (`unlock-dialog` has no
  `allowScreencast`). Mutter ends every capture and input session then, a moment before
  `LockedHint` is set. A headless shell is exempt, so only a real session shows this.
- The app shows no cover for a locked screen (it expects the lock screen's picture), only for
  another user. That's why the placeholder carries its own words.

### 2026-12-07 — Resumed: the host as an app, and the apps without the extension

The second iPhone test: the Apps drawer was empty, windows, gestures and the window list's
thumbnails missing. The cause was not the host: GNOME had every user extension switched off
(`org.gnome.shell disable-user-extensions true`, the Extensions app's main switch), so the
extension never ran, and without it the host's desktop had no apps either.

- `PlainDesktop` (desktop.rs): without the extension, the installed apps still come from the
  desktop entries and open with `gio launch`.
- `shell::why_not_running` asks GNOME Shell's `org.gnome.Shell.Extensions` why (user extensions
  off, not installed, not enabled, failed, out of date); the host's log, `extension install` and
  `extension status` say it with the command that fixes it.
- The host as an app (Sill.app's menu bar item): `sill-linux install` writes the extension, a
  systemd user unit (`service.rs`) and an app grid entry (`sill-linux open`). The extension
  (version 3) adds `indicator.js`: a top-bar icon and menu on the host's control interface, which
  gained `Status` (JSON: connected devices, what streams, paired devices, the pairing window with
  its QR code as SVG, the lock, Remote Access, the stream settings, Launch at Login),
  `SetStreamSetting`, `RemoveDevice`, `SetLaunchAtLogin`, `Quit` and a `Changed` signal
  (following `Host::changes`, at most every 250 ms). The coordinator reports who is connected
  and what streams (`Host::set_activity`).
- Checked in a headless shell with a test-only extension that turns on unsafe mode (Eval and
  Screenshot), never in the real session: the menu opens with every item, the quality submenu
  marks the setting, the pairing dialog shows the code and the QR code and closes at Cancel.
- Learned: a `ModalDialog` subclass must not define `show`/`hide` (Clutter.Actor's, which
  ModalDialog calls itself); a modal one fails in a headless shell (its lightbox's effect is
  missing), so the pairing dialog is `shellReactive` (not modal, as Sill.app's window) and kept
  (`destroyOnClose: false`).

### 2026-12-07 — The Desktop's stops

- `mutter::displays()` lists every logical monitor (connector, `display-name`, primary, scale,
  mode, place); `Target::Monitor` names its connector; `Screen::displays` gives the coordinator
  the monitors (a fake screen in tests).
- `displays.rs`, pure, after DesktopDisplays.swift: the stops left to right then top to bottom,
  turned to start at the primary monitor, then the Virtual Desktop while `virtual_desktop` is on
  (a Mutter virtual monitor at the device's panel size at its text scale, at least 640×400); kind
  47 steps to the next, wrapping; the window list says how many, which, their names and which is
  virtual, with two or more and unlocked. The choice is kept while a device is connected.
- Checked: unit tests, a loopback test stepping through two monitors and the Virtual Desktop, and
  the headless desktop tests. Not checked: two real monitors (this machine has one).

### 2026-12-07 — Sound, and the Virtual Desktop from a device

- `sound.rs`: the default output's monitor through GStreamer's `pulsesrc` (PipeWire's PulseAudio
  service), S16 48 kHz stereo in 10.7 ms chunks; `Packetizer` (pure) cuts 512-frame blocks, a
  chunk more than a quarter chunk off where the last ended starting a new segment (what was short
  is dropped, a fresh encoder); `AacEld` wraps the `fdk-aac` crate (feature `sound`): measured
  512 frames a packet, about 170 bytes at 128 kbps, cookie `F8 E6 40 00`, delay 256 frames (the
  format's `primingFrames`; an impulse decoded 256–296 frames late). Each message carries one
  packet stamped with the wall time of its first decoded sample (GStreamer's capture stamp, the
  pipeline clock turned into the wall clock as the Mac turns its host clock).
- The coordinator runs the sound while Send Audio is on, something streams, the screen is unlocked
  and a device's hello lists `aac-eld`; it sends each device the epoch's format before its first
  packet, and drops packets past 100 unsent (1500 away), in the session's frame slot so they never
  wait behind the control queue. A failed or ended capture is tried again after 10 s.
- The device's Settings now show the Virtual Desktop switch (`settings.virtualDesktop` and
  `virtualDesktopState`), taken from a paired device alone; turning it on shows it at once.
- The top-bar menu gained Send Audio (shown only in a build with sound); extension version 4.
- Checked: unit tests (with and without the feature), the ignored loopback test reading the real
  monitor (`cargo test --features sound --test loopback -- --ignored sound`), headless tests.
  Not yet heard on an iPhone.

### 2026-12-07 — The clipboard after its session ends

- On the iPhone, copy and paste did not work while the headless tests passed. Found: when Mutter
  ends the clipboard's remote-desktop session by itself (GNOME inhibits remote access, as at the
  lock screen, and the lock reading may not have caught it), the hub kept the dead board: the
  device's text went nowhere and no copy came back until every device left. Now the board's end
  (`HubEvent::Ended`) closes it and it opens again 1 s later; a board that would not open is tried
  again every 10 s (`HubEvent::Retry`). Test: `a_session_that_ends_by_itself_opens_again`.
- How the device shares, for testing: a copy on the computer lands on the device's clipboard at
  once (Share Clipboard on, in the device's Settings); the device's own clipboard goes to the
  computer only on a tap, the "Paste on ‹name›" chip that shows when Sill comes to the front with
  new text, or Paste in Settings, and then ⌘V (Control+V here) is pressed for you. Text only:
  the iOS app sends no images (`ClipboardPolicy`).
- `cargo doc` is clean.

### 2026-12-07 — Second iPhone test: windows, extra Desktops, a false lock, sound

- **Windows never streamed on the real desktop** ("we stay stuck on one window"): every pick
  failed with `pipewiresrc: no more input formats`. Mutter offers a window's stream at
  `max-framerate` 60/1 exactly, a monitor's up to its refresh rate, and the host asked for exactly
  120. It now asks for a list (the rate wanted, then 60, then 30) and the first that fits is taken
  (`capture::rates`; a range would settle on its lowest). The headless tests streamed windows at
  60, so they never saw it. A pipeline that will not start now says why in the element's words.
- **Extra Desktop stops**: the Virtual Desktop's own virtual monitor (`Meta-0`) was listed as a
  screen while it ran. As on the Mac (DesktopDisplays' `stage` and `sillDesktop` roles), the
  monitor this host made is never a stop, and another app's virtual monitor is a screen. Mutter
  names them all `Meta-N` and says nothing of who made one, so the host notes the virtual monitors
  there were when its Virtual Desktop started, and the new ones are its own
  (`displays::own_virtual`).
- **A false lock**: removing a virtual monitor stalls GNOME Shell for over 500 ms, and an
  unanswered `org.gnome.ScreenSaver` counted as locked; the reading flipped for 3–5 s ("one is
  locked"). A slow witness is now asked again with 2 s (`console::patiently`).
- **The Virtual Desktop's size** follows the Mac's rule (VirtualDesktopSize.swift): the panel in
  points, at least 800 on the shorter side (it was 640×400).
- **Sound**: the host captured (the monitor measured −20 dB RMS while Firefox played), encoded and
  sent epochs, and libav's AAC decoder decodes the packets with the cookie exactly (a 1 kHz tone
  back at 999 Hz, RMS 7059 of 7071), so the stream is sound; why the phone was silent is not known
  yet. The log now says every ~10 s what the device reports (`audioBehindMs`, `audioLate`).

### 2026-12-07 — Third iPhone test: an app opened from the phone crashed GNOME Shell; still no sound

- Windows now switch on the phone (the 60 fps fix, once installed).
- **Opening an app from the phone's Apps list crashed GNOME Shell** (signal 11, after
  `meta_multi_texture_get_n_planes: assertion 'META_IS_MULTI_TEXTURE (multi_texture)' failed` and
  `meta_window_set_stack_position_no_sync` assertions), which logs the session out. The app was
  launched twice (two taps), and its window was screencast, raised and resized the moment it
  appeared, before it had drawn a frame. A Mutter bug, but the host now leaves a window alone for
  1.5 s after it appears (`NEW_WINDOW_SETTLE`): a pick of it waits (`pick_due`), and it has no
  thumbnail until then; a second launch of the same app from the same device within 3 s is
  dropped. Not yet retried on the real desktop.
- **Sound**: the device's stats said it played none (`audioBehindMs` absent) while the host sent.
  The likeliest cause is the cookie: AudioToolbox's AAC magic cookie is an MPEG-4 ES descriptor
  (the body of an `esds` box) around the AudioSpecificConfig, as FFmpeg's AudioToolbox decoder
  builds it and its encoder unwraps it; the host sent the bare config. It now sends the descriptor
  (`sound::magic_cookie`), and if no device has played any sound 8 s after it starts, it starts
  again once with the bare config (`Cookie::Bare`); the log says which one a device played.

### 2026-12-07 — Fourth iPhone test: windows "zoomed in"

- Window switching, opening apps from the phone and sound all work.
- **A streamed window showed only its top left two thirds**, enlarged. On a monitor at a
  fractional scale (the laptop's 2560×1600 at 133 %, 1920×1200 logical), Mutter draws a window
  into its picture at the scale rounded up (2), in a picture of the monitor's logical size at that
  scale (3840×2400), and the host cut the frame out at 133 %. It now reads the picture's logical
  width from the stream's `size` parameter, finds the frame at the picture's own scale
  (`capture::place`, once PipeWire settles the size), and scales it to the monitor's (Standard:
  to 1). Firefox maximised now arrives whole at 2496×1558.
- **Clicks in a window**: Mutter takes a window stream's pointer positions in logical pixels from
  the buffer's top left, not in the picture's pixels (a monitor stream's are in its pixels), so
  at 133 % a click landed at twice its distance from the corner. A window's input is now mapped
  over its frame in logical pixels.
- Test: `a_window_streams_whole_at_a_fractional_scale` sets the headless monitor to 133 % and
  checks the stream's size (960×600 at 133 % is 1280×800) and two clicks.
- **The Virtual Desktop's monitor as a stop again**: stepping from the Virtual Desktop to the
  laptop's screen stopped its stream, and the look right after still listed `Meta-0`, which Mutter
  removes a moment later; the host had already forgotten it was its own, so it showed as a third
  stop, and a device stepped to it. The host now watches its virtual monitor after its stream
  stops, until a look shows it gone (or 5 s pass: `VIRTUAL_GONE_WITHIN`). The fake screen in
  `the_desktop_steps_through_each_monitor_then_the_virtual_desktop` keeps `Meta-0` listed after
  the Virtual Desktop stops, as Mutter does.

### 2026-12-07 — the top-bar menu: one width, and Sill's glyph
- Opening Resolution widened the menu (220 → 261 px in the headless shell: its items' names are
  the longest lines). The menu now has one width (21em; 322 px at 100 %) whatever it shows; a
  longer line, such as a long window title in the status line, ends in an ellipsis.
- The top-bar icon is Sill's own glyph, as Sill.app's menu bar draws it (`StatusGlyph.swift`): the
  iMac with the iPad tilted in its screen, empty when idle, a dot with a device connected, a window
  while streaming. Three symbolic SVGs in the extension's `icons/`, filled shapes only (GNOME
  recolours symbolic icons by fill), Apache-2.0 as `design/AppIcon.svg` is.
- Checked in a private headless shell with a probe extension that fills the menu, opens it and
  the Resolution submenu, measures it and takes screenshots (not committed).

### 2026-12-07 — `LinuxHost/` is now `RustHost/`
- The user agreed (docs/windows-host-plan.md §7): the directory will hold the Windows host too.
  Paths in this file were changed to match; nothing else moved.
