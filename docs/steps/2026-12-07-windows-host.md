**Windows host, and one code base for every non-Mac host**

Branch `windows-host` (from `linux-host`), begun 2026-12-07. Plan: docs/windows-host-plan.md.
The Linux host's log: docs/steps/2026-12-06-linux-host.md.

## Handover (read first, on any machine)

- The rules for working on the host (checks, never touching the real desktop session, commit
  style, privacy) are in `RustHost/CLAUDE.md`. Read it before changing anything.
- State on 2026-12-07: the Linux host works end to end with the user's iPhone (pairing, the
  Desktop and its stops, the Virtual Desktop, single windows at fractional scales, apps, input,
  clipboard, sound). Left on Linux: app menus (kinds 24/25/27), CI.
- The user's machine dual-boots Ubuntu 26.04 and Windows. Windows work starts with phase W1 of
  the plan, after the "before the reboot" phases done here.
- The user's answers are in the plan, §7.

## Log

### 2026-12-07 — the plan
- Researched the Windows counterparts (plan §2). Confirmed: GStreamer's `d3d11screencapturesrc`
  captures a window by HWND through Windows.Graphics.Capture (`capture-api=wgc`,
  `window-handle`, `show-border` on Windows 11); `DnsServiceRegister` advertises DNS-SD services
  (Windows 10+); process loopback (one app's sound) needs build 20348+, so Windows 11; virtual
  monitors need an IddCx driver (Virtual Display Driver, MIT, signed, on winget).
- This machine has Docker (server 29.10) and `/dev/kvm`, so Ubuntu 24.04 can be tested in a
  container with a headless GNOME Shell, and a Windows VM is possible if the user wants one.
- The branch touches no upstream file outside `RustHost/` and new `docs/` files; upstream `main`
  has nothing new since the Linux work began.

### 2026-12-07 — answers, and the branch
- The user: rename to `RustHost/` (done on `linux-host`), GStreamer on Windows, test on the real
  Windows install. `windows-host` is `linux-host` plus this branch's commits, rebuilt after the
  rename. They reboot into Windows the next day; until then the "before the reboot" phases.

### 2026-12-08 — phase 2, the split
- `RustHost/crates/sill-host` is now three crates: `sill-core` (no operating system: trust,
  doors, sessions, the coordinator, settings, the Mac's rules, the platform traits; depends on no
  zbus or GStreamer), `sill-media` (the GStreamer HEVC pipeline and AAC-ELD) and `sill-linux`
  (the GNOME platform and the `sill-linux` binary). Files were moved with `git mv` where whole,
  and split where GNOME code sat beside platform-free code (desktop, screen, clipboard, ui, apps,
  capture, sound).
- New seams: `sound::SoundSource` (the coordinator's `with_sound`; `NoSound` by default, so a
  coordinator in a test sends no sound and says so), `menu` (the status menu's model and its
  actions, which `control.rs` now only puts on D-Bus), `displays::{Display, Monitor}` and
  `fit::Rect` (were Mutter's and the shell's), `advertise::txt_record`.
- Same tests before and after (178 test functions), all green: fmt, clippy plain and with
  `sound`, `cargo test` both ways, `cargo doc` with warnings denied, `scripts/headless-test.sh`.
- Installing from source is now `cargo install --locked --path crates/sill-linux --features sound`
  (README updated). The user's installed binary was not touched.
- Not yet: `cargo check --target x86_64-pc-windows-gnu` for core (the target and a MinGW C
  compiler for aws-lc-sys are phase 4's first step).

### 2026-12-08 — phase 3, other Ubuntu releases in containers
- `RustHost/scripts/container-test.sh 24.04|26.04 [CMD…|shell]`: a Docker image of that Ubuntu
  release with its GNOME Shell, Mutter, PipeWire, GStreamer and rustup's Rust; builds, runs
  `cargo test`, then `scripts/headless-test.sh` inside, as the user, with output in
  `target/container-<release>/` and crates cached in `~/.cache/sill-container/`. GNOME Shell 46
  needs a system bus to start (it asks logind), so the container runs an empty stand-in.
- GNOME 46 (Ubuntu 24.04) now works, all desktop tests green there. What it needed, all in the
  extension, found at run time in one `compat` object: `get_maximized()` and `maximize(flags)`
  where newer Mutter has `is_maximized()` and `maximize()`; the cursor tracker from
  `Meta.CursorTracker.get_for_display()`; Cogl's context from `Clutter.get_default_backend()`.
  `metadata.json` lists 46 to 50. (`is_maximized()` is likely missing on GNOME 48 too, which the
  extension claimed before; now it works either way.)
- The harness: GNOME 46 opens the overview at start, over the windows, so `headless-test.sh`
  closes it through the extension first (and the gesture test starts from the desktop either
  way); it shows the shell's log when the shell dies, and exports `SILL_TEST_SHELL_LOG`. The
  fractional-scale test asks Mutter which scales it offers and skips when 4/3 is not among them
  (46's virtual monitor offers 1, 2…; 50's has 4/3).
- Known: in the 26.04 container (GNOME 50.1, same as this machine) the pointer test moves the
  pointer to (0, 400) or (320, 0) instead of (320, 400), every time; the same test passes on this
  machine's own GNOME 50.1 and in the 24.04 container, the loopback input tests pass in both
  containers, and the user's real session works. Not a pause and not a missing stream consumer
  (both tried). Left open; it does not affect the host.

### 2026-12-08 — phase 4 begins: core builds for Windows
- `RustHost/scripts/windows-check.sh`: `cargo check` and clippy for `x86_64-pc-windows-gnu` in a
  Docker container with MinGW-w64 (nothing installed here), GStreamer's -sys crates told the
  libraries' names instead of asking pkg-config. Without `sound`: the FDK AAC library does not
  compile with MinGW; MSVC builds it on Windows. Both container scripts now take this machine's
  Rust version (1.91), so they lint as here.
- Core was Unix-only in four places, now in one module, `sill_core::os`, the only `cfg` in core:
  the store's 0700/0600 modes, Linux's `TCP_USER_TIMEOUT` (the Mac's 15 s drop time; keepalive
  alone elsewhere), tailscaled's local API (its Unix socket, or its named pipe on Windows), and
  the machine's name (`/proc` or `COMPUTERNAME`).
- `store::Sealer`: secrets (identity, recognition key, paired devices) are sealed at rest when a
  platform gives one (DPAPI on Windows); settings stay plain text. Linux gives none.
- `sill-protocol`, `sill-core` and `sill-media` pass check and clippy for Windows.

### 2026-12-08 — phase 4: the `sill-windows` crate, enough for W1
- `RustHost/crates/sill-windows`: the binary `sill-windows` (`run [--pair]`, `devices`,
  `remove`, `info`, `login on|off`) runs core with no screen and no desktop yet: the home and
  remote doors, pairing (code and QR in the terminal), Bonjour, the lock, the store. On Linux it
  builds a stub that says to run sill-linux.
- Windows modules (type-checked and linted by `scripts/windows-check.sh`, not yet run):
  `discovery` (`DnsServiceRegister`), `dpapi` (core's `Sealer` with `CryptProtectData`; the
  store in `%APPDATA%\Sill`), `autostart` (the `Run` key), `input` (`SendInput`: scan codes,
  absolute positions over the virtual screen, wheel, `KEYEVENTF_UNICODE` text), `lock`
  (`WTSSessionInfoEx`: active and the lock flag, polled 1 s while a device is connected, 30 s
  otherwise). Unsafe is allowed only in those modules, each block with its `SAFETY` reason.
- Pure and tested here: `keys` (evdev → scan codes, every key core makes has one; buttons; wheel
  units with the rest carried; stream → virtual-desktop coordinates) and `lock`'s reading.
- Core: `keys::TextEntry` (GNOME's Ctrl+Shift+U entry, or each character as its keysym, which
  Windows types as itself; an `InputSink` says which) and `ui::announce` (what the host says
  about pairing events, shared by the Linux notifier and the Windows terminal).
- Next: the windows and apps list, clipboard, tray, then the capture pipeline (phase 5).

### 2026-12-08 — phase 6 early: docs/windows-setup.md
- The Windows machine's setup (winget: Git, rustup, the VS Build Tools' C++ workload; GStreamer
  only from W2), building `windows-host`, the first run for W1, a checklist per phase, and how
  Claude on Windows picks up the work from the repository. Written now so the first reboot can
  try W1 whatever else is done by then.
- `sill-windows` no longer depends on `sill-media` until the capture pipeline uses it (phase 5),
  so W1 builds without GStreamer.

### 2026-12-08 — phase 4: windows, apps and the clipboard on Windows
- `listing` (pure, tested here): which top-level windows are listed (what the taskbar shows:
  visible, titled, unowned or asking for a button, not a tool window, not cloaked except for
  another virtual desktop, which is listed off screen), their logical size at the monitor's DPI,
  the invisible resize borders as the frame offset and kept outside the frame when placing,
  where a minimized window comes back, full screen (no caption, covering the monitor). Apps are
  named by the "All apps" folder's IDs (`shell:AppsFolder`, packaged and desktop apps alike); a
  window finds its app by the AppUserModelID it sets, else by its program through the folder's
  shortcut targets (known-folder GUIDs expanded), so a launched app's window is found as on GNOME.
  Uninstallers, documents, links and help files are not listed.
- `desktop` (`WindowsDesktop`): `EnumWindows` every 500 ms, sent when changed; activate (joins the
  foreground thread's input for the moment, as Windows allows), close (`WM_CLOSE`), minimize,
  maximize, place (`SetWindowPos`); full screen is maximize (Windows has none of its own);
  thumbnails through `PrintWindow` (`PW_RENDERFULLCONTENT`), cut to the frame. The process is
  per-monitor DPI aware from the start, so positions are physical pixels everywhere.
- `apps`: the folder's entries with names, targets and 64 px icons (`IShellItemImageFactory`);
  opening one with `ShellExecuteExW` (`shell:AppsFolder\<ID>`, or the program's path).
- `clipboard` (`WindowsBoard`): a message-only window on its own thread listens for changes and
  sets text (`CF_UNICODETEXT`); its own changes are not sent back (the clipboard's sequence
  number), nor are ones a password manager marks `ExcludeClipboardContentFromMonitorProcessing`.
- Core: `apps::png_from_bgra` and `thumbnails::jpeg_from_bgra` (Windows' bitmaps to the icons and
  thumbnails devices take), tested here.
- `sill-windows run` now gives core this desktop and clipboard (still no screen). All of it is
  type-checked and linted for Windows; none has run on Windows yet. Next: the tray menu, firewall
  rules, then the capture pipeline (phase 5).

### 2026-12-08 — phase 4: the tray menu and the pairing window on Windows
- Core: the menu's lines (`menu::items`: the same items, words and order as the GNOME menu's
  `indicator.js`) and what picking one does (`menu::perform`, with the platform's Launch at
  Login passed in; it says when the coordinator must hear `SettingsChanged`), the status line,
  the pairing window's words (`menu::pairing_text`, `time_left`), and `ui::render_svg` for a
  platform that draws pictures itself. Tested here against a real `Host` in a temporary store.
- `look` (pure, tested): which glyph shows (idle, connected, streaming; the extension's SVGs,
  drawn from Sill.app's glyph), drawn white on a dark taskbar and black on a light one, and the
  tooltip cut to Windows' 127 characters.
- `tray`: one thread with a hidden window: the notification-area icon (`Shell_NotifyIconW`,
  version 4; added again when Explorer restarts; redrawn when the theme changes), its popup
  menu from `menu::items`, notifications for what the host says about pairing (as GNOME's
  notifications), and the pairing window (title, words, the QR code, the code, the time left,
  Cancel; closing it cancels, as Sill.app's). The host's changes reach the thread as a posted
  message; window procedures never hold the state across a Windows call that sends messages
  back. `run --no-tray` keeps to the terminal.
- Firewall rules wait for the installer (W6): Windows asks on the first listen, and a rule made
  without asking needs administrator rights. Phase 4 is otherwise done; next is phase 5, the
  capture pipeline in `sill-media` and a Windows `Screen`.

### 2026-12-08 — phase 5: the picture and sound on Windows
- `sill-media`: a pipeline's source is a `video::Source`: a PipeWire node (GNOME, as before) or a
  monitor or window through `d3d11screencapturesrc` (DXGI duplication for a monitor,
  Windows.Graphics.Capture for a window, the cursor drawn in, no yellow border). The texture
  stays on the GPU: `d3d11convert` makes NV12 (scaled for Standard or a window's size) for
  `nvd3d11h265enc`, `qsvh265enc`, `amfh265enc` or `mfh265enc`, picked in that order
  (`SILL_WINDOWS_ENCODER` picks one); x265 gets it downloaded. GNOME's encoders and their order
  are unchanged. The Windows encoders' settings (CBR, no B-frames, no lookahead, the fastest
  preset for Prioritize Speed) are set only where the element has the property, since names
  differ between GStreamer releases. Sound: `AudioSource::WindowsLoopback` (`wasapi2src`).
- `monitors` (pure, tested): Windows' monitors as core's displays (`\\.\DISPLAY1` is the
  connector, "Display 1" the name; the area in logical pixels at the monitor's own scale), which
  monitor a Desktop stop names, which one holds most of a window.
- `screen` (`WindowsScreen`): the Desktop (a monitor, input in its pixels), a window (input in
  its frame's logical pixels, placed on where the frame is now, looked at four times a second),
  the lock placeholder; the Virtual Desktop says it needs the virtual display driver (W5).
- `sill-windows` features: `capture` (default; needs GStreamer, docs/windows-setup.md) and
  `sound`. Without GStreamer, `--no-default-features` builds a host with no picture.
- To check on Windows first: whether Windows.Graphics.Capture's picture of a window includes
  the invisible resize borders (then it needs the frame offset cut off, as GNOME's crop does),
  which encoder properties each element really has (debug log: "has no property"), and the
  caps `d3d11screencapturesrc` offers at 120 fps.

### 2026-12-08 — on Windows: the first build and what it found
- The Windows install of the same machine: Windows 11 (build 26300), an NVIDIA laptop GPU, one
  2560×1600 monitor at 150 %. Rust stable (MSVC) and 1.91 for the checks, VS Build Tools 2022,
  GStreamer 1.28.9 from winget (one installer since 1.26: runtime, development files and its own
  `pkg-config.exe`; docs/windows-setup.md updated).
- Everything builds with MSVC on the first try, with and without `capture` and with `sound` (FDK
  AAC compiles under MSVC). fmt, clippy (1.91, all three feature sets), and the tests of
  protocol, core, media and the Windows crate pass on Windows.
- New read-only checks, run here without a device and without touching the session:
  `sill-windows windows [--thumbnails DIR]`, `apps [--icons DIR]`, `check-video [--monitor |
  --window KEY | --placeholder] [--standard] [--speed] [--dump FILE]`, `check-sound`.
- Works on real hardware: a monitor through DXGI into `nvd3d11h265enc` at 2560×1600, 120 fps
  (and 1708×1068 at Standard), keyframe requests answered, the dump decodes to the right
  picture; a window through Windows.Graphics.Capture; the lock placeholder (2 fps, the words
  drawn); WASAPI loopback into AAC-ELD (packets of silence when nothing plays); "All apps":
  252 apps, every one with an icon (packaged apps, PWAs, non-Latin names), in about 5.6 s;
  window thumbnails; secrets sealed by DPAPI in `%APPDATA%\Sill`.
- Answered: Windows.Graphics.Capture's picture of a window is its visible frame, without the
  invisible resize borders and without the yellow border, so no crop is needed.
- Fixed:
  - `nvd3d11h265enc` calls no reordering `zerolatency` (not `zero-reorder-delay`, which was
    skipped without a word); Media Foundation has no `bframes` but a `quality-vs-speed`, now set.
  - A still window sent one frame: Windows.Graphics.Capture sends a window's frame only when it
    changes, so a device's keyframe request would go unanswered (GNOME's `keepalive-time`
    covers this). A `d3d11compositor` after the leaky queue sends the last frame again at the
    rate wanted (still window: 359 frames, 86 KB in 3 s). Monitors need none: DXGI repeats.
  - The window list showed what the taskbar does not: a suspended packaged app's frame and its
    `CoreWindow`, and the touch keyboard's host. All three are cloaked by the shell on no
    virtual desktop (a null desktop ID); now a shell-cloaked window is listed only when it is on
    another virtual desktop.
  - Windows Terminal sets no AppUserModelID on its window: a window's app now falls back to its
    process's package (`GetApplicationUserModelId`), then its program.
  - A program that is not DPI aware (WinForms) reported scale 1 on a 150 % monitor, as
    `GetDpiForWindow` answers 96 for it: a window's scale is now its monitor's DPI (positions
    here are physical). Its thumbnail filled two thirds of the picture, as `PrintWindow` draws
    such a window at its own size: `listing::as_drawn` cuts it where it is drawn.
  - Several Start menu shortcuts start powershell.exe (Anaconda's prompt among them): the
    plainest names the program's windows (its name holds the program's, the shortest).
  - The host's name was `COMPUTERNAME`, upper case; now the DNS host name as Settings shows it
    (the `hostname` crate, in core's `os`, Windows only).
- Not tried yet, for the user (they touch the session or need the iPhone): the firewall prompt
  and `run --pair` with the iPhone (W1), input on the Desktop (W2), opening an app and streaming
  a window to the device (W3), the tray, clipboard, Send Audio on the device, locking, Launch at
  Login (W4).

### 2026-12-08 — first try with the iPhone
- "Nothing answered at <the PC's address>": the doors bound `::`, which on Windows is IPv6 only
  (IPV6_V6ONLY is on by default there, off on Linux). `os::listen` asks for dual stack; fixed.
- Also found: the PC's Wi-Fi profile was Public, and Windows Firewall's rule (the user allowed
  Private only, as the setup says) blocks the host there; the Wi-Fi must be Private (the
  user's change, in Settings). Bonjour discovery is blocked on Public too.
- A core test that listens on `::` made Windows Firewall ask about the test binary; it is
  ignored on Windows by default now.
- The pairing window shows Sill's app icon (it had Windows' blank one); the tray's glyph stays.
- With the iPhone (after the network was made Private): pinch zoom, the Desktop, opening an
  app and Send Audio work. Not working: gestures (the Windows desktop took none, so it never
  offered them; now Windows' own shortcuts) and the Desktop stuck at "Desktop 2" (the
  Virtual Desktop switch was on and Windows makes none yet; a screen now says so, and the
  Virtual Desktop is then not a stop).
- Remote Access through Tailscale needs Tailscale on the PC (not installed yet); the remote
  door listens on 7455, both IPv4 and IPv6 since the dual-stack fix.
- Tailscale on Windows did not work: interfaces are told apart by Linux's names, case and
  all, and Windows' adapter is "Tailscale", so it counted as a LAN: no Tailscale address was
  offered, and a tailnet connection was classified as from the internet and refused at the
  remote door. Fixed (case ignored, Windows' loopback, Hyper-V switches as bridges). Linux's
  names are lower case, so the Linux host never had this. Also, the PC's Remote Access was
  off (`remote_access = false`): the remote door listens only while it is on or a pairing
  window is open. Still missing on Windows: the default route (no /proc/net/route), so the
  router's public address for the internet switch.

### 2026-12-09 — Sill as an app
- The user asked for an app instead of a terminal, opened at login. `Sill.exe` is a second
  binary of the crate (`app_main.rs`, building `main.rs` in): the Windows subsystem, so no
  console; the log goes to `%LOCALAPPDATA%\Sill\Sill.log`; an error that would end the program
  says so in a message box. `sill-windows.exe` stays the terminal's.
- Both carry Sill's icon and name (`build.rs`: `Sill.ico`, written from the app icon by look.rs's
  ignored `write_sill_ico`, and version info, through rc.exe; skipped off Windows, so the Linux
  check is unchanged). Task Manager and Explorer say "Sill".
- One host per session (a `Local\Sill.Host` mutex): Sill from the Start menu while the one
  started at login runs says it already runs, instead of a second tray icon and a second
  Bonjour name. Launch at Login registers `Sill.exe` when it is beside the program.
- `RustHost/packaging/windows-install.ps1` builds, installs to `%LOCALAPPDATA%\Programs\Sill`,
  adds the Start menu shortcut, turns on Launch at Login and opens it; `-Uninstall`. A stopgap
  for W6's installer.
- Tried here: installed, running from the Start menu's copy, the Run key pointing at it, the
  log written, a second host refused, the version info read back. Windows Firewall asked again
  for the new program (the user allowed Private); a prompt left unanswered records Block on
  every profile, which the setup says how to undo.


### 2026-12-09 — the checks before main
- Run here through WSL's Docker, on a clean clone: fmt, clippy (with and without sound) and
  docs on Ubuntu 26.04; `container-test.sh 24.04` (build, tests, the desktop tests in GNOME
  46) and `windows-check.sh` pass. On Windows: fmt, clippy, tests and docs pass.
- Two script fixes on the way: `container-test.sh` failed for any user ID but 1000 (D-Bus could
  not look the user up), and both container scripts mounted `RustHost` alone while sill-windows
  takes the app icon from `design/`.
- `container-test.sh 26.04` (GNOME Shell 50.1, the image's current packages) fails four desktop
  tests: an absolute pointer move lands on one axis only (`gnome_pointer`, and
  `the_gnome_desktop_takes_input`), and windows come out at 960×600 where 1280×800 is expected
  (the virtual monitor at another scale). Nothing the Windows work changed reaches them; the
  Linux host was developed against the machine's own GNOME 50 with `headless-test.sh`. To be
  run there before anything else: whether the machine's GNOME passes, or a newer 50.x changed.

### 2026-12-10 — Sill's icon on Linux
- The app grid showed "Sill Linux host" with the stock `phone-symbolic`, and notifications the
  stock `video-display`. `sill-linux install` now also writes Sill's app icon to
  `$XDG_DATA_HOME/icons/hicolor/scalable/apps/sill-linux.svg` (the user's part of the theme
  every icon theme falls back to; looked up through Yaru here), and the desktop entry says
  `Icon=sill-linux`; `uninstall` removes it.
- The icon is `design/AppIcon.svg`, as Windows' `Sill.ico` is: the app icon and its corner
  radius moved from sill-windows' `look` to `sill_core::ui` (`APP_ICON`, `APP_ICON_CORNER`),
  and `rounded_app_icon()` masks it to the rounded square with the Mac icon grid's margin (824
  of 1024), so it sits as large as the apps beside it. GNOME draws it with librsvg; checked
  rendered at 256 px, and by resvg in the test.
- Notifications carry the icon once installed (the stock one before), and the `desktop-entry`
  hint, so GNOME shows them as Sill's; the entry says `X-GNOME-UsesNotifications=true`, which
  lists Sill in Settings → Notifications.
- An installed host takes the icon at `sill-linux install` again (the README's update step now
  says so). The machine's own GNOME 50 passes `headless-test.sh` in full, so the 26.04
  container's four failures (above) are the container's.


### 2026-12-10 — the top-bar glyph drew nothing
- After the reinstall the user saw an empty top-bar button. The three glyphs
  (`gnome-extension/…/icons/*-symbolic.svg`, unchanged since 2026-12-07) began with a long
  licence comment, which put `<svg` at byte 329. GNOME Shell loads them through gdk-pixbuf, which
  knows an SVG only by `<svg` in the first 256 bytes, so St could not load them ("Could not load
  a pixbuf from icon theme") and the button showed nothing. The running shell had kept the old
  extension's icon until the files were rewritten.
- Reproduced in the private headless shell with a probe added to a scratch copy of the
  extension: the icon's content stayed null with the warning; with the comment moved inside
  `<svg>` it loads (an `St.ImageContent`) and the warning is gone. `gnome_knows_the_glyphs_for_svg`
  keeps every glyph's `<svg` in its first 256 bytes. Windows draws them with resvg, which never
  minded.
- Checks: fmt, clippy (with and without sound), tests, docs, `headless-test.sh`,
  `container-test.sh 24.04` and `windows-check.sh` pass.
