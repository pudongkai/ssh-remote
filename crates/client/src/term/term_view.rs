//! One session's terminal on screen: parses its output, draws it cell by
//! cell, and turns keyboard and mouse into input for the program.

use std::num::NonZeroU16;

use egui::text::{LayoutJob, TextWrapping};
use egui::{pos2, vec2, Color32, CursorIcon, Event, EventFilter, FontFamily, FontId, Id, Key, Modifiers, Pos2, Rect, Sense, Stroke, StrokeKind, Ui};
use sshr_proto::term::client::paste;
use sshr_proto::term::SCROLLBACK_LINES;
use vt100::{Callbacks, Cell, Color, MouseProtocolMode, Parser, Screen};

use super::keys;
use super::selection::{Point, Selection};
use crate::fonts::{TERMINAL, TERMINAL_BOLD};

pub const BACKGROUND: Color32 = Color32::from_rgb(0x12, 0x17, 0x1f);
const FOREGROUND: Color32 = Color32::from_rgb(0xdc, 0xe3, 0xec);
const CURSOR: Color32 = Color32::from_rgb(0x3f, 0xd3, 0xe8);
const SELECTED: Color32 = Color32::from_rgba_unmultiplied_const(0x4a, 0x90, 0xd9, 0x70);

const ANSI: [Color32; 16] = [
    Color32::from_rgb(0x2b, 0x33, 0x40),
    Color32::from_rgb(0xe8, 0x5c, 0x5c),
    Color32::from_rgb(0x4e, 0xc0, 0x7a),
    Color32::from_rgb(0xdd, 0xb0, 0x4e),
    Color32::from_rgb(0x5a, 0x9c, 0xf0),
    Color32::from_rgb(0xc4, 0x7f, 0xe0),
    Color32::from_rgb(0x45, 0xbd, 0xcc),
    Color32::from_rgb(0xc8, 0xd0, 0xda),
    Color32::from_rgb(0x6b, 0x78, 0x8a),
    Color32::from_rgb(0xff, 0x82, 0x82),
    Color32::from_rgb(0x74, 0xe0, 0x9b),
    Color32::from_rgb(0xf5, 0xcf, 0x75),
    Color32::from_rgb(0x86, 0xb8, 0xff),
    Color32::from_rgb(0xdd, 0xa5, 0xf5),
    Color32::from_rgb(0x72, 0xdc, 0xe8),
    Color32::from_rgb(0xff, 0xff, 0xff),
];

/// Space between the terminal's edge and its cells.
const MARGIN: f32 = 6.0;

/// Something the terminal asks its window to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewAction {
    Input(Vec<u8>),
    /// The paste shortcut was pressed; `TermView::paste` makes the input.
    Paste,
}

/// Answers to questions programs ask their terminal.
#[derive(Debug, Default)]
struct Replies(Vec<u8>);

impl Callbacks for Replies {
    fn unhandled_csi(&mut self, screen: &mut Screen, i1: Option<u8>, _: Option<u8>, params: &[&[u16]], c: char) {
        let param = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
        match (i1, param, c) {
            // A VT220 with colour.
            (None, 0, 'c') => self.0.extend(b"\x1b[?62;22c"),
            (Some(b'>'), 0, 'c') => self.0.extend(b"\x1b[>1;10;0c"),
            (None, 5, 'n') => self.0.extend(b"\x1b[0n"),
            (None, 6, 'n') => {
                let (row, col) = screen.cursor_position();
                self.0.extend(format!("\x1b[{};{}R", row + 1, col + 1).bytes());
            }
            _ => {}
        }
    }
}

pub struct TermView {
    parser: Parser<Replies>,
    selection: Option<Selection>,
    /// Text being composed with an input method.
    preedit: String,
    /// Scrolling not yet turned into whole lines.
    wheel: f32,
}

/// Size of one cell.
#[derive(Debug, Clone, Copy)]
struct Grid {
    origin: Pos2,
    cell: egui::Vec2,
}

