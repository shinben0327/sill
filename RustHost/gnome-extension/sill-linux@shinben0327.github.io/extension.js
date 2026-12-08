// SPDX-License-Identifier: Apache-2.0 OR GPL-2.0-or-later
//
// The Sill Linux host's window service.
//
// GNOME on Wayland lets no ordinary process list or arrange other applications' windows; GNOME
// Shell can. This extension exports what sill-linux needs on the session bus and nothing else:
//
//   bus name   io.github.shinben0327.SillLinux.Shell
//   path       /io/github/shinben0327/SillLinux/Shell
//   interface  io.github.shinben0327.SillLinux.Shell1   (INTERFACE below)
//
// Windows are named by Mutter's window ID (`Meta.Window.get_id()`), the ID Mutter's ScreenCast
// `RecordWindow` takes as `window-id`, so sill-linux can stream the window it lists.
//
// Like Mutter's own ScreenCast and RemoteDesktop interfaces, the service answers any process of
// this user's session; it lists and arranges windows, reports the pointer (where it is and its
// picture) and opens the shell's own views. It never reads the windows' contents.
//
// RustHost/gnome-extension/README.md describes the interface; RustHost/crates/sill-linux/src/shell.rs
// is its client.

import Clutter from 'gi://Clutter';
import Cogl from 'gi://Cogl';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';
import Shell from 'gi://Shell';

import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';

import {SillIndicator} from './indicator.js';

const BUS_NAME = 'io.github.shinben0327.SillLinux.Shell';
const OBJECT_PATH = '/io/github/shinben0327/SillLinux/Shell';
// Rises with each change a client must know of; additions to the window dictionary do not raise it.
const VERSION = 4;
// Changes in a burst (a window resizing, a title typing) become one signal after this many ms.
const SETTLE_MS = 100;
// While watched, PointerMoved comes at most this often (ms): about 120 a second.
const POINTER_MS = 8;
// And CursorChanged at most this often (ms): an animated pointer (busy) changes every frame.
const CURSOR_MS = 50;

