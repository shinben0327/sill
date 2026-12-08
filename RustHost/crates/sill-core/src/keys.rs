//! A device's keys and typed text as Linux key events (`KeyStrokes`, `TypedText` and the key half
//! of `InputInjector` on the Mac).
//!
//! Pure: no I/O. [`Keyboard`] turns kind 8's `.key` and `.text` into [`KeyAction`]s, which
//! [`crate::input`] sends to Mutter.
//!
//! # Keys
//!
//! A device names a key by its USB HID usage, which maps to an evdev key code ([`evdev_code`]);
//! the desktop's keyboard layout then applies, as the Mac's does to its virtual key codes. A device
//! sends a shortcut as one key carrying its modifiers (⌘S as the S key with the command flag), not
//! with the modifier's own key around it as a keyboard does. Linux has no flags on a key event, so
//! the modifiers a key's flags ask for and that no modifier key holds are pressed just before it and
//! released just after its up ("synthetic" modifiers). The rest is the Mac's rule:
//!
//! - a device's key saying it no longer holds a modifier lets go of that device's modifier key
//!   first (a lost release never leaves a modifier stuck);
//! - a device that leaves has every key it holds let go ([`Keyboard::release`]);
//! - text goes with no modifiers: the device's modifier keys go up first.
//!
//! **Command** maps to Control by default, so ⌘C, ⌘V, ⌘Z, ⌘S, ⌘W, ⌘T, ⌘F do on Linux what they do
//! on a Mac ([`CommandKey`]). Option is Alt; Control is Control.
//!
//! Wayland clients repeat a held key themselves, so a device's held key repeats with the desktop's
//! own delay and rate (the Mac's `KeyRepeat` does by hand what the compositor does here).
//!
//! # Text
//!
//! Mutter's `NotifyKeyboardKeysym` types only symbols the current layout has, and drops the rest
//! without a word (é, emoji and Cyrillic all vanish on a US layout; measured 2026-12-06). So:
//! - "\n", "\r", "\r\n" are Return, "\t" Tab, "\u{8}" Backspace, by key code (`TypedText`);
//! - printable ASCII goes as its keysym, which every Latin layout has (Mutter adds Shift or AltGr);
//! - anything else is typed as Unicode entry: Ctrl+Shift+U, its hex code, Space. GTK and IBus
//!   (GNOME's input method, so Qt, Firefox and Chromium too) turn that into the character. An
//!   application with no input method would see the keys instead; such applications are rare on
//!   GNOME.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sill_protocol::messages::modifiers;

/// One key event for the desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    /// An evdev key code (`KEY_*` in `linux/input-event-codes.h`) going down or up.
    Key {
        /// The code.
        code: u32,
        /// Down or up.
        down: bool,
    },
    /// An X keysym, which Mutter types with whatever key and level the layout has for it.
    Keysym {
        /// The keysym.
        sym: u32,
        /// Down or up.
        down: bool,
    },
}

/// How typed text with no key of its own (`é` on a US layout, `日`) reaches applications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextEntry {
    /// GTK's and Qt's Unicode entry: Ctrl+Shift+U, the code in hex, Space (GNOME).
    #[default]
    UnicodeEntry,
    /// Each character as its keysym ([`keysym_of`]), which the platform types as the character
    /// itself (Windows' `KEYEVENTF_UNICODE`).
    Keysyms,
}

/// A character's X keysym: Latin-1's own code, else `0x0100_0000` plus its code point.
pub fn keysym_of(c: char) -> u32 {
    let cp = u32::from(c);
    if (0x20..=0x7E).contains(&cp) || (0xA0..=0xFF).contains(&cp) {
        cp
    } else {
        0x0100_0000 + cp
    }
}

/// The character a keysym of [`keysym_of`]'s forms stands for.
pub fn char_of_keysym(sym: u32) -> Option<char> {
    match sym {
        0x20..=0x7E | 0xA0..=0xFF => char::from_u32(sym),
        0x0100_0000..=0x0110_FFFF => char::from_u32(sym - 0x0100_0000),
        _ => None,
    }
}

/// What a device's ⌘ is on Linux.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommandKey {
    /// Control: ⌘C copies, ⌘V pastes, as on the Mac (the default).
    #[default]
    Control,
    /// Super (the Windows key): ⌘ opens the Activities overview, ⌘C is Super+C.
    Super,
}