impl Grid {
    fn at(&self, row: u16, col: u16) -> Pos2 {
        self.origin + vec2(f32::from(col) * self.cell.x, f32::from(row) * self.cell.y)
    }

    fn span(&self, row: u16, from: u16, to: u16) -> Rect {
        Rect::from_min_max(self.at(row, from), self.at(row + 1, to))
    }
}

impl TermView {
    pub fn new(cols: u16, rows: u16) -> TermView {
        let parser = Parser::new_with_callbacks(dimension(rows), dimension(cols), SCROLLBACK_LINES, Replies::default());
        TermView { parser, selection: None, preedit: String::new(), wheel: 0.0 }
    }

    /// Replaces everything with the state `data` rebuilds.
    pub fn restore(&mut self, cols: u16, rows: u16, data: &[u8]) {
        *self = TermView::new(cols, rows);
        self.parser.process(data);
        self.parser.callbacks_mut().0.clear();
    }

    /// Handles new output; returns what to answer to the program.
    pub fn process(&mut self, data: &[u8]) -> Vec<u8> {
        self.parser.process(data);
        let rows = self.parser.screen().size().0.get();
        if let Some(selection) = &mut self.selection {
            if !selection.follow(self.parser.screen_mut(), rows) {
                self.selection = None;
            }
        }
        std::mem::take(&mut self.parser.callbacks_mut().0)
    }

    pub fn set_size(&mut self, cols: u16, rows: u16) {
        let size = (dimension(rows), dimension(cols));
        if self.parser.screen().size() != size {
            self.parser.set_size(size.0, size.1);
            self.selection = None;
        }
    }

    pub fn application_cursor(&self) -> bool {
        self.parser.screen().application_cursor()
    }

    /// `text` as this program expects pasted input.
    pub fn paste(&self, text: &str) -> Vec<u8> {
        paste(text, self.parser.screen().bracketed_paste())
    }

    /// Draws the terminal in all of the remaining space and handles its input.
    pub fn show(&mut self, ui: &mut Ui, font_size: f32) -> Vec<ViewAction> {
        let rect = ui.available_rect_before_wrap();
        let response = ui.interact(rect, terminal_id(), Sense::click_and_drag()).on_hover_cursor(CursorIcon::Text);
        ui.advance_cursor_after_rect(rect);
        let grid = Grid { origin: rect.min + vec2(MARGIN, MARGIN), cell: cell_size(ui, font_size) };
        let mut actions = Vec::new();
        if response.clicked() || response.drag_started() {
            response.request_focus();
        }
        self.select(ui, &response, grid);
        if response.hovered() {
            self.scroll(ui, grid, &mut actions);
        }
        let focused = response.has_focus();
        if focused {
            self.type_keys(ui, &mut actions);
        }
        self.paint(ui, rect, grid, font_size, focused);
        if focused {
            self.place_input_method(ui, rect, grid);
        }
        actions
    }

    /// Selects text with the mouse.
    fn select(&mut self, ui: &Ui, response: &egui::Response, grid: Grid) {
        if response.clicked() {
            self.selection = None;
        }
        let screen = self.parser.screen_mut();
        if response.drag_started_by(egui::PointerButton::Primary) {
            let start = ui.input(|i| i.pointer.press_origin()).or(response.interact_pointer_pos());
            self.selection = start.map(|pos| Selection::start(point_at(screen, grid, pos)));
        }
        let (Some(selection), Some(pos)) = (&mut self.selection, response.interact_pointer_pos()) else { return };
        if !response.dragged_by(egui::PointerButton::Primary) {
            return;
        }
        // Dragging past the edge scrolls.
        let offset = screen.scrollback();
        if pos.y < response.rect.top() {
            screen.set_scrollback(offset + 1);
            ui.ctx().request_repaint();
        } else if pos.y > response.rect.bottom() && offset > 0 {
            screen.set_scrollback(offset - 1);
            ui.ctx().request_repaint();
        }
        let point = point_at(screen, grid, pos);
        selection.extend(screen, point);
    }

