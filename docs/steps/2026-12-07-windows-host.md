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
