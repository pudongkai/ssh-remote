//! Finds where a terminal byte stream can be cut without splitting an escape
//! sequence or a UTF-8 character.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    /// After `ESC`, or `ESC` plus intermediate bytes.
    Escape,
    Csi,
    /// OSC, DCS, APC, PM or SOS body. Only an OSC also ends at `BEL`.
    Text { osc: bool },
    /// Continuation bytes still missing from a UTF-8 character.
    Utf8 { missing: u8 },
}

/// Follows the stream just closely enough to know whether it is between
/// sequences.
#[derive(Debug)]
pub struct Boundary(State);

impl Boundary {
    pub fn new() -> Boundary {
        Boundary(State::Ground)
    }

    /// Consumes `bytes` and returns how many of them end at the last point
    /// between sequences; 0 when there is none.
    pub fn advance(&mut self, bytes: &[u8]) -> usize {
        let mut complete = 0;
        for (i, &b) in bytes.iter().enumerate() {
            self.0 = next(self.0, b);
            if self.0 == State::Ground {
                complete = i + 1;
            }
        }
        complete
    }
}

fn next(state: State, b: u8) -> State {
    const ESC: u8 = 0x1b;
    const CANCEL: [u8; 2] = [0x18, 0x1a];
    if b == ESC {
        return State::Escape;
    }
    match state {
        State::Ground => ground(b),
        State::Utf8 { missing } if (0x80..0xc0).contains(&b) => match missing {
            1 => State::Ground,
            n => State::Utf8 { missing: n - 1 },
        },
        // An invalid character: `b` starts something new.
        State::Utf8 { .. } => ground(b),
        _ if CANCEL.contains(&b) => State::Ground,
        State::Escape => match b {
            b'[' => State::Csi,
            b']' => State::Text { osc: true },
            b'P' | b'_' | b'^' | b'X' => State::Text { osc: false },
            0x30..=0x7e => State::Ground,
            _ => State::Escape,
        },
        State::Csi if (0x40..=0x7e).contains(&b) => State::Ground,
        State::Text { osc: true } if b == 0x07 => State::Ground,
        State::Csi | State::Text { .. } => state,
    }
}

fn ground(b: u8) -> State {
    match b {
        0xc2..=0xdf => State::Utf8 { missing: 1 },
        0xe0..=0xef => State::Utf8 { missing: 2 },
        0xf0..=0xf4 => State::Utf8 { missing: 3 },
        _ => State::Ground,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn complete(bytes: &[u8]) -> usize {
        Boundary::new().advance(bytes)
    }

    #[test]
    fn stops_before_an_unfinished_sequence() {
        let cases: [(&[u8], usize); 12] = [
            (b"plain", 5),
            (b"ab\x1b", 2),
            (b"ab\x1b[38;5;1", 2),
            (b"ab\x1b[38;5;1m", 11),
            (b"ab\x1b(", 2),
            (b"ab\x1b(B", 5),
            (b"\x1b]0;title", 0),
            (b"\x1b]0;title\x07x", 11),
            (b"\x1b]0;title\x1b\\", 11),
            (b"\x1bPq\x07", 0),
            (b"a\x1b[12\x18b", 7),
            ("好".as_bytes(), 3),
        ];
        for (bytes, expected) in cases {
            assert_eq!(complete(bytes), expected, "{:?}", String::from_utf8_lossy(bytes));
        }
    }

    #[test]
    fn state_carries_over_between_calls() {
        let mut boundary = Boundary::new();
        let text = "好".as_bytes();
        assert_eq!(boundary.advance(&text[..2]), 0);
        assert_eq!(boundary.advance(&text[2..]), 1);
        assert_eq!(boundary.advance(b"\x1b["), 0);
        assert_eq!(boundary.advance(b"1mx"), 3);
    }
}
