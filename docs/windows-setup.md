# Setting up a Windows PC to build and test the Windows host

For the Windows host (`RustHost/crates/sill-windows`, plan: docs/windows-host-plan.md). Windows 10
or 11, 64-bit. Everything below installs for the current user or from winget; nothing changes
the Mac app or the Linux host.

## 1. The tools

In PowerShell (not as administrator unless a step says so):

```powershell
winget install --id Git.Git -e
winget install --id Rustlang.Rustup -e
# The MSVC compiler and Windows SDK Rust links with (about 3 GB):
winget install --id Microsoft.VisualStudio.2022.BuildTools -e --override "--passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
```

Open a new terminal so `git`, `rustup` and `cargo` are on the PATH, then:

```powershell
rustup default stable-x86_64-pc-windows-msvc
```

If a build ever asks for NASM or CMake (the TLS library's C code can): `winget install --id
NASM.NASM -e` and `winget install --id Kitware.CMake -e`.

The screen and sound go through GStreamer. Since 1.26 one installer has the runtime and the
development files, and it brings its own `pkg-config.exe` (winget asks for administrator rights
once):

```powershell
winget install --id gstreamerproject.gstreamer -e --override "/SILENT /SUPPRESSMSGBOXES /NORESTART /TYPE=full /SP-"
$gst = "C:\Program Files\gstreamer\1.0\msvc_x86_64"
[Environment]::SetEnvironmentVariable("PKG_CONFIG_PATH", "$gst\lib\pkgconfig", "User")
[Environment]::SetEnvironmentVariable("Path", [Environment]::GetEnvironmentVariable("Path", "User") + ";$gst\bin", "User")
```

(Without winget: the "MSVC 64-bit" installer from https://gstreamer.freedesktop.org/download/,
"Complete" or "full". An older release's separate runtime and development installers work too.)

Open a new terminal again; `pkg-config --modversion gstreamer-1.0` should print a version.
Without GStreamer the host still builds and runs with no picture:
`cargo build --release -p sill-windows --no-default-features`.

## 2. The code

```powershell
git clone https://github.com/shinben0327/sill.git
cd sill
git checkout windows-host
cd RustHost
cargo build --release -p sill-windows
```

## 3. First run

```powershell
cargo run --release -p sill-windows -- run --pair
# with Send Audio (the FDK AAC library, built from source by MSVC):
cargo run --release -p sill-windows --features sound -- run --pair
```

The log's first lines say which video encoder it found (NVIDIA, Intel Quick Sync, AMD, Media
Foundation, or x265 in software); `$env:SILL_WINDOWS_ENCODER="mf"` (or `nvenc`, `qsv`, `amf`,
`x265`) picks one.

- Windows Defender Firewall asks whether `sill-windows` may use the network the first time it
  listens: allow it on **private** networks (home Wi-Fi), not public ones.
- The terminal shows a pairing code and a QR code. In Sill on the iPhone, the PC should appear
  under its computer name; pick it and type the code (or scan the QR code).
- What should work: the PC is found, pairing succeeds, the device connects and stays
  connected; the Desktop shows the primary monitor (another monitor through the Desktop's
  stops), and taps, drags, scrolling and typing land where aimed; a window streams alone;
  the device's window bar lists the PC's windows with
  thumbnails, "All apps" lists the Start menu's apps with their icons and opens one, and text
  copied on either side reaches the other (once the device subscribes, as with the Mac).
- Sill's icon sits in the notification area (perhaps under the ^ overflow arrow; drag it out
  to keep it in view). Its menu has what the Mac's and GNOME's have: Pair iPhone or iPad…,
  the stream settings, Remote Access, Paired Devices, Launch at Login, Quit. Pairing opens a
  window with the code and QR code. `run --no-tray` keeps to the terminal.
- `sill-windows info` prints the name, Mac ID, key and where its files are
  (`%APPDATA%\Sill`); `sill-windows devices` lists paired devices.

If something fails, the log in the terminal says what; `$env:RUST_LOG="debug"` before
`cargo run` says more.

Checks that need no device and change nothing on the screen (Claude runs these itself):

```powershell
sill-windows windows [--thumbnails DIR]       # monitors and the windows devices would see
sill-windows apps [--icons DIR]               # "All apps", with icons
sill-windows check-video [--monitor \\.\DISPLAY2 | --window KEY | --placeholder] [--standard] [--speed] [--dump FILE]
sill-windows check-sound                      # with --features sound
```

`cargo build` on a newer Rust than the Linux machine's may warn that `fetch_update` is
deprecated; the checks lint with the same Rust as Linux: `rustup toolchain install 1.91 -c
clippy -c rustfmt`, then `cargo +1.91 clippy …` and `cargo +1.91 fmt`.

## 3a. Sill as an app

To have Sill like any other app, in the Start menu and started at login, with no terminal:

```powershell
powershell -ExecutionPolicy Bypass -File RustHost\packaging\windows-install.ps1
```

It builds (release, with Send Audio; `-NoSound` without, `-NoBuild` uses what is built), copies
`Sill.exe` (the app) and `sill-windows.exe` (the commands above) to
`%LOCALAPPDATA%\Programs\Sill`, adds Sill to the Start menu, turns on Launch at Login and opens
Sill. Run it again after pulling to update; `-Uninstall` takes it out (pairings stay in
`%APPDATA%\Sill`). No administrator rights.

- `Sill.exe` is a new program to Windows Defender Firewall, which asks again: allow it on
  **private** networks. A prompt left unanswered is taken as Block, on every profile; then, in
  PowerShell as administrator:
  `Get-NetFirewallApplicationFilter | Where-Object Program -like '*\Programs\Sill\Sill.exe' | Get-NetFirewallRule | Remove-NetFirewallRule`
  and `New-NetFirewallRule -DisplayName Sill -Direction Inbound -Action Allow -Profile Private -Program "$env:LOCALAPPDATA\Programs\Sill\Sill.exe"`.
- The app's log is `%LOCALAPPDATA%\Sill\Sill.log` (the run before, `Sill.previous.log`).
- One host runs at a time: opening Sill again, or `sill-windows run`, while it runs says so
  and stops. Quit Sill from its menu before running one from a terminal.

## 4. Checklist for each phase

| Phase | What to try | Works when |
|---|---|---|
| W1 | `run --pair`, pair the iPhone, reconnect after quitting and starting again | found on Bonjour, paired, connects again without pairing |
| W2 | The Desktop on the iPhone; tap, drag, scroll, type | picture follows the screen, input lands where aimed |
| W3 | Windows and apps in Sill; stream one window; open an app | the list matches, a window is sized to the device and put back |
| W4 | Tray menu, clipboard both ways, Send Audio, lock the PC, Launch at Login | each as on the Mac and Linux hosts |
| W5 | The Virtual Desktop (needs the Virtual Display Driver; not built yet) | a monitor appears at the device's size, goes when stopped |

All of W1–W4 is in the build and can be tried at once; none of it has run on Windows before,
so expect fixes. For each that fails, the terminal's lines around it (with
`$env:RUST_LOG="debug"`) are what Claude needs.

## 5. Working with Claude on Windows

Install Claude Code on Windows and open it in the `sill` folder. Everything it needs is in the
repository, not in the Linux session's memory:

- `RustHost/CLAUDE.md`: the hosts' rules (checks, never touching the real session, commit style).
- docs/windows-host-plan.md: the plan, its phases and the answers already given.
- docs/steps/2026-12-07-windows-host.md: what was done and what is next, newest last.

Tell it which phase you are testing and paste what the terminal shows.
