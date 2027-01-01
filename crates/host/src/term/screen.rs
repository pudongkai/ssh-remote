//! Screen state of one session, and the byte stream that rebuilds it in a
//! client's terminal.

use std::num::NonZeroU16;

use sshr_proto::term::{MAX_SNAPSHOT_LEN, SCROLLBACK_LINES, SNAPSHOT_RESET};
use vt100::{Callbacks, Parser, Screen};

use super::boundary::Boundary;

const RESET_ATTRS: &str = "\x1b[m";
/// Switch grids without clearing or moving the cursor.
const SHOW_MAIN: &[u8] = b"\x1b[?47l";
const SHOW_ALTERNATE: &[u8] = b"\x1b[?47h";
/// Saves the cursor, then switches to an empty alternate screen.
const ENTER_ALTERNATE: &str = "\x1b[?1049h";

/// An unfinished sequence longer than this is handed to the parser anyway.
const MAX_PENDING: usize = 1024 * 1024;

/// Smallest and largest accepted terminal dimension. A wide character needs
/// two columns.
const MIN_SIZE: u16 = 2;
const MAX_SIZE: u16 = 1000;

/// Largest accepted number of cells. Keeps a snapshot below the longest
/// message even if every cell of both screens has its own colours.
const MAX_CELLS: u32 = 150_000;

/// Limits a client's terminal size to what the screen can handle.
pub fn clamp_size(cols: u16, rows: u16) -> (u16, u16) {
    let cols = cols.clamp(MIN_SIZE, MAX_SIZE);
    let rows = u32::from(rows.clamp(MIN_SIZE, MAX_SIZE)).min(MAX_CELLS / u32::from(cols));
    (cols, u16::try_from(rows).unwrap_or(MAX_SIZE))
}

/// Terminal state that `vt100` reports but does not keep.
#[derive(Debug, Default)]
struct Extras {
    title: Option<String>,
    focus_events: bool,
    /// Kitty keyboard protocol flags, innermost last.
    keyboard_flags: Vec<u16>,
    modify_other_keys: Option<u16>,
}

impl Extras {
    /// Sequences that turn the kept modes on again.
    fn formatted(&self) -> String {
        let mut out = String::new();
        if self.focus_events {
            out.push_str("\x1b[?1004h");
        }
        if let Some(level) = self.modify_other_keys {
            out.push_str(&format!("\x1b[>4;{level}m"));
        }
        for flags in &self.keyboard_flags {
            out.push_str(&format!("\x1b[>{flags}u"));
        }
        out
    }

    fn keyboard(&mut self, action: u8, first: u16) {
        /// Terminals keep a limited stack; so does this copy.
        const MAX_DEPTH: usize = 16;
        match action {
            b'>' if self.keyboard_flags.len() < MAX_DEPTH => self.keyboard_flags.push(first),
            b'<' => {
                let kept = self.keyboard_flags.len().saturating_sub(first.max(1).into());
                self.keyboard_flags.truncate(kept);
            }
            _ => {}
        }
    }
}

impl Callbacks for Extras {
    fn set_window_title(&mut self, _: &mut Screen, title: &[u8]) {
        self.title = Some(String::from_utf8_lossy(title).into_owned());
    }

    fn unhandled_csi(&mut self, _: &mut Screen, i1: Option<u8>, _i2: Option<u8>, params: &[&[u16]], c: char) {
        let param = |n: usize| params.get(n).and_then(|p| p.first()).copied().unwrap_or(0);
        match (i1, c) {
            (Some(b'?'), 'h' | 'l') if params.contains(&&[1004][..]) => self.focus_events = c == 'h',
            (Some(b'>'), 'm') if param(0) == 4 => self.modify_other_keys = Some(param(1)).filter(|&level| level > 0),
            (Some(action), 'u') => self.keyboard(action, param(0)),
            _ => {}
        }
    }
}

/// Parsed state of a session's terminal output.
pub struct TermScreen {
    parser: Parser<Extras>,
    boundary: Boundary,
    /// Start of a sequence whose end has not arrived. Kept out of the parser
    /// so that the screen can be read, and switched between grids, at any time.
    pending: Vec<u8>,
}

