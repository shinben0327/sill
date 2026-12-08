# Windows host plan, and one code base for every non-Mac host

A host for Windows 10 and 11 that the unmodified Sill app for iPhone and iPad pairs with and
streams from, as it does with Sill for Mac and the Linux host (docs/linux-host-plan.md). It is
built from the Linux host's Rust code on branch `windows-host` (from `linux-host`, begun
2026-12-07; work log `docs/steps/2026-12-07-windows-host.md`). The same work makes room for more
Linux versions (Ubuntu 24.04's GNOME 46 beside 26.04's GNOME 50) and, later, other desktops.

## 1. Is it possible?

Yes. Every part of the Mac host has a Windows counterpart, and several are simpler than on GNOME:
Windows lets an ordinary program list, move, raise and capture any window, so no shell extension
is needed, and it can capture one app's sound, as the Mac does, where GNOME gives only the whole
desktop's. The device never changes (docs/COMPATIBILITY.md): it cannot tell a Windows host from a
Mac. The hard parts are known, and none blocks the start:

| Hard part | What it means | Plan |
|---|---|---|
| The Virtual Desktop | Windows makes a monitor only through a display driver (IddCx); no API, unlike Mutter's `RecordVirtual` | Use the signed, MIT-licensed [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver) when it is installed (winget); without it the switch is not offered, as a host without the feature. Phase W5. |
| The lock screen and UAC prompts | They are on the secure desktop: a program in the user's session can neither capture nor click them | The lock placeholder the Linux host already sends (`lock.rs`); "a Windows prompt is open" for UAC. As on the Mac, which cannot stream its lock screen either. |
| Windows run as administrator | Input from a normal program does not reach them (UIPI) | Say so in the log and the README; running Sill itself elevated is the user's choice, never the default. |
| Bringing a window forward | `SetForegroundWindow` is refused unless the caller has the input | The usual allowed route: the host has just received the device's input; `AllowSetForegroundWindow`, the Alt-key method as fallback. |
| The firewall | Windows asks the first time a program listens | `sill-windows install` adds the rules once (one UAC prompt), as `sill-linux install` sets up its unit. |
| An unsigned program | SmartScreen warns on first run | Documented; signing is a later, separate decision. |

## 2. Each part, on each platform

