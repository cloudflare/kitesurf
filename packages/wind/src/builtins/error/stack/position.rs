// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Line and column of the frames in a stack trace.

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use crate::atom::{Atom, AtomTable};
use crate::compiler::bytecode::{ChunkArena, ChunkStorage, SourceText};
use crate::compiler::lazy_store::LazyStore;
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
    let text = chunks
        .source_text_by_id(chunks.source_id_of_body(chunk_id, body))
        .and_then(|source| {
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
const MAX_TABLES: usize = 64;

const POS_CACHE_LEN: usize = 32;

/// Cached line/column and source-table index for one `(chunk, pc)` stack frame site.
/// Stamped with `evictions` and cleared in `drop_unused` so reused chunks never hit.
#[derive(Clone, Copy)]
struct PosEntry {
    chunk: u32,
    pc: u32,
    evictions: u32,
    line: u32,
    column: u32,
    table_index: u16,
    resolved: bool,
}

impl PosEntry {
    const EMPTY: Self = Self {
        chunk: 0,
        pc: 0,
        evictions: 0,
        line: 1,
        column: 1,
        table_index: u16::MAX,
        resolved: false,
    };
}

#[inline(always)]
fn pos_slot(chunk: ChunkId, pc: u32) -> usize {
    let mixed = chunk.0.get().wrapping_mul(0x9E37_79B1) ^ pc.wrapping_mul(0x85EB_CA6B);
    (mixed as usize) & (POS_CACHE_LEN - 1)
}

/// Where the lines of recent sources begin and recently resolved frame positions.
/// Lazily allocated on first stack read so scripts that never read `.stack` pay 0 bytes.
#[derive(Clone)]
pub(crate) struct SourceTables {
    tables: Vec<SourceTable>,
    pos_cache: Vec<PosEntry>,
    prepare_atom: Option<Atom>,
    prepare_atoms_len: usize,
    prepare_gc: u64,
    prepare_reclaims: u64,
}

impl Default for SourceTables {
    fn default() -> Self {
        Self {
            tables: Vec::new(),
            pos_cache: Vec::new(),
            prepare_atom: None,
            prepare_atoms_len: usize::MAX,
            prepare_gc: u64::MAX,
            prepare_reclaims: u64::MAX,
        }
    }
}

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
    fn index_of(&mut self, source: &SourceText) -> usize {
        // A hit moves its table to the end, so eviction drops the least recent source.
        if let Some(known) = self
            .tables
            .iter()
            .position(|table| Arc::ptr_eq(&table.source, source))
        {
            let last = self.tables.len() - 1;
            if known != last {
                self.tables[known..].rotate_left(1);
                for entry in &mut self.pos_cache {
                    let index = usize::from(entry.table_index);
                    if index > last {
                        continue;
                    }
                    if index == known {
                        entry.table_index = last as u16;
                    } else if index > known {
                        entry.table_index = (index - 1) as u16;
                    }
                }
            }
            return last;
        }
        if self.tables.len() == MAX_TABLES {
            self.tables.remove(0);
            self.pos_cache.clear();
        }
        self.tables.push(SourceTable::new(source));
        self.tables.len() - 1
    }

    #[optimize(size)]
    pub(super) fn of(&mut self, source: &SourceText) -> &SourceTable {
        let index = self.index_of(source);
        &self.tables[index]
    }

    fn locate_in_source(
        &mut self,
        chunks: &ChunkArena,
        lazy_store: &LazyStore,
        chunk_id: ChunkId,
        offset: u32,
    ) -> (usize, usize, u16) {
        let Some(chunk) = chunks.get(chunk_id) else {
            return (1, 1, u16::MAX);
        };
        match &chunk.storage {
            ChunkStorage::Lazy(lazy_id) => {
                let Some(entry) = lazy_store.entry(*lazy_id) else {
                    return (1, 1, u16::MAX);
                };
                let script = lazy_store.script_of(*lazy_id, entry);
                let Some(src) = lazy_store.script_source(script) else {
                    return (1, 1, u16::MAX);
                };
                let idx = self.index_of(&src);
                let (line, col) = self.tables[idx].locate(offset);
                (line, col, idx as u16)
            }
            _ => {
                let Some(src) = chunks.source_text_by_id(chunks.source_id_of(chunk_id)) else {
                    return (1, 1, u16::MAX);
                };
                let idx = self.index_of(src);
                let (line, col) = self.tables[idx].locate(offset);
                (line, col, idx as u16)
            }
        }
    }

    /// Resolves `(line, column, own_url)` for a frame using the direct-mapped position cache.
    /// Falls back to `source_offset_at` and `SourceTable::locate` on cache miss or eviction.
    pub(super) fn locate_frame(
        &mut self,
        chunks: &ChunkArena,
        lazy_store: &LazyStore,
        chunk_id: ChunkId,
        pc: u32,
        resolved: bool,
    ) -> (usize, usize, Option<&str>) {
        let evictions = chunks.evictions();
        let slot = pos_slot(chunk_id, pc);
        if let Some(&entry) = self.pos_cache.get(slot)
            && entry.chunk == chunk_id.0.get()
            && entry.pc == pc
            && entry.resolved == resolved
            && entry.evictions == evictions
        {
            let own_url = self
                .tables
                .get(usize::from(entry.table_index))
                .and_then(|table| table.own_url.as_deref());
            return (entry.line as usize, entry.column as usize, own_url);
        }
        let offset = if resolved {
            pc
        } else {
            source_offset_at(chunks, chunk_id, pc)
        };
        let (line, column, table_index) =
            self.locate_in_source(chunks, lazy_store, chunk_id, offset);
        if self.pos_cache.is_empty() {
            self.pos_cache = vec![PosEntry::EMPTY; POS_CACHE_LEN];
        }
        self.pos_cache[slot] = PosEntry {
            chunk: chunk_id.0.get(),
            pc,
            evictions,
            line: line as u32,
            column: column as u32,
            table_index,
            resolved,
        };
        let own_url = self
            .tables
            .get(usize::from(table_index))
            .and_then(|table| table.own_url.as_deref());
        (line, column, own_url)
    }

    /// Returns the `"prepareStackTrace"` atom if interned, avoiding repeated string hashing.
    /// Re-checks `AtomTable::find` when the live count, reclaim count or `gc_count` changes.
    pub(super) fn prepare_stack_trace_atom(
        &mut self,
        atoms: &AtomTable,
        gc_count: u64,
    ) -> Option<Atom> {
        let live = atoms.live_len();
        let reclaims = atoms.reclaims();
        if self.prepare_atoms_len != live
            || self.prepare_gc != gc_count
            || self.prepare_reclaims != reclaims
        {
            self.prepare_atom = atoms.find("prepareStackTrace");
            self.prepare_atoms_len = live;
            self.prepare_gc = gc_count;
            self.prepare_reclaims = reclaims;
        }
        self.prepare_atom
    }

    /// Lets go of sources nothing else holds and clears cached `(chunk, pc)` positions.
    /// Clearing `pos_cache` ensures freed `ChunkId`s and shifted indices never false-hit.
    #[optimize(size)]
    pub(crate) fn drop_unused(&mut self) {
        self.tables
            .retain(|table| Arc::strong_count(&table.source) > 1);
        self.pos_cache.clear();
    }

    /// Clears cached `(chunk, pc)` positions when code is swapped out.
    /// Ensures swapped or reused chunks recompute line and column cleanly.
    #[cold]
    #[inline(never)]
    pub(crate) fn clear_pos_cache(&mut self) {
        self.pos_cache.clear();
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
    use alloc::vec;
    use alloc::string::{String, ToString};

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
            assert_eq!(tables.tables.len(), 1);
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
        assert_eq!(tables.tables.len(), MAX_TABLES);
        tables.drop_unused();
        assert_eq!(tables.tables.len(), 1);
    }

    #[test]
    fn prepare_stack_trace_atom_survives_a_reclaim_and_new_name() {
        let mut atoms = crate::atom::AtomTable::with_known_names();
        let gc = 0;
        let probe = atoms.intern("__ks_prepare_probe");
        let mut tables = SourceTables::default();
        assert!(tables.prepare_stack_trace_atom(&atoms, gc).is_none());
        let mut live = vec![true; atoms.len()];
        live[probe.0 as usize] = false;
        assert!(atoms.reclaim(&live) > 0);
        let found = atoms.intern("prepareStackTrace");
        assert_eq!(tables.prepare_stack_trace_atom(&atoms, gc), Some(found));
    }
}