/// Evdev key codes this module uses by name.
pub mod code {
    /// Backspace.
    pub const BACKSPACE: u32 = 14;
    /// Tab.
    pub const TAB: u32 = 15;
    /// Return.
    pub const ENTER: u32 = 28;
    /// Left Control.
    pub const LEFT_CTRL: u32 = 29;
    /// Left Shift.
    pub const LEFT_SHIFT: u32 = 42;
    /// Left Alt.
    pub const LEFT_ALT: u32 = 56;
    /// U.
    pub const U: u32 = 22;
    /// Right Control.
    pub const RIGHT_CTRL: u32 = 97;
    /// Left Super.
    pub const LEFT_META: u32 = 125;
    /// Right Super.
    pub const RIGHT_META: u32 = 126;
}

/// The evdev key code of a HID keyboard usage (page 7), as Linux's own `hid-input` maps a USB
/// keyboard. `None` for a usage with no key here.
pub fn evdev_code(usage: u16) -> Option<u32> {
    // Letters a–z (0x04–0x1D), in usage order.
    const LETTERS: [u32; 26] =
        [30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44];
    // 0x1E–0x38: 1–9, 0, Return, Escape, Backspace, Tab, Space, - = [ ] \ (non-US #) ; ' ` , . /
    const ROW: [u32; 27] =
        [2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 28, 1, 14, 15, 57, 12, 13, 26, 27, 43, 43, 39, 40, 41, 51, 52, 53];
    // 0x39–0x67: Caps Lock, F1–F12, Print, Scroll Lock, Pause, Insert, Home, Page Up, Delete, End,
    // Page Down, → ← ↓ ↑, Num Lock, the keypad (/ * - + Enter 1–9 0 .), non-US \, Compose, Power, keypad =.
    const BLOCK: [u32; 47] = [
        58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 87, 88, 99, 70, 119, 110, 102, 104, 111, 107, 109, 106, 105, 108,
        103, 69, 98, 55, 74, 78, 96, 79, 80, 81, 75, 76, 77, 71, 72, 73, 82, 83, 86, 127, 116, 117,
    ];
    let u = usize::from(usage);
    Some(match usage {
        0x04..=0x1D => LETTERS[u - 0x04],
        0x1E..=0x38 => ROW[u - 0x1E],
        0x39..=0x67 => BLOCK[u - 0x39],
        0x68..=0x73 => 183 + u32::from(usage - 0x68), // F13–F24
        0x7F => 113,                                  // Mute
        0x80 => 115,                                  // Volume Up
        0x81 => 114,                                  // Volume Down
        0x87 => 89,                                   // International1 (Ro)
        0x88 => 93,                                   // Katakana/Hiragana
        0x89 => 124,                                  // Yen
        0x8A => 92,                                   // Henkan
        0x8B => 94,                                   // Muhenkan
        0x90 => 122,                                  // Hangeul
        0x91 => 123,                                  // Hanja
        0xE0 => code::LEFT_CTRL,
        0xE1 => code::LEFT_SHIFT,
        0xE2 => code::LEFT_ALT,
        0xE3 => code::LEFT_META,
        0xE4 => code::RIGHT_CTRL,
        0xE5 => 54,  // Right Shift
        0xE6 => 100, // Right Alt
        0xE7 => code::RIGHT_META,
        _ => return None,
    })
}

/// A modifier key's usage: the flag it holds.
fn modifier_flag(usage: u16) -> Option<u64> {
    match usage {
        0xE0 | 0xE4 => Some(modifiers::CONTROL),
        0xE1 | 0xE5 => Some(modifiers::SHIFT),
        0xE2 | 0xE6 => Some(modifiers::ALTERNATE),
        0xE3 | 0xE7 => Some(modifiers::COMMAND),
        _ => None,
    }
}

/// Who pressed a key: a session's ID.
pub type Device = u64;

/// One key down that came from a device.
#[derive(Debug, Clone)]
struct Down {
    device: Device,
    code: u32,
    /// The modifier codes pressed for this key alone (its flags', not held by a modifier key).
    synthetic: Vec<u32>,
}

/// The keyboard as the devices left it: which keys are down, and why each evdev code is pressed.
#[derive(Debug, Default)]
pub struct Keyboard {
    command: CommandKey,
    text_entry: TextEntry,
    /// Keys down by usage.
    down: HashMap<u16, Down>,
    /// How many reasons hold each evdev code down (a modifier key, a key's synthetic modifier): the
    /// code goes down at the first and up after the last.
    pressed: HashMap<u32, u32>,
}

impl Keyboard {
    /// A keyboard with nothing down, mapping ⌘ as `command` says.
    pub fn new(command: CommandKey) -> Keyboard {
        Keyboard { command, ..Keyboard::default() }
    }

    /// Changes what ⌘ maps to, for keys pressed from now on.
    pub fn set_command_key(&mut self, command: CommandKey) {
        self.command = command;
    }

