# The Sill Linux GNOME Shell extension

GNOME on Wayland does not let an ordinary process list other applications' windows or arrange
them. GNOME Shell can. This extension is the small piece of the Sill Linux host that runs inside
GNOME Shell: it exports a D-Bus service on the session bus that `sill-linux` uses to list
windows, bring one forward, close, minimize or full-screen it, and launch apps. It reads no
window contents (Mutter's ScreenCast does the streaming) and does nothing on its own.

## Install

```
sill-linux extension install     # writes this version to ~/.local/share/gnome-shell/extensions and enables it
sill-linux extension status      # whether it runs, and the windows it lists
```

GNOME Shell on Wayland loads a newly installed extension at the next login, so log out and back
in once. An update of an extension the shell already knows is enabled at once. The files are
built into the `sill-linux` binary, so the extension always matches the host that installs it.
Without the extension the host still serves the Desktop; devices see no windows.

To remove it: `gnome-extensions uninstall sill-linux@saffsanity.github.io`.

## The interface

Bus name `io.github.saffsanity.SillLinux.Shell`, object `/io/github/saffsanity/SillLinux/Shell`,
interface `io.github.saffsanity.SillLinux.Shell1`. Any process of the user's session may call it,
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
| signal `WindowsChanged` | Something `ListWindows` answers changed (settled for 100 ms). |
| property `Version u` | 1. It rises only with a change a client must know of. |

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
offset) and adds the same offset to pointer positions (`LinuxHost/crates/sill-host/src/screen.rs`,
`window_crop`).

## Thumbnails

`Thumbnail` draws the window actor's content (`Meta.WindowActor.paint_to_content`) into a small
Cogl offscreen texture with mipmapped filtering, cropping the shadows through texture
coordinates, and encodes only that small picture (`Shell.Screenshot.composite_to_stream`). Cogl
queues drawing, so the framebuffer is flushed before the read-back; without the flush the
picture comes back empty. The host turns the PNG into the JPEG devices take.

## Testing

`LinuxHost/scripts/headless-test.sh` installs this checkout's extension into a private headless
GNOME Shell and runs the window tests against it (`the_gnome_windows_are_listed_streamed_and_commanded`).
