// SPDX-License-Identifier: Apache-2.0 OR GPL-2.0-or-later
//
// The Sill Linux host's top-bar icon and menu: what Sill.app's menu bar item is on a Mac.
//
// It reads the running host over its control interface (LinuxHost/crates/sill-host/src/control.rs):
// `Status` is a JSON object, read again at each `Changed` signal and whenever the host comes or
// goes on the bus. Everything it changes goes through the host (or, to start it, through systemd's
// user manager), so the host's config.toml stays the one place settings live. With no host running
// the menu offers to start it (the `sill-linux.service` user unit, `sill-linux install`).

import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import GObject from 'gi://GObject';
import St from 'gi://St';

import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as ModalDialog from 'resource:///org/gnome/shell/ui/modalDialog.js';
import * as PanelMenu from 'resource:///org/gnome/shell/ui/panelMenu.js';
import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';

const HOST_NAME = 'io.github.shinben0327.SillLinux';
const HOST_PATH = '/io/github/shinben0327/SillLinux';
const HOST_IFACE = 'io.github.shinben0327.SillLinux1';
const UNIT = 'sill-linux.service';

// The Mac's quality presets (HostSettings.swift `QualityPreset`), bits per second at 60 fps.
const QUALITY = [
    ['Low', 4_000_000],
    ['Efficient', 8_000_000],
    ['Balanced', 15_000_000],
    ['High', 25_000_000],
    ['Pro', 40_000_000],
    ['Ultra', 80_000_000],
    ['Extreme', 150_000_000],
];

/** Calls `method` on the host; resolves with the unpacked reply, or rejects. */
function callHost(method, params = null, replyType = null) {
    return new Promise((resolve, reject) => {
        Gio.DBus.session.call(HOST_NAME, HOST_PATH, HOST_IFACE, method, params,
            replyType ? new GLib.VariantType(replyType) : null, Gio.DBusCallFlags.NONE, -1, null,
            (bus, result) => {
                try {
                    resolve(bus.call_finish(result).deepUnpack());
                } catch (e) {
                    reject(e);
                }
            });
    });
}

/** Calls systemd's user manager. */
function callSystemd(method, params) {
    return new Promise((resolve, reject) => {
        Gio.DBus.session.call('org.freedesktop.systemd1', '/org/freedesktop/systemd1',
            'org.freedesktop.systemd1.Manager', method, params, null, Gio.DBusCallFlags.NONE, -1, null,
            (bus, result) => {
                try {
                    resolve(bus.call_finish(result));
                } catch (e) {
                    reject(e);
                }
            });
    });
}

function plural(n, one, many) {
    return `${n} ${n === 1 ? one : many}`;
}

/** The status card's second line. */
/** The menu's width: room for its longest fixed line, "Retina (the screen’s own pixels)" in a submenu. */
const MENU_WIDTH = '21em';

function statusLine(status) {
    if (!status)
        return 'Not running';
    if (status.lock !== 'unlocked')
        return 'Locked: devices see nothing until it is unlocked';
    if (status.connected.length > 0) {
        const names = status.connected.map(d => d.name).join(', ');
        return status.streaming ? `${names} · streaming ${status.streaming}` : `${names} connected`;
    }
    if (status.paired.length === 0)
        return 'No device paired yet';
    return `Ready · ${plural(status.paired.length, 'paired device', 'paired devices')}`;
}

