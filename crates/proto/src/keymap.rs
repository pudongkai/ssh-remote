//! macOS virtual keycodes (the wire encoding of `Message::Key`) and PC set-1
//! scancodes as Windows reports them. Extended keys carry the `0xE0` prefix in
//! the high byte (`0xE05B` is the left Windows key), the same form winit's
//! `to_scancode` returns on Windows.
//!
//! Both codes describe physical key positions, so the mapping does not depend
//! on keyboard layout. Keys that only exist on one side follow Apple's
//! position conventions: PrintScreen/ScrollLock sit where F13/F14 are on an
//! Apple extended keyboard, Insert where Help is, NumLock where Clear is.
//!
//! `PAIRS` is one-to-one and used in both directions. `WIN_ALIASES` lists PC
//! keys that map onto a mac key already paired with another PC key; they are
//! only used for Windows → mac, so mac → Windows always yields the `PAIRS`
//! entry. Not mapped: `kVK_Function` (0x3F, handled inside the Mac keyboard)
//! and Pause (its scancode sequence cannot be replayed as a single code).

/// `(mac keycode, Windows scancode)`.
const PAIRS: &[(u16, u16)] = &[
    // Letters.
    (0x00, 0x1E), // A
    (0x01, 0x1F), // S
    (0x02, 0x20), // D
    (0x03, 0x21), // F
    (0x04, 0x23), // H
    (0x05, 0x22), // G
    (0x06, 0x2C), // Z
    (0x07, 0x2D), // X
    (0x08, 0x2E), // C
    (0x09, 0x2F), // V
    (0x0B, 0x30), // B
    (0x0C, 0x10), // Q
    (0x0D, 0x11), // W
    (0x0E, 0x12), // E
    (0x0F, 0x13), // R
    (0x10, 0x15), // Y
    (0x11, 0x14), // T
    (0x1F, 0x18), // O
    (0x20, 0x16), // U
    (0x22, 0x17), // I
    (0x23, 0x19), // P
    (0x25, 0x26), // L
    (0x26, 0x24), // J
    (0x28, 0x25), // K
    (0x2D, 0x31), // N
    (0x2E, 0x32), // M
    // Digits.
    (0x12, 0x02), // 1
    (0x13, 0x03), // 2
    (0x14, 0x04), // 3
    (0x15, 0x05), // 4
    (0x17, 0x06), // 5
    (0x16, 0x07), // 6
    (0x1A, 0x08), // 7
    (0x1C, 0x09), // 8
    (0x19, 0x0A), // 9
    (0x1D, 0x0B), // 0
    // Symbols.
    (0x1B, 0x0C), // -
    (0x18, 0x0D), // =
    (0x21, 0x1A), // [
    (0x1E, 0x1B), // ]
    (0x2A, 0x2B), // backslash
    (0x29, 0x27), // ;
    (0x27, 0x28), // '
    (0x32, 0x29), // `
    (0x2B, 0x33), // ,
    (0x2F, 0x34), // .
    (0x2C, 0x35), // /
    (0x0A, 0x56), // ISO section key, next to left Shift
    // Whitespace and control.
    (0x24, 0x1C),   // Return
    (0x30, 0x0F),   // Tab
    (0x31, 0x39),   // Space
    (0x33, 0x0E),   // Delete (Backspace)
    (0x35, 0x01),   // Escape
    (0x39, 0x3A),   // Caps Lock
    (0x6E, 0xE05D), // Contextual menu ↔ Menu (Apps)
    // Modifiers: Command ↔ Windows key, Option ↔ Alt.
    (0x37, 0xE05B), // Command ↔ left Win
    (0x36, 0xE05C), // right Command ↔ right Win
    (0x38, 0x2A),   // Shift
    (0x3C, 0x36),   // right Shift
    (0x3B, 0x1D),   // Control
    (0x3E, 0xE01D), // right Control
    (0x3A, 0x38),   // Option ↔ left Alt
    (0x3D, 0xE038), // right Option ↔ right Alt (AltGr)
    // Function keys. F13–F15 sit on PrintScreen/ScrollLock/Pause on Apple
    // extended keyboards; F13/F14 go to those PC keys, see `WIN_ALIASES`.
    (0x7A, 0x3B),   // F1
    (0x78, 0x3C),   // F2
    (0x63, 0x3D),   // F3
    (0x76, 0x3E),   // F4
    (0x60, 0x3F),   // F5
    (0x61, 0x40),   // F6
    (0x62, 0x41),   // F7
    (0x64, 0x42),   // F8
    (0x65, 0x43),   // F9
    (0x6D, 0x44),   // F10
    (0x67, 0x57),   // F11
    (0x6F, 0x58),   // F12
    (0x69, 0xE037), // F13 ↔ PrintScreen
    (0x6B, 0x46),   // F14 ↔ Scroll Lock
    (0x71, 0x66),   // F15
    (0x6A, 0x67),   // F16
    (0x40, 0x68),   // F17
    (0x4F, 0x69),   // F18
    (0x50, 0x6A),   // F19
    (0x5A, 0x6B),   // F20
    // Navigation and editing.
    (0x7B, 0xE04B), // Left
    (0x7C, 0xE04D), // Right
    (0x7D, 0xE050), // Down
    (0x7E, 0xE048), // Up
    (0x73, 0xE047), // Home
    (0x77, 0xE04F), // End
    (0x74, 0xE049), // Page Up
    (0x79, 0xE051), // Page Down
    (0x75, 0xE053), // Forward Delete ↔ Delete
    (0x72, 0xE052), // Help ↔ Insert
    // Keypad.
    (0x52, 0x52),   // 0
    (0x53, 0x4F),   // 1
    (0x54, 0x50),   // 2
    (0x55, 0x51),   // 3
    (0x56, 0x4B),   // 4
    (0x57, 0x4C),   // 5
    (0x58, 0x4D),   // 6
    (0x59, 0x47),   // 7
    (0x5B, 0x48),   // 8
    (0x5C, 0x49),   // 9
    (0x41, 0x53),   // .
    (0x43, 0x37),   // *
    (0x45, 0x4E),   // +
    (0x4E, 0x4A),   // -
    (0x4B, 0xE035), // /
    (0x4C, 0xE01C), // Enter
    (0x51, 0x59),   // =
    (0x47, 0xE045), // Clear ↔ Num Lock
    // Media.
    (0x48, 0xE030), // Volume Up
    (0x49, 0xE02E), // Volume Down
    (0x4A, 0xE020), // Mute
    // Japanese (JIS) keys. 英数/かな sit left/right of Space like 無変換/変換.
    (0x66, 0x7B), // 英数 ↔ 無変換
    (0x68, 0x79), // かな ↔ 変換
    (0x5D, 0x7D), // ¥
    (0x5E, 0x73), // _ (Ro)
    (0x5F, 0x7E), // keypad ,
];

