//! Keyboard, wheel and pasted text as the bytes a terminal program expects.

use egui::{Key, Modifiers};
use vt100::MouseProtocolEncoding;

/// Bytes for a pressed key. `None` for keys that only type text, which
/// arrives separately, and for combinations with Cmd. Which symbol Shift
/// makes depends on the keyboard, so for Alt+Shift+symbol the text is needed.
pub fn encode(key: Key, modifiers: Modifiers, application_cursor: bool) -> Option<Vec<u8>> {
    if modifiers.mac_cmd || (modifiers.command && !modifiers.ctrl) {
        return None;
    }
    if let Some(bytes) = encode_named(key, modifiers, application_cursor) {
        return Some(bytes);
    }
    let symbol = single_char(key)?;
    let byte = match (modifiers.ctrl, modifiers.alt) {
        (true, _) => control_byte(symbol)?,
        (false, true) if modifiers.shift && !symbol.is_ascii_alphabetic() => return None,
        (false, true) if modifiers.shift => symbol.to_ascii_uppercase() as u8,
        (false, true) => symbol.to_ascii_lowercase() as u8,
        (false, false) => return None,
    };
    Some(if modifiers.alt { vec![0x1b, byte] } else { vec![byte] })
}

/// Keys that are not characters.
fn encode_named(key: Key, modifiers: Modifiers, application_cursor: bool) -> Option<Vec<u8>> {
    let alt = if modifiers.alt { "\x1b" } else { "" };
    let text = match key {
        // Meta+Enter is a line break in Claude Code, and in shells inserts one.
        Key::Enter if modifiers.shift || modifiers.alt => "\x1b\r".into(),
        Key::Enter => "\r".into(),
        Key::Tab if modifiers.shift => "\x1b[Z".into(),
        Key::Tab => "\t".into(),
        Key::Escape => format!("{alt}\x1b"),
        Key::Backspace if modifiers.ctrl => format!("{alt}\x08"),
        Key::Backspace => format!("{alt}\x7f"),
        Key::ArrowUp => letter_key('A', modifiers, application_cursor),
        Key::ArrowDown => letter_key('B', modifiers, application_cursor),
        Key::ArrowRight => letter_key('C', modifiers, application_cursor),
        Key::ArrowLeft => letter_key('D', modifiers, application_cursor),
        Key::End => letter_key('F', modifiers, application_cursor),
        Key::Home => letter_key('H', modifiers, application_cursor),
        Key::F1 => letter_key('P', modifiers, true),
        Key::F2 => letter_key('Q', modifiers, true),
        Key::F3 => letter_key('R', modifiers, true),
        Key::F4 => letter_key('S', modifiers, true),
        _ => numbered_key(tilde_number(key)?, modifiers),
    };
    Some(text.into_bytes())
}

/// Number of the keys sent as `ESC [ <n> ~`.
fn tilde_number(key: Key) -> Option<u8> {
    Some(match key {
        Key::Insert => 2,
        Key::Delete => 3,
        Key::PageUp => 5,
        Key::PageDown => 6,
        Key::F5 => 15,
        Key::F6 => 17,
        Key::F7 => 18,
        Key::F8 => 19,
        Key::F9 => 20,
        Key::F10 => 21,
        Key::F11 => 23,
        Key::F12 => 24,
        _ => return None,
    })
}

/// xterm's modifier parameter; 1 means none.
fn modifier_parameter(m: Modifiers) -> u8 {
    1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.ctrl)
}

/// `ss3` selects the `ESC O` form that keys without modifiers have in
/// application mode.
fn letter_key(letter: char, modifiers: Modifiers, ss3: bool) -> String {
    match modifier_parameter(modifiers) {
        1 if ss3 => format!("\x1bO{letter}"),
        1 => format!("\x1b[{letter}"),
        n => format!("\x1b[1;{n}{letter}"),
    }
}

fn numbered_key(number: u8, modifiers: Modifiers) -> String {
    match modifier_parameter(modifiers) {
        1 => format!("\x1b[{number}~"),
        n => format!("\x1b[{number};{n}~"),
    }
}

/// The ASCII character printed on a key.
fn single_char(key: Key) -> Option<char> {
    if key == Key::Space {
        return Some(' ');
    }
    let mut chars = key.symbol_or_name().chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii() => Some(c),
        // Some symbols are shown with a look-alike outside ASCII.
        _ => match key {
            Key::Minus => Some('-'),
            _ => None,
        },
    }
}

/// What Ctrl makes of a character.
fn control_byte(symbol: char) -> Option<u8> {
    match symbol.to_ascii_uppercase() {
        c @ ('A'..='Z' | '[' | '\\' | ']') => Some(c as u8 & 0x1f),
        ' ' | '@' | '2' => Some(0),
        '6' | '^' => Some(0x1e),
        '-' | '_' | '/' | '?' => Some(0x1f),
        _ => None,
    }
}