    /// The wheel moves through the history, or goes to programs that use the
    /// mouse or fill the screen.
    fn scroll(&mut self, ui: &Ui, grid: Grid, actions: &mut Vec<ViewAction>) {
        self.wheel += ui.input(|i| i.smooth_scroll_delta().y) / grid.cell.y;
        let lines = self.wheel.trunc();
        self.wheel -= lines;
        if lines == 0.0 {
            return;
        }
        let (up, count) = (lines > 0.0, lines.abs() as usize);
        let screen = self.parser.screen_mut();
        let step = if screen.mouse_protocol_mode() != MouseProtocolMode::None {
            let pos = ui.input(|i| i.pointer.hover_pos()).unwrap_or(grid.origin);
            let (row, col) = cell_at(screen, grid, pos);
            keys::wheel_report(up, col, row, screen.mouse_protocol_encoding())
        } else if screen.alternate_screen() {
            keys::wheel_as_arrow(up, screen.application_cursor())
        } else {
            let offset = screen.scrollback();
            screen.set_scrollback(if up { offset + count } else { offset.saturating_sub(count) });
            return;
        };
        actions.push(ViewAction::Input(step.repeat(count)));
    }

    fn type_keys(&mut self, ui: &Ui, actions: &mut Vec<ViewAction>) {
        let filter = EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true };
        ui.memory_mut(|m| m.set_focus_lock_filter(terminal_id(), filter));
        let mut input = Vec::new();
        // The text that comes with a key which was already sent as bytes.
        let mut text_sent = false;
        // Alt was held, but only the text tells which character it goes with.
        let mut meta = false;
        for event in ui.input(|i| i.events.clone()) {
            match event {
                Event::Key { key, pressed: true, modifiers, .. } => {
                    match shortcut(key, modifiers) {
                        Some(Shortcut::Copy) => self.copy(ui),
                        Some(Shortcut::Paste) => actions.push(ViewAction::Paste),
                        None => {}
                    }
                    let bytes = shortcut(key, modifiers).is_none().then(|| keys::encode(key, modifiers, self.application_cursor()));
                    text_sent = matches!(bytes, Some(Some(_)));
                    meta = !text_sent && modifiers.alt && !modifiers.ctrl;
                    input.extend(bytes.flatten().unwrap_or_default());
                }
                Event::Text(text) if !std::mem::take(&mut text_sent) => {
                    input.extend(std::mem::take(&mut meta).then_some(0x1b));
                    input.extend(text.into_bytes());
                }
                Event::Ime(egui::ImeEvent::Preedit { text, .. }) => self.preedit = text,
                Event::Ime(egui::ImeEvent::Commit(text)) => {
                    self.preedit.clear();
                    input.extend(text.into_bytes());
                }
                _ => {}
            }
        }
        if !input.is_empty() {
            self.selection = None;
            self.parser.screen_mut().set_scrollback(0);
            actions.push(ViewAction::Input(input));
        }
    }

    fn copy(&self, ui: &Ui) {
        if let Some(selection) = self.selection.as_ref().filter(|s| !s.text().is_empty()) {
            ui.ctx().copy_text(selection.text().to_string());
        }
    }

    /// Lets input methods work here and open next to the cursor.
    fn place_input_method(&self, ui: &Ui, rect: Rect, grid: Grid) {
        let (row, col) = self.parser.screen().cursor_position();
        let cursor_rect = Rect::from_min_size(grid.at(row, col), vec2(1.0, grid.cell.y));
        ui.output_mut(|o| {
            o.ime = Some(egui::output::IMEOutput {
                purpose: egui::IMEPurpose::Normal,
                rect,
                cursor_rect,
                should_interrupt_composition: false,
            });
        });
    }

    fn paint(&self, ui: &Ui, rect: Rect, grid: Grid, font_size: f32, focused: bool) {
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, 0, BACKGROUND);
        let screen = self.parser.screen();
        let (rows, cols) = screen.size();
        let selection = self.selection.as_ref().map(Selection::range);
        for row in 0..rows.get() {
            if grid.at(row, 0).y > rect.bottom() {
                break;
            }
            paint_backgrounds(&painter, screen, grid, row);
            if let Some((from, to)) = selection.and_then(|range| selected_columns(range, screen, row, cols.get())) {
                painter.rect_filled(grid.span(row, from, to), 0, SELECTED);
            }
            paint_text(&painter, screen, grid, row, font_size);
        }
        if screen.scrollback() == 0 {
            self.paint_cursor(&painter, grid, font_size, focused);
        }
    }

    fn paint_cursor(&self, painter: &egui::Painter, grid: Grid, font_size: f32, focused: bool) {
        let screen = self.parser.screen();
        let (row, col) = screen.cursor_position();
        if !self.preedit.is_empty() && focused {
            let galley = painter.layout_no_wrap(self.preedit.clone(), font(font_size, false), FOREGROUND);
            let area = Rect::from_min_size(grid.at(row, col), vec2(galley.size().x, grid.cell.y));
            painter.rect_filled(area, 0, BACKGROUND);
            painter.galley(area.min, galley, FOREGROUND);
            painter.hline(area.x_range(), area.bottom() - 1.0, Stroke::new(1.0, CURSOR));
            return;
        }
        if screen.hide_cursor() {
            return;
        }
        let cell = screen.cell(row, col);
        let width = if cell.is_some_and(Cell::is_wide) { 2 } else { 1 };
        let area = grid.span(row, col, col + width);
        if !focused {
            painter.rect_stroke(area, 0, Stroke::new(1.0, CURSOR), StrokeKind::Inside);
            return;
        }
        painter.rect_filled(area, 0, CURSOR);
        if let Some(cell) = cell.filter(|c| c.has_contents()) {
            let job = job(cell.contents(), font(font_size, cell.bold()), BACKGROUND);
            painter.galley(area.min, painter.layout_job(job), BACKGROUND);
        }
    }

    /// Text of the visible screen.
    #[cfg(test)]
    pub fn text(&self) -> String {
        self.parser.screen().contents()
    }
}

