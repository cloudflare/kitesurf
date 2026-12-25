// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Line and column of the frames in a stack trace.

use std::sync::Arc;

use crate::compiler::bytecode::{ChunkArena, SourceText};
use crate::value::ChunkId;

/// Byte offset of the instruction before `pc` in `chunk_id`.
/// Returns 0 when the chunk body is no longer resident.
#[optimize(size)]
pub(crate) fn source_offset_at(chunks: &ChunkArena, chunk_id: ChunkId, pc: u32) -> u32 {
    let Some(chunk) = chunks.get(chunk_id) else {
        return 0;
    };
    let Some(body) = chunk.as_resident() else {
        return 0;
    };
    let Some(span) = body.span_at(pc.saturating_sub(1) as usize) else {
        return 0;
    };
    let text = chunk.text.as_ref().and_then(|(source, _)| {
        let range = span.start as usize..span.end as usize;
        source.get(range)
    });
    span.start + text.map_or(0, property_start) as u32
}

/// V8 reports the property of `a.b`, not the start of the expression. `new a.b` is reported at
/// `new`.
#[optimize(size)]
fn property_start(text: &str) -> usize {
    let is_name = |c: char| c == '$' || c == '_' || c == '#' || c.is_alphanumeric();
    let object = text.trim_end_matches(is_name);
    let after_new = text
        .strip_prefix("new")
        .is_some_and(|rest| !rest.starts_with(|c| is_name(c) || c == '.'));
    if object.trim_end().ends_with('.') && object.len() < text.len() && !after_new {
        object.len()
    } else {
        0
    }
}

const BLOCK_BYTES: usize = 1024;
const MAX_TABLES: usize = 16;

/// Where the lines of recent sources begin. A script can read thousands of stacks, and a bundle
/// can be one line of megabytes, so each source is scanned once and not for every stack.
#[derive(Clone, Default)]
pub(crate) struct SourceTables(Vec<SourceTable>);

#[derive(Clone)]
pub(super) struct SourceTable {
    source: SourceText,
    /// The first byte of each line after the first.
    starts: Vec<u32>,
    /// The UTF-16 units before each block of bytes. ASCII has none, as its units are its bytes.
    units: Vec<u32>,
    pub(super) own_url: Option<Arc<str>>,
}

impl SourceTables {
    pub(crate) fn memory_bytes(
        &self,
        url: &mut impl FnMut(&Arc<str>),
        source: &mut impl FnMut(&SourceText),
    ) -> usize {
        use crate::vm::memory::list;
        let mut bytes = list(&self.0);
        for table in &self.0 {
            source(&table.source);
            if let Some(own_url) = &table.own_url {
                url(own_url);
            }
            bytes += list(&table.starts) + list(&table.units);
        }
        bytes
    }

    #[optimize(size)]
    pub(super) fn of(&mut self, source: &SourceText) -> &SourceTable {
        let known = self
            .0
            .iter()
            .position(|table| Arc::ptr_eq(&table.source, source));
        let index = known.unwrap_or_else(|| {
            if self.0.len() == MAX_TABLES {
                self.0.remove(0);
            }
            self.0.push(SourceTable::new(source));
            self.0.len() - 1
        });
        &self.0[index]
    }

    /// Lets go of the sources that nothing else holds.
    #[optimize(size)]
    pub(crate) fn drop_unused(&mut self) {
        self.0.retain(|table| Arc::strong_count(&table.source) > 1);
    }
}

impl SourceTable {
    #[optimize(size)]
    fn new(source: &SourceText) -> Self {
        let mut units = Vec::new();
        if !source.is_ascii() {
            let mut before = 0;
            for block in source.as_bytes().chunks(BLOCK_BYTES) {
                units.push(before);
                before += utf16_units(block);
            }
        }
        Self {
            source: Arc::clone(source),
            starts: line_starts(source).collect(),
            units,
            own_url: source_url_comment(source).map(Arc::<str>::from),
        }
    }

    /// The line and the column in UTF-16 units of byte `offset`, both from 1.
    #[optimize(size)]
    pub(super) fn locate(&self, offset: u32) -> (usize, usize) {
        let line = self.starts.partition_point(|&start| start <= offset);
        let start = line
            .checked_sub(1)
            .and_then(|index| self.starts.get(index))
            .map_or(0, |&start| start as usize);
        let column = self.units_before(offset as usize) - self.units_before(start);
        (line + 1, column + 1)
    }