/// `(Windows scancode, mac keycode)` for PC keys whose mac key is already
/// paired in `PAIRS`; Windows → mac only.
const WIN_ALIASES: &[(u16, u16)] = &[
    (0x64, 0x69), // F13
    (0x65, 0x6B), // F14
    (0x70, 0x68), // カタカナ/ひらがな → かな
];

/// Windows scancode for a mac keycode, `None` for keys without a PC counterpart.
pub fn mac_to_win_scancode(keycode: u16) -> Option<u16> {
    PAIRS.iter().find(|&&(mac, _)| mac == keycode).map(|&(_, win)| win)
}

/// Mac keycode for a Windows scancode (extended keys as `0xE0xx`), `None`
/// for keys without a mac counterpart.
pub fn win_scancode_to_mac(scancode: u32) -> Option<u16> {
    let scancode = u16::try_from(scancode).ok()?;
    PAIRS
        .iter()
        .find(|&&(_, win)| win == scancode)
        .map(|&(mac, _)| mac)
        .or_else(|| WIN_ALIASES.iter().find(|&&(win, _)| win == scancode).map(|&(_, mac)| mac))
}

/// Whether a scancode needs `KEYEVENTF_EXTENDEDKEY` (the `0xE0` prefix).
pub fn is_extended(scancode: u16) -> bool {
    scancode & 0xFF00 == 0xE000
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn pairs_are_one_to_one() {
        let macs: HashSet<u16> = PAIRS.iter().map(|p| p.0).collect();
        let wins: HashSet<u16> = PAIRS.iter().map(|p| p.1).collect();
        assert_eq!(macs.len(), PAIRS.len(), "duplicate mac keycode");
        assert_eq!(wins.len(), PAIRS.len(), "duplicate Windows scancode");
        assert!(PAIRS.len() >= 115, "table has {} entries", PAIRS.len());
    }

    #[test]
    fn round_trip_every_pair() {
        for &(mac, win) in PAIRS {
            assert_eq!(mac_to_win_scancode(mac), Some(win), "mac {mac:#04x}");
            assert_eq!(win_scancode_to_mac(u32::from(win)), Some(mac), "win {win:#06x}");
            let back = mac_to_win_scancode(mac).and_then(|w| win_scancode_to_mac(u32::from(w)));
            assert_eq!(back, Some(mac), "mac {mac:#04x} -> win -> mac");
        }
    }

    /// Aliases map to an already paired mac key; going back to Windows gives
    /// that key's primary PC scancode, not the alias.
    #[test]
    fn aliases_are_windows_to_mac_only() {
        for &(win, mac) in WIN_ALIASES {
            assert!(PAIRS.iter().all(|p| p.1 != win), "alias {win:#06x} also in PAIRS");
            assert_eq!(win_scancode_to_mac(u32::from(win)), Some(mac));
            let primary = mac_to_win_scancode(mac).expect("alias target is paired");
            assert_ne!(primary, win);
            assert_eq!(win_scancode_to_mac(u32::from(primary)), Some(mac));
        }
        assert_eq!(mac_to_win_scancode(0x69), Some(0xE037), "mac F13 sends PrintScreen");
        assert_eq!(mac_to_win_scancode(0x6B), Some(0x46), "mac F14 sends Scroll Lock");
    }

    #[test]
    fn modifiers() {
        assert_eq!(mac_to_win_scancode(0x37), Some(0xE05B));
        assert_eq!(mac_to_win_scancode(0x36), Some(0xE05C));
        assert_eq!(mac_to_win_scancode(0x3B), Some(0x1D));
        assert_eq!(mac_to_win_scancode(0x3E), Some(0xE01D));
        assert_eq!(mac_to_win_scancode(0x3A), Some(0x38));
        assert_eq!(mac_to_win_scancode(0x3D), Some(0xE038));
        assert_eq!(mac_to_win_scancode(0x38), Some(0x2A));
        assert_eq!(mac_to_win_scancode(0x3C), Some(0x36));
    }

    #[test]
    fn unmapped_keys() {
        assert_eq!(mac_to_win_scancode(0x3F), None, "kVK_Function");
        assert_eq!(win_scancode_to_mac(0x45), None, "Pause");
        assert_eq!(win_scancode_to_mac(0x1_E05B), None, "out of range");
    }

    #[test]
    fn extended_flag() {
        assert!(is_extended(0xE05B));
        assert!(is_extended(0xE01C));
        assert!(!is_extended(0x1C));
        assert!(!is_extended(0x56));
        for &(_, win) in PAIRS {
            assert_eq!(is_extended(win), win > 0xFF);
        }
    }
}