/// Fixed, so the window can move the keyboard focus here.
pub fn terminal_id() -> Id {
    Id::unique("terminal")
}

/// Columns and rows that fit into `area`.
pub fn size_for(ui: &Ui, area: egui::Vec2, font_size: f32) -> (u16, u16) {
    let cell = cell_size(ui, font_size);
    let count = |space: f32, cell: f32| ((space - 2.0 * MARGIN) / cell).floor().clamp(2.0, 1000.0) as u16;
    (count(area.x, cell.x), count(area.y, cell.y))
}

enum Shortcut {
    Copy,
    Paste,
}

/// Cmd+C and Cmd+V on macOS, elsewhere Ctrl+Shift+C and Ctrl+Shift+V, since
/// Ctrl+C belongs to the program.
fn shortcut(key: Key, modifiers: Modifiers) -> Option<Shortcut> {
    let held = if cfg!(target_os = "macos") { modifiers.mac_cmd && !modifiers.ctrl } else { modifiers.ctrl && modifiers.shift };
    match key {
        Key::C if held => Some(Shortcut::Copy),
        Key::V if held => Some(Shortcut::Paste),
        _ => None,
    }
}

fn dimension(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n).unwrap_or(NonZeroU16::MIN)
}

fn font(size: f32, bold: bool) -> FontId {
    FontId::new(size, FontFamily::Name(if bold { TERMINAL_BOLD } else { TERMINAL }.into()))
}

fn cell_size(ui: &Ui, font_size: f32) -> egui::Vec2 {
    let font = font(font_size, false);
    ui.ctx().fonts_mut(|f| vec2(f.glyph_width(&font, 'M'), f.row_height(&font).ceil()))
}

