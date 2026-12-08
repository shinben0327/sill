//! What Sill.app's menu shows and does, for any platform's menu: the status a menu draws
//! ([`Status`], sent as JSON to the GNOME top-bar menu) and the actions its items take, over the
//! shared [`Host`]. The Linux host serves these on D-Bus (`control.rs`), and its GNOME Shell
//! extension draws the menu itself; a menu drawn by the host (the Windows tray) takes its items
//! from [`items`] and does what one picks with [`perform`], the same items and words as the
//! GNOME menu's (`indicator.js`).

use std::sync::Arc;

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

// MARK: A menu the host draws

/// The Quality submenu's choices: name and bits per second (Sill.app's presets).
pub const QUALITY: [(&str, i64); 7] = [
    ("Low", 4_000_000),
    ("Efficient", 8_000_000),
    ("Balanced", 15_000_000),
    ("High", 25_000_000),
    ("Pro", 40_000_000),
    ("Ultra", 80_000_000),
    ("Extreme", 150_000_000),
];

/// The Frame Rate submenu's choices.
pub const FRAME_RATES: [i64; 2] = [60, 120];

/// The Resolution submenu's choices: name and capture scale.
pub const RESOLUTIONS: [(&str, i64); 2] =
    [("Retina (the screen’s own pixels)", 2), ("Standard (a quarter of them)", 1)];

/// What a menu item does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Pair iPhone or iPad…
    Pair,
    /// Frame Rate.
    MaxFps(i64),
    /// Quality, bits per second.
    Bitrate(i64),
    /// Resolution: 2 or 1.
    CaptureScale(i64),
    /// Prioritize Speed.
    PrioritizeSpeed(bool),
    /// Send Audio.
    SendAudio(bool),
    /// Virtual Desktop.
    VirtualDesktop(bool),
    /// Remote Access.
    RemoteAccess(bool),
    /// Remove a paired device, by its key.
    Remove(String),
    /// Launch at Login.
    LaunchAtLogin(bool),
    /// Quit.
    Quit,
}

/// One line of the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// Text that does nothing (the title, the status line).
    Text(String),
    /// A line between groups.
    Separator,
    /// An item: what it says, whether it is checked, and what it does.
    Choice(String, bool, Action),
    /// A submenu.
    Submenu(String, Vec<Item>),
}

/// The status line under the title, as the GNOME menu's.
pub fn status_line(status: &Status) -> String {
    if status.lock != "unlocked" {
        return "Locked: devices see nothing until it is unlocked".to_owned();
    }
    if !status.connected.is_empty() {
        let names = status.connected.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(", ");
        return match &status.streaming {
            Some(what) => format!("{names} · streaming {what}"),
            None => format!("{names} connected"),
        };
    }
    match status.paired.len() {
        0 => "No device paired yet".to_owned(),
        1 => "Ready · 1 paired device".to_owned(),
        n => format!("Ready · {n} paired devices"),
    }
}

/// The menu's lines for `status`, top to bottom, as the GNOME menu shows them.
pub fn items(status: &Status) -> Vec<Item> {
    let choice = |label: String, on: bool, action: Action| Item::Choice(label, on, action);
    let mut items = vec![
        Item::Text(format!("Sill · {}", status.name)),
        Item::Text(status_line(status)),
        Item::Separator,
        choice("Pair iPhone or iPad…".into(), false, Action::Pair),
        Item::Submenu(
            "Frame Rate".into(),
            FRAME_RATES
                .iter()
                .map(|&f| choice(format!("Up to {f} fps"), status.max_fps == f, Action::MaxFps(f)))
                .collect(),
        ),
        Item::Submenu(
            "Quality".into(),
            QUALITY
                .iter()
                .map(|&(name, b)| {
                    choice(format!("{name} · {} Mbps", b / 1_000_000), status.bitrate == b, Action::Bitrate(b))
                })
                .collect(),
        ),
        Item::Submenu(
            "Resolution".into(),
            RESOLUTIONS
                .iter()
                .map(|&(name, scale)| {
                    #[allow(clippy::cast_precision_loss)] // 1 or 2
                    let on = (status.capture_scale - scale as f64).abs() < f64::EPSILON;
                    choice(name.into(), on, Action::CaptureScale(scale))
                })
                .collect(),
        ),
        choice("Prioritize Speed".into(), status.prioritize_speed, Action::PrioritizeSpeed(!status.prioritize_speed)),
    ];
    if status.sound_available {
        items.push(choice("Send Audio".into(), status.send_audio, Action::SendAudio(!status.send_audio)));
    }
    items.extend([
        choice("Virtual Desktop".into(), status.virtual_desktop, Action::VirtualDesktop(!status.virtual_desktop)),
        Item::Separator,
        choice("Remote Access".into(), status.remote_access, Action::RemoteAccess(!status.remote_access)),
        Item::Submenu(
            "Paired Devices".into(),
            if status.paired.is_empty() {
                vec![Item::Text("No paired devices yet".into())]
            } else {
                status
                    .paired
                    .iter()
                    .map(|d| choice(format!("Remove “{}”", d.name), false, Action::Remove(d.key.clone())))
                    .collect()
            },
        ),
        choice("Launch at Login".into(), status.launch_at_login, Action::LaunchAtLogin(!status.launch_at_login)),
        Item::Separator,
        choice("Quit Sill".into(), false, Action::Quit),
    ]);
    items
}

