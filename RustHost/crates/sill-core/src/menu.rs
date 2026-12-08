//! What Sill.app's menu shows and does, for any platform's menu: the status a menu draws
//! ([`Status`], sent as JSON to the GNOME top-bar menu) and the actions its items take, over the
//! shared [`Host`]. The Linux host serves these on D-Bus (`control.rs`); a Windows tray calls
//! them directly.

use serde::Serialize;

use crate::host::{Host, HostEvent};
use crate::remote::Change;

/// What the status menu shows, as `Status` (the D-Bus method) sends it (JSON, camelCase).
#[derive(Debug, Serialize)]
#[allow(clippy::struct_excessive_bools)] // one per switch the menu shows
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// The name devices show.
    pub name: String,
    /// This host's version.
    pub version: String,
    /// The devices connected now.
    pub connected: Vec<ConnectedStatus>,
    /// What streams, in words.
    pub streaming: Option<String>,
    /// The paired devices.
    pub paired: Vec<PairedStatus>,
    /// The open pairing window.
    pub pairing: Option<PairingStatus>,
    /// "unlocked", "locked" or "offConsole".
    pub lock: &'static str,
    /// Remote Access is on.
    pub remote_access: bool,
    /// The remote door listens (0: it does not).
    pub remote_listening: u16,
    /// The internet switch.
    pub internet: bool,
    /// The stream settings.
    pub max_fps: i64,
    /// Bits per second.
    pub bitrate: i64,
    /// 2 ("Retina") or 1 ("Standard").
    pub capture_scale: f64,
    /// The encoder's fastest preset.
    pub prioritize_speed: bool,
    /// The Desktop's last stop is the Virtual Desktop.
    pub virtual_desktop: bool,
    /// Send Audio.
    pub send_audio: bool,
    /// This build can send sound (the cargo feature `sound`).
    pub sound_available: bool,
    /// The systemd user unit starts the host at login.
    pub launch_at_login: bool,
}

/// A connected device.
#[derive(Debug, Serialize)]
pub struct ConnectedStatus {
    /// Its name.
    pub name: String,
    /// Where it comes from, in words.
    pub origin: String,
}

/// A paired device.
#[derive(Debug, Serialize)]
pub struct PairedStatus {
    /// Its name.
    pub name: String,
    /// Its key (base64url), for the D-Bus method `RemoveDevice`.
    pub key: String,
}

/// An open pairing window.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingStatus {
    /// The 12 digits, grouped.
    pub code: String,
    /// The QR code as an SVG document.
    pub qr_svg: String,
    /// Seconds left.
    pub seconds_left: u64,
    /// The device that asked, when one did.
    pub asked_by: Option<String>,
}

/// Remote Access as `RemoteStatus` reports it: on, the configured port, the port the door listens
/// on (0: it does not), the internet switch, the address name, and the addresses as (host, port
/// (0: the remote port), kind, via).
pub type RemoteStatus = (bool, u16, u16, bool, String, Vec<(String, u16, String, String)>);

/// What the platform knows that the host does not.
#[derive(Debug, Clone, Copy, Default)]
pub struct Facts {
    /// This build can send sound.
    pub sound_available: bool,
    /// The host starts at login.
    pub launch_at_login: bool,
}

/// What the menu shows now.
pub fn status(host: &Host, facts: Facts) -> Status {
    let config = host.config();
    let activity = host.activity();
    let pairing = match host.pairing_offer() {
        Some(HostEvent::PairingOffer { code, url, seconds_left, asked_by }) => Some(PairingStatus {
            code: sill_protocol::pairing::code::grouped(&code),
            qr_svg: crate::ui::qr_svg(&url).unwrap_or_default(),
            seconds_left,
            asked_by,
        }),
        _ => None,
    };
    Status {
        name: host.name(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        connected: activity.devices.into_iter().map(|d| ConnectedStatus { name: d.name, origin: d.origin }).collect(),
        streaming: activity.streaming,
        paired: host
            .devices()
            .into_iter()
            .map(|d| PairedStatus { name: d.display_name().to_owned(), key: d.fingerprint })
            .collect(),
        pairing,
        lock: match host.gate().reading() {
            crate::lock::Reading::Unlocked => "unlocked",
            crate::lock::Reading::ScreenLocked => "locked",
            crate::lock::Reading::OffConsole => "offConsole",
        },
        remote_access: config.remote_access,
        remote_listening: host.reach().listening.unwrap_or(0),
        internet: config.internet,
        max_fps: config.stream.max_fps,
        bitrate: config.stream.bitrate,
        capture_scale: config.stream.capture_scale,
        prioritize_speed: config.stream.prioritize_speed,
        virtual_desktop: config.virtual_desktop,
        send_audio: config.stream.send_audio,
        sound_available: facts.sound_available,
        launch_at_login: facts.launch_at_login,
    }
}

/// Opens a pairing window and returns its code, grouped; or shows the open one again and
/// returns nothing.
pub fn open_pairing(host: &std::sync::Arc<Host>) -> String {
    if host.pairing_open() {
        host.offer();
        String::new()
    } else {
        sill_protocol::pairing::code::grouped(&host.open_pairing(None))
    }
}

/// Remote Access as it is now.
pub fn remote_status(host: &Host) -> RemoteStatus {
    let config = host.config();
    let addresses = host.addresses().into_iter().map(|a| (a.host, a.port.unwrap_or(0), a.kind, a.via)).collect();
    let listening = host.reach().listening.unwrap_or(0);
    (config.remote_access, config.remote_port, listening, config.internet, config.address_name, addresses)
}

/// Changes Remote Access's settings; `Err` says why one is refused.
pub fn change_remote(host: &Host, change: &Change) -> Result<(), String> {
    let mut refused = None;
    host.update_config(|c| refused = change.apply(c).err()).map_err(|e| format!("{e:#}"))?;
    refused.map_or(Ok(()), Err)
}

/// Changes one stream setting, as a device's Settings would: `maxFps` (60, 120), `bitrate` (bits
/// per second), `captureScale` (1, 2), `prioritizeSpeed` or `sendAudio` (0, 1). The caller tells
/// the coordinator (`Event::SettingsChanged`).
pub fn set_stream_setting(host: &Host, key: &str, value: f64) -> Result<(), String> {
    let mut wanted = host.config().stream.to_wire();
    #[allow(clippy::cast_possible_truncation)] // checked by `accept`, which drops what is out of range
    match key {
        "maxFps" => wanted.max_fps = value as i64,
        "bitrate" => wanted.bitrate = value as i64,
        "captureScale" => wanted.capture_scale = value,
        "prioritizeSpeed" => wanted.prioritize_speed = value != 0.0,
        "sendAudio" => wanted.send_audio = Some(value != 0.0),
        _ => return Err(format!("no stream setting \"{key}\"")),
    }
    host.update_config(|c| c.stream.accept(&wanted)).map(|_| ()).map_err(|e| format!("{e:#}"))
}

/// The Virtual Desktop as the Desktop's last stop, or not. The caller tells the coordinator.
pub fn set_virtual_desktop(host: &Host, on: bool) -> Result<(), String> {
    host.update_config(|c| c.virtual_desktop = on).map(|_| ()).map_err(|e| format!("{e:#}"))
}