    /// Changes how typed text with no key is entered (the desktop's [`TextEntry`]).
    pub fn set_text_entry(&mut self, entry: TextEntry) {
        self.text_entry = entry;
    }

    /// Whether any key is down.
    pub fn any_down(&self) -> bool {
        !self.down.is_empty()
    }

    /// The devices holding a key down.
    pub fn holders(&self) -> Vec<Device> {
        let mut out: Vec<Device> = self.down.values().map(|d| d.device).collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Forgets everything without sending anything: the desktop's keyboard went away (a new Mutter
    /// session has a new virtual keyboard with nothing down).
    pub fn reset(&mut self) {
        self.down.clear();
        self.pressed.clear();
    }

    /// The evdev code a usage presses, after the ⌘ mapping.
    fn code_for(&self, usage: u16) -> Option<u32> {
        let code = evdev_code(usage)?;
        Some(match (usage, self.command) {
            (0xE3, CommandKey::Control) => code::LEFT_CTRL,
            (0xE7, CommandKey::Control) => code::RIGHT_CTRL,
            _ => code,
        })
    }

    /// The modifier codes a flag set asks for.
    fn codes_for_flags(&self, flags: u64) -> Vec<u32> {
        let mut out = Vec::new();
        let command = match self.command {
            CommandKey::Control => code::LEFT_CTRL,
            CommandKey::Super => code::LEFT_META,
        };
        for (flag, code) in [
            (modifiers::CONTROL, code::LEFT_CTRL),
            (modifiers::COMMAND, command),
            (modifiers::ALTERNATE, code::LEFT_ALT),
            (modifiers::SHIFT, code::LEFT_SHIFT),
        ] {
            if flags & flag != 0 && !out.contains(&code) {
                out.push(code);
            }
        }
        out
    }

    fn hold(&mut self, code: u32, out: &mut Vec<KeyAction>) {
        let n = self.pressed.entry(code).or_insert(0);
        *n += 1;
        if *n == 1 {
            out.push(KeyAction::Key { code, down: true });
        }
    }

    fn unhold(&mut self, code: u32, out: &mut Vec<KeyAction>) {
        if let Some(n) = self.pressed.get_mut(&code) {
            *n -= 1;
            if *n == 0 {
                self.pressed.remove(&code);
                out.push(KeyAction::Key { code, down: false });
            }
        }
    }

    /// Lets go of `device`'s modifier keys whose flag `keeping` lacks (but `except`).
    fn let_go(&mut self, device: Device, keeping: u64, except: Option<u16>, out: &mut Vec<KeyAction>) {
        let mut gone: Vec<u16> = self
            .down
            .iter()
            .filter(|(usage, d)| {
                d.device == device
                    && Some(**usage) != except
                    && modifier_flag(**usage).is_some_and(|flag| keeping & flag == 0)
            })
            .map(|(usage, _)| *usage)
            .collect();
        gone.sort_unstable();
        for usage in gone {
            self.up(usage, out);
        }
    }

    fn up(&mut self, usage: u16, out: &mut Vec<KeyAction>) {
        let Some(down) = self.down.remove(&usage) else { return };
        self.unhold(down.code, out);
        for code in down.synthetic.into_iter().rev() {
            self.unhold(code, out);
        }
    }

    /// A device's key (kind 8's `.key`): the events to send, in order. Empty for a usage with no
    /// key, and for the up of a key that is not down.
    pub fn key(&mut self, usage: u16, down: bool, flags: u64, device: Device) -> Vec<KeyAction> {
        let mut out = Vec::new();
        let Some(code) = self.code_for(usage) else { return out };
        self.let_go(device, flags, Some(usage), &mut out);
        if !down {
            self.up(usage, &mut out);
            return out;
        }
        if let Some(d) = self.down.get_mut(&usage) {
            d.device = device; // pressed again (another device, or a lost up): it stays down
            return out;
        }
        let synthetic: Vec<u32> = if modifier_flag(usage).is_some() {
            Vec::new()
        } else {
            self.codes_for_flags(flags).into_iter().filter(|c| !self.pressed.contains_key(c)).collect()
        };
        for &c in &synthetic {
            self.hold(c, &mut out);
        }
        self.hold(code, &mut out);
        self.down.insert(usage, Down { device, code, synthetic });
        out
    }

    /// Text from a device (kind 8's `.text`): its modifier keys go up, then each character.
    pub fn text(&mut self, text: &str, device: Device) -> Vec<KeyAction> {
        let mut out = Vec::new();
        self.let_go(device, 0, None, &mut out);
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    tap(code::ENTER, &mut out);
                }
                '\n' => tap(code::ENTER, &mut out),
                '\t' => tap(code::TAB, &mut out),
                '\u{8}' => tap(code::BACKSPACE, &mut out),
                ' '..='~' => tap_sym(u32::from(c), &mut out),
                c if c.is_control() => {}
                c => match self.text_entry {
                    TextEntry::UnicodeEntry => unicode_entry(c, &mut out),
                    TextEntry::Keysyms => tap_sym(keysym_of(c), &mut out),
                },
            }
        }
        out
    }

    /// A device left: the ups of every key it holds, other keys before modifier keys.
    pub fn release(&mut self, device: Device) -> Vec<KeyAction> {
        let mut out = Vec::new();
        let mut usages: Vec<u16> = self.down.iter().filter(|(_, d)| d.device == device).map(|(u, _)| *u).collect();
        usages.sort_unstable_by_key(|u| (modifier_flag(*u).is_some(), *u));
        for usage in usages {
            self.up(usage, &mut out);
        }
        out
    }
}