/// What a pairing window says, as Sill.app's Pair iPhone or iPad window (and the GNOME menu's).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingText {
    /// The window's heading.
    pub title: String,
    /// What to do, in a sentence.
    pub words: String,
    /// The code, grouped.
    pub code: String,
    /// The QR code to show (none when a device asked: it types the code).
    pub qr_svg: Option<String>,
    /// Seconds the window has left.
    pub seconds_left: u64,
}

/// What the open pairing window says, if one is open.
pub fn pairing_text(status: &Status) -> Option<PairingText> {
    let p = status.pairing.as_ref()?;
    Some(match &p.asked_by {
        Some(device) => PairingText {
            title: format!("{device} asks to pair"),
            words: format!("Type this code in Sill on {device}."),
            code: p.code.clone(),
            qr_svg: None,
            seconds_left: p.seconds_left,
        },
        None => PairingText {
            title: "Pair iPhone or iPad".into(),
            words: format!(
                "In Sill on your iPhone or iPad, pick “{}” and type this code, or scan the QR code with Add a Mac.",
                status.name
            ),
            code: p.code.clone(),
            qr_svg: Some(p.qr_svg.clone()).filter(|svg| !svg.is_empty()),
            seconds_left: p.seconds_left,
        },
    })
}

/// "Open for 4:59": a pairing window's time left.
pub fn time_left(seconds: u64) -> String {
    format!("Open for {}:{:02}", seconds / 60, seconds % 60)
}

/// What [`perform`] leaves for its caller to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Done {
    /// Nothing more.
    Nothing,
    /// A stream setting changed: tell the coordinator (`Event::SettingsChanged`).
    SettingsChanged,
}