const INTERFACE = `
<node>
  <interface name="io.github.shinben0327.SillLinux.Shell1">
    <!-- The windows a person would switch between, front to back. Each is a dictionary:
         id t, title s, app_id s (the .desktop file ID without ".desktop", or the window's
         application ID), app_name s, pid i, focused b, minimized b, fullscreen b, maximized b,
         x i, y i, width i, height i (the frame in logical pixels), buffer_x i, buffer_y i,
         buffer_width i, buffer_height i (the frame and its client-drawn shadows), monitor i, workspace i (-1 on
         every workspace), on_active_workspace b, scale d (its monitor's scale). -->
    <method name="ListWindows">
      <arg type="aa{sv}" name="windows" direction="out"/>
    </method>
    <!-- Each returns false when no such window is listed. -->
    <method name="Activate">
      <arg type="t" name="id" direction="in"/>
      <arg type="b" name="found" direction="out"/>
    </method>
    <method name="Close">
      <arg type="t" name="id" direction="in"/>
      <arg type="b" name="found" direction="out"/>
    </method>
    <method name="Minimize">
      <arg type="t" name="id" direction="in"/>
      <arg type="b" name="found" direction="out"/>
    </method>
    <method name="SetFullscreen">
      <arg type="t" name="id" direction="in"/>
      <arg type="b" name="fullscreen" direction="in"/>
      <arg type="b" name="found" direction="out"/>
    </method>
    <method name="SetMaximized">
      <arg type="t" name="id" direction="in"/>
      <arg type="b" name="maximized" direction="in"/>
      <arg type="b" name="found" direction="out"/>
    </method>
    <!-- The frame's new place and size in logical pixels; a maximized or full-screen window
         leaves that state first, and the frame is moved left and up as far as it must to stay
         on its monitor's work area. -->
    <method name="MoveResize">
      <arg type="t" name="id" direction="in"/>
      <arg type="i" name="x" direction="in"/>
      <arg type="i" name="y" direction="in"/>
      <arg type="i" name="width" direction="in"/>
      <arg type="i" name="height" direction="in"/>
      <arg type="b" name="found" direction="out"/>
    </method>
    <!-- A picture of the window's frame (no shadows), scaled on the GPU to width x height
         pixels, as PNG; empty when no such window is listed or it has nothing to show
         (minimized, not yet drawn). -->
    <method name="Thumbnail">
      <arg type="t" name="id" direction="in"/>
      <arg type="u" name="width" direction="in"/>
      <arg type="u" name="height" direction="in"/>
      <arg type="ay" name="png" direction="out"/>
    </method>
    <!-- Opens an app by its .desktop file ID (with or without ".desktop"), or brings its
         window forward if it runs; false when no such app is installed. -->
    <method name="LaunchApp">
      <arg type="s" name="app_id" direction="in"/>
      <arg type="b" name="found" direction="out"/>
    </method>
    <!-- Where the pointer is, in the desktop's logical pixels (the windows' x and y). -->
    <method name="Pointer">
      <arg type="d" name="x" direction="out"/>
      <arg type="d" name="y" direction="out"/>
    </method>
    <!-- The pointer's picture as PNG at its own pixels, and its hotspot and size in logical
         pixels; an empty PNG while it is hidden or has none. -->
    <method name="CursorSprite">
      <arg type="ay" name="png" direction="out"/>
      <arg type="d" name="hot_x" direction="out"/>
      <arg type="d" name="hot_y" direction="out"/>
      <arg type="d" name="width" direction="out"/>
      <arg type="d" name="height" direction="out"/>
    </method>
    <!-- While some caller watches (from true until it says false or leaves the bus), the
         pointer's signals come: PointerMoved, CursorChanged. -->
    <method name="WatchPointer">
      <arg type="b" name="watch" direction="in"/>
    </method>
    <!-- One of the Sill app's trackpad gestures (swipeUp, swipeDown, swipeLeft, swipeRight,
         pinch, spread) as the shell's own views and workspaces; what it did, in words. -->
    <method name="Gesture">
      <arg type="s" name="gesture" direction="in"/>
      <arg type="s" name="did" direction="out"/>
    </method>
    <!-- Something ListWindows answers changed: a window came or went, or its title, state,
         size or the focus changed. -->
    <signal name="WindowsChanged"/>
    <!-- The pointer moved (at most every 8 ms), in logical pixels. -->
    <signal name="PointerMoved">
      <arg type="d" name="x"/>
      <arg type="d" name="y"/>
    </signal>
    <!-- The pointer's picture changed (at most every 50 ms): CursorSprite has the new one. -->
    <signal name="CursorChanged"/>
    <property name="Version" type="u" access="read"/>
  </interface>
</node>`;

// GNOME versions differ in a few calls; each is found by what the running Mutter has, here only
// (checked against Mutter 46, GNOME 46 on Ubuntu 24.04, and Mutter 50):
// - Older Mutter has `get_maximized()` (flags) where newer has `is_maximized()`, and
//   `maximize(flags)` and `unmaximize(flags)` where newer takes no flags.
// - Older Mutter has the cursor tracker from `Meta.CursorTracker.get_for_display()`, newer from
//   the backend.
// - Older Mutter has Clutter's backend (and so Cogl's context) from `Clutter`, newer from the
//   stage's context.
const compat = {
    isMaximized: win => (win.is_maximized
        ? win.is_maximized()
        : win.get_maximized() === Meta.MaximizeFlags.BOTH),
    maximize: win => (win.is_maximized ? win.maximize() : win.maximize(Meta.MaximizeFlags.BOTH)),
    unmaximize: win => (win.is_maximized ? win.unmaximize() : win.unmaximize(Meta.MaximizeFlags.BOTH)),
    cursorTracker: () => (global.backend.get_cursor_tracker
        ? global.backend.get_cursor_tracker()
        : Meta.CursorTracker.get_for_display(global.display)),
    coglContext: () => (global.stage.context?.get_backend() ?? Clutter.get_default_backend()).get_cogl_context(),
};

/** Whether a window belongs in the list: an application's own window a person would pick. */
function listed(win) {
    if (win.is_override_redirect() || win.is_skip_taskbar())
        return false;
    const type = win.get_window_type();
    return type === Meta.WindowType.NORMAL || type === Meta.WindowType.DIALOG ||
        type === Meta.WindowType.MODAL_DIALOG || type === Meta.WindowType.UTILITY;
}

