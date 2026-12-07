//! The JSON payloads, shaped exactly as Swift's synthesized `Codable` writes and reads them.
//!
//! Rules (docs/linux-host-plan.md §4.2, docs/COMPATIBILITY.md):
//!
//! - Field names are the Swift property names (camelCase, `bundleID`, `macID` as spelled there).
//! - An optional that is `None` is left out, as `JSONEncoder` leaves out a `nil`; readers ignore
//!   keys they do not know, so every type here tolerates extra fields.
//! - A Swift enum with associated values is an object with one key, the case name, whose value
//!   is an object of the associated values: labelled ones by label, unlabelled ones as `_0`,
//!   `_1`… So `StreamSource.window(7)` is `{"window":{"_0":7}}` and `.desktop` is
//!   `{"desktop":{}}`.
//! - `Data` is a base64 string (standard alphabet, padded), `JSONEncoder`'s default.
//!
//! Each type names the Swift type it mirrors; keep them in step when upstream adds a field.

use serde::{Deserialize, Serialize};

/// The protocol generation (`SillProtocol.current`). Rises only with a change an older peer
/// cannot skip.
pub const PROTOCOL_CURRENT: i64 = 1;

/// Kind 6 and the window list's `active` (`StreamSource`, Switcher.swift).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StreamSource {
    /// Nothing streams.
    None {},
    /// One window, by the host's window ID (stable for the window's life).
    Window {
        /// The window ID.
        #[serde(rename = "_0")]
        id: u32,
    },
    /// The desktop: the main display unless a device stepped to another (kind 47).
    Desktop {},
}

/// One window in the catalog (`WindowInfo`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowInfo {
    /// Stable for the life of the window.
    pub id: u32,
    /// The window's title.
    pub title: String,
    /// The owning app's display name.
    pub app_name: String,
    /// The owning app's ID; on Linux the `.desktop` file ID without `.desktop`
    /// (`org.gnome.Nautilus`), matching [`AppInfo::bundle_id`] so the device groups by app.
    #[serde(rename = "bundleID")]
    pub bundle_id: String,
    /// Width in points (logical pixels).
    pub width: i64,
    /// Height in points.
    pub height: i64,
}

/// One installed app for the drawer's "All apps" (`AppInfo`); kind 5 is a JSON array of these.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    /// Display name.
    pub name: String,
    /// The app's ID (see [`WindowInfo::bundle_id`]).
    #[serde(rename = "bundleID")]
    pub bundle_id: String,
}

/// Kind 2 (`WindowList`): the catalog, sent on connect and whenever windows or the active source
/// change. The optional fields are capabilities a device reads; leave one out to say "not here".
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowList {
    /// The host's name as the device shows it.
    pub mac_name: String,
    /// Windows, front to back.
    pub windows: Vec<WindowInfo>,
    /// What streams now.
    pub active: StreamSource,
    /// Random, picked once per launch of the host and the same in every list to every device: two
    /// connections whose lists carry the same one reach the same running host (a UUID string).
    #[serde(rename = "launchID", skip_serializing_if = "Option::is_none")]
    pub launch_id: Option<String>,
    /// The host's version (the Linux host's own version).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_version: Option<String>,
    /// [`PROTOCOL_CURRENT`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<i64>,
    /// Trackpad gesture generation the host takes (kind 28), if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gestures: Option<i64>,
    /// Clipboard generation the host takes (kind 32), if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clipboard: Option<i64>,
    /// Key repeat generation: the host repeats held keys itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_repeat: Option<i64>,
    /// How many displays the Desktop can step through (kind 47 needs 2 or more).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_displays: Option<i64>,
    /// Which display the Desktop shows (0-based), while it streams.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_display: Option<i64>,
    /// The displays' names, in stepping order.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_display_names: Option<Vec<String>>,
    /// Virtual desktop generation, if the host offers one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_virtual: Option<i64>,
    /// The host's screen is locked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locked: Option<bool>,
    /// Another user has the screen (with `locked`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub off_console: Option<bool>,
    /// While off console, the device sees the account's own desktop.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub off_console_view: Option<bool>,
}

impl Default for StreamSource {
    fn default() -> Self {
        StreamSource::None {}
    }
}

