**Linux host: the unmodified Sill app for iPhone and iPad, served by a Rust host on GNOME/Wayland**

Branch `linux-host`, begun 2026-12-06. Plan and milestone checklist: docs/linux-host-plan.md.

## Log

### 2026-12-06
- Read the wire (Sources/StreamProtocol), the compatibility floor and the Mac host's session code;
  wrote docs/linux-host-plan.md. Decided Rust + Mutter's private ScreenCast/RemoteDesktop APIs.
- Machine: Ubuntu 26.04, GNOME 50 (Wayland only), RTX 4060, `nvh265enc` and `pipewiresrc`
  present; GStreamer *development* headers are not installed yet (needed from M2:
  `libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev`).

### 2026-12-06 — M1 built (waiting for the iPhone test)
- `sill-host`: store, config, TLS (rustls + aws-lc-rs: the post-quantum hybrid key exchange that
  current iOS offers, X25519 otherwise), origin policy, doors, pairing window, sessions,
  coordinator, Avahi advertising, D-Bus control (`io.github.saffsanity.SillLinux`), terminal QR.
- Ran for real: Avahi registers `"Desk"` `_sill._tcp`; `busctl --user call … OpenPairing`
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
- Built without the GStreamer -dev packages through a pkg-config shim in the scratchpad
  (`.pc` files pointing at the runtime libraries); installing
  `libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev` makes it unnecessary.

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
  appears on the user's screen and their input is untouched. Both GNOME tests pass there.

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
  the user's settings, a fresh shell may open a modal dialog (the welcome tour) that takes focus:
  the harness uses its own settings.
- `notify::is-active` does not always fire for a window active from its first frame; the probe
  says READY on `map` instead.
- Frames that arrive before the coordinator has processed "started" are dropped; a keyframe is
  asked for at start, so the first picture is at most one frame later.
- Swift's synthesized Codable writes `StreamSource.window(7)` as `{"window":{"_0":7}}`.
- `JSONEncoder()` leaves nil optionals out; the device ignores unknown keys.
- `SafeText.label` drops U+200D (a format character), so joined emoji split; mirrored as is.

### 2026-12-06 — M0 done
- `LinuxHost/` workspace: `sill-protocol` (framing, video, blobs, messages, identity, pairing,
  version, text) and a stub `sill-host`. 27 tests, among them every pairing/Mac ID/tag/base64url
  vector of Tests/checks/protocol.
- The self-signed certificate checked with OpenSSL: parses as X.509 v3, self-signature verifies,
  and `openssl pkey | sha256` of its key equals our SPKI fingerprint.
- Clippy pedantic on, with `doc_markdown`, `missing_panics_doc`, `unreadable_literal` allowed
  (reasons in LinuxHost/Cargo.toml).