function appOf(win) {
    const app = Shell.WindowTracker.get_default().get_window_app(win);
    if (app && !app.is_window_backed()) {
        const id = app.get_id() ?? '';
        return [id.replace(/\.desktop$/, ''), app.get_name() ?? ''];
    }
    const id = win.get_sandboxed_app_id() ?? win.get_gtk_application_id() ?? win.get_wm_class() ?? '';
    return [id, app?.get_name() ?? win.get_wm_class() ?? id];
}

function describe(win) {
    const rect = win.get_frame_rect();
    const buffer = win.get_buffer_rect();
    const workspace = win.get_workspace();
    const [appId, appName] = appOf(win);
    const v = (type, value) => new GLib.Variant(type, value);
    return {
        id: v('t', win.get_id()),
        title: v('s', win.get_title() ?? ''),
        app_id: v('s', appId),
        app_name: v('s', appName),
        pid: v('i', win.get_pid()),
        focused: v('b', win.has_focus()),
        minimized: v('b', win.minimized),
        fullscreen: v('b', win.is_fullscreen()),
        maximized: v('b', compat.isMaximized(win)),
        x: v('i', rect.x),
        y: v('i', rect.y),
        width: v('i', rect.width),
        height: v('i', rect.height),
        buffer_x: v('i', buffer.x),
        buffer_y: v('i', buffer.y),
        buffer_width: v('i', buffer.width),
        buffer_height: v('i', buffer.height),
        monitor: v('i', win.get_monitor()),
        workspace: v('i', win.is_on_all_workspaces() || !workspace ? -1 : workspace.index()),
        on_active_workspace: v('b', win.located_on_workspace(global.workspace_manager.get_active_workspace())),
        scale: v('d', win.get_monitor() >= 0 ? global.display.get_monitor_scale(win.get_monitor()) : 1),
    };
}

/** The largest thumbnail side the service makes. */
const MAX_THUMBNAIL = 1024;

/**
 * Draws the window's frame, scaled, into a new texture of `width` x `height`: the GPU does the
 * scaling (with mipmaps), so only the small picture is read back and encoded.
 */
function scaledFrame(win, width, height) {
    const actor = win.get_compositor_private();
    const content = actor?.paint_to_content(null);
    const source = content?.get_texture();
    if (!source)
        return null;
    // The content is the whole buffer (the frame and the client's shadows); keep the frame.
    const frame = win.get_frame_rect();
    const buffer = win.get_buffer_rect();
    if (buffer.width <= 0 || buffer.height <= 0)
        return null;
    const s0 = (frame.x - buffer.x) / buffer.width;
    const t0 = (frame.y - buffer.y) / buffer.height;
    const s1 = s0 + frame.width / buffer.width;
    const t1 = t0 + frame.height / buffer.height;

    const context = compat.coglContext();
    const target = Cogl.Texture2D.new_with_size(context, width, height);
    const framebuffer = Cogl.Offscreen.new_with_texture(target);
    framebuffer.allocate();
    framebuffer.orthographic(0, 0, width, height, -1, 1);
    framebuffer.clear4f(Cogl.BufferBit.COLOR, 0, 0, 0, 0);
    const pipeline = Cogl.Pipeline.new(context);
    pipeline.set_layer_texture(0, source);
    pipeline.set_layer_filters(0, Cogl.PipelineFilter.LINEAR_MIPMAP_LINEAR, Cogl.PipelineFilter.LINEAR);
    framebuffer.draw_textured_rectangle(pipeline, 0, 0, width, height, s0, t0, s1, t1);
    // Cogl queues drawing; the picture must be in the texture before it is read back.
    framebuffer.flush();
    return target;
}

/** Calls `fire` now, and then at most once per `ms` however often `poke` is called. */
class Throttle {
    constructor(ms, fire) {
        this._ms = ms;
        this._fire = fire;
        this._id = 0;
        this._owed = false;
    }

    poke() {
        if (this._id) {
            this._owed = true;
            return;
        }
        this._fire();
        this._id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, this._ms, () => {
            if (this._owed) {
                this._owed = false;
                this._fire();
                return GLib.SOURCE_CONTINUE;
            }
            this._id = 0;
            return GLib.SOURCE_REMOVE;
        });
    }

    destroy() {
        if (this._id)
            GLib.source_remove(this._id);
        this._id = 0;
    }
}