fn cell_at(screen: &Screen, grid: Grid, pos: Pos2) -> (u16, u16) {
    let (rows, cols) = screen.size();
    let offset = pos - grid.origin;
    let index = |distance: f32, cell: f32, count: NonZeroU16| (distance / cell).floor().clamp(0.0, f32::from(count.get() - 1)) as u16;
    (index(offset.y, grid.cell.y, rows), index(offset.x, grid.cell.x, cols))
}

/// The gap between two characters nearest to `pos`, never inside a wide one.
fn point_at(screen: &Screen, grid: Grid, pos: Pos2) -> Point {
    let (row, _) = cell_at(screen, grid, pos);
    let x = (pos.x - grid.origin.x) / grid.cell.x;
    let mut col = x.round().clamp(0.0, f32::from(screen.size().1.get())) as u16;
    if screen.cell(row, col).is_some_and(Cell::is_wide_continuation) {
        col = if x < f32::from(col) { col - 1 } else { col + 1 };
    }
    Point { line: i64::from(row) - screen.scrollback() as i64, col }
}

/// The part of a visible row inside the selection.
fn selected_columns((start, end): (Point, Point), screen: &Screen, row: u16, cols: u16) -> Option<(u16, u16)> {
    let line = i64::from(row) - screen.scrollback() as i64;
    if line < start.line || line > end.line {
        return None;
    }
    let from = if line == start.line { start.col } else { 0 };
    let to = if line == end.line { end.col } else { cols };
    (from < to).then_some((from, to))
}

fn paint_backgrounds(painter: &egui::Painter, screen: &Screen, grid: Grid, row: u16) {
    let cols = screen.size().1.get();
    let background = |col: u16| {
        let cell = screen.cell(row, col)?;
        // The second half of a wide character has no style of its own.
        let styled = if cell.is_wide_continuation() { screen.cell(row, col.checked_sub(1)?)? } else { cell };
        Some(colors(styled).1)
    };
    let mut from = 0;
    while from < cols {
        let color = background(from);
        let to = (from + 1..cols).find(|&col| background(col) != color).unwrap_or(cols);
        if let Some(color) = color.filter(|&c| c != BACKGROUND) {
            painter.rect_filled(grid.span(row, from, to), 0, color);
        }
        from = to;
    }
}

/// Characters of one style, drawn together.
struct Run {
    from: u16,
    text: String,
    style: Style,
}

#[derive(Clone, Copy, PartialEq)]
struct Style {
    color: Color32,
    bold: bool,
    underline: bool,
}

fn paint_text(painter: &egui::Painter, screen: &Screen, grid: Grid, row: u16, font_size: f32) {
    let cols = screen.size().1.get();
    let mut run: Option<Run> = None;
    let flush = |run: &mut Option<Run>| {
        if let Some(Run { from, text, style }) = run.take() {
            paint_run(painter, grid.at(row, from), &text, style, font_size);
        }
    };
    for col in 0..cols {
        let Some(cell) = screen.cell(row, col).filter(|c| !c.is_wide_continuation()) else { continue };
        let style = Style { color: colors(cell).0, bold: cell.bold(), underline: cell.underline() };
        let text = if cell.has_contents() { cell.contents() } else { " " };
        if text == " " && !style.underline {
            flush(&mut run);
        } else if text.is_ascii() {
            match &mut run {
                Some(run) if run.style == style => run.text.push_str(text),
                _ => {
                    flush(&mut run);
                    run = Some(Run { from: col, text: text.into(), style });
                }
            }
        } else {
            flush(&mut run);
            paint_symbol(painter, grid.span(row, col, col + if cell.is_wide() { 2 } else { 1 }), text, style, font_size);
        }
    }
    flush(&mut run);
}

fn paint_run(painter: &egui::Painter, pos: Pos2, text: &str, style: Style, font_size: f32) {
    let galley = painter.layout_job(job(text, font(font_size, style.bold), style.color));
    if style.underline {
        let y = pos.y + galley.size().y - 1.5;
        painter.hline(pos.x..=pos.x + galley.size().x, y, Stroke::new(1.0, style.color));
    }
    painter.galley(pos, galley, style.color);
}