fn tap(code: u32, out: &mut Vec<KeyAction>) {
    out.push(KeyAction::Key { code, down: true });
    out.push(KeyAction::Key { code, down: false });
}

fn tap_sym(sym: u32, out: &mut Vec<KeyAction>) {
    out.push(KeyAction::Keysym { sym, down: true });
    out.push(KeyAction::Keysym { sym, down: false });
}

/// Ctrl+Shift+U, the character's code in lower-case hex, Space.
fn unicode_entry(c: char, out: &mut Vec<KeyAction>) {
    out.push(KeyAction::Key { code: code::LEFT_CTRL, down: true });
    out.push(KeyAction::Key { code: code::LEFT_SHIFT, down: true });
    tap(code::U, out);
    out.push(KeyAction::Key { code: code::LEFT_SHIFT, down: false });
    out.push(KeyAction::Key { code: code::LEFT_CTRL, down: false });
    for digit in format!("{:x}", u32::from(c)).chars() {
        tap_sym(u32::from(digit), out);
    }
    tap_sym(u32::from(' '), out);
}

#[cfg(test)]
mod tests {
    use super::*;
    use KeyAction::{Key, Keysym};

    const S: u16 = 0x16;
    const KEY_S: u32 = 31;
    const LEFT_CMD: u16 = 0xE3;
    const LEFT_SHIFT: u16 = 0xE1;

    fn k(code: u32, down: bool) -> KeyAction {
        Key { code, down }
    }

    #[test]
    fn hid_table_matches_linux() {
        assert_eq!(evdev_code(0x04), Some(30)); // A
        assert_eq!(evdev_code(0x1D), Some(44)); // Z
        assert_eq!(evdev_code(0x1E), Some(2)); // 1
        assert_eq!(evdev_code(0x27), Some(11)); // 0
        assert_eq!(evdev_code(0x28), Some(28)); // Return
        assert_eq!(evdev_code(0x38), Some(53)); // /
        assert_eq!(evdev_code(0x39), Some(58)); // Caps Lock
        assert_eq!(evdev_code(0x45), Some(88)); // F12
        assert_eq!(evdev_code(0x4C), Some(111)); // Delete
        assert_eq!(evdev_code(0x52), Some(103)); // Up
        assert_eq!(evdev_code(0x58), Some(96)); // keypad Enter
        assert_eq!(evdev_code(0x62), Some(82)); // keypad 0
        assert_eq!(evdev_code(0x67), Some(117)); // keypad =
        assert_eq!(evdev_code(0x73), Some(194)); // F24
        assert_eq!(evdev_code(0xE7), Some(126)); // Right GUI
        assert_eq!(evdev_code(0x00), None);
        assert_eq!(evdev_code(0xFF), None);
    }

    #[test]
    fn a_shortcut_presses_its_modifiers_around_the_key() {
        let mut kb = Keyboard::new(CommandKey::Control);
        let down = kb.key(S, true, modifiers::COMMAND, 1);
        assert_eq!(down, [k(code::LEFT_CTRL, true), k(KEY_S, true)]);
        let up = kb.key(S, false, modifiers::COMMAND, 1);
        assert_eq!(up, [k(KEY_S, false), k(code::LEFT_CTRL, false)]);
        assert!(!kb.any_down());

        let mut kb = Keyboard::new(CommandKey::Super);
        assert_eq!(
            kb.key(S, true, modifiers::COMMAND | modifiers::SHIFT, 1)[..2],
            [k(code::LEFT_META, true), k(code::LEFT_SHIFT, true)]
        );
    }

