//! The host's settings: `config.toml` in the store, every field optional so a hand-written file
//! with one line works, and the device's Settings panel can change the stream settings (kind 17),
//! which are saved back here.

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use sill_protocol::messages::StreamSettings;

use crate::keys::CommandKey;
use crate::store::Store;

/// `config.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)] // a settings file: each switch is the person's own
pub struct Config {
    /// The name devices show; empty means the machine's hostname.
    pub name: String,
    /// Home door: only paired devices may start a session (the Mac's "Require pairing").
    pub require_pairing: bool,
    /// Serve the remote door on VPN addresses (the Mac's "Remote Access").
    pub remote_access: bool,
    /// The remote door's port.
    pub remote_port: u16,
    /// Let the remote door take connections from internet addresses too (only with Remote
    /// Access on).
    pub internet: bool,
    /// A name or address that reaches this machine from the internet, maybe with its own port
    /// (`home.example.net`, `home.example.net:17455`): a dynamic DNS name for a router that
    /// forwards the remote port. Listed first among the internet addresses.
    pub address_name: String,
    /// Share the clipboard with devices that ask (each device has its own switch too).
    pub share_clipboard: bool,
    /// The Desktop's last stop is a virtual monitor made at the device's size (the Mac's Virtual
    /// Desktop; [`crate::displays`]).
    pub virtual_desktop: bool,
    /// The stream settings.
    pub stream: Stream,
    /// How a device's keys land.
    pub input: Input,
}

/// `[input]`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Input {
    /// What a device's ⌘ is: `"control"` (⌘C copies, the default) or `"super"`.
    pub command_key: CommandKey,
}

/// The stream settings as stored (`StreamSettings` on the wire).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Stream {
    /// 60 or 120.
    pub max_fps: i64,
    /// Bits per second.
    pub bitrate: i64,
    /// 2 (sharp, "Retina") or 1.
    pub capture_scale: f64,
    /// Prefer latency over quality.
    pub prioritize_speed: bool,
    /// Size windows on a virtual monitor made for the device.
    pub virtual_display: bool,
    /// Send the desktop's sound.
    pub send_audio: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            name: String::new(),
            require_pairing: true,
            remote_access: false,
            remote_port: sill_protocol::DEFAULT_REMOTE_PORT,
            internet: false,
            address_name: String::new(),
            share_clipboard: true,
            virtual_desktop: false,
            stream: Stream::default(),
            input: Input::default(),
        }
    }
}

impl Default for Stream {
    fn default() -> Self {
        Stream {
            max_fps: 60,
            bitrate: 15_000_000,
            capture_scale: 2.0,
            prioritize_speed: false,
            virtual_display: false,
            send_audio: false,
        }
    }
}

impl Stream {
    /// As kind 16 carries it.
    pub fn to_wire(&self) -> StreamSettings {
        StreamSettings {
            max_fps: self.max_fps,
            bitrate: self.bitrate,
            capture_scale: self.capture_scale,
            prioritize_speed: self.prioritize_speed,
            virtual_display: self.virtual_display,
            direct_wireless: None,
            send_audio: Some(self.send_audio),
            virtual_desktop: None,
            virtual_desktop_apps: None,
        }
    }

    /// From kind 17's result, keeping only values this host accepts (a device can send anything).
    pub fn accept(&mut self, wanted: &StreamSettings) {
        if [60, 120].contains(&wanted.max_fps) {
            self.max_fps = wanted.max_fps;
        }
        if (1_000_000..=200_000_000).contains(&wanted.bitrate) {
            self.bitrate = wanted.bitrate;
        }
        if [1.0, 2.0].contains(&wanted.capture_scale) {
            self.capture_scale = wanted.capture_scale;
        }
        self.prioritize_speed = wanted.prioritize_speed;
        self.virtual_display = wanted.virtual_display;
        if let Some(audio) = wanted.send_audio {
            self.send_audio = audio;
        }
    }
}

impl Config {
    /// Loads `config.toml`, the defaults when it does not exist.
    pub fn load(store: &Store) -> Result<Config> {
        let path = store.path("config.toml");
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).with_context(|| format!("parsing {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Saves `config.toml`.
    pub fn save(&self, store: &Store) -> Result<()> {
        let text = format!("# sill-linux settings (LinuxHost/README.md)\n{}", toml::to_string_pretty(self)?);
        store.write_secret("config.toml", text.as_bytes())
    }

    /// Whether the remote door takes internet connections: the switch, while Remote Access is on.
    pub fn internet_access(&self) -> bool {
        self.remote_access && self.internet
    }

    /// The address name, when it parses.
    pub fn parsed_address_name(&self) -> Option<sill_protocol::address::ParsedAddress> {
        sill_protocol::address::parse(&self.address_name).ok()
    }

    /// The name devices show: the configured one, else the hostname.
    pub fn display_name(&self) -> String {
        let configured = sill_protocol::text::label(&self.name, 63);
        if !configured.is_empty() {
            return configured;
        }
        std::fs::read_to_string("/proc/sys/kernel/hostname")
            .map(|h| sill_protocol::text::label(&h, 63))
            .ok()
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| "Linux".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_file_and_round_trip() {
        let config: Config = toml::from_str("name = \"Desk\"\n[stream]\nmax_fps = 120\n").unwrap();
        assert_eq!(config.name, "Desk");
        assert!(config.require_pairing);
        assert_eq!(config.stream.max_fps, 120);
        assert_eq!(config.stream.bitrate, 15_000_000);
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path()).unwrap();
        config.save(&store).unwrap();
        assert_eq!(Config::load(&store).unwrap(), config);
        assert!(toml::from_str::<Config>("nmae = 1").is_err(), "typos are caught");
    }

    #[test]
    fn accept_filters_device_values() {
        let mut stream = Stream::default();
        let mut wanted = stream.to_wire();
        wanted.max_fps = 1000;
        wanted.bitrate = 25_000_000;
        wanted.capture_scale = 3.0;
        stream.accept(&wanted);
        assert_eq!(stream.max_fps, 60);
        assert_eq!(stream.bitrate, 25_000_000);
        assert!((stream.capture_scale - 2.0).abs() < f64::EPSILON);
    }
}