/// A character that may come from a fallback font with other widths: centred
/// in its cells, and made smaller when it is too wide.
fn paint_symbol(painter: &egui::Painter, area: Rect, text: &str, style: Style, font_size: f32) {
    let layout = |size| painter.layout_job(job(text, font(size, style.bold), style.color));
    let mut galley = layout(font_size);
    if galley.size().x > area.width() * 1.1 {
        galley = layout((font_size * area.width() / galley.size().x).floor().max(4.0));
    }
    let pos = pos2(area.center().x - galley.size().x / 2.0, area.center().y - galley.size().y / 2.0);
    if style.underline {
        painter.hline(area.x_range(), area.bottom() - 1.5, Stroke::new(1.0, style.color));
    }
    painter.galley(pos, galley, style.color);
}

fn job(text: &str, font: FontId, color: Color32) -> LayoutJob {
    LayoutJob { wrap: TextWrapping::no_max_width(), ..LayoutJob::simple_singleline(text.to_string(), font, color) }
}

/// Text and background colour of a cell.
fn colors(cell: &Cell) -> (Color32, Color32) {
    let mut foreground = color(cell.fgcolor()).unwrap_or(FOREGROUND);
    let mut background = color(cell.bgcolor()).unwrap_or(BACKGROUND);
    if cell.inverse() {
        std::mem::swap(&mut foreground, &mut background);
    }
    if cell.dim() {
        foreground = foreground.lerp_to_gamma(background, 0.4);
    }
    (foreground, background)
}

/// `None` for the default colour.
fn color(color: Color) -> Option<Color32> {
    /// Channel values of the 6×6×6 colour cube.
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    Some(match color {
        Color::Default => return None,
        Color::Rgb(r, g, b) => Color32::from_rgb(r, g, b),
        Color::Idx(n @ 0..=15) => ANSI[usize::from(n)],
        Color::Idx(n @ 16..=231) => {
            let n = usize::from(n - 16);
            Color32::from_rgb(LEVELS[n / 36], LEVELS[n / 6 % 6], LEVELS[n % 6])
        }
        Color::Idx(n) => Color32::from_gray(8 + 10 * (n - 232)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_are_answered_but_not_those_in_a_snapshot() {
        let mut view = TermView::new(80, 24);
        assert_eq!(view.process(b"ab\x1b[6n\x1b[c"), b"\x1b[1;3R\x1b[?62;22c");
        view.restore(80, 24, b"ab\x1b[6n");
        assert_eq!(view.process(b"c"), b"");
        assert_eq!(view.text(), "abc");
    }

    #[test]
    fn selection_ends_between_characters() {
        let mut view = TermView::new(10, 2);
        view.process("a中b".as_bytes());
        let grid = Grid { origin: pos2(0.0, 0.0), cell: vec2(10.0, 20.0) };
        let col = |x: f32| point_at(view.parser.screen(), grid, pos2(x, 5.0)).col;
        assert_eq!([col(9.0), col(16.0), col(19.0), col(21.0), col(24.0), col(31.0)], [1, 1, 1, 3, 3, 3]);
    }

    #[test]
    fn indexed_colours() {
        assert_eq!(color(Color::Default), None);
        assert_eq!(color(Color::Idx(16)), Some(Color32::from_rgb(0, 0, 0)));
        assert_eq!(color(Color::Idx(214)), Some(Color32::from_rgb(255, 175, 0)));
        assert_eq!(color(Color::Idx(255)), Some(Color32::from_gray(238)));
    }

    #[test]
    fn paste_follows_the_program() {
        let mut view = TermView::new(80, 24);
        assert_eq!(view.paste("a\nb"), b"a\rb");
        view.process(b"\x1b[?2004h");
        assert_eq!(view.paste("a\nb"), b"\x1b[200~a\rb\x1b[201~");
    }
}
