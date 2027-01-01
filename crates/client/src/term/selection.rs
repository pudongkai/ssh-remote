//! Text selected with the mouse, which stays on its text while output
//! scrolls the screen.

use vt100::Screen;

/// A gap between two characters. Lines count from the top of the live
/// screen; history has negative numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Point {
    pub line: i64,
    pub col: u16,
}

#[derive(Debug)]
pub struct Selection {
    anchor: Point,
    head: Point,
    text: String,
}

impl Selection {
    pub fn start(at: Point) -> Selection {
        Selection { anchor: at, head: at, text: String::new() }
    }

    pub fn extend(&mut self, screen: &mut Screen, head: Point) {
        self.head = head;
        self.text = text_between(screen, self.range());
    }

    /// Start and end in reading order.
    pub fn range(&self) -> (Point, Point) {
        (self.anchor.min(self.head), self.anchor.max(self.head))
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Moves along when the text was scrolled up by at most `limit` lines.
    /// Returns false when it is gone.
    pub fn follow(&mut self, screen: &mut Screen, limit: u16) -> bool {
        if self.text.trim().is_empty() {
            return true;
        }
        let (start, end) = self.range();
        let up = |p: Point, lines| Point { line: p.line - lines, ..p };
        let moved = (0..=i64::from(limit)).find(|&n| text_between(screen, (up(start, n), up(end, n))) == self.text);
        if let Some(lines) = moved {
            self.anchor = up(self.anchor, lines);
            self.head = up(self.head, lines);
        }
        moved.is_some()
    }
}

/// Lines the terminal wrapped are joined again.
fn text_between(screen: &mut Screen, (start, end): (Point, Point)) -> String {
    let offset = screen.scrollback();
    let cols = screen.size().1.get();
    let mut out = String::new();
    for line in start.line..=end.line {
        let Some((row, wrapped)) = show_line(screen, line) else { continue };
        let from = if line == start.line { start.col } else { 0 };
        let to = if line == end.line { end.col } else { cols };
        out.push_str(&screen.contents_between(row, from, row, to));
        if line < end.line && !wrapped {
            out.push('\n');
        }
    }
    screen.set_scrollback(offset);
    out
}

/// Scrolls so that `line` is visible; returns its row and whether it wraps.
fn show_line(screen: &mut Screen, line: i64) -> Option<(u16, bool)> {
    let back = usize::try_from(-line).unwrap_or(0);
    screen.set_scrollback(back);
    if screen.scrollback() != back {
        return None;
    }
    let row = u16::try_from(line.max(0)).ok().filter(|&row| row < screen.size().0.get())?;
    Some((row, screen.row_wrapped(row)))
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU16;

    use super::*;

    fn parser(rows: u16, cols: u16) -> vt100::Parser {
        vt100::Parser::new(NonZeroU16::new(rows).unwrap(), NonZeroU16::new(cols).unwrap(), 100)
    }

    fn point(line: i64, col: u16) -> Point {
        Point { line, col }
    }

    #[test]
    fn selects_across_history_in_either_direction() {
        let mut p = parser(3, 10);
        p.process("one\r\ntwo\r\nthree\r\n四五\r\nsix".as_bytes());
        let mut selection = Selection::start(point(1, 2));
        selection.extend(p.screen_mut(), point(-1, 1));
        assert_eq!(selection.text(), "wo\nthree\n四");
        assert_eq!(p.screen().scrollback(), 0);
    }

    #[test]
    fn wrapped_lines_are_joined() {
        let mut p = parser(3, 5);
        p.process(b"abcdefg\r\nx");
        let mut selection = Selection::start(point(0, 0));
        selection.extend(p.screen_mut(), point(2, 1));
        assert_eq!(selection.text(), "abcdefg\nx");
    }

    #[test]
    fn follows_scrolling_text_and_notices_when_it_is_gone() {
        let mut p = parser(3, 10);
        p.process(b"one\r\ntwo\r\nthree");
        let mut selection = Selection::start(point(1, 0));
        selection.extend(p.screen_mut(), point(1, 3));
        p.process(b"\r\nfour\r\nfive");
        assert!(selection.follow(p.screen_mut(), 3));
        assert_eq!(selection.range(), (point(-1, 0), point(-1, 3)));
        p.process(b"\x1bc\x1b[3J");
        assert!(!selection.follow(p.screen_mut(), 3));
    }
}