    #[optimize(size)]
    fn units_before(&self, offset: usize) -> usize {
        let bytes = self.source.as_bytes();
        let offset = offset.min(bytes.len());
        let block = offset / BLOCK_BYTES;
        match self.units.get(block) {
            Some(&before) => {
                before as usize + utf16_units(&bytes[block * BLOCK_BYTES..offset]) as usize
            }
            None if self.units.is_empty() => offset,
            None => self.source.encode_utf16().count(),
        }
    }
}

/// Counts a character at its first byte, so a block may begin inside one.
#[optimize(size)]
fn utf16_units(bytes: &[u8]) -> u32 {
    let units = |&byte: &u8| u32::from(byte & 0xC0 != 0x80) + u32::from(byte >= 0xF0);
    bytes.iter().map(units).sum()
}

/// The name that a script gives itself with `//# sourceURL=` near its end.
#[optimize(size)]
fn source_url_comment(source: &str) -> Option<&str> {
    let tail = &source[source.ceil_char_boundary(source.len().saturating_sub(1024))..];
    let start = ["//# sourceURL=", "//@ sourceURL="]
        .iter()
        .filter_map(|mark| tail.rfind(mark).map(|at| at + mark.len()))
        .max()?;
    let name = tail[start..].lines().next()?.trim();
    let valid = !name.is_empty() && !name.contains(['"', '\'', ' ', '\t']);
    valid.then_some(name)
}

/// Where each line after the first begins.
#[optimize(size)]
fn line_starts(source: &str) -> impl Iterator<Item = u32> + '_ {
    let bytes = source.as_bytes();
    let ends = (0..bytes.len()).filter(move |&at| match bytes[at] {
        b'\n' => true,
        b'\r' => bytes.get(at + 1) != Some(&b'\n'),
        // The last byte of U+2028 and U+2029.
        0xA8 | 0xA9 => at >= 2 && bytes[at - 2..at] == [0xE2, 0x80],
        _ => false,
    });
    ends.map(|at| at as u32 + 1)
}

#[cfg(test)]
mod tests {
    use super::{BLOCK_BYTES, MAX_TABLES, SourceTables};
    use crate::compiler::bytecode::{source_text_from_str, source_text_from_string};

    fn scanned(source: &str, offset: usize) -> (usize, usize) {
        let before = source[..offset].replace("\r\n", "\n");
        let last = before.rfind(['\n', '\r', '\u{2028}', '\u{2029}']);
        let breaks = before.matches(['\n', '\r', '\u{2028}', '\u{2029}']).count();
        let start = last.map_or(0, |at| {
            at + before[at..].chars().next().map_or(0, char::len_utf8)
        });
        (breaks + 1, before[start..].encode_utf16().count() + 1)
    }

    #[test]
    fn a_table_agrees_with_a_scan_at_every_offset() {
        let mixed = "ab\u{e9}\u{1f600}\n\u{2028}x\u{2029}\r\ny\rz".repeat(150);
        let one_line = "\u{20ac}a\u{1f600}".repeat(BLOCK_BYTES);
        for text in [mixed, one_line, "a;\n".repeat(BLOCK_BYTES), String::new()] {
            let source = source_text_from_str(&text);
            let mut tables = SourceTables::default();
            for offset in (0..=text.len()).filter(|&at| text.is_char_boundary(at)) {
                if text.as_bytes().get(offset) == Some(&b'\n') && text[..offset].ends_with('\r') {
                    continue;
                }
                let found = tables.of(&source).locate(offset as u32);
                assert_eq!(found, scanned(&text, offset), "{offset}");
            }
            assert_eq!(tables.0.len(), 1);
        }
    }

    #[test]
    fn tables_are_bounded_and_let_go_of_dead_sources() {
        let mut tables = SourceTables::default();
        let kept = source_text_from_str("kept");
        for index in 0..MAX_TABLES * 2 {
            tables.of(&source_text_from_string(index.to_string()));
        }
        tables.of(&kept);
        assert_eq!(tables.0.len(), MAX_TABLES);
        tables.drop_unused();
        assert_eq!(tables.0.len(), 1);
    }
}