/** The shell view a person sees: 'none', 'overview' (the windows) or 'apps' (the app grid). */
function shellView() {
    if (!Main.overview.visibleTarget)
        return 'none';
    return Main.overview.dash.showAppsButton.checked ? 'apps' : 'overview';
}

/** The workspace beside the active one, toward `direction`; null at the end. */
function neighbor(direction) {
    const active = global.workspace_manager.get_active_workspace();
    const next = active.get_neighbor(direction);
    return next === active ? null : next;
}

class WindowService {
    constructor() {
        this._exported = Gio.DBusExportedObject.wrapJSObject(INTERFACE, this);
        this._exported.export(Gio.DBus.session, OBJECT_PATH);
        this._nameId = Gio.bus_own_name_on_connection(Gio.DBus.session, BUS_NAME,
            Gio.BusNameOwnerFlags.REPLACE, null, null);
        this._settleId = 0;
        this._windowSignals = new Map();
        this._displaySignals = [
            global.display.connect('window-created', (_d, win) => {
                this._watch(win);
                this._changed();
            }),
            global.display.connect('notify::focus-window', () => this._changed()),
            global.display.connect('restacked', () => this._changed()),
            global.workspace_manager.connect('active-workspace-changed', () => this._changed()),
        ];
        for (const win of global.display.list_all_windows())
            this._watch(win);
        // The pointer's watchers (bus name → name watch) and, while there are any, the tracker's
        // signals.
        this._pointerWatchers = new Map();
        this._trackerSignals = null;
        this._pointerThrottle = new Throttle(POINTER_MS, () => {
            const [x, y] = this.Pointer();
            this._exported.emit_signal('PointerMoved', new GLib.Variant('(dd)', [x, y]));
        });
        this._cursorThrottle = new Throttle(CURSOR_MS, () => this._exported.emit_signal('CursorChanged', null));
        // The windows Show Desktop minimized, which its second time brings back.
        this._desktopShown = [];
    }

    destroy() {
        if (this._settleId)
            GLib.source_remove(this._settleId);
        for (const id of this._displaySignals)
            global.display.disconnect(id);
        for (const [win, ids] of this._windowSignals)
            ids.forEach(id => win.disconnect(id));
        this._windowSignals.clear();
        for (const id of this._pointerWatchers.values())
            Gio.bus_unwatch_name(id);
        this._pointerWatchers.clear();
        this._track();
        this._pointerThrottle.destroy();
        this._cursorThrottle.destroy();
        Gio.bus_unown_name(this._nameId);
        this._exported.unexport();
    }

    _watch(win) {
        if (this._windowSignals.has(win))
            return;
        const ids = ['notify::title', 'notify::minimized', 'notify::fullscreen', 'notify::maximized-horizontally',
            'notify::maximized-vertically', 'size-changed', 'position-changed', 'workspace-changed']
            .map(signal => win.connect(signal, () => this._changed()));
        ids.push(win.connect('unmanaged', () => {
            this._windowSignals.get(win)?.forEach(id => win.disconnect(id));
            this._windowSignals.delete(win);
            this._changed();
        }));
        this._windowSignals.set(win, ids);
    }

