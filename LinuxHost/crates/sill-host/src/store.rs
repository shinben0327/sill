//! What the host keeps on disk: its identity, its recognition key, the devices it has paired,
//! and its settings.
//!
//! Everything lives in one directory, `$XDG_CONFIG_HOME/sill-linux/` (`~/.config/sill-linux/`),
//! made mode 0700. Secrets are written 0600 and replaced atomically (write a temporary file in the
//! same directory, `fsync`, rename), so a crash never leaves half a key. This is the Linux
//! counterpart of the Mac host's `KeychainIdentityStore` and its paired-devices list.
//!
//! | File | What |
//! |---|---|
//! | `identity.key` | the host's P-256 private key, PKCS#8 DER (0600) |
//! | `recognition.key` | 32 random bytes for the Bonjour recognition tag (0600) |
//! | `devices.json` | paired devices (0600) |
//! | `config.toml` | settings a person may edit (0600; see [`crate::config`]) |

use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context as _, Result};
use serde::{Deserialize, Serialize};
use sill_protocol::identity::{base64url, Fingerprint, Identity};

/// One paired device (`PairedDevice` on the Mac).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedDevice {
    /// base64url of the device key's SPKI fingerprint: the pin.
    pub fingerprint: String,
    /// The name the device gave, cleaned (`text::label`).
    pub name: String,
    /// The model it gave, cleaned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Seconds since 1970.
    pub paired_at: f64,
    /// `"qr"` or `"code"`.
    pub method: String,
    /// When a session of this device last started, seconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_connected: Option<f64>,
}

impl PairedDevice {
    /// The fingerprint as bytes, `None` if the stored text is damaged.
    pub fn fingerprint_bytes(&self) -> Option<Fingerprint> {
        base64url::decode(&self.fingerprint)?.try_into().ok()
    }

    /// How the device is named in the log and in `sill-linux devices`.
    pub fn display_name(&self) -> &str {
        if self.name.is_empty() {
            self.model.as_deref().unwrap_or("A device")
        } else {
            &self.name
        }
    }
}

/// The state directory and the files in it.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    /// The default directory: `$XDG_CONFIG_HOME/sill-linux`, else `~/.config/sill-linux`.
    pub fn default_dir() -> Result<PathBuf> {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(xdg).join("sill-linux"));
        }
        let home = std::env::var_os("HOME").context("neither XDG_CONFIG_HOME nor HOME is set")?;
        Ok(PathBuf::from(home).join(".config").join("sill-linux"))
    }

    /// Opens (making it if needed) the store at `dir`, tightening it to 0700.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Store> {
        let dir = dir.into();
        fs::create_dir_all(&dir).with_context(|| format!("making {}", dir.display()))?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("restricting {}", dir.display()))?;
        Ok(Store { dir })
    }

    /// The directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The path of `name` in the store.
    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// The host's identity, made and saved on first use.
    pub fn identity(&self) -> Result<Identity> {
        let path = self.path("identity.key");
        match fs::read(&path) {
            Ok(der) => Identity::from_pkcs8_der(&der).with_context(|| {
                format!(
                    "{} is not a P-256 PKCS#8 key; move it away to make a new identity",
                    path.display()
                )
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let identity = Identity::generate();
                self.write_secret("identity.key", &identity.to_pkcs8_der())?;
                tracing::info!("made a new identity, Mac ID {}", identity.mac_id());
                Ok(identity)
            }
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// The recognition key, made and saved on first use. A device learns it when it pairs and
    /// matches the Bonjour `r` tag with it.
    pub fn recognition_key(&self) -> Result<[u8; 32]> {
        let path = self.path("recognition.key");
        match fs::read(&path) {
            Ok(bytes) => match <[u8; 32]>::try_from(bytes.as_slice()) {
                Ok(key) => Ok(key),
                Err(_) => bail!(
                    "{} is not 32 bytes; move it away to make a new one",
                    path.display()
                ),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let key: [u8; 32] = sill_protocol::pairing::random_bytes();
                self.write_secret("recognition.key", &key)?;
                Ok(key)
            }
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// The paired devices; none when the file does not exist yet.
    pub fn paired_devices(&self) -> Result<Vec<PairedDevice>> {
        let path = self.path("devices.json");
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("parsing {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Replaces the paired devices.
    pub fn save_paired_devices(&self, devices: &[PairedDevice]) -> Result<()> {
        let mut json = serde_json::to_vec_pretty(devices)?;
        json.push(b'\n');
        self.write_secret("devices.json", &json)
    }

    /// Writes `name` atomically with mode 0600.
    pub fn write_secret(&self, name: &str, bytes: &[u8]) -> Result<()> {
        let final_path = self.path(name);
        let temp_path = self.path(&format!(".{name}.tmp"));
        let _ = fs::remove_file(&temp_path);
        let mut file: File = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp_path)
            .with_context(|| format!("creating {}", temp_path.display()))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp_path, &final_path)
            .with_context(|| format!("replacing {}", final_path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_and_keys_persist_with_tight_modes() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("state")).unwrap();
        let a = store.identity().unwrap();
        let b = store.identity().unwrap();
        assert_eq!(a.fingerprint(), b.fingerprint());
        assert_eq!(
            store.recognition_key().unwrap(),
            store.recognition_key().unwrap()
        );
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(store.dir()), 0o700);
        assert_eq!(mode(&store.path("identity.key")), 0o600);
        assert_eq!(mode(&store.path("recognition.key")), 0o600);
    }

    #[test]
    fn paired_devices_round_trip() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path()).unwrap();
        assert!(store.paired_devices().unwrap().is_empty());
        let device = PairedDevice {
            fingerprint: base64url::encode(&[3; 32]),
            name: "iPhone".into(),
            model: Some("iPhone17,1".into()),
            paired_at: 1.0,
            method: "qr".into(),
            last_connected: None,
        };
        store
            .save_paired_devices(std::slice::from_ref(&device))
            .unwrap();
        assert_eq!(store.paired_devices().unwrap(), vec![device.clone()]);
        assert_eq!(device.fingerprint_bytes(), Some([3; 32]));
    }

    #[test]
    fn a_damaged_key_is_an_error_not_a_new_identity() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path()).unwrap();
        store.write_secret("identity.key", b"nonsense").unwrap();
        assert!(store.identity().is_err());
    }
}