/// Does what a menu item says; `launch_at_login` turns the platform's autostart on or off.
/// `Err` says why it could not, for the person.
pub fn perform(
    host: &Arc<Host>,
    action: &Action,
    launch_at_login: &dyn Fn(bool) -> Result<(), String>,
) -> Result<Done, String> {
    let stream = |key: &str, value: f64| set_stream_setting(host, key, value).map(|()| Done::SettingsChanged);
    match action {
        Action::Pair => {
            open_pairing(host);
            Ok(Done::Nothing)
        }
        #[allow(clippy::cast_precision_loss)] // menu values: 60, 120, bit rates, 1 or 2
        Action::MaxFps(fps) => stream("maxFps", *fps as f64),
        #[allow(clippy::cast_precision_loss)]
        Action::Bitrate(bits) => stream("bitrate", *bits as f64),
        #[allow(clippy::cast_precision_loss)]
        Action::CaptureScale(scale) => stream("captureScale", *scale as f64),
        Action::PrioritizeSpeed(on) => stream("prioritizeSpeed", f64::from(u8::from(*on))),
        Action::SendAudio(on) => stream("sendAudio", f64::from(u8::from(*on))),
        Action::VirtualDesktop(on) => set_virtual_desktop(host, *on).map(|()| Done::SettingsChanged),
        Action::RemoteAccess(on) => change_remote(host, &Change::Access(*on, None)).map(|()| Done::Nothing),
        Action::Remove(key) => host.remove_devices(key).map(|_| Done::Nothing).map_err(|e| format!("{e:#}")),
        Action::LaunchAtLogin(on) => {
            launch_at_login(*on)?;
            host.changed();
            Ok(Done::Nothing)
        }
        Action::Quit => {
            host.request_quit();
            Ok(Done::Nothing)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn host() -> (tempfile::TempDir, Arc<Host>) {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path()).unwrap();
        (temp, Host::load(store).unwrap())
    }

    fn find<'a>(items: &'a [Item], label: &str) -> Option<&'a Item> {
        items.iter().find_map(|i| match i {
            Item::Choice(l, ..) | Item::Submenu(l, _) if l == label => Some(i),
            Item::Submenu(_, inner) => find(inner, label),
            _ => None,
        })
    }

    #[tokio::test]
    async fn the_menu_shows_the_settings_as_the_gnome_menu_does() {
        let (_temp, host) = host();
        let mut status = status(&host, Facts::default());
        status.lock = "unlocked";
        let items = items(&status);
        assert_eq!(items[0], Item::Text(format!("Sill · {}", host.name())));
        assert_eq!(items[1], Item::Text("No device paired yet".into()));
        assert_eq!(find(&items, "Up to 60 fps"), Some(&Item::Choice("Up to 60 fps".into(), true, Action::MaxFps(60))));
        assert!(matches!(find(&items, "Balanced · 15 Mbps"), Some(Item::Choice(_, true, _))));
        assert!(matches!(find(&items, "Retina (the screen’s own pixels)"), Some(Item::Choice(_, true, _))));
        assert!(find(&items, "Send Audio").is_none(), "no sound in this build");
        assert_eq!(
            find(&items, "Launch at Login"),
            Some(&Item::Choice("Launch at Login".into(), false, Action::LaunchAtLogin(true))),
            "a switch's action turns it the other way"
        );
        assert!(matches!(items.last(), Some(Item::Choice(_, false, Action::Quit))));

        let sound = super::status(&host, Facts { sound_available: true, launch_at_login: true });
        assert!(find(&super::items(&sound), "Send Audio").is_some());
    }

    #[tokio::test]
    async fn picking_an_item_changes_the_setting_and_says_what_to_tell() {
        let (_temp, host) = host();
        let no_login = |_: bool| Err::<(), _>("no autostart here".to_owned());
        assert_eq!(perform(&host, &Action::MaxFps(120), &no_login), Ok(Done::SettingsChanged));
        assert_eq!(host.config().stream.max_fps, 120);
        assert_eq!(perform(&host, &Action::Bitrate(40_000_000), &no_login), Ok(Done::SettingsChanged));
        assert_eq!(host.config().stream.bitrate, 40_000_000);
        assert_eq!(perform(&host, &Action::VirtualDesktop(true), &no_login), Ok(Done::SettingsChanged));
        assert!(host.config().virtual_desktop);
        assert_eq!(perform(&host, &Action::Pair, &no_login), Ok(Done::Nothing));
        assert!(host.pairing_open());
        assert_eq!(perform(&host, &Action::LaunchAtLogin(true), &no_login), Err("no autostart here".into()));
        assert_eq!(perform(&host, &Action::LaunchAtLogin(true), &|_| Ok(())), Ok(Done::Nothing));
    }

    #[tokio::test]
    async fn the_status_line_says_what_the_host_is_doing() {
        let (_temp, host) = host();
        let mut s = status(&host, Facts::default());
        s.lock = "unlocked";
        s.paired = vec![PairedStatus { name: "iPhone".into(), key: "k".into() }];
        assert_eq!(status_line(&s), "Ready · 1 paired device");
        s.connected = vec![ConnectedStatus { name: "iPhone".into(), origin: "home".into() }];
        assert_eq!(status_line(&s), "iPhone connected");
        s.streaming = Some("Safari".into());
        assert_eq!(status_line(&s), "iPhone · streaming Safari");
        s.lock = "locked";
        assert_eq!(status_line(&s), "Locked: devices see nothing until it is unlocked");
    }

    #[tokio::test]
    async fn a_pairing_window_says_what_to_do() {
        let (_temp, host) = host();
        assert_eq!(pairing_text(&status(&host, Facts::default())), None);
        open_pairing(&host);
        let text = pairing_text(&status(&host, Facts::default())).unwrap();
        assert_eq!(text.title, "Pair iPhone or iPad");
        assert!(text.words.contains(&host.name()));
        assert_eq!(text.code.len(), 14, "12 digits in groups of four");
        assert!(text.qr_svg.is_some_and(|svg| svg.contains("<svg")));
        assert_eq!(time_left(299), "Open for 4:59");
        assert_eq!(time_left(5), "Open for 0:05");
    }
}
