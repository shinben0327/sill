//! The host as an app: a systemd user unit that runs it in the graphical session (and, when
//! enabled, from login), and a desktop entry, "Sill Linux host", that starts it from the app grid.
//! The GNOME Shell extension's top-bar icon is its window onto the running host
//! ([`crate::control`]).
//!
//! | File | What |
//! |---|---|
//! | `$XDG_CONFIG_HOME/systemd/user/sill-linux.service` | runs `<this binary> run`, restarted on failure |
//! | `…/graphical-session.target.wants/sill-linux.service` | the link `systemctl --user enable` makes: Launch at Login |
//! | `$XDG_DATA_HOME/applications/sill-linux.desktop` | the app grid's entry: `<this binary> open` |
//! | `$XDG_DATA_HOME/icons/hicolor/scalable/apps/sill-linux.svg` | Sill's app icon, for the entry and notifications |
//!
//! The unit and the entry name this binary by its absolute path, so `sill-linux install` again
//! after moving it.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context as _, Result};

/// The unit's name.
pub const UNIT: &str = "sill-linux.service";
/// The desktop entry's file name.
pub const DESKTOP_ENTRY: &str = "sill-linux.desktop";
/// The app icon's name in the icon theme (the desktop entry's `Icon=`, notifications' icon).
pub const ICON: &str = "sill-linux";
/// The target the unit is part of, and wanted by when enabled.
const TARGET: &str = "graphical-session.target";

fn xdg(var: &str, fallback: &str) -> Result<PathBuf> {
    match std::env::var_os(var).filter(|v| !v.is_empty()) {
        Some(dir) => Ok(PathBuf::from(dir)),
        None => Ok(PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(fallback)),
    }
}

/// Where the unit goes.
pub fn unit_path() -> Result<PathBuf> {
    Ok(xdg("XDG_CONFIG_HOME", ".config")?.join("systemd/user").join(UNIT))
}

/// Where the desktop entry goes.
pub fn desktop_entry_path() -> Result<PathBuf> {
    Ok(xdg("XDG_DATA_HOME", ".local/share")?.join("applications").join(DESKTOP_ENTRY))
}

/// Where the app icon goes: the user's own part of the `hicolor` theme, which every icon theme
/// falls back to.
pub fn icon_path() -> Result<PathBuf> {
    Ok(xdg("XDG_DATA_HOME", ".local/share")?.join("icons/hicolor/scalable/apps").join(format!("{ICON}.svg")))
}

/// Whether the app icon is installed (otherwise notifications use a stock icon).
pub fn icon_installed() -> bool {
    icon_path().is_ok_and(|p| p.exists())
}

/// The unit for the binary at `exe`.
pub fn unit_text(exe: &Path) -> String {
    format!(
        "# Made by `sill-linux install`; `sill-linux uninstall` removes it.\n\
         [Unit]\n\
         Description=Sill Linux host (serves the Sill iPhone and iPad app)\n\
         PartOf={TARGET}\n\
         After={TARGET} pipewire.service\n\
         \n\
         [Service]\n\
         ExecStart=\"{}\" run\n\
         Restart=on-failure\n\
         RestartSec=5\n\
         \n\
         [Install]\n\
         WantedBy={TARGET}\n",
        exe.display()
    )
}

/// The desktop entry for the binary at `exe`.
pub fn desktop_entry_text(exe: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Sill Linux host\n\
         Comment=Use this computer from the Sill app on an iPhone or iPad\n\
         Exec=\"{}\" open\n\
         Icon={ICON}\n\
         Categories=Network;RemoteAccess;\n\
         Keywords=sill;iphone;ipad;remote;screen;\n\
         StartupNotify=false\n\
         X-GNOME-UsesNotifications=true\n",
        exe.display()
    )
}

/// Writes the unit, the desktop entry and the app icon for this binary, and has systemd read the unit.
///
/// # Errors
///
/// A file could not be written, or `systemctl --user daemon-reload` failed.
pub async fn install() -> Result<()> {
    let exe = std::env::current_exe().context("finding this binary")?;
    write(&unit_path()?, &unit_text(&exe))?;
    write(&icon_path()?, &sill_core::ui::rounded_app_icon())?;
    write(&desktop_entry_path()?, &desktop_entry_text(&exe))?;
    systemctl(&["daemon-reload"]).await
}

/// Stops and disables the unit and removes its files.
///
/// # Errors
///
/// A file could not be removed.
pub async fn uninstall() -> Result<()> {
    let _ = systemctl(&["disable", "--now", UNIT]).await;
    for path in [unit_path()?, desktop_entry_path()?, icon_path()?] {
        match std::fs::remove_file(&path) {
            Ok(()) => println!("removed {}", path.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("removing {}", path.display())),
        }
    }
    systemctl(&["daemon-reload"]).await
}

/// Whether the unit is installed.
pub fn installed() -> bool {
    unit_path().is_ok_and(|p| p.exists())
}

/// Whether the unit starts at login (enabled): the link `systemctl --user enable` makes.
pub fn enabled() -> bool {
    unit_path().is_ok_and(|p| p.with_file_name(format!("{TARGET}.wants")).join(UNIT).exists())
}

/// Enables or disables the unit (Launch at Login), installing it first if it is not there.
///
/// # Errors
///
/// `systemctl --user` failed.
pub async fn set_enabled(on: bool) -> Result<()> {
    if on && !installed() {
        install().await?;
    }
    systemctl(&[if on { "enable" } else { "disable" }, UNIT]).await
}

/// Starts the unit, installing it first if it is not there.
///
/// # Errors
///
/// `systemctl --user` failed.
pub async fn start() -> Result<()> {
    if !installed() {
        install().await?;
    }
    systemctl(&["start", UNIT]).await
}

fn write(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))?;
    }
    std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))?;
    println!("wrote {}", path.display());
    Ok(())
}

async fn systemctl(args: &[&str]) -> Result<()> {
    let out = tokio::process::Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .await
        .context("running systemctl")?;
    if out.status.success() {
        Ok(())
    } else {
        Err(anyhow!("systemctl --user {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_and_the_entry_name_this_binary() {
        let exe = Path::new("/home/someone/.cargo/bin/sill-linux");
        let unit = unit_text(exe);
        assert!(unit.contains("ExecStart=\"/home/someone/.cargo/bin/sill-linux\" run\n"), "{unit}");
        assert!(unit.contains("WantedBy=graphical-session.target") && unit.contains("PartOf=graphical-session.target"));
        let entry = desktop_entry_text(exe);
        assert!(
            entry.starts_with("[Desktop Entry]\n")
                && entry.contains("Exec=\"/home/someone/.cargo/bin/sill-linux\" open")
                && entry.contains("\nIcon=sill-linux\n"),
            "{entry}"
        );
    }
}
