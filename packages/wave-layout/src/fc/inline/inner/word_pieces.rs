// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cuts the shaped runs of a word that is too long for its line into one piece per character.

use smallvec::SmallVec;
use wave_text::shape::ShapedGlyph;

use super::Part;

/// The bytes of one piece. Only the last piece of a word has spaces, from `trim` to `end`.
#[derive(Clone, Copy)]
pub(super) struct Piece {
    pub start: usize,
    pub word_end: usize,
    pub trim: usize,
    pub end: usize,
}

/// The runs of one word and how far their glyphs were handed out. A right-to-left run stores its
/// first character last, so it is read from its end.
pub(super) struct WordPieces {
    parts: Vec<Part>,
    cursors: SmallVec<[usize; 8]>,
    first: usize,
}

impl WordPieces {
    pub fn new(parts: Vec<Part>) -> Self {
        let cursor = |part: &Part| {
            let start = part.run.glyph_start as usize;
            let len = if part.run.is_rtl {
                part.run.glyph_len as usize
            } else {
                0
            };
            start.saturating_add(len)
        };
        let cursors = parts.iter().map(cursor).collect();
        Self {
            parts,
            cursors,
            first: 0,
        }
    }

    /// Append the parts of `piece` to `out` and return the advance of its spaces. Pieces are
    /// asked for in text order.
    pub fn push(&mut self, piece: Piece, glyphs: &[ShapedGlyph], out: &mut Vec<Part>) -> f32 {
        while self
            .parts
            .get(self.first)
            .is_some_and(|part| part.run.source_end as usize <= piece.start)
        {
            self.first += 1;
        }
        let mut spaces = 0.0;
        for index in self.first..self.parts.len() {
            let part = self.parts[index];
            let source_start = part.run.source_start as usize;
            if source_start >= piece.end {
                break;
            }
            let (from, to) = self.take(index, piece, glyphs);
            let taken = glyphs.get(from..to).unwrap_or(&[]);
            if !taken.is_empty() {
                let cut = cut_part(part, from, taken, piece);
                spaces += cut.trailing_width;
                out.push(cut);
            } else if part.run.glyph_len == 0 && source_start >= piece.start {
                let mut empty = part;
                (empty.run.source_start, empty.run.source_end) =
                    (to_u32(piece.start), to_u32(piece.end));
                out.push(empty);
            }
        }
        spaces
    }

    /// The glyphs of run `index` that belong to `piece`, as a range of the glyph buffer.
    fn take(&mut self, index: usize, piece: Piece, glyphs: &[ShapedGlyph]) -> (usize, usize) {
        let run = self.parts[index].run;
        let start = run.glyph_start as usize;
        let end = start
            .saturating_add(run.glyph_len as usize)
            .min(glyphs.len());
        let cursor = self.cursors[index].clamp(start.min(end), end);
        let inside =
            |glyph: &&ShapedGlyph| (piece.start..piece.end).contains(&(glyph.cluster as usize));
        let (from, to) = if run.is_rtl {
            let count = glyphs[start.min(end)..cursor]
                .iter()
                .rev()
                .take_while(inside)
                .count();
            (cursor - count, cursor)
        } else {
            let count = glyphs[cursor..end].iter().take_while(inside).count();
            (cursor, cursor + count)
        };
        self.cursors[index] = if run.is_rtl { from } else { to };
        (from, to)
    }
}

fn cut_part(mut part: Part, from: usize, glyphs: &[ShapedGlyph], piece: Piece) -> Part {
    let vertical = part.run.is_vertical;
    let advance = |glyph: &ShapedGlyph| {
        if vertical {
            glyph.y_advance
        } else {
            glyph.x_advance
        }
    };
    let is_space = |glyph: &ShapedGlyph| glyph.cluster as usize >= piece.trim;
    let spaces = glyphs.iter().filter(|glyph| is_space(glyph));
    let space_count = spaces.clone().count();
    part.trailing_start = glyphs.iter().position(is_space).map_or(u16::MAX, to_u16);
    part.trailing_len = to_u16(space_count);
    part.trailing_width = spaces.map(advance).sum();
    part.run.glyph_start = to_u32(from);
    part.run.glyph_len = to_u32(glyphs.len());
    part.run.advance = glyphs.iter().map(advance).sum();
    let only_spaces = space_count == glyphs.len();
    part.run.source_start = to_u32(if only_spaces { piece.trim } else { piece.start });
    part.run.source_end = to_u32(if space_count > 0 {
        piece.end
    } else {
        piece.word_end
    });
    part
}

fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn to_u16(value: usize) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}