/// Kind 7 (`LaunchApp`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchApp {
    /// The app to open.
    #[serde(rename = "bundleID")]
    pub bundle_id: String,
}

/// What a kind 15 asks of a window (`WindowCommand.Action`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WindowAction {
    /// Close it.
    Close,
    /// Minimize it.
    Minimize,
    /// Toggle full screen.
    FullScreen,
}

/// Kind 15 (`WindowCommand`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowCommand {
    /// The window.
    pub id: u32,
    /// What to do.
    pub action: WindowAction,
}

/// A pointer action (`PointerAction`, Input.swift).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PointerAction {
    /// Move only (hover, finger position).
    Move,
    /// Primary button down.
    LeftDown,
    /// Primary button up.
    LeftUp,
    /// Secondary button down.
    RightDown,
    /// Secondary button up.
    RightUp,
}

/// A scroll gesture phase (`ScrollPhase`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScrollPhase {
    /// Fingers touched.
    Began,
    /// Fingers lifted.
    Ended,
    /// Momentum started.
    MomentumBegan,
    /// Momentum ended.
    MomentumEnded,
}

/// Kind 8 (`InputEvent`). Coordinates are in the streamed source's points, origin top left.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InputEvent {
    /// `.pointer(action, x:, y:)`.
    Pointer {
        /// What the pointer did.
        #[serde(rename = "_0")]
        action: PointerAction,
        /// X as a fraction (0…1) of the video frame's width.
        x: f64,
        /// Y as a fraction (0…1) of the video frame's height.
        y: f64,
    },
    /// `.scroll(x:, y:, dx:, dy:)`: scroll with the pointer at `x`/`y`; `dx`/`dy` are fractions of
    /// the frame the content moves (positive `dy`: the content moves down, natural scrolling).
    Scroll {
        /// Pointer X, a fraction of the frame.
        x: f64,
        /// Pointer Y, a fraction of the frame.
        y: f64,
        /// Horizontal content motion, a fraction of the frame's width.
        dx: f64,
        /// Vertical content motion, a fraction of the frame's height.
        dy: f64,
    },
    /// `.text(String)`: text to type as-is.
    Text {
        /// The text.
        #[serde(rename = "_0")]
        text: String,
    },
    /// `.scrollGesture(phase, x:, y:)`.
    ScrollGesture {
        /// The phase.
        #[serde(rename = "_0")]
        phase: ScrollPhase,
        /// Pointer X.
        x: f64,
        /// Pointer Y.
        y: f64,
    },
    /// `.key(hidUsage:, down:, modifiers:)`: a USB HID usage (page 7) and the Mac's
    /// `CGEventFlags` modifier mask.
    Key {
        /// HID keyboard usage ID.
        #[serde(rename = "hidUsage")]
        hid_usage: u16,
        /// Pressed or released.
        down: bool,
        /// `CGEventFlags` bits (see [`modifiers`]).
        modifiers: u64,
    },
}

/// The `CGEventFlags` bits a [`InputEvent::Key`] carries.
pub mod modifiers {
    /// Caps Lock.
    pub const ALPHA_SHIFT: u64 = 0x0001_0000;
    /// Shift.
    pub const SHIFT: u64 = 0x0002_0000;
    /// Control.
    pub const CONTROL: u64 = 0x0004_0000;
    /// Option (Alt).
    pub const ALTERNATE: u64 = 0x0008_0000;
    /// Command.
    pub const COMMAND: u64 = 0x0010_0000;
    /// Fn.
    pub const SECONDARY_FN: u64 = 0x0080_0000;
}

/// Kind 9 (`Viewport`): the device's stream panel and what it wants.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Viewport {
    /// Panel width in points.
    pub width: f64,
    /// Panel height in points.
    pub height: f64,
    /// Wanted pixels per point.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
    /// The device draws its own cursor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_cursor: Option<bool>,
    /// The frame rate the device wants.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fps: Option<i64>,
    /// Room the device has for a window sized to it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room: Option<ViewportRoom>,
    /// The device's screen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen: Option<ViewportScreen>,
}

/// `ViewportRoom`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ViewportRoom {
    /// Points.
    pub width: f64,
    /// Points.
    pub height: f64,
}