/// One line of scrolling as an arrow key, for programs that fill the screen
/// but do not use the mouse.
pub fn wheel_as_arrow(up: bool, application_cursor: bool) -> Vec<u8> {
    letter_key(if up { 'A' } else { 'B' }, Modifiers::NONE, application_cursor).into_bytes()
}

/// One wheel step at a cell (counted from 0), for programs that use the mouse.
pub fn wheel_report(up: bool, col: u16, row: u16, encoding: MouseProtocolEncoding) -> Vec<u8> {
    let button = if up { 64 } else { 65 };
    let (x, y) = (u32::from(col) + 1, u32::from(row) + 1);
    if encoding == MouseProtocolEncoding::Sgr {
        return format!("\x1b[<{button};{x};{y}M").into_bytes();
    }
    // The older encodings send each number as one character, offset by 32.
    let mut out = b"\x1b[M".to_vec();
    for value in [button, x, y] {
        let value = value + 32;
        match encoding {
            MouseProtocolEncoding::Utf8 => out.extend(char::from_u32(value).unwrap_or(' ').to_string().bytes()),
            _ => out.push(u8::try_from(value).unwrap_or(u8::MAX)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Modifiers = Modifiers::NONE;
    const SHIFT: Modifiers = Modifiers::SHIFT;
    const ALT: Modifiers = Modifiers::ALT;
    const CTRL: Modifiers = Modifiers::CTRL;

    #[track_caller]
    fn check(key: Key, modifiers: Modifiers, expected: &str) {
        let bytes = encode(key, modifiers, false).map(|b| String::from_utf8(b).unwrap());
        assert_eq!(bytes.as_deref(), Some(expected), "{key:?} {modifiers:?}");
    }

    #[test]
    fn arrows_follow_the_cursor_mode() {
        let arrow = |modifiers, mode| encode(Key::ArrowUp, modifiers, mode).unwrap();
        assert_eq!(arrow(NONE, false), b"\x1b[A");
        assert_eq!(arrow(NONE, true), b"\x1bOA");
        assert_eq!(arrow(SHIFT, true), b"\x1b[1;2A");
        assert_eq!(arrow(ALT, false), b"\x1b[1;3A");
        check(Key::ArrowLeft, CTRL, "\x1b[1;5D");
        assert_eq!(encode(Key::Home, NONE, true).unwrap(), b"\x1bOH");
        check(Key::End, NONE, "\x1b[F");
    }

    #[test]
    fn named_keys() {
        check(Key::Enter, NONE, "\r");
        check(Key::Enter, SHIFT, "\x1b\r");
        check(Key::Tab, NONE, "\t");
        check(Key::Tab, SHIFT, "\x1b[Z");
        check(Key::Escape, NONE, "\x1b");
        check(Key::Backspace, NONE, "\x7f");
        check(Key::Backspace, ALT, "\x1b\x7f");
        check(Key::Delete, NONE, "\x1b[3~");
        check(Key::PageUp, SHIFT, "\x1b[5;2~");
        check(Key::F1, NONE, "\x1bOP");
        check(Key::F12, NONE, "\x1b[24~");
    }

    #[test]
    fn control_combinations() {
        check(Key::C, CTRL, "\x03");
        check(Key::Z, CTRL | SHIFT, "\x1a");
        check(Key::OpenBracket, CTRL, "\x1b");
        check(Key::Space, CTRL, "\0");
        check(Key::Minus, CTRL, "\x1f");
        check(Key::X, CTRL | ALT, "\x1b\x18");
        assert_eq!(encode(Key::Num9, CTRL, false), None);
        // On Windows the platform's command key is Ctrl.
        check(Key::C, Modifiers { ctrl: true, command: true, ..NONE }, "\x03");
    }

    #[test]
    fn option_works_as_meta() {
        check(Key::B, ALT, "\x1bb");
        check(Key::B, ALT | SHIFT, "\x1bB");
        check(Key::Period, ALT, "\x1b.");
        assert_eq!(encode(Key::Period, ALT | SHIFT, false), None);
    }

    #[test]
    fn text_and_command_keys_are_left_alone() {
        assert_eq!(encode(Key::A, NONE, false), None);
        assert_eq!(encode(Key::A, SHIFT, false), None);
        assert_eq!(encode(Key::Space, NONE, false), None);
        assert_eq!(encode(Key::ArrowLeft, Modifiers::MAC_CMD | Modifiers::COMMAND, false), None);
    }

    #[test]
    fn wheel() {
        assert_eq!(wheel_report(true, 4, 9, MouseProtocolEncoding::Sgr), b"\x1b[<64;5;10M");
        assert_eq!(wheel_report(false, 0, 0, MouseProtocolEncoding::Default), b"\x1b[Ma!!");
        assert_eq!(wheel_as_arrow(false, false), b"\x1b[B");
    }
}
