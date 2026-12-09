//! `Sill.exe`: the Windows host as an app, Sill.app's counterpart. It is `sill-windows`
//! (`main.rs`, built in here too) without a terminal: what the Start menu and Launch at Login
//! open. Its icon in the notification area is its window; its log is in
//! `%LOCALAPPDATA%\Sill\Sill.log`.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
#[path = "main.rs"]
#[allow(dead_code)] // main.rs's own `main`, the terminal's
mod cli;

#[cfg(windows)]
fn main() {
    cli::windows_main::app();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Sill.exe runs on Windows; on Linux, run sill-linux.");
    std::process::exit(1);
}