    _changed() {
        if (this._settleId)
            return;
        this._settleId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, SETTLE_MS, () => {
            this._settleId = 0;
            this._exported.emit_signal('WindowsChanged', null);
            return GLib.SOURCE_REMOVE;
        });
    }

    _windows() {
        const all = global.display.list_all_windows().filter(listed);
        return global.display.sort_windows_by_stacking(all).reverse();
    }

    _find(id) {
        return this._windows().find(win => win.get_id() === id) ?? null;
    }

    _with(id, act) {
        const win = this._find(id);
        if (win)
            act(win);
        return win !== null;
    }

    get Version() {
        return VERSION;
    }

    ListWindows() {
        return this._windows().map(describe);
    }

    Activate(id) {
        return this._with(id, win => win.activate(global.get_current_time()));
    }

    Close(id) {
        return this._with(id, win => win.delete(global.get_current_time()));
    }

    Minimize(id) {
        return this._with(id, win => win.minimize());
    }

    SetFullscreen(id, on) {
        return this._with(id, win => (on ? win.make_fullscreen() : win.unmake_fullscreen()));
    }

    SetMaximized(id, on) {
        return this._with(id, win => (on ? compat.maximize(win) : compat.unmaximize(win)));
    }

    MoveResize(id, x, y, width, height) {
        return this._with(id, win => {
            if (win.is_fullscreen())
                win.unmake_fullscreen();
            if (compat.isMaximized(win))
                compat.unmaximize(win);
            // Kept on its monitor: moved left and up as far as its new size needs.
            const area = win.get_work_area_current_monitor();
            const left = Math.max(area.x, Math.min(x, area.x + area.width - width));
            const top = Math.max(area.y, Math.min(y, area.y + area.height - height));
            win.move_resize_frame(true, left, top, width, height);
        });
    }

    ThumbnailAsync([id, width, height], invocation) {
        const empty = () => invocation.return_value(new GLib.Variant('(ay)', [[]]));
        const win = this._find(id);
        const w = Math.min(Math.max(width, 1), MAX_THUMBNAIL);
        const h = Math.min(Math.max(height, 1), MAX_THUMBNAIL);
        let texture = null;
        try {
            texture = win && !win.minimized ? scaledFrame(win, w, h) : null;
        } catch (e) {
            logError(e, 'Sill: a thumbnail');
        }
        if (!texture) {
            empty();
            return;
        }
        const stream = Gio.MemoryOutputStream.new_resizable();
        Shell.Screenshot.composite_to_stream(texture, 0, 0, -1, -1, 1, null, 0, 0, 1, stream, (_o, result) => {
            try {
                Shell.Screenshot.composite_to_stream_finish(result);
                stream.close(null);
                const png = GLib.Variant.new_from_bytes(new GLib.VariantType('ay'), stream.steal_as_bytes(), true);
                invocation.return_value(GLib.Variant.new_tuple([png]));
            } catch (e) {
                logError(e, 'Sill: a thumbnail');
                empty();
            }
        });
    }

    Pointer() {
        const [point] = compat.cursorTracker().get_pointer();
        return [point.x, point.y];
    }

    CursorSpriteAsync(_params, invocation) {
        const none = () => invocation.return_value(new GLib.Variant('(aydddd)', [[], 0, 0, 0, 0]));
        const tracker = compat.cursorTracker();
        const sprite = tracker.get_pointer_visible() ? tracker.get_sprite() : null;
        if (!sprite) {
            none();
            return;
        }
        // The sprite's pixels times its scale are logical pixels (a 48 px picture at scale 0.5
        // on a 200 % monitor is a 24 px pointer).
        const scale = tracker.get_scale();
        const [hotX, hotY] = tracker.get_hot();
        const width = sprite.get_width() * scale;
        const height = sprite.get_height() * scale;
        const stream = Gio.MemoryOutputStream.new_resizable();
        Shell.Screenshot.composite_to_stream(sprite, 0, 0, -1, -1, 1, null, 0, 0, 1, stream, (_o, result) => {
            try {
                Shell.Screenshot.composite_to_stream_finish(result);
                stream.close(null);
                const png = GLib.Variant.new_from_bytes(new GLib.VariantType('ay'), stream.steal_as_bytes(), true);
                const d = v => new GLib.Variant('d', v);
                invocation.return_value(GLib.Variant.new_tuple([png, d(hotX * scale), d(hotY * scale), d(width), d(height)]));
            } catch (e) {
                logError(e, 'Sill: the pointer\'s picture');
                none();
            }
        });
    }

    WatchPointerAsync([watch], invocation) {
        const sender = invocation.get_sender();
        if (watch && sender && !this._pointerWatchers.has(sender)) {
            const id = Gio.bus_watch_name_on_connection(Gio.DBus.session, sender, Gio.BusNameWatcherFlags.NONE,
                null, () => this._unwatchPointer(sender));
            this._pointerWatchers.set(sender, id);
        } else if (!watch) {
            this._unwatchPointer(sender);
        }
        this._track();
        invocation.return_value(null);
    }

    _unwatchPointer(sender) {
        const id = this._pointerWatchers.get(sender);
        if (id === undefined)
            return;
        Gio.bus_unwatch_name(id);
        this._pointerWatchers.delete(sender);
        this._track();
    }

    /** Listens to the cursor tracker while someone watches the pointer, and only then. */
    _track() {
        const tracker = compat.cursorTracker();
        const wanted = this._pointerWatchers.size > 0;
        if (wanted && !this._trackerSignals) {
            this._trackerSignals = [
                tracker.connect('position-invalidated', () => this._pointerThrottle.poke()),
                tracker.connect('cursor-changed', () => this._cursorThrottle.poke()),
                tracker.connect('visibility-changed', () => this._cursorThrottle.poke()),
            ];
        } else if (!wanted && this._trackerSignals) {
            this._trackerSignals.forEach(id => tracker.disconnect(id));
            this._trackerSignals = null;
        }
    }

    Gesture(gesture) {
        const view = shellView();
        switch (gesture) {
        case 'swipeUp':
            // Mission Control on a Mac: the overview.
            if (view === 'overview')
                return 'nothing: the overview is open';
            if (view === 'apps')
                Main.overview.dash.showAppsButton.checked = false;
            else
                Main.overview.show();
            return 'the overview';
        case 'swipeDown':
            // Closes what a swipe up or a pinch opened; GNOME has no App Exposé.
            if (view === 'none')
                return 'nothing: GNOME has no view of one app\'s windows';
            Main.overview.hide();
            return view === 'apps' ? 'closes the apps' : 'closes the overview';
        case 'swipeLeft':
        case 'swipeRight': {
            // Natural direction: fingers moving left bring the workspace on the right.
            const right = gesture === 'swipeLeft';
            const next = neighbor(right ? Meta.MotionDirection.RIGHT : Meta.MotionDirection.LEFT);
            if (!next)
                return `nothing: no workspace on the ${right ? 'right' : 'left'}`;
            Main.wm.actionMoveWorkspace(next);
            return `the workspace on the ${right ? 'right' : 'left'}`;
        }
        case 'pinch':
            // Apps on a Mac: the app grid; or brings back what a spread put away.
            if (this._showingDesktop())
                return this._bringBackWindows();
            if (view === 'apps')
                return 'nothing: the apps are open';
            Main.overview.showApps();
            return 'the apps';
        case 'spread':
            // Show Desktop on a Mac; closes the apps a pinch opened.
            if (view !== 'none') {
                Main.overview.hide();
                return view === 'apps' ? 'closes the apps' : 'closes the overview';
            }
            return this._showingDesktop() ? this._bringBackWindows() : this._showDesktop();
        default:
            return 'nothing: not a gesture this host knows';
        }
    }

    _showingDesktop() {
        this._desktopShown = this._desktopShown.filter(win => win.get_compositor_private() && win.minimized);
        return this._desktopShown.length > 0;
    }

    _showDesktop() {
        const active = global.workspace_manager.get_active_workspace();
        this._desktopShown = this._windows().filter(win => !win.minimized && win.located_on_workspace(active));
        this._desktopShown.forEach(win => win.minimize());
        return this._desktopShown.length > 0 ? 'the desktop' : 'nothing: no window to put away';
    }

    _bringBackWindows() {
        const time = global.get_current_time();
        // Back to front, so the front one ends up in front.
        [...this._desktopShown].reverse().forEach(win => win.unminimize(time));
        this._desktopShown = [];
        return 'the windows back';
    }

    LaunchApp(appId) {
        const system = Shell.AppSystem.get_default();
        const app = system.lookup_app(appId.endsWith('.desktop') ? appId : `${appId}.desktop`);
        if (!app)
            return false;
        app.activate();
        return true;
    }
}

export default class SillLinuxExtension extends Extension {
    enable() {
        this._service = new WindowService();
        // The host's top-bar icon and menu (indicator.js).
        this._indicator = new SillIndicator(GLib.build_filenamev([this.path, 'icons']));
        Main.panel.addToStatusArea(this.uuid, this._indicator);
    }

    disable() {
        this._indicator?.destroy();
        this._indicator = null;
        this._service?.destroy();
        this._service = null;
    }
}
