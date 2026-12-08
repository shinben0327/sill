# The Sill Linux GNOME Shell extension

GNOME on Wayland does not let an ordinary process list other applications' windows or arrange
them. GNOME Shell can. This extension is the small piece of the Sill Linux host that runs inside
GNOME Shell: it exports a D-Bus service on the session bus that `sill-linux` uses to list
windows, bring one forward, close, minimize or full-screen it, launch apps, follow the pointer
(where it is and its picture, so a device can draw it) and open the shell's views for a device's
trackpad gestures. It reads no window contents (Mutter's ScreenCast does the streaming).

It also puts the host's icon and menu in the top bar (`indicator.js`), what Sill's menu bar item
is on a Mac. The menu is a client of the host's own control interface
(`io.github.shinben0327.SillLinux1`, `crates/sill-linux/src/control.rs`): it reads `Status` (JSON)
again at each `Changed` signal, changes settings through the host, and shows the pairing window
(code, QR code, time left) whenever one is open, as a non-modal dialog. With no host running it
offers to start the `sill-linux.service` user unit (`sill-linux install`).

## Install

```
sill-linux extension install     # writes this version to ~/.local/share/gnome-shell/extensions and enables it
sill-linux extension status      # whether it runs, and the windows it lists
```

GNOME Shell on Wayland loads a newly installed extension at the next login, so log out and back
in once. An update of an extension the shell already knows is enabled at once. The files are
built into the `sill-linux` binary, so the extension always matches the host that installs it.
Without the extension the host still serves the Desktop and the apps; devices see no windows.
If GNOME has every user extension switched off (the Extensions app's main switch,
`org.gnome.shell disable-user-extensions`), `sill-linux extension install` and `status` say so.

To remove it: `gnome-extensions uninstall sill-linux@shinben0327.github.io`.

## The interface

Bus name `io.github.shinben0327.SillLinux.Shell`, object `/io/github/shinben0327/SillLinux/Shell`,
interface `io.github.shinben0327.SillLinux.Shell1`. Any process of the user's session may call it,
as with Mutter's own ScreenCast and RemoteDesktop interfaces.

| Member | What |
|---|---|
| `ListWindows() → aa{sv}` | The windows a person would switch between, front to back (see below). |
| `Activate(t id) → b` | Bring forward and focus (a minimized window comes back). |
| `Close(t id) → b` | Ask to close (the app may ask to save first). |
| `Minimize(t id) → b` | Minimize. |
| `SetFullscreen(t id, b on) → b` | Enter or leave full screen. |
| `SetMaximized(t id, b on) → b` | Maximize or restore. |
| `MoveResize(t id, i x, i y, i w, i h) → b` | Place the frame (logical pixels), leaving full screen or maximized first, moved left and up as far as it must to stay on its monitor's work area. |
| `Thumbnail(t id, u w, u h) → ay` | The frame (no shadows) scaled to w×h on the GPU, as PNG; empty for a minimized or missing window. |
| `LaunchApp(s app_id) → b` | Open an app by its `.desktop` ID, or bring it forward. |
| `Pointer() → (d x, d y)` | Where the pointer is, in logical pixels (the windows' `x` and `y`). |
| `CursorSprite() → (ay png, d hot_x, d hot_y, d width, d height)` | The pointer's picture as PNG at its own pixels; hotspot and size in logical pixels. Empty PNG while it is hidden or has none. |
| `WatchPointer(b watch)` | From `true` until `false` or the caller leaves the bus, the two pointer signals below come. |
| `Gesture(s gesture) → s` | One of the Sill app's trackpad gestures as the shell's views and workspaces (below); what it did, in words. |
| signal `WindowsChanged` | Something `ListWindows` answers changed (settled for 100 ms). |
| signal `PointerMoved(d x, d y)` | While watched: the pointer moved (at most every 8 ms). |
| signal `CursorChanged` | While watched: its picture changed (at most every 50 ms); `CursorSprite` has it. |
| property `Version u` | 2. It rises only with a change a client must know of (2: the pointer and gestures). |

Each window method returns `false` when no such window is listed. A window is named by Mutter's
window ID, the ID Mutter's `ScreenCast.Session.RecordWindow` takes as `window-id`.

`ListWindows` dictionaries: `id t`, `title s`, `app_id s` (the `.desktop` ID without `.desktop`,
else the window's application ID), `app_name s`, `pid i`, `focused b`, `minimized b`,
`fullscreen b`, `maximized b`, `x i`, `y i`, `width i`, `height i` (the frame, logical pixels),
`buffer_x i`, `buffer_y i`, `buffer_width i`, `buffer_height i` (the frame and the shadows the
client draws around it), `monitor i`, `workspace i` (-1: every workspace),
`on_active_workspace b`, `scale d` (its monitor's scale). New keys may be added without raising
`Version`; clients ignore keys they do not know and default missing ones.

## Why the buffer rectangle

Mutter streams a window as a picture the size of its monitor with the window's *buffer* at the
top left: the frame plus the shadows a client-side-decorated window draws. Pointer positions for
the stream are in that picture. The host crops the picture to the frame (`buffer` → `frame`
offset) and adds the same offset to pointer positions (`RustHost/crates/sill-linux/src/gnome_screen.rs`,
`window_crop`).

## Thumbnails

`Thumbnail` draws the window actor's content (`Meta.WindowActor.paint_to_content`) into a small
Cogl offscreen texture with mipmapped filtering, cropping the shadows through texture
coordinates, and encodes only that small picture (`Shell.Screenshot.composite_to_stream`). Cogl
queues drawing, so the framebuffer is flushed before the read-back; without the flush the
picture comes back empty. The host turns the PNG into the JPEG devices take.

## The pointer

The host leaves the pointer out of the picture (ScreenCast `cursor-mode` hidden) and devices draw
it themselves. `Meta.CursorTracker` has its position (`get_pointer`, fractions of a pixel) and its
picture (`get_sprite`, a Cogl texture, with `get_hot` and `get_scale`: the texture's pixels times
the scale are logical pixels, so a 48 px picture at scale 0.5 on a 200 % monitor is a 24 px
pointer). The picture is encoded as `Thumbnail`'s is. The tracker's `position-invalidated` and
`cursor-changed` are listened to only while some caller watches, and throttled, so nothing runs
for the pointer while nobody streams.

A shell that has never had a pointer over a window may have no picture yet (the headless test
shell, before the pointer first crosses its window): `CursorSprite` is empty then.

## Gestures

| Gesture | Mac | Here |
|---|---|---|
| `swipeUp` | Mission Control | the overview |
| `swipeDown` | App Exposé | closes the overview or the app grid; nothing on the desktop (GNOME has no App Exposé) |
| `swipeLeft` / `swipeRight` | the Space on the right / left | the workspace on the right / left (`Main.wm.actionMoveWorkspace`) |
| `pinch` | Apps | the app grid, or brings back what a spread put away |
| `spread` | Show Desktop | closes the app grid or the overview, else minimizes the active workspace's windows (and the next spread or pinch brings them back) |

Unlike the Mac host, which posts keyboard shortcuts and remembers the view its last gesture
opened, the extension reads what the shell shows (`Main.overview.visibleTarget`, the app grid's
button), so a view closed with the desktop's own keyboard is never mistaken for open.

## Testing

`RustHost/scripts/headless-test.sh` installs this checkout's extension into a private headless
GNOME Shell and runs the window tests against it (`the_gnome_windows_are_listed_streamed_and_commanded`),
and the pointer and gestures (`tests/gnome_pointer.rs`).

## License

The extension's files are under your choice of the Apache License 2.0 (the rest of the
repository's, see its LICENSE) or the GNU General Public License, version 2 or (at your option)
any later version (`LICENSE-GPL-2.0` here): `SPDX-License-Identifier: Apache-2.0 OR
GPL-2.0-or-later`. GNOME Shell is under GPL-2.0-or-later, and extensions.gnome.org distributes
extensions under terms compatible with it; offering both keeps the extension usable there and
under the same license as the host that installs it.

The top-bar glyphs in `icons/` are Sill's own menu bar glyph (the Mac's `StatusGlyph`), drawn from
the project's `design/AppIcon.svg`, so they stay under the Apache License 2.0 as that artwork is
(`SPDX-License-Identifier: Apache-2.0` in each file). The Sill name and icon identify the Sill
project this host serves; the Apache License grants no trademark rights (its section 6), and they
are used here only to say what the host is for.