impl TermScreen {
    /// `cols` and `rows` must come from `clamp_size`.
    pub fn new(cols: u16, rows: u16) -> TermScreen {
        let parser = Parser::new_with_callbacks(dimension(rows), dimension(cols), SCROLLBACK_LINES, Extras::default());
        TermScreen { parser, boundary: Boundary::new(), pending: Vec::new() }
    }

    pub fn process(&mut self, bytes: &[u8]) {
        let complete = self.boundary.advance(bytes);
        self.pending.extend_from_slice(&bytes[..complete]);
        if complete > 0 {
            self.flush();
        }
        self.pending.extend_from_slice(&bytes[complete..]);
        if self.pending.len() > MAX_PENDING {
            self.flush();
        }
    }

    /// Hands the collected bytes to the parser. A full reset (`ESC c`) is
    /// not reported to `Extras`, so its modes are cleared here.
    fn flush(&mut self) {
        const FULL_RESET: &[u8] = b"\x1bc";
        let bytes = std::mem::take(&mut self.pending);
        let mut rest = &bytes[..];
        while let Some(at) = rest.windows(FULL_RESET.len()).position(|w| w == FULL_RESET) {
            let (before, after) = rest.split_at(at + FULL_RESET.len());
            self.parser.process(before);
            let extras = self.parser.callbacks_mut();
            *extras = Extras { title: extras.title.take(), ..Extras::default() };
            rest = after;
        }
        self.parser.process(rest);
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.parser.set_size(dimension(rows), dimension(cols));
    }

    /// Window title set by the program, if any.
    pub fn title(&self) -> Option<&str> {
        self.parser.callbacks().title.as_deref()
    }

    /// Control sequences that rebuild history, screen, cursor and modes in
    /// any terminal of the same size. Output that arrives afterwards
    /// continues seamlessly, even in the middle of a sequence.
    pub fn snapshot(&mut self) -> Vec<u8> {
        let alternate = self.parser.screen().alternate_screen();
        if alternate {
            self.parser.process(SHOW_MAIN);
        }
        let history = history_lines(self.parser.screen_mut());
        let mut current = self.parser.screen().contents_formatted();
        if alternate {
            self.parser.process(SHOW_ALTERNATE);
            current.push_str(ENTER_ALTERNATE);
            current.push_str(&self.parser.screen().contents_formatted());
        }
        current.push_str(&self.parser.screen().input_mode_formatted());
        current.push_str(&self.parser.callbacks().formatted());
        let mut out = String::from(SNAPSHOT_RESET);
        let rows = usize::from(self.parser.screen().size().0.get());
        let used = out.len() + 2 * rows + current.len() + self.pending.len();
        push_history(&history, rows, MAX_SNAPSHOT_LEN.saturating_sub(used), &mut out);
        out.push_str(&current);
        let mut out = out.into_bytes();
        out.extend_from_slice(&self.pending);
        out
    }

    #[cfg(test)]
    pub fn screen(&self) -> &Screen {
        self.parser.screen()
    }
}

fn dimension(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n).unwrap_or(NonZeroU16::MIN)
}

/// One line of history. `joined` lines continue the previous one, which the
/// terminal wrapped.
struct HistoryLine {
    text: String,
    joined: bool,
}

/// Appends the newest `lines` that fit into `limit` bytes, leaving them
/// scrolled out above an empty screen of `rows` lines.
fn push_history(lines: &[HistoryLine], rows: usize, limit: usize, out: &mut String) {
    if lines.is_empty() {
        return;
    }
    let mut size = 0;
    let kept = lines.iter().rev().take_while(|line| {
        size += line.text.len() + RESET_ATTRS.len() + 2;
        size <= limit
    });
    let first = lines.len() - kept.count();
    for (i, line) in lines[first..].iter().enumerate() {
        if i > 0 && !line.joined {
            out.push_str("\r\n");
        }
        out.push_str(&line.text);
        out.push_str(RESET_ATTRS);
    }
    out.push_str(&"\r\n".repeat(rows));
}

