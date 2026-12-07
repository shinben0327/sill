# Sill Linux host

A host for **GNOME on Wayland** that the Sill app for iPhone and iPad connects to as it connects
to Sill for Mac: find it at home or through your own VPN, pair it with a QR code or a 12-digit
code, then stream the desktop or single windows and use them from the device.

> Status: early development. The wire protocol crate is complete for the session and pairing
> messages; the networking, capture, encoding and input layers are being built milestone by
> milestone. See [docs/linux-host-plan.md](../docs/linux-host-plan.md) for the plan and the
> checklist, and [docs/steps/2026-12-06-linux-host.md](../docs/steps/2026-12-06-linux-host.md)
> for the work log.

## Layout

| Path | What |
|---|---|
| `crates/sill-protocol/` | The wire in pure Rust (no I/O): framing, payloads, identities, pairing. Mirrors `Sources/StreamProtocol/` and carries its known-answer tests. |
| `crates/sill-host/` | The host library and the `sill-linux` binary. |

## Requirements

- Ubuntu 26.04 or another distribution with GNOME 50+ on Wayland (Mutter's ScreenCast and
  RemoteDesktop D-Bus APIs), PipeWire and Avahi.
- Rust 1.85 or newer.
- For video (from milestone M2): GStreamer 1.24+ with `pipewiresrc` and an HEVC encoder
  (`nvh265enc` on NVIDIA, `vah265enc` on Intel/AMD, or `x265enc` in software), plus
  `libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev` to build.

## Build, test, run

```
cargo build --release
cargo test                                   # unit tests, including the upstream vectors
cargo clippy --all-targets -- -D warnings    # must be clean
cargo fmt --check
./target/release/sill-linux
```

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