/** The pairing window, as Sill.app's Pair iPhone or iPad window shows it. */
const PairDialog = GObject.registerClass(
class PairDialog extends ModalDialog.ModalDialog {
    _init(onCancel) {
        // Not modal (the desktop stays usable while it shows, as Sill.app's window), and kept for
        // the next window rather than destroyed when it closes.
        super._init({styleClass: 'sill-pair-dialog', shellReactive: true, destroyOnClose: false});
        this._onCancel = onCancel;
        const box = new St.BoxLayout({vertical: true, style: 'spacing: 12px; padding: 12px;'});
        this._title = new St.Label({style: 'font-weight: bold; font-size: 16pt;', x_align: Clutter.ActorAlign.CENTER});
        this._words = new St.Label({x_align: Clutter.ActorAlign.CENTER});
        this._words.clutter_text.line_wrap = true;
        this._qr = new St.Icon({icon_size: 240, x_align: Clutter.ActorAlign.CENTER});
        this._code = new St.Label({style: 'font-family: monospace; font-size: 22pt; font-weight: bold;',
            x_align: Clutter.ActorAlign.CENTER});
        this._left = new St.Label({style: 'opacity: 0.7;', x_align: Clutter.ActorAlign.CENTER});
        for (const actor of [this._title, this._words, this._qr, this._code, this._left])
            box.add_child(actor);
        this.contentLayout.add_child(box);
        this.addButton({label: 'Cancel', action: () => this._onCancel(), key: Clutter.KEY_Escape});
        this._file = null;
        this._ticker = 0;
    }

    // Not `show`/`hide`: those are Clutter.Actor's, which ModalDialog calls itself.
    present(status) {
        const p = status.pairing;
        this._title.text = p.askedBy ? `${p.askedBy} asks to pair` : 'Pair iPhone or iPad';
        this._words.text = p.askedBy
            ? `Type this code in Sill on ${p.askedBy}.`
            : `In Sill on your iPhone or iPad, pick “${status.name}” and type this code, or scan the QR code with Add a Mac.`;
        this._code.text = p.code;
        this._qr.visible = !p.askedBy && p.qrSvg.length > 0;
        if (this._qr.visible)
            this._qr.gicon = this._qrIcon(p.code, p.qrSvg);
        this._deadline = GLib.get_monotonic_time() / 1e6 + p.secondsLeft;
        this._tick();
        if (!this._ticker) {
            this._ticker = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 1, () => {
                this._tick();
                return GLib.SOURCE_CONTINUE;
            });
        }
        if (this.state !== ModalDialog.State.OPENED && this.state !== ModalDialog.State.OPENING)
            this.open();
    }

    _tick() {
        const left = Math.max(0, Math.round(this._deadline - GLib.get_monotonic_time() / 1e6));
        this._left.text = `Open for ${Math.floor(left / 60)}:${String(left % 60).padStart(2, '0')}`;
    }

    // The shell caches pictures by file, so each code gets its own file in the runtime directory.
    _qrIcon(code, svg) {
        this._removeFile();
        const name = `sill-linux-pair-${code.replace(/\D/g, '')}.svg`;
        const path = GLib.build_filenamev([GLib.get_user_runtime_dir(), name]);
        GLib.file_set_contents(path, svg);
        this._file = Gio.File.new_for_path(path);
        return new Gio.FileIcon({file: this._file});
    }

    _removeFile() {
        try {
            this._file?.delete(null);
        } catch (e) {
            // Gone already.
        }
        this._file = null;
    }

    dismiss() {
        if (this._ticker) {
            GLib.source_remove(this._ticker);
            this._ticker = 0;
        }
        this._removeFile();
        if (this.state === ModalDialog.State.OPENED || this.state === ModalDialog.State.OPENING)
            this.close();
    }

    destroy() {
        this.dismiss();
        super.destroy();
    }
});