| Mac host | Linux (GNOME) host today | Windows |
|---|---|---|
| ScreenCaptureKit: a window, a display | Mutter ScreenCast (window, monitor) over PipeWire | Windows.Graphics.Capture (window by HWND, monitor by HMONITOR; Windows 10 1903+; no yellow border on 11 with `IsBorderRequired = false`) |
| VideoToolbox HEVC | GStreamer: nvh265enc, vah265enc, x265enc | Recommended: GStreamer's Windows plugins, the same pipeline ([`d3d11screencapturesrc`](https://gstreamer.freedesktop.org/documentation/d3d11/d3d11screencapturesrc.html) with `capture-api=wgc`, `window-handle`, `show-border`; nvd3d11h265enc, qsvh265enc, amfh265enc, mfh265enc). Alternative: Media Foundation's hardware HEVC encoder by hand (§4.2) |
| Virtual display | Mutter `RecordVirtual` | IddCx driver (above) |
| CGEvent input | Mutter RemoteDesktop | `SendInput`: absolute pointer over the virtual desktop, buttons, wheel (smooth deltas), scan codes, `KEYEVENTF_UNICODE` for typed text; pinch as Ctrl+wheel, swipes as the shortcuts GNOME's chords use |
| Accessibility: windows, frames, raise, close, full screen | The Sill GNOME Shell extension | Win32: `EnumWindows` (skipping cloaked, tool and owned windows), `SetWinEventHook` for changes, `SetWindowPos`, `ShowWindow`, `WM_CLOSE`; app identity from the AppUserModelID or the executable |
| Installed apps, icons | Desktop entries | The shell's Apps folder (`FOLDERID_AppsFolder`: desktop and Store apps), icons through `IShellItemImageFactory`, launch by AppUserModelID (`IApplicationActivationManager`) |
| Window thumbnails | ScreenCast still → JPEG | One Windows.Graphics.Capture frame (or `PrintWindow(PW_RENDERFULLCONTENT)`) → the same JPEG code |
| Sound (per app) | The desktop's sound (PulseAudio/PipeWire monitor) | WASAPI loopback of the default output; one app's sound by [process loopback](https://learn.microsoft.com/en-us/windows/win32/api/audioclientactivationparams/ns-audioclientactivationparams-audioclient_process_loopback_params) (build 20348+, so Windows 11), the Mac's behaviour. AAC-ELD by the same fdk-aac code |
| Clipboard | Mutter RemoteDesktop selection | `AddClipboardFormatListener`, `CF_UNICODETEXT` |
| Lock state | logind `LockedHint`, GNOME's screen shield | `WTSRegisterSessionNotification` (lock/unlock), the input desktop's name for UAC |
| Bonjour | Avahi over D-Bus | [`DnsServiceRegister`](https://learn.microsoft.com/en-us/windows/win32/api/Windns/nf-windns-dnsserviceregister) (Windows 10 1809+, the system's own mDNS responder, TXT records included) |
| Keychain | A 0600 file | The same file, its private key sealed with DPAPI (`CryptProtectData`) |
| Menu bar app | Top-bar menu (the extension), D-Bus control | A notification-area icon and menu (`Shell_NotifyIcon`), the pairing window as a small Win32 window (the QR code drawn by the resvg code already here) |
| Login item | systemd user unit | The `HKCU\…\Run` value |
| App Nap, sleep | — | `SetThreadExecutionState` while streaming |
| Remote Access (Tailscale) | `if-addrs`, origin rules | The same crates and rules; Windows' adapters through `if-addrs` |

The Windows floor: Windows 10 22H2 and Windows 11, 64-bit (x64 first, ARM64 later). Per-app sound
and the border-free capture need Windows 11; Windows 10 sends the computer's sound and may show
the capture border.

## 3. One code base for every non-Mac host

Until 2026-12-08 `RustHost/` (`LinuxHost/` until 2026-12-07) was one workspace with two crates:
`sill-protocol` (the wire, no I/O) and `sill-host` (everything else, GNOME code beside
platform-free code); phase 2 split it as below. The platform-free part is
most of it: pairing, trust, doors, sessions, the coordinator, settings, the lock rules, the
Desktop's stops, window sizing rules, thumbnails' schedule, the clipboard policy, the sound
packetizer, the pointer and input logic. The split:

```
RustHost/                       (LinuxHost/ until 2026-12-07)
  crates/
    sill-protocol/              the wire (unchanged)
    sill-core/                  everything without an OS: host, store, config, tls, pairing,
                                origin, reach, remote, door, session, coordinator, quality,
                                displays, lock (rules), fit (rules), thumbnails (schedule),
                                clipboard (policy, hub), pointer, gesture, input (logic), keys
                                (the HID model), sound (packetizer, messages, SoundSource),
                                ui (QR, SVG), menu (the menu's status and actions), advertise
                                (the TXT record), video (capture events, window placement),
                                apps (the list's type); the traits a platform implements (§3.1)
    sill-media/                 encoding shared by platforms: the GStreamer HEVC pipeline (its
                                source element is the platform's), AAC-ELD (feature `sound`)
    sill-linux/                 Linux GNOME: mutter, shell (the extension's client), console
                                (logind, screen shield), Avahi, gnome_clipboard, gnome_desktop,
                                gnome_screen, D-Bus control over core's menu, notifications,
                                systemd unit, desktop entries; binary `sill-linux`
    sill-windows/               Windows: capture, input, windows and apps, DNS-SD, WASAPI,
                                clipboard, session lock, tray, Run key, firewall; binary
                                `sill-windows`
  gnome-extension/              (unchanged)
```

### 3.1 The seam

`sill-core` already reaches the desktop through traits: `Screen` (start a stream, list monitors),
`Desktop` (windows, apps, actions), `InputSink`. The split finishes that line, so the coordinator
names no GNOME type:

- `Screen`, `Running`, `Desktop`, `InputSink` as now; `mutter::Display` becomes a neutral
  `displays::Display`.
- `LockWitness`: the lock readings `console.rs` makes from logind today.
- `ClipboardBackend`: read, write, owner changes (Mutter's selection today).
- `SoundSource`: PCM frames at 48 kHz stereo (the PulseAudio monitor today, WASAPI on Windows);
  the encoder and packetizer stay shared.
- `Advertiser`: register and withdraw `_sill._tcp` with its TXT record (Avahi, DNS-SD).
- `StatusSurface`: what the menu shows and the switches it sets (the D-Bus control today, the tray
  on Windows), with the pairing window.
- `Autostart`: install, remove, status.

As built in phase 2 (2026-12-08): the coordinator takes a `Desktop`, a `Screen`
(`Coordinator::new`), a `Board` (`with_clipboard`) and a `SoundSource` (`with_sound`), and names
no GNOME type; `menu` holds what a menu shows and does, so the D-Bus control and a Windows tray
are thin faces over it. The lock's witnesses, the advertiser and autostart are called only by each
binary (they feed `Host`, which core already owns), so they need no trait in core; a `Platform`
bundle and `sill_core::run` come when `sill-windows`' `main` would otherwise repeat `sill-linux`'s.
The tests build fakes, as `tests/loopback.rs` does. Rules stay where they are: `cfg(target_os)`
appears only in `sill-media` (which source element) and in the binaries' crates, never in core.

### 3.2 Versions of one platform

A version difference is found at run time and kept in one module per backend, with a test for
each known version, never by compiling separate builds:

- GNOME: Mutter's ScreenCast and RemoteDesktop carry a `Version` property and the shell its
  `ShellVersion`; `sill_linux::compat` turns them into the few switches the code needs (for
  example whether a window stream reports its `size`). The extension lists every GNOME version it
  runs on in `metadata.json` (45 and later share its ES-module form, so 46 through 50).
- Windows: the build number (`RtlGetVersion`) decides per-app sound and the border.
- Another desktop (KDE, wlroots) would be another backend crate, most likely through
  xdg-desktop-portal's ScreenCast and RemoteDesktop (with restore tokens, so it asks once).

### 3.3 Staying close to the Mac host

- The fork changes no upstream file. Everything is under the host directory, plus new files in
  `docs/` (this plan, the Linux plan, step files). `git diff main..linux-host` today touches only
  `RustHost/`, `docs/linux-host-plan.md` and its step file, so merging upstream never conflicts.
- Each core module names the Swift type it mirrors (the table in `lib.rs`), and keeps the Mac's
  rules and names, so a change upstream maps to one place here.
- `sill-protocol` checks itself against upstream's own test vectors; after each merge of
  upstream `main`, its tests say whether the wire moved. A script, `scripts/upstream-sync.sh`,
  fetches upstream, merges it into the branch and runs the protocol tests and the Swift-side
  checks' vectors.
- New kinds or fields upstream: mirrored in `sill-protocol` first (additive, as the floor says),
  then served by core, then by each platform where it applies.

## 4. Choices made, and why

### 4.1 Rust, and the same core

The core is tested and runs on a real iPhone. Windows needs nothing in it but the platform seam.
`windows` (Microsoft's crate) covers every API above. `unsafe` stays denied in core; the Windows
crate allows it module by module, each block with a `SAFETY:` comment.

### 4.2 Encoding on Windows: GStreamer first

GStreamer's Windows build has a Windows.Graphics.Capture source and the NVIDIA, Intel, AMD and
Media Foundation HEVC encoders, so the Linux pipeline (`capture.rs`: leaky queue, low-latency
settings, keyframes on request, parameter sets) carries over with another source element, and the
same encoder settings already tuned for NVENC. The cost is the GStreamer runtime (an MSVC
installer, LGPL, about 150 MB), which the user installs once. The other way, Windows.Graphics.
Capture into Media Foundation's hardware encoder by hand, needs no runtime but about 1,500 lines
of COM and its own tuning; it can replace the GStreamer path later behind the same `Screen` trait
if the install size matters.

### 4.3 What the device is told

As on Linux: Mac-only kinds (the Mac's menu bar, Spaces) are not sent; a host without a feature
says so the way an older Mac host does (the Virtual Desktop without its driver, per-app sound on
Windows 10).

## 5. Testing

- **Pure logic** (core, the mapping tables, the window filters, coordinate maps): `cargo test` on
  any machine, including the Windows crate's pure modules.
- **Windows code on Linux, before the reboot**: `cargo check --target x86_64-pc-windows-gnu` and
  clippy for that target type-check the Windows crate here (the `windows` crate needs no Windows
  to compile; GStreamer's `-sys` crates are pointed past pkg-config for the check).
- **On the Windows install of this machine** (dual boot): the real thing, against the iPhone.
  `sill-windows check-video` and the loopback tests, as on Linux.
- **Ubuntu 24.04 (GNOME 46) on this machine**: `scripts/headless-test.sh` inside a Docker
  container from `ubuntu:24.04` with gnome-shell, mutter, PipeWire and GStreamer installed: a
  private headless GNOME Shell needs no GPU or screen (x265 encodes there). The same script runs
  26.04's image, so `scripts/container-test.sh 24.04|26.04` is a test matrix, and CI later.
- **Optional, a Windows VM** under KVM (this machine has `/dev/kvm`) with Microsoft's free
  evaluation image, for smoke tests without rebooting. Needs QEMU installed (sudo) and a 6 GB
  download (§7, question 3).

## 6. Phases

Before the reboot, on Linux (each a commit, all checks green, Linux behaviour unchanged):

1. This plan; the host's own `CLAUDE.md` (its rules, for any agent on any machine); the step file.
2. Split the workspace (§3): `sill-core`, `sill-media`, `sill-linux`; the platform seam (§3.1).
   Every Linux test passes unchanged. Done 2026-12-08.
3. `scripts/container-test.sh`: Ubuntu 24.04 and 26.04 images; fix what GNOME 46 needs
   (`sill_linux::compat`, the extension's `shell-version`). Done 2026-12-08: every difference
   found was in the extension (its `compat` object), none in the Rust code, so no
   `sill_linux::compat` yet.
4. `sill-windows` crate: the platform pieces that need no capture (discovery, store with DPAPI,
   windows list, input, clipboard, lock, tray, autostart, firewall rules), type-checked for
   Windows here; their pure parts (HID → scan codes, coordinates, window filters) tested here. Done
   2026-12-08 but for firewall rules: Windows asks on the first listen (docs/windows-setup.md),
   and a rule made without asking needs administrator rights, so it waits for the installer (W6).
5. The Windows pipeline in `sill-media` (the source element and encoders by name), type-checked. Done
   2026-12-08, with the Windows `Screen` and Send Audio's WASAPI loopback.
6. `docs/windows-setup.md`: the Windows machine's setup (winget: Git, Rust, Visual Studio Build
   Tools, GStreamer runtime and development packages), and the first-boot checklist. Written
   2026-12-08, before phases 4 and 5 were finished, so W1 can be tried at the first reboot.

On Windows, after the reboot:

- W1. Build; pairing, sessions and Bonjour with the phone (core unchanged, a fake screen).
- W2. The Desktop: a monitor through Windows.Graphics.Capture and NVENC; input.
- W3. Windows, apps, thumbnails; a window streamed alone, sized to the device and put back.
- W4. The tray, settings, clipboard, sound, the lock placeholder, Launch at Login, firewall.
- W5. The Virtual Desktop through the virtual display driver.
- W6. Packaging: a zip with `sill-windows install`; later winget or MSIX.

## 7. Questions for the user

Answered 2026-12-07: the directory is `RustHost/` (renamed on `linux-host`); GStreamer on
Windows; testing on the real Windows install, no VM. Open: none.
