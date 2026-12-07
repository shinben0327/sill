// The Sill Linux host's window service.
//
// GNOME on Wayland lets no ordinary process list or arrange other applications' windows; GNOME
// Shell can. This extension exports what sill-linux needs on the session bus and nothing else:
//
//   bus name   io.github.saffsanity.SillLinux.Shell
//   path       /io/github/saffsanity/SillLinux/Shell
//   interface  io.github.saffsanity.SillLinux.Shell1   (INTERFACE below)
//
// Windows are named by Mutter's window ID (`Meta.Window.get_id()`), the ID Mutter's ScreenCast
// `RecordWindow` takes as `window-id`, so sill-linux can stream the window it lists.
//
// Like Mutter's own ScreenCast and RemoteDesktop interfaces, the service answers any process of
// this user's session; it lists and arranges windows, it never reads their contents.
//
// LinuxHost/gnome-extension/README.md describes the interface; LinuxHost/crates/sill-host/src/shell.rs
// is its client.

import Cogl from 'gi://Cogl';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';
import Shell from 'gi://Shell';

import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

const BUS_NAME = 'io.github.saffsanity.SillLinux.Shell';
const OBJECT_PATH = '/io/github/saffsanity/SillLinux/Shell';
// Rises with each change a client must know of; additions to the window dictionary do not raise it.
const VERSION = 1;
// Changes in a burst (a window resizing, a title typing) become one signal after this many ms.
const SETTLE_MS = 100;

const INTERFACE = `
<node>
  <interface name="io.github.saffsanity.SillLinux.Shell1">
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
    <!-- Something ListWindows answers changed: a window came or went, or its title, state,
         size or the focus changed. -->
    <signal name="WindowsChanged"/>
    <property name="Version" type="u" access="read"/>
  </interface>
</node>`;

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
        maximized: v('b', win.is_maximized()),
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

    const context = global.stage.context.get_backend().get_cogl_context();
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
    }

    destroy() {
        if (this._settleId)
            GLib.source_remove(this._settleId);
        for (const id of this._displaySignals)
            global.display.disconnect(id);
        for (const [win, ids] of this._windowSignals)
            ids.forEach(id => win.disconnect(id));
        this._windowSignals.clear();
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
        return this._with(id, win => (on ? win.maximize() : win.unmaximize()));
    }

    MoveResize(id, x, y, width, height) {
        return this._with(id, win => {
            if (win.is_fullscreen())
                win.unmake_fullscreen();
            if (win.is_maximized())
                win.unmaximize();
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
    }

    disable() {
        this._service?.destroy();
        this._service = null;
    }
}
