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

## Learned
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