/// `ViewportScreen`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewportScreen {
    /// Native pixels.
    pub pixel_width: i64,
    /// Native pixels.
    pub pixel_height: i64,
    /// Points to pixels.
    pub scale: f64,
    /// An iPhone (not an iPad).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone: Option<bool>,
}

impl Viewport {
    /// Allowed side lengths in points (`ViewportBounds.sides`).
    pub const SIDES: std::ops::RangeInclusive<f64> = 1.0..=16384.0;
    /// Allowed scales (`ViewportBounds.scales`).
    pub const SCALES: std::ops::RangeInclusive<f64> = 0.25..=4.0;

    /// The viewport clamped into bounds (`ViewportBounds.held`): `None` for a non-finite or
    /// non-positive size; a bad scale, room or screen is dropped rather than refused.
    pub fn held(&self) -> Option<Viewport> {
        let ok = |v: f64| v.is_finite() && v > 0.0;
        if !ok(self.width) || !ok(self.height) {
            return None;
        }
        let side = |v: f64| v.clamp(*Self::SIDES.start(), *Self::SIDES.end());
        Some(Viewport {
            width: side(self.width),
            height: side(self.height),
            scale: self.scale.filter(|&s| ok(s)).map(|s| s.clamp(*Self::SCALES.start(), *Self::SCALES.end())),
            local_cursor: self.local_cursor,
            fps: self.fps,
            room: self
                .room
                .filter(|r| ok(r.width) && ok(r.height))
                .map(|r| ViewportRoom { width: side(r.width), height: side(r.height) }),
            screen: self.screen.filter(|s| {
                (1..=32768).contains(&s.pixel_width)
                    && (1..=32768).contains(&s.pixel_height)
                    && (1.0..=4.0).contains(&s.scale)
            }),
        })
    }
}

/// Kind 12 (`ClientStats`), about once a second.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientStats {
    /// Frames shown in the last second.
    pub fps: i64,
    /// Host timestamp → received, milliseconds.
    pub frame_age_ms: i64,
    /// Ping round trip, milliseconds.
    pub rtt_ms: i64,
    /// Device model.
    pub device: String,
    /// Worst frame age in the second.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_age_max_ms: Option<i64>,
    /// Worst round trip in the second.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtt_max_ms: Option<i64>,
    /// How far behind the device's audio plays.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_behind_ms: Option<i64>,
    /// Audio packets that came late.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_late: Option<i64>,
}

/// The settings both sides show (`StreamSettings`, HostSettings.swift).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamSettings {
    /// 60 or 120.
    #[serde(rename = "maxFPS")]
    pub max_fps: i64,
    /// Bits per second (one of [`QUALITY_PRESETS`] or custom).
    pub bitrate: i64,
    /// 2 (Retina) or 1 (Standard).
    pub capture_scale: f64,
    /// Prefer latency over quality.
    pub prioritize_speed: bool,
    /// Stream windows on a virtual display sized to the device.
    pub virtual_display: bool,
    /// Mac only (AWDL); the Linux host leaves it out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direct_wireless: Option<bool>,
    /// Send Audio.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub send_audio: Option<bool>,
    /// Virtual desktop on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtual_desktop: Option<bool>,
    /// Apps open on the virtual desktop.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtual_desktop_apps: Option<bool>,
}

/// The quality presets in bits per second (`QualityPreset`): Low … Extreme.
pub const QUALITY_PRESETS: [i64; 7] =
    [4_000_000, 8_000_000, 15_000_000, 25_000_000, 40_000_000, 80_000_000, 150_000_000];

/// What streams now (`RunningStream`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningStream {
    /// Encoded width in pixels.
    pub width: i64,
    /// Encoded height in pixels.
    pub height: i64,
    /// Frame rate.
    pub fps: i64,
    /// Megabits per second.
    pub mbps: i64,
    /// Whether it streams from a virtual display.
    pub on_virtual_display: bool,
}

/// `VirtualDesktopState`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualDesktopState {
    /// Whether this host can make one.
    pub available: bool,
    /// Why not, when not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Whether it is shown now.
    pub shown: bool,
    /// `"<w>x<h>@<scale>"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    /// Refresh rate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hz: Option<i64>,
}