/// Reads the scrollback a screenful at a time, oldest line first.
fn history_lines(screen: &mut Screen) -> Vec<HistoryLine> {
    let height = usize::from(screen.size().0.get());
    screen.set_scrollback(usize::MAX);
    let mut offset = screen.scrollback();
    let mut lines = Vec::with_capacity(offset);
    let mut wrapped = false;
    while offset > 0 {
        screen.set_scrollback(offset);
        let count = height.min(offset);
        for (row, text) in (0u16..).zip(screen.rows_formatted(0, u16::MAX).take(count)) {
            // Text only flows into the next line if that line starts with a character.
            let joined = wrapped && screen.cell(row, 0).is_some_and(|cell| cell.has_contents());
            lines.push(HistoryLine { text, joined });
            wrapped = screen.row_wrapped(row);
        }
        offset -= count;
    }
    screen.set_scrollback(0);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLS: u16 = 80;
    const ROWS: u16 = 24;

    fn screen_with(bytes: &[u8]) -> TermScreen {
        let mut screen = TermScreen::new(COLS, ROWS);
        screen.process(bytes);
        screen
    }

    /// Every cell of the visible screen and the state around it.
    fn describe(screen: &Screen) -> Vec<String> {
        let (rows, cols) = screen.size();
        let mut out: Vec<String> = (0..rows.get())
            .map(|r| {
                (0..cols.get())
                    .map(|c| {
                        let cell = screen.cell(r, c).unwrap();
                        let text = if cell.has_contents() { cell.contents() } else { " " };
                        let flags = (cell.bold(), cell.dim(), cell.italic(), cell.underline(), cell.inverse());
                        format!("{text}{:?}{:?}{flags:?}|", cell.fgcolor(), cell.bgcolor())
                    })
                    .collect()
            })
            .collect();
        out.push(format!(
            "cursor {:?} hidden {} alt {} appcur {} keypad {} paste {} mouse {:?} {:?} fg {:?} bg {:?}",
            screen.cursor_position(),
            screen.hide_cursor(),
            screen.alternate_screen(),
            screen.application_cursor(),
            screen.application_keypad(),
            screen.bracketed_paste(),
            screen.mouse_protocol_mode(),
            screen.mouse_protocol_encoding(),
            screen.fgcolor(),
            screen.bgcolor(),
        ));
        out
    }

    fn history_text(screen: &mut TermScreen) -> Vec<String> {
        let parser = screen.parser.screen_mut();
        parser.set_scrollback(usize::MAX);
        let mut offset = parser.scrollback();
        let mut out = Vec::new();
        while offset > 0 {
            parser.set_scrollback(offset);
            out.push(parser.rows(0, COLS).next().unwrap());
            offset -= 1;
        }
        parser.set_scrollback(0);
        out
    }

    #[track_caller]
    fn assert_restores(original: &mut TermScreen) {
        let mut copy = TermScreen::new(COLS, ROWS);
        copy.process(b"left over from before \x1b[31m\x1b[?1049h");
        copy.process(&original.snapshot());
        assert_eq!(describe(copy.screen()), describe(original.screen()));
        assert_eq!(history_text(&mut copy), history_text(original));
        assert_eq!(copy.parser.callbacks().formatted(), original.parser.callbacks().formatted());
        assert_eq!(copy.pending, original.pending);
    }

    #[test]
    fn recorded_output_is_restored() {
        let samples: [(&str, &[u8]); 4] = [
            ("startup", include_bytes!("testdata/startup.bin")),
            ("reply", include_bytes!("testdata/reply.bin")),
            ("permission", include_bytes!("testdata/permission.bin")),
            ("long_output", include_bytes!("testdata/long_output.bin")),
        ];
        for (name, sample) in samples {
            // Cutting the stream anywhere must not matter.
            for part in 1..=8 {
                eprintln!("{name}, {part}/8");
                assert_restores(&mut screen_with(&sample[..sample.len() * part / 8]));
            }
        }
    }

    #[test]
    fn styles_wide_characters_and_history_are_restored() {
        let mut bytes = Vec::new();
        for i in 0..100 {
            bytes.extend(format!("\x1b[1;38;5;{i}m第 {i} 行 👍\x1b[0;44m  \x1b[K\x1b[0m\r\n").bytes());
        }
        // A line longer than the screen is wide, and one with a gap.
        bytes.extend("长".repeat(100).bytes());
        bytes.extend(b"\r\nleft\x1b[20Cright\r\n");
        bytes.extend(b"\x1b[41mred\x1b[5;10H\x1b[3m");
        assert_restores(&mut screen_with(&bytes));
        bytes.extend("\r\n".repeat(50).bytes());
        assert_restores(&mut screen_with(&bytes));
    }

    #[test]
    fn modes_are_restored() {
        let modes = b"\x1b[?1h\x1b=\x1b[?2004h\x1b[?1002h\x1b[?1006h\x1b[?25l\x1b[?1004h\x1b[>4;2m\x1b[>1u";
        let mut screen = screen_with(modes);
        assert!(screen.parser.callbacks().formatted().contains("\x1b[>1u"));
        assert_restores(&mut screen);
        screen.process(b"\x1b[<u\x1b[?1004l\x1b[>4;0m");
        assert_eq!(screen.parser.callbacks().formatted(), "");
        assert_restores(&mut screen);
        screen.process(modes);
        screen.process(b"\x1b");
        screen.process(b"c\x1b[?1004h");
        assert_eq!(screen.parser.callbacks().formatted(), "\x1b[?1004h");
        assert_restores(&mut screen);
    }

    #[test]
    fn alternate_screen_keeps_the_main_one_behind_it() {
        let mut screen = screen_with(b"$ vim\r\nbefore\x1b[?1049h\x1b[2J\x1b[3;4Hin vim");
        assert_restores(&mut screen);
        let mut copy = screen_with(&screen.snapshot());
        for s in [&mut screen, &mut copy] {
            s.process(b"\x1b[?1049l");
        }
        assert_eq!(copy.screen().contents(), "$ vim\nbefore");
        assert_eq!(describe(copy.screen()), describe(screen.screen()));
    }

    #[test]
    fn output_continues_after_a_snapshot_at_any_byte() {
        let bytes = "a\x1b[1;32m好\x1b]0;标题\x07b\x1b[0m\x1b[2;5H👍end".as_bytes();
        let expected = describe(screen_with(bytes).screen());
        for cut in 0..=bytes.len() {
            let mut copy = screen_with(&screen_with(&bytes[..cut]).snapshot());
            copy.process(&bytes[cut..]);
            assert_eq!(describe(copy.screen()), expected, "cut at {cut}");
        }
    }

    #[test]
    fn history_is_limited_in_lines_and_bytes() {
        let lines = |n: usize, text: &str| (0..n).map(|i| format!("{i} {text}\r\n")).collect::<String>();
        let mut screen = screen_with(lines(6000, "x").as_bytes());
        let snapshot = String::from_utf8(screen.snapshot()).unwrap();
        assert!(!snapshot.contains("\n1 x") && snapshot.contains("5999 x"));
        assert_eq!(history_text(&mut screen).len(), SCROLLBACK_LINES);

        let colored = "\x1b[38;2;1;2;3mx\x1b[38;2;3;2;1my".repeat(35);
        let mut screen = screen_with(lines(6000, &colored).as_bytes());
        let snapshot = screen.snapshot();
        assert!(snapshot.len() <= MAX_SNAPSHOT_LEN, "{}", snapshot.len());
        assert!(String::from_utf8_lossy(&snapshot).contains("5999 "));
    }

    #[test]
    fn largest_screens_fit_into_a_message() {
        for (cols, rows) in [(1000, 1000), (300, 1000), (2, 1000)] {
            let (cols, rows) = clamp_size(cols, rows);
            let mut screen = TermScreen::new(cols, rows);
            let fill: String = (0..u32::from(cols) * u32::from(rows))
                .map(|i| format!("\x1b[38;2;200;200;{};48;2;200;200;{}mx", 100 + i % 100, 200 - i % 100))
                .collect();
            screen.process(fill.as_bytes());
            screen.process(format!("\x1b[?1049h{fill}").as_bytes());
            let len = screen.snapshot().len();
            assert!(len + MAX_PENDING < sshr_proto::MAX_FRAME_LEN, "{cols}x{rows}: {len}");
        }
    }

    #[test]
    fn wide_history_survives_a_narrower_screen() {
        let line = "0123456789".repeat(7);
        let mut screen = screen_with(format!("{line}\r\n{}", "\r\n".repeat(30)).as_bytes());
        screen.resize(40, ROWS);
        let mut copy = TermScreen::new(40, ROWS);
        copy.process(&screen.snapshot());
        copy.parser.screen_mut().set_scrollback(usize::MAX);
        assert!(copy.screen().contents().starts_with(&line));
    }
}