/** The top-bar icon and its menu. */
export const SillIndicator = GObject.registerClass(
class SillIndicator extends PanelMenu.Button {
    /** `iconDir`: the extension's `icons` folder, with Sill's glyph in each state. */
    _init(iconDir) {
        super._init(0.5, 'Sill Linux host');
        // Sill's own glyph, as Sill.app's menu bar item draws it (icons/, from design/AppIcon.svg).
        this._glyphs = Object.fromEntries(['sill', 'sill-connected', 'sill-streaming'].map(name =>
            [name, Gio.icon_new_for_string(GLib.build_filenamev([iconDir, `${name}-symbolic.svg`]))]));
        this._icon = new St.Icon({gicon: this._glyphs.sill, style_class: 'system-status-icon'});
        this.add_child(this._icon);
        // One width, whatever it shows: opening a submenu (Resolution's long names) or a long
        // window title never widens it; longer lines end in an ellipsis.
        this.menu.box.style = `width: ${MENU_WIDTH};`;
        this._status = null;
        this._dialog = null;
        this._build();

        this._changed = Gio.DBus.session.signal_subscribe(HOST_NAME, HOST_IFACE, 'Changed', HOST_PATH, null,
            Gio.DBusSignalFlags.NONE, () => this._refresh());
        this._watch = Gio.bus_watch_name(Gio.BusType.SESSION, HOST_NAME, Gio.BusNameWatcherFlags.NONE,
            () => this._refresh(), () => this._show(null));
        this.menu.connect('open-state-changed', (menu, open) => {
            if (open)
                this._refresh();
        });
    }

    _build() {
        const card = new PopupMenu.PopupBaseMenuItem({reactive: false});
        const lines = new St.BoxLayout({vertical: true});
        this._title = new St.Label({style: 'font-weight: bold;'});
        this._line = new St.Label({style: 'opacity: 0.75;'});
        lines.add_child(this._title);
        lines.add_child(this._line);
        card.add_child(lines);
        this.menu.addMenuItem(card);

        this._start = new PopupMenu.PopupMenuItem('Start Sill Linux host');
        this._start.connect('activate', () => this._startHost());
        this.menu.addMenuItem(this._start);

        // Everything below needs a running host.
        this._running = new PopupMenu.PopupMenuSection();
        this.menu.addMenuItem(this._running);
        const add = item => {
            this._running.addMenuItem(item);
            return item;
        };
        add(new PopupMenu.PopupSeparatorMenuItem());
        this._pair = add(new PopupMenu.PopupMenuItem('Pair iPhone or iPad…'));
        this._pair.connect('activate', () => this._act(callHost('OpenPairing', null, '(s)')));

        this._fps = add(new PopupMenu.PopupSubMenuMenuItem('Frame Rate'));
        this._fpsItems = [60, 120].map(fps => this._choice(this._fps, `Up to ${fps} fps`,
            () => this._setStream('maxFps', fps)));
        this._quality = add(new PopupMenu.PopupSubMenuMenuItem('Quality'));
        this._qualityItems = QUALITY.map(([name, bitrate]) => this._choice(this._quality,
            `${name} · ${bitrate / 1_000_000} Mbps`, () => this._setStream('bitrate', bitrate)));
        this._resolution = add(new PopupMenu.PopupSubMenuMenuItem('Resolution'));
        this._resolutionItems = [['Retina (the screen’s own pixels)', 2], ['Standard (a quarter of them)', 1]]
            .map(([name, scale]) => this._choice(this._resolution, name, () => this._setStream('captureScale', scale)));
        this._speed = add(new PopupMenu.PopupSwitchMenuItem('Prioritize Speed', false));
        this._speed.connect('toggled', (item, on) => this._setStream('prioritizeSpeed', on ? 1 : 0));
        this._sound = add(new PopupMenu.PopupSwitchMenuItem('Send Audio', false));
        this._sound.connect('toggled', (item, on) => this._setStream('sendAudio', on ? 1 : 0));
        this._virtual = add(new PopupMenu.PopupSwitchMenuItem('Virtual Desktop', false));
        this._virtual.connect('toggled', (item, on) =>
            this._act(callHost('SetVirtualDesktop', new GLib.Variant('(b)', [on]))));

        add(new PopupMenu.PopupSeparatorMenuItem());
        this._remote = add(new PopupMenu.PopupSwitchMenuItem('Remote Access', false));
        this._remote.connect('toggled', (item, on) =>
            this._act(callHost('SetRemoteAccess', new GLib.Variant('(bq)', [on, 0]))));
        this._devices = add(new PopupMenu.PopupSubMenuMenuItem('Paired Devices'));
        this._login = add(new PopupMenu.PopupSwitchMenuItem('Launch at Login', false));
        this._login.connect('toggled', (item, on) =>
            this._act(callHost('SetLaunchAtLogin', new GLib.Variant('(b)', [on]))));

        add(new PopupMenu.PopupSeparatorMenuItem());
        const log = add(new PopupMenu.PopupMenuItem('Show Log…'));
        log.connect('activate', () => this._showLog());
        const quit = add(new PopupMenu.PopupMenuItem('Quit Sill Linux host'));
        quit.connect('activate', () => this._act(callHost('Quit')));
        this._show(null);
    }

    _choice(submenu, label, action) {
        const item = new PopupMenu.PopupMenuItem(label);
        item.connect('activate', action);
        submenu.menu.addMenuItem(item);
        return item;
    }

    _setStream(key, value) {
        this._act(callHost('SetStreamSetting', new GLib.Variant('(sd)', [key, value])));
    }

    _act(promise) {
        promise.then(() => this._refresh()).catch(e => {
            Main.notifyError('Sill Linux host', e.message);
            this._refresh();
        });
    }

    _refresh() {
        callHost('Status', null, '(s)')
            .then(([json]) => this._show(JSON.parse(json)))
            .catch(() => this._show(null));
    }

    _show(status) {
        this._status = status;
        this._title.text = status ? `Sill · ${status.name}` : 'Sill Linux host';
        this._line.text = statusLine(status);
        this._start.visible = !status;
        this._running.actor.visible = Boolean(status);
        this._icon.opacity = status ? 255 : 128;
        const glyph = !status?.connected.length ? 'sill' : status.streaming ? 'sill-streaming' : 'sill-connected';
        this._icon.gicon = this._glyphs[glyph];
        if (status) {
            const mark = (item, on) => item.setOrnament(on ? PopupMenu.Ornament.CHECK : PopupMenu.Ornament.NONE);
            this._fpsItems.forEach((item, i) => mark(item, [60, 120][i] === status.maxFps));
            this._qualityItems.forEach((item, i) => mark(item, QUALITY[i][1] === status.bitrate));
            this._resolutionItems.forEach((item, i) => mark(item, [2, 1][i] === status.captureScale));
            this._speed.setToggleState(status.prioritizeSpeed);
            this._virtual.setToggleState(status.virtualDesktop);
            this._sound.setToggleState(status.sendAudio);
            this._sound.visible = status.soundAvailable;
            this._remote.setToggleState(status.remoteAccess);
            this._login.setToggleState(status.launchAtLogin);
            this._showDevices(status.paired);
        }
        this._showPairing(status);
    }

    _showDevices(paired) {
        this._devices.menu.removeAll();
        if (paired.length === 0) {
            this._devices.menu.addMenuItem(new PopupMenu.PopupMenuItem('No paired devices yet', {reactive: false}));
            return;
        }
        for (const device of paired) {
            const item = new PopupMenu.PopupMenuItem(`Remove “${device.name}”`);
            item.connect('activate', () => this._act(callHost('RemoveDevice', new GLib.Variant('(s)', [device.key]))));
            this._devices.menu.addMenuItem(item);
        }
    }

    _showPairing(status) {
        if (status?.pairing) {
            this._dialog ??= new PairDialog(() => this._act(callHost('CancelPairing')));
            this._dialog.present(status);
        } else {
            this._dialog?.dismiss();
        }
    }

    _startHost() {
        callSystemd('StartUnit', new GLib.Variant('(ss)', [UNIT, 'replace'])).catch(() =>
            Main.notifyError('Sill Linux host', 'Run `sill-linux install` once, then start it again.'));
    }

    _showLog() {
        const path = GLib.build_filenamev([GLib.get_user_runtime_dir(), 'sill-linux.log']);
        const command = `sh -c 'journalctl --user -u ${UNIT} -n 1000 --no-pager > "${path}"; gio open "${path}"'`;
        try {
            GLib.spawn_command_line_async(command);
        } catch (e) {
            Main.notifyError('Sill Linux host', e.message);
        }
    }

    destroy() {
        Gio.DBus.session.signal_unsubscribe(this._changed);
        Gio.bus_unwatch_name(this._watch);
        this._dialog?.destroy();
        this._dialog = null;
        super.destroy();
    }
});