/// Kind 16 (`HostSettingsState`). `AwayQuality` and `LinkReport` are not modelled yet: the Linux
/// host leaves them out, which a device reads as "not offered".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostSettingsState {
    /// The settings.
    pub settings: StreamSettings,
    /// Whether changes are saved for the next start.
    pub persistent: bool,
    /// Whether the host can stream from a virtual display.
    pub virtual_display_available: bool,
    /// Why not, when not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtual_display_note: Option<String>,
    /// Whether the encoder is a software one.
    pub software_encoder: bool,
    /// What streams now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<RunningStream>,
    /// The token of the kind 17 this answers (to that device alone).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answering: Option<i64>,
    /// Why sound is off or unavailable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_note: Option<String>,
    /// Whether this session's device is paired.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_paired: Option<bool>,
    /// The virtual desktop.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtual_desktop_state: Option<VirtualDesktopState>,
}

/// Kind 17 (`HostSettingsChange`): only the fields one control changed, plus a token.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostSettingsChange {
    /// Echoed as `answering`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<i64>,
    /// New frame rate cap.
    #[serde(rename = "maxFPS", skip_serializing_if = "Option::is_none")]
    pub max_fps: Option<i64>,
    /// New bitrate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<i64>,
    /// New capture scale.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_scale: Option<f64>,
    /// New speed preference.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prioritize_speed: Option<bool>,
    /// New virtual display choice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtual_display: Option<bool>,
    /// Mac only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direct_wireless: Option<bool>,
    /// New Send Audio.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub send_audio: Option<bool>,
    /// New virtual desktop.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtual_desktop: Option<bool>,
    /// New virtual desktop apps.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtual_desktop_apps: Option<bool>,
}

impl HostSettingsChange {
    /// `settings` with this change applied (`applied(to:)`).
    pub fn applied_to(&self, settings: &StreamSettings) -> StreamSettings {
        let mut s = settings.clone();
        if let Some(v) = self.max_fps {
            s.max_fps = v;
        }
        if let Some(v) = self.bitrate {
            s.bitrate = v;
        }
        if let Some(v) = self.capture_scale {
            s.capture_scale = v;
        }
        if let Some(v) = self.prioritize_speed {
            s.prioritize_speed = v;
        }
        if let Some(v) = self.virtual_display {
            s.virtual_display = v;
        }
        if let Some(v) = self.direct_wireless {
            s.direct_wireless = Some(v);
        }
        if let Some(v) = self.send_audio {
            s.send_audio = Some(v);
        }
        if let Some(v) = self.virtual_desktop {
            s.virtual_desktop = Some(v);
        }
        if let Some(v) = self.virtual_desktop_apps {
            s.virtual_desktop_apps = Some(v);
        }
        s
    }
}

/// Kind 23 (`Hello`, Compatibility.swift): the first message of every session.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hello {
    /// `CFBundleShortVersionString`, e.g. `"1.4"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    /// `CFBundleVersion`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    /// The device's protocol generation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<i64>,
    /// The device's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// Audio codecs the device takes (`"aac-eld"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<Vec<String>>,
    /// Off-console view generation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub off_console_view: Option<i64>,
}

/// Kind 22 (`Goodbye`): why the host is about to close a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Goodbye {
    /// One of [`goodbye_reason`], or another a device shows `message` for.
    pub reason: String,
    /// Text to show.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// With `update`: the version the device needs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimum_version: Option<String>,
    /// Whether the device should dial again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reconnect: Option<bool>,
}

/// `Goodbye`'s reasons.
pub mod goodbye_reason {
    /// The device was removed from the host's paired devices.
    pub const REMOVED: &str = "removed";
    /// Remote Access was turned off.
    pub const REMOTE_OFF: &str = "remoteOff";
    /// Internet access was turned off.
    pub const INTERNET_OFF: &str = "internetOff";
    /// The host is quitting.
    pub const QUIT: &str = "quit";
    /// Another session holds the host.
    pub const BUSY: &str = "busy";
    /// This door needs pairing first.
    pub const PAIRING_REQUIRED: &str = "pairingRequired";
    /// The device is too old for this host.
    pub const UPDATE: &str = "update";
    /// The host is restarting; dial again.
    pub const RESTARTING: &str = "restarting";
}

