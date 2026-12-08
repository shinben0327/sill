//! The installed apps as a platform lists them, for a device's "All apps" drawer (kind 5) and
//! their icons (kind 4) (`InstalledApps` and the catalog's icons on the Mac).

use std::collections::HashMap;

use sill_protocol::messages::AppInfo;

/// Icons are this many pixels square.
pub const ICON_SIZE: u32 = 64;

/// The apps and their icons.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Apps {
    /// By name, case ignored.
    pub list: Vec<AppInfo>,
    /// PNGs by app ID.
    pub icons: HashMap<String, Vec<u8>>,
}
