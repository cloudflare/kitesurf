// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Terminal cell buffer and ANSI row output with style changes between cells.
#![cfg(any(test, feature = "native-host"))]

use std::ops::{Index, IndexMut, Sub};

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl Rect {
    pub const fn new(x: u16, y: u16, width: u16, height: u16) -> Self {
        let max_width = u16::MAX - x;
        let max_height = u16::MAX - y;
        let width = if width > max_width { max_width } else { width };
        let height = if height > max_height {
            max_height
        } else {
            height
        };
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn area(self) -> u32 {
        (self.width as u32) * (self.height as u32)
    }

    pub const fn left(self) -> u16 {
        self.x
    }

    pub const fn right(self) -> u16 {
        self.x.saturating_add(self.width)
    }

    pub const fn top(self) -> u16 {
        self.y
    }

    pub const fn bottom(self) -> u16 {
        self.y.saturating_add(self.height)
    }

    pub fn intersection(self, other: Self) -> Self {
        let x1 = self.x.max(other.x);
        let y1 = self.y.max(other.y);
        let x2 = self.right().min(other.right());
        let y2 = self.bottom().min(other.bottom());
        Self {
            x: x1,
            y: y1,
            width: x2.saturating_sub(x1),
            height: y2.saturating_sub(y1),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Color {
    Reset,
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    Gray,
    DarkGray,
    LightRed,
    LightGreen,
    LightYellow,
    LightBlue,
    LightMagenta,
    LightCyan,
    White,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct Modifier(u16);

impl Modifier {
    pub const BOLD: Self = Self(1 << 0);
    pub const DIM: Self = Self(1 << 1);
    pub const ITALIC: Self = Self(1 << 2);
    pub const UNDERLINED: Self = Self(1 << 3);
    pub const REVERSED: Self = Self(1 << 6);
    pub const CROSSED_OUT: Self = Self(1 << 8);

    pub const fn empty() -> Self {
        Self(0)
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
}

impl std::ops::BitOr for Modifier {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl Sub for Modifier {
    type Output = Self;

    fn sub(self, rhs: Self) -> Self {
        Self(self.0 & !rhs.0)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct Style {
    pub fg: Option<Color>,
    pub bg: Option<Color>,
    pub add_modifier: Modifier,
}

impl Style {
    pub const fn new() -> Self {
        Self {
            fg: None,
            bg: None,
            add_modifier: Modifier::empty(),
        }
    }

    pub const fn fg(mut self, color: Color) -> Self {
        self.fg = Some(color);
        self
    }

    pub const fn bg(mut self, color: Color) -> Self {
        self.bg = Some(color);
        self
    }

    pub const fn add_modifier(mut self, modifier: Modifier) -> Self {
        self.add_modifier = Modifier(self.add_modifier.0 | modifier.0);
        self
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct Cell {
    symbol: String,
    fg: Color,
    bg: Color,
    modifier: Modifier,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            symbol: " ".to_string(),
            fg: Color::Reset,
            bg: Color::Reset,
            modifier: Modifier::empty(),
        }
    }
}

impl Cell {
    pub fn symbol(&self) -> &str {
        &self.symbol
    }

    pub fn set_symbol(&mut self, symbol: &str) -> &mut Self {
        self.symbol.clear();
        self.symbol.push_str(symbol);
        self
    }

    pub fn set_style(&mut self, style: Style) -> &mut Self {
        if let Some(c) = style.fg {
            self.fg = c;
        }
        if let Some(c) = style.bg {
            self.bg = c;
        }
        self.modifier = self.modifier | style.add_modifier;
        self
    }

    pub fn style(&self) -> Style {
        Style {
            fg: Some(self.fg),
            bg: Some(self.bg),
            add_modifier: self.modifier,
        }
    }

    pub fn reset(&mut self) {
        self.symbol.clear();
        self.symbol.push(' ');
        self.fg = Color::Reset;
        self.bg = Color::Reset;
        self.modifier = Modifier::empty();
    }
}

pub struct Buffer {
    pub area: Rect,
    content: Vec<Cell>,
}

impl Buffer {
    pub fn empty(area: Rect) -> Self {
        Self {
            area,
            content: vec![Cell::default(); area.area() as usize],
        }
    }

    fn index_of(&self, x: u16, y: u16) -> usize {
        let Some(row) = y.checked_sub(self.area.y) else {
            panic!("cell ({x}, {y}) outside buffer");
        };
        let Some(col) = x.checked_sub(self.area.x) else {
            panic!("cell ({x}, {y}) outside buffer");
        };
        (row as usize) * (self.area.width as usize) + (col as usize)
    }

    pub fn set_style(&mut self, area: Rect, style: Style) {
        let area = self.area.intersection(area);
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                self[(x, y)].set_style(style);
            }
        }
    }

    pub fn set_string(&mut self, mut x: u16, y: u16, string: &str, style: Style) {
        let mut remaining = self.area.right().saturating_sub(x);
        let graphemes = UnicodeSegmentation::graphemes(string, true)
            .filter(|symbol| !symbol.contains(|c: char| c.is_control()))
            .map(|symbol| (symbol, UnicodeWidthStr::width(symbol) as u16))
            .filter(|(_, width)| *width > 0);
        for (symbol, width) in graphemes {
            let Some(rest) = remaining.checked_sub(width) else {
                break;
            };
            remaining = rest;
            self[(x, y)].set_symbol(symbol).set_style(style);
            let next = x + width;
            x += 1;
            while x < next {
                self[(x, y)].reset();
                x += 1;
            }
        }
    }
}

impl Index<(u16, u16)> for Buffer {
    type Output = Cell;

    fn index(&self, (x, y): (u16, u16)) -> &Cell {
        let i = self.index_of(x, y);
        &self.content[i]
    }
}

impl IndexMut<(u16, u16)> for Buffer {
    fn index_mut(&mut self, (x, y): (u16, u16)) -> &mut Cell {
        let i = self.index_of(x, y);
        &mut self.content[i]
    }
}

pub fn row_to_ansi(buf: &Buffer, y: u16) -> String {
    let mut out = String::with_capacity(buf.area.width as usize * 2 + 64);
    let mut cur: Option<Style> = None;
    let mut owned = 0u16;
    for x in buf.area.left()..buf.area.right() {
        if owned > 0 {
            owned -= 1;
            continue;
        }
        let cell = &buf[(x, y)];
        if cell.symbol().is_empty() {
            continue;
        }
        owned = UnicodeWidthStr::width(cell.symbol()).saturating_sub(1) as u16;
        let style = cell.style();
        if cur != Some(style) {
            emit_delta(&mut out, cur.as_ref(), &style);
            cur = Some(style);
        }
        out.push_str(cell.symbol());
    }
    out.push_str("\x1b[0m");
    out
}

fn emit_delta(out: &mut String, from: Option<&Style>, to: &Style) {
    let (old_mods, old_fg, old_bg) = match from {
        Some(s) => (s.add_modifier, s.fg, s.bg),
        None => (Modifier::empty(), None, None),
    };
    let gone = old_mods - to.add_modifier;
    if !gone.is_empty() {
        if gone.intersects(Modifier::BOLD | Modifier::DIM) {
            // SGR 22 clears both bold and dim; reapply whichever target modifier remains.
            out.push_str("\x1b[22m");
        }
        for (m, code) in [
            (Modifier::ITALIC, "23"),
            (Modifier::UNDERLINED, "24"),
            (Modifier::REVERSED, "27"),
            (Modifier::CROSSED_OUT, "29"),
        ] {
            if gone.contains(m) {
                out.push_str(&format!("\x1b[{code}m"));
            }
        }
    }
    let added = if gone.intersects(Modifier::BOLD | Modifier::DIM) {
        to.add_modifier
    } else {
        to.add_modifier - old_mods
    };
    for (m, code) in [
        (Modifier::BOLD, "1"),
        (Modifier::DIM, "2"),
        (Modifier::ITALIC, "3"),
        (Modifier::UNDERLINED, "4"),
        (Modifier::REVERSED, "7"),
        (Modifier::CROSSED_OUT, "9"),
    ] {
        if added.contains(m) {
            out.push_str(&format!("\x1b[{code}m"));
        }
    }
    if from.is_none() || old_fg != to.fg {
        out.push_str(&sgr_colour(to.fg.unwrap_or(Color::Reset), false));
    }
    if from.is_none() || old_bg != to.bg {
        out.push_str(&sgr_colour(to.bg.unwrap_or(Color::Reset), true));
    }
}

fn sgr_colour(c: Color, bg: bool) -> String {
    let base = if bg { 40 } else { 30 };
    let bright = if bg { 100 } else { 90 };
    let n = match c {
        Color::Reset => return format!("\x1b[{}m", if bg { 49 } else { 39 }),
        Color::Black => base,
        Color::Red => base + 1,
        Color::Green => base + 2,
        Color::Yellow => base + 3,
        Color::Blue => base + 4,
        Color::Magenta => base + 5,
        Color::Cyan => base + 6,
        Color::Gray => base + 7,
        Color::DarkGray => bright,
        Color::LightRed => bright + 1,
        Color::LightGreen => bright + 2,
        Color::LightYellow => bright + 3,
        Color::LightBlue => bright + 4,
        Color::LightMagenta => bright + 5,
        Color::LightCyan => bright + 6,
        Color::White => bright + 7,
        Color::Indexed(i) => return format!("\x1b[{};5;{i}m", base + 8),
        Color::Rgb(r, g, b) => return format!("\x1b[{};2;{r};{g};{b}m", base + 8),
    };
    format!("\x1b[{n}m")
}