/// Kind 19 (`PairRequest`, Remote.swift).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairRequest {
    /// Always 1.
    pub v: i64,
    /// One of [`pair_method`].
    pub method: String,
    /// base64url proof_D (empty for `ask`/`cancel`).
    pub proof: String,
    /// The device's name (clean it with [`crate::text::label`] before showing it).
    pub name: String,
    /// The device's model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Over the USB cable (Mac only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cable: Option<bool>,
}

/// `PairRequest`'s methods.
pub mod pair_method {
    /// Scanned the QR code.
    pub const QR: &str = "qr";
    /// Typed the code.
    pub const CODE: &str = "code";
    /// Asks the person at the host to accept (home door only).
    pub const ASK: &str = "ask";
    /// Withdraws an `ask`.
    pub const CANCEL: &str = "cancel";
}

/// Kind 20 (`PairResult`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairResult {
    /// Paired.
    pub ok: bool,
    /// base64url proof_M, with `ok`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proof: Option<String>,
    /// The host's Mac ID, with `ok`.
    #[serde(rename = "macID", skip_serializing_if = "Option::is_none")]
    pub mac_id: Option<String>,
    /// The host's name, with `ok`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// base64url of the 32-byte recognition key, with `ok`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recognition_key: Option<String>,
    /// One of [`pair_reason`] when not `ok`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Tries left in this pairing window after a wrong code.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tries_left: Option<i64>,
    /// Seconds before trying again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<f64>,
    /// The method that was answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// Text for a reason the device does not know.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// `PairResult`'s reasons.
pub mod pair_reason {
    /// Wrong code or proof.
    pub const CODE: &str = "code";
    /// No pairing window is open.
    pub const CLOSED: &str = "closed";
    /// The pairing window ran out.
    pub const EXPIRED: &str = "expired";
    /// Too many tries; the window closed.
    pub const STOPPED: &str = "stopped";
    /// Another device is pairing.
    pub const BUSY: &str = "busy";
    /// (`ask`) The code is now shown at the host.
    pub const SHOWN: &str = "shown";
    /// Pair from the host's own UI.
    pub const OPEN_ON_MAC: &str = "openOnMac";
    /// The host is locked.
    pub const LOCKED: &str = "locked";
}

/// Kind 28 (`TrackpadGesture`, Gesture.swift).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackpadGesture {
    /// `swipeUp`, `swipeDown`, `swipeLeft`, `swipeRight`, `pinch` or `spread`.
    pub gesture: String,
    /// Three or four.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fingers: Option<i64>,
}

/// The gesture generation a host offers in its window list (`TrackpadGesture.generation`).
pub const GESTURE_GENERATION: i64 = 1;

/// Kind 26 (`MacPointer`, Pointer.swift): where the host's pointer is while this device is not
/// the one moving it. Every field is optional: over the stream
/// `{"inside":true,"seen":12,"x":0.4213,"y":0.1873}`, off it `{"inside":false,"seen":12}`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct MacPointer {
    /// Across the streamed frame, 0…1 (kind 8's space), at most 4 decimal places
    /// ([`MacPointer::rounded`]); `None` when `inside` is false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    /// Down the streamed frame, as `x`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    /// Over the streamed source (inside its rectangle, and a window on screen).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inside: Option<bool>,
    /// How many kind 8 messages the host had read on this connection when it sent this: a device
    /// that has sent more since drops it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seen: Option<i64>,
}

impl MacPointer {
    /// A fraction as the wire carries it: 4 decimal places (0.3 px on a 3000 px frame).
    pub fn rounded(v: f64) -> f64 {
        (v * 10_000.0).round() / 10_000.0
    }

    /// Where a device draws the pointer: x and y when `inside` is true and both are finite.
    pub fn position(&self) -> Option<(f64, f64)> {
        match (self.inside, self.x, self.y) {
            (Some(true), Some(x), Some(y)) if x.is_finite() && y.is_finite() => Some((x, y)),
            _ => None,
        }
    }
}

