# Sill hosts for Windows and Linux (a personal fork)

This is a personal fork of [Sill](https://github.com/Saffsanity/sill). It adds two hosts that
the Sill app for iPhone and iPad can connect to, as it connects to Sill for Mac:

- **Windows**: Windows 11 (10 should work, but is untested), in `RustHost/crates/sill-windows`.
- **Linux**: Ubuntu 26.04 with GNOME on Wayland, in `RustHost/crates/sill-linux`.

You use the Sill app from the App Store as it is. Find the PC on your network, pair it with a
code or a QR code, and then use its desktop or a single window from your device with touch,
a trackpad or a keyboard.

> [!IMPORTANT]
> **Unofficial, personal and unsupported.**
> - I made this fork for my own use, on my own Windows 11 and Ubuntu 26.04 machines. It is
>   not made, endorsed or supported by Sill's makers. Please don't contact Sill's support about
>   it, or report its problems to the upstream repository.
> - **Use it at your own risk.** It is provided "as is", without warranty of any kind
>   (Apache-2.0, sections 7 and 8). A paired device can see your screen and control your
>   computer.
> - There is no support: this repository takes no issues, and I can't promise a reply or a
>   fix. You're welcome to fork it and change it for yourself. Other hardware,
>   other Linux distributions and other desktops are untested.

The Mac app, the iPhone and iPad app and the rest of the repository are upstream's, unchanged.
For those, see the [upstream README](../README.md). This fork adds `RustHost/` and a few files
in `docs/` and `.github/`.

## What works

| | Windows 11 | Ubuntu 26.04 (GNOME, Wayland) |
|---|---|---|
| Found on the network, pairing (code or QR code) | ✓ | ✓ |
| The desktop, each monitor, and single windows | ✓ | ✓ |
| Touch, trackpad, keyboard, pinch zoom | ✓ | ✓ |
| Trackpad gestures | ✓ (as Windows' own shortcuts) | ✓ |
| The window list with thumbnails; opening apps | ✓ | ✓ |
| Clipboard both ways | ✓ | ✓ |
| Sound (optional, `sound` build feature) | ✓ | ✓ |
| Remote Access through your own VPN, such as Tailscale | ✓ | ✓ |
| Icon and menu, Launch at Login | notification area | top bar (extension) |
| Virtual Desktop (a monitor sized to the device) | not yet | ✓ |
| App menus | not yet | not yet |

The picture is HEVC, from the GPU's encoder where there is one:
- NVIDIA's NVENC, on both;
- Intel's and AMD's: Quick Sync, AMF or Media Foundation on Windows, VA-API on Linux;
- otherwise x265, in software.

## Install on Windows

What you need:
- Windows 10 or 11, 64-bit.
- Git, Rust and Visual Studio's C++ Build Tools.
- GStreamer 1.26 or newer, the MSVC 64-bit build.

The exact `winget` commands are in [docs/windows-setup.md](../docs/windows-setup.md), section 1.
When they are done, in PowerShell:

```powershell
git clone https://github.com/shinben0327/sill.git
cd sill
powershell -ExecutionPolicy Bypass -File RustHost\packaging\windows-install.ps1
```

The script:
- builds the host (release, with sound);
- installs it to `%LOCALAPPDATA%\Programs\Sill`;
- adds **Sill** to the Start menu;
- turns on Launch at Login;
- opens Sill.

No administrator rights are needed.

- When Windows Firewall asks about Sill, allow it on **Private** networks only. Your Wi-Fi must
  be set to Private (Settings › Network & internet › Wi-Fi › your network).
- Sill's icon is in the notification area, by the clock. Its menu has Pair iPhone or iPad…,
  the stream settings, Remote Access, Paired Devices, Launch at Login and Quit.
- **Update:** `git pull`, then run the script again.
- **Uninstall:** run the script with `-Uninstall`. Your pairings stay in `%APPDATA%\Sill`.
- **Log:** `%LOCALAPPDATA%\Sill\Sill.log`.

## Install on Ubuntu 26.04

```sh
sudo apt install git build-essential pkg-config libgstreamer1.0-dev \
    libgstreamer-plugins-base1.0-dev gstreamer1.0-pipewire gstreamer1.0-plugins-bad avahi-daemon
curl -sSf https://sh.rustup.rs | sh && . "$HOME/.cargo/env"   # Rust, if you don't have it
git clone https://github.com/shinben0327/sill.git
cd sill/RustHost
cargo install --locked --path crates/sill-linux --features sound
sill-linux install      # the GNOME Shell extension, a systemd user service, the app grid entry
```

- Log out and back in once, so GNOME loads the extension. Then open **Sill Linux host** from
  the app grid.
- Sill's icon is in the top bar. Launch at Login is in its menu.
- If GNOME has user extensions switched off, turn them on in the Extensions app. Without the
  extension you get the desktop and apps, but no window list, gestures or menu.
- **Update:** `git pull`, then the `cargo install` line and `sill-linux install` again.
- **Uninstall:** `sill-linux uninstall`. Your pairings stay in `~/.config/sill-linux`.
- **Log:** `journalctl --user -u sill-linux -f`.

The [RustHost README](../RustHost/README.md) has more:
- Fedora and Arch packages;
- firewall ports;
- configuration;
- the locked screen;
- troubleshooting.

## Pair your iPhone or iPad

1. Install [Sill from the App Store](https://apps.apple.com/app/id6816359860) on the device.
2. On the computer, choose **Pair iPhone or iPad…** from Sill's menu. It shows a code and a
   QR code.
3. In Sill on the device, pick the computer under the computers nearby. Type the code, or scan
   the QR code with Add a Mac.

Both must be on the same network, and the network must allow devices to see each other. Away
from home, turn on Remote Access in the menu, and connect both through your own VPN, such as
Tailscale.

## Security and privacy

- There is no account and no server. Sessions are TLS 1.3, with both sides' keys pinned.
- Only paired devices are let in. Pairing needs the code shown on the computer.
- A paired device can do what someone at the keyboard can:
  - see the screen and type and click;
  - use the clipboard, if it is shared;
  - open apps, and close, minimize or arrange windows.

  Unpair any device you don't use, from Paired Devices in the menu, or with
  `sill-windows remove` or `sill-linux remove`.
- Allow the host on private networks only. Use Remote Access only through a VPN you control.
- Security problems in these hosts: use **Report a vulnerability** on this repository's
  Security tab, so they stay private. Upstream's SECURITY.md covers only
  upstream's apps.

## When something goes wrong

The log says what happened: on Windows, `%LOCALAPPDATA%\Sill\Sill.log`; on Ubuntu,
`journalctl --user -u sill-linux`. For more detail, set `RUST_LOG=debug` before starting the
host. [docs/windows-setup.md](../docs/windows-setup.md) and the
[RustHost README](../RustHost/README.md) list the common problems (the firewall, a Public
network, the GNOME extension).

## For developers

Before working on the code, read:
- [RustHost/README.md](../RustHost/README.md): the layout, building and the tests;
- [RustHost/CLAUDE.md](../RustHost/CLAUDE.md): the rules and the checks every change passes;
- [docs/windows-setup.md](../docs/windows-setup.md): building and checking on Windows.

The design and its history are in [docs/linux-host-plan.md](../docs/linux-host-plan.md),
[docs/windows-host-plan.md](../docs/windows-host-plan.md) and `docs/steps/`. The hosts keep to
upstream's wire format, so the App Store app works with them unchanged
([docs/COMPATIBILITY.md](../docs/COMPATIBILITY.md)).

## License and credits

- **License:** Apache-2.0, as upstream ([LICENSE](../LICENSE)).
- **Credit:** `RustHost/` is a derived work of [Sill](https://github.com/Saffsanity/sill). Its
  protocol, behaviour and wording follow Sill's Swift sources.
- **Name and icon:** Sill's name and icon belong to its makers. They are used here only so
  the hosts are recognisable to the app they serve.
- **GNOME Shell extension:** Apache-2.0 OR GPL-2.0-or-later.
- **Sound:** a build with the `sound` feature contains the Fraunhofer FDK AAC library, under
  its own license.
- **Tip jar:** the Sponsor button on this repository is upstream's. It supports Sill's makers,
  not this fork.