    #[test]
    fn a_held_modifier_key_is_not_pressed_again() {
        let mut kb = Keyboard::new(CommandKey::Control);
        assert_eq!(kb.key(LEFT_CMD, true, modifiers::COMMAND, 1), [k(code::LEFT_CTRL, true)]);
        assert_eq!(kb.key(S, true, modifiers::COMMAND, 1), [k(KEY_S, true)]);
        assert_eq!(kb.key(S, false, modifiers::COMMAND, 1), [k(KEY_S, false)]);
        assert_eq!(kb.key(LEFT_CMD, false, 0, 1), [k(code::LEFT_CTRL, false)]);
    }

    #[test]
    fn a_key_without_the_modifier_lets_go_of_its_modifier_key() {
        let mut kb = Keyboard::new(CommandKey::Control);
        kb.key(LEFT_SHIFT, true, modifiers::SHIFT, 1);
        // The device's next key says shift is not held: its lost up is made good first.
        assert_eq!(kb.key(S, true, 0, 1), [k(code::LEFT_SHIFT, false), k(KEY_S, true)]);
        // Another device's key never lets go of this one's modifier.
        kb.key(LEFT_SHIFT, true, modifiers::SHIFT, 1);
        assert_eq!(kb.key(0x04, true, 0, 2), [k(30, true)]);
    }

    #[test]
    fn leaving_releases_keys_then_modifiers() {
        let mut kb = Keyboard::new(CommandKey::Control);
        kb.key(LEFT_SHIFT, true, modifiers::SHIFT, 1);
        kb.key(S, true, modifiers::SHIFT | modifiers::ALTERNATE, 1);
        kb.key(0x04, true, 0, 2);
        assert_eq!(kb.holders(), [1, 2]);
        assert_eq!(kb.release(1), [k(KEY_S, false), k(code::LEFT_ALT, false), k(code::LEFT_SHIFT, false)]);
        assert_eq!(kb.holders(), [2]);
        assert!(kb.release(1).is_empty());
    }

    #[test]
    fn an_up_without_a_down_and_unknown_usages_send_nothing() {
        let mut kb = Keyboard::new(CommandKey::Control);
        assert!(kb.key(S, false, 0, 1).is_empty());
        assert!(kb.key(0xFF, true, 0, 1).is_empty());
        kb.key(S, true, 0, 1);
        assert!(kb.key(S, true, 0, 2).is_empty(), "already down");
    }

    #[test]
    fn text_types_keys_keysyms_and_unicode_entry() {
        let mut kb = Keyboard::new(CommandKey::Control);
        kb.key(LEFT_CMD, true, modifiers::COMMAND, 1);
        let out = kb.text("A\r\n\té", 1);
        let mut want = vec![k(code::LEFT_CTRL, false)]; // the device's ⌘ goes up first
        want.extend([Keysym { sym: 0x41, down: true }, Keysym { sym: 0x41, down: false }]);
        want.extend([k(code::ENTER, true), k(code::ENTER, false), k(code::TAB, true), k(code::TAB, false)]);
        want.extend([k(code::LEFT_CTRL, true), k(code::LEFT_SHIFT, true), k(code::U, true), k(code::U, false)]);
        want.extend([k(code::LEFT_SHIFT, false), k(code::LEFT_CTRL, false)]);
        for c in ['e', '9', ' '] {
            want.extend([Keysym { sym: u32::from(c), down: true }, Keysym { sym: u32::from(c), down: false }]);
        }
        assert_eq!(out, want);
        assert_eq!(kb.text("\u{8}", 1), [k(code::BACKSPACE, true), k(code::BACKSPACE, false)]);
        kb.set_text_entry(TextEntry::Keysyms);
        let sym = |c: char| [Keysym { sym: keysym_of(c), down: true }, Keysym { sym: keysym_of(c), down: false }];
        assert_eq!(kb.text("é日", 1), [sym('é'), sym('日')].concat(), "each character as itself");
        assert_eq!(kb.text("\u{7}", 1), []);
    }

    #[test]
    fn keysyms_and_characters_round_trip() {
        assert_eq!(keysym_of('A'), 0x41);
        assert_eq!(keysym_of('é'), 0xE9);
        assert_eq!(keysym_of('€'), 0x0100_20AC);
        assert_eq!(keysym_of('😀'), 0x0101_F600);
        for c in ['A', ' ', '~', 'é', 'ÿ', '€', '日', '😀'] {
            assert_eq!(char_of_keysym(keysym_of(c)), Some(c));
        }
        assert_eq!(char_of_keysym(0xFF0D), None, "a function keysym (Return) is no character");
    }
}