/// Kind 32 (`Clipboard`, Clipboard.swift).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Clipboard {
    /// Copied text (at most [`Clipboard::MAX_TEXT_BYTES`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// An image, base64 in JSON (not used by the Linux host yet).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Device → host: end the subscription.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<bool>,
}

impl Clipboard {
    /// Longest text either side sends.
    pub const MAX_TEXT_BYTES: usize = 256 * 1024;
}

/// Encodes a payload as `JSONEncoder` would (compact, nil left out).
pub fn encode<T: Serialize>(value: &T) -> Vec<u8> {
    serde_json::to_vec(value).expect("protocol types always encode")
}

/// Decodes a payload, `None` when it does not parse (the message is then skipped, as
/// `Wire.decode` returning nil is on the Mac).
pub fn decode<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Option<T> {
    serde_json::from_slice(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_source_is_swift_shaped() {
        assert_eq!(String::from_utf8(encode(&StreamSource::Window { id: 7 })).unwrap(), r#"{"window":{"_0":7}}"#);
        assert_eq!(String::from_utf8(encode(&StreamSource::Desktop {})).unwrap(), r#"{"desktop":{}}"#);
        assert_eq!(String::from_utf8(encode(&StreamSource::None {})).unwrap(), r#"{"none":{}}"#);
        assert_eq!(decode::<StreamSource>(br#"{"window":{"_0":42}}"#), Some(StreamSource::Window { id: 42 }));
        assert_eq!(decode::<StreamSource>(br#"{"virtual":{}}"#), None);
    }

    #[test]
    fn input_events_decode_from_swift_json() {
        let cases: [(&str, InputEvent); 5] = [
            (
                r#"{"pointer":{"_0":"leftDown","x":10.5,"y":20}}"#,
                InputEvent::Pointer { action: PointerAction::LeftDown, x: 10.5, y: 20.0 },
            ),
            (r#"{"scroll":{"x":1,"y":2,"dx":-3.5,"dy":4}}"#, InputEvent::Scroll { x: 1.0, y: 2.0, dx: -3.5, dy: 4.0 }),
            (r#"{"text":{"_0":"héllo"}}"#, InputEvent::Text { text: "héllo".into() }),
            (
                r#"{"scrollGesture":{"_0":"momentumBegan","x":0,"y":0}}"#,
                InputEvent::ScrollGesture { phase: ScrollPhase::MomentumBegan, x: 0.0, y: 0.0 },
            ),
            (
                r#"{"key":{"hidUsage":4,"down":true,"modifiers":1048576}}"#,
                InputEvent::Key { hid_usage: 4, down: true, modifiers: modifiers::COMMAND },
            ),
        ];
        for (json, want) in cases {
            assert_eq!(decode::<InputEvent>(json.as_bytes()), Some(want.clone()), "{json}");
            assert_eq!(decode::<InputEvent>(&encode(&want)), Some(want));
        }
    }

    #[test]
    fn nil_fields_are_left_out_and_unknown_fields_ignored() {
        let list = WindowList {
            mac_name: "Desk".into(),
            windows: vec![WindowInfo {
                id: 3,
                title: "Files".into(),
                app_name: "Files".into(),
                bundle_id: "org.gnome.Nautilus".into(),
                width: 800,
                height: 600,
            }],
            active: StreamSource::Desktop {},
            host_version: Some("0.1.0".into()),
            protocol: Some(PROTOCOL_CURRENT),
            ..WindowList::default()
        };
        let json = String::from_utf8(encode(&list)).unwrap();
        assert_eq!(
            json,
            r#"{"macName":"Desk","windows":[{"id":3,"title":"Files","appName":"Files","bundleID":"org.gnome.Nautilus","width":800,"height":600}],"active":{"desktop":{}},"hostVersion":"0.1.0","protocol":1}"#
        );
        let hello: Hello = decode(br#"{"appVersion":"1.4","protocol":1,"device":"iPhone","future":{"x":1}}"#).unwrap();
        assert_eq!(hello.app_version.as_deref(), Some("1.4"));
        assert_eq!(hello.protocol, Some(1));
    }

    #[test]
    fn pair_messages_and_settings() {
        let request: PairRequest =
            decode(br#"{"v":1,"method":"code","proof":"abc","name":"iPhone","model":"iPhone17,1"}"#).unwrap();
        assert_eq!(request.method, pair_method::CODE);
        let result = PairResult {
            ok: false,
            reason: Some(pair_reason::CODE.into()),
            tries_left: Some(4),
            ..PairResult::default()
        };
        assert_eq!(String::from_utf8(encode(&result)).unwrap(), r#"{"ok":false,"reason":"code","triesLeft":4}"#);

        let settings = StreamSettings {
            max_fps: 60,
            bitrate: 15_000_000,
            capture_scale: 2.0,
            prioritize_speed: false,
            virtual_display: false,
            direct_wireless: None,
            send_audio: Some(false),
            virtual_desktop: None,
            virtual_desktop_apps: None,
        };
        let change: HostSettingsChange = decode(br#"{"token":3,"maxFPS":120}"#).unwrap();
        assert_eq!(change.applied_to(&settings).max_fps, 120);
        assert!(String::from_utf8(encode(&settings)).unwrap().contains(r#""maxFPS":60"#));
    }

    #[test]
    fn viewport_held() {
        let v: Viewport = decode(br#"{"width":40000,"height":800,"scale":9,"room":{"width":-1,"height":5}}"#).unwrap();
        let held = v.held().unwrap();
        assert!((held.width - 16384.0).abs() < f64::EPSILON);
        assert_eq!(held.scale, Some(4.0));
        assert!(held.room.is_none());
        assert!(Viewport {
            width: f64::NAN,
            height: 1.0,
            scale: None,
            local_cursor: None,
            fps: None,
            room: None,
            screen: None
        }
        .held()
        .is_none());
    }

    #[test]
    fn mac_pointer_json_as_the_mac_writes_it() {
        let over = MacPointer { x: Some(0.4213), y: Some(0.1873), inside: Some(true), seen: Some(12) };
        let value: serde_json::Value = serde_json::from_slice(&encode(&over)).unwrap();
        assert_eq!(value, serde_json::json!({"inside": true, "seen": 12, "x": 0.4213, "y": 0.1873}));
        let off = MacPointer { inside: Some(false), seen: Some(12), ..MacPointer::default() };
        assert_eq!(encode(&off), br#"{"inside":false,"seen":12}"#, "x and y left out");
        assert_eq!(encode(&MacPointer::default()), b"{}");
        assert_eq!(decode::<MacPointer>(&encode(&over)), Some(over));
        assert_eq!(
            decode::<MacPointer>(br#"{"inside":true,"x":0.5,"y":0.25,"seen":3,"who":"mac","extra":[1,{"a":2}]}"#),
            Some(MacPointer { x: Some(0.5), y: Some(0.25), inside: Some(true), seen: Some(3) }),
            "unknown keys are skipped"
        );
        assert_eq!(decode::<MacPointer>(br#"{"x":"0.5"}"#), None);
        assert_eq!(decode::<MacPointer>(br#"{"seen":1.5}"#), None);
        let example = MacPointer { x: Some(0.4213), y: Some(0.1873), inside: Some(true), seen: Some(1234) };
        assert_eq!(encode(&example).len(), 49, "the plan's example is 49 bytes");
    }

    #[test]
    fn mac_pointer_rounds_and_places() {
        assert!((MacPointer::rounded(0.42134) - 0.4213).abs() < 1e-12);
        assert!((MacPointer::rounded(0.42136) - 0.4214).abs() < 1e-12);
        assert!((MacPointer::rounded(1.0 / 3.0) - 0.3333).abs() < 1e-12);
        assert!((MacPointer::rounded(0.99996) - 1.0).abs() < 1e-12);
        assert!(MacPointer::rounded(-0.00004).abs() < 1e-12);
        let over = MacPointer { x: Some(0.4213), y: Some(0.1873), inside: Some(true), seen: None };
        assert_eq!(over.position(), Some((0.4213, 0.1873)));
        assert_eq!(MacPointer { inside: Some(false), ..over }.position(), None);
        assert_eq!(MacPointer { inside: None, ..over }.position(), None, "inside missing counts as false");
    }
}
