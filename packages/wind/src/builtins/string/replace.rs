// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `replace` and `replaceAll` for a pattern that is text. A plain search needs no regular
//! expression, and the parts of the result are copied directly from where they are.

use alloc::vec::Vec;

use smallvec::SmallVec;

use super::string_ops;
use crate::builtins::{R, err, to_str, with_roots};
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::string::{JsStringData, SHORT_ASCII, StringArena, Text, TextBuilder};
use crate::value::{StringId, Value};
use crate::vm::Vm;

const DOLLAR: u16 = b'$' as u16;

#[derive(Clone, Copy)]
pub(super) enum Piece {
    Literal { from: u32, len: u32 },
    Matched,
    Before,
    After,
}

pub(super) enum Replacement {
    Function(Value),
    Template(StringId, SmallVec<[Piece; 4]>),
}

impl Replacement {
    /// A pattern that is text has no groups, so `$1` and `$<name>` stand for themselves.
    /// The template is taken apart once, however often the pattern matches.
    pub(super) fn template(strings: &mut StringArena, id: StringId) -> Self {
        let pieces = match strings.read(id) {
            Text::Latin1(bytes) => template_pieces(bytes),
            Text::Utf16(units) => template_pieces(units),
            Text::Wide(wide) => template_pieces(&wide.to_vec()),
        };
        Self::Template(id, pieces)
    }
}

fn template_pieces<T: Copy + Into<u16>>(text: &[T]) -> SmallVec<[Piece; 4]> {
    let mut pieces = SmallVec::new();
    let mut literal = 0;
    let mut at = 0;
    while at + 1 < text.len() {
        if text[at].into() != DOLLAR {
            at += 1;
            continue;
        }
        let (end, piece) = match text[at + 1].into() {
            DOLLAR => (at + 1, None),
            0x26 => (at, Some(Piece::Matched)),
            0x60 => (at, Some(Piece::Before)),
            0x27 => (at, Some(Piece::After)),
            _ => {
                at += 1;
                continue;
            }
        };
        push_literal(&mut pieces, literal, end);
        pieces.extend(piece);
        at += 2;
        literal = at;
    }
    push_literal(&mut pieces, literal, text.len());
    pieces
}

fn push_literal(pieces: &mut SmallVec<[Piece; 4]>, from: usize, end: usize) {
    if from < end {
        pieces.push(Piece::Literal {
            from: from as u32,
            len: (end - from) as u32,
        });
    }
}

/// The flat Latin-1 bytes of `id`, or `None` for a rope or wide text.
fn flat_latin1(strings: &StringArena, id: StringId) -> Option<&[u8]> {
    match strings.text(id)? {
        Text::Latin1(bytes) => Some(bytes),
        Text::Utf16(_) | Text::Wide(_) => None,
    }
}

/// Returns flat Latin-1 bytes and their ASCII trait in one arena lookup.
/// Avoids re-fetching the string header when assembling the replacement buffer.
#[inline(always)]
fn flat_latin1_ascii(strings: &StringArena, id: StringId) -> Option<(&[u8], bool)> {
    if !id.is_gc_managed() {
        let Text::Latin1(bytes) = strings.text(id)? else {
            return None;
        };
        return Some((bytes, true));
    }
    let data = strings.get(id)?;
    let ascii = data.is_ascii();
    let bytes = match data {
        JsStringData::AsciiShort { hi, bytes, .. } => &bytes[..usize::from(*hi >> 4)],
        JsStringData::AsciiLong { text, .. } => text.as_bytes(),
        JsStringData::Latin1 { bytes, .. } => bytes.as_ref(),
        _ => return None,
    };
    Some((bytes, ascii))
}

/// Replaces the first match for flat Latin-1 inputs with no `$` in the replacement.
/// Short ASCII writes directly into a free arena slot; long outputs route out of line.
#[inline]
pub(crate) fn replace_first(
    strings: &mut StringArena,
    [input_id, search, template]: [StringId; 3],
) -> Option<(StringId, u64)> {
    if !search.is_gc_managed()
        && search.0 != 0
        && !template.is_gc_managed()
        && template.0 != 0
        && let Some(JsStringData::AsciiShort { hi, bytes, .. }) = strings.get(input_id)
    {
        let repl = (template.0 - 1) as u8;
        if repl == DOLLAR as u8 {
            return None;
        }
        let target = (search.0 - 1) as u8;
        let len = usize::from(*hi >> 4);
        let mut at = 0usize;
        while at < len && bytes[at] != target {
            at += 1;
        }
        if at == len {
            return Some((input_id, len as u64));
        }
        if len > strings.max_string_units() as usize {
            return None;
        }
        let work = (len + at + 1) as u64;
        if len == 1 {
            return Some((StringId(u32::from(repl) + 1), work));
        }
        let mut out = *bytes;
        out[at] = repl;
        return Some((strings.alloc_short_inline(out, len as u8), work));
    }
    let (input, input_ascii) = flat_latin1_ascii(strings, input_id)?;
    let needle = flat_latin1(strings, search)?;
    let (with, with_ascii) = flat_latin1_ascii(strings, template)?;
    if with.contains(&(DOLLAR as u8)) {
        return None;
    }
    let at = if needle.len() == 1 {
        let target = needle[0];
        if input.len() < 32 {
            let mut i = 0usize;
            while i < input.len() && input[i] != target {
                i += 1;
            }
            if i == input.len() {
                return Some((input_id, input.len() as u64));
            }
            i
        } else {
            let Some(at) = string_ops::find_byte(input, target) else {
                return Some((input_id, input.len() as u64));
            };
            at
        }
    } else {
        let Some(at) = string_ops::find_bytes_short(input, needle) else {
            return Some((input_id, input.len() as u64));
        };
        at
    };
    let tail = at + needle.len();
    let out_len = input.len() - needle.len() + with.len();
    if out_len > strings.max_string_units() as usize {
        return None;
    }
    let work = (input.len() + at + with.len()) as u64;
    if out_len == 0 {
        return Some((StringId::EMPTY, work));
    }
    let both_ascii = input_ascii && with_ascii;
    if out_len <= SHORT_ASCII && both_ascii {
        let mut buf = [0u8; SHORT_ASCII];
        buf[..at].copy_from_slice(&input[..at]);
        buf[at..at + with.len()].copy_from_slice(with);
        buf[at + with.len()..out_len].copy_from_slice(&input[tail..]);
        if out_len == 1 {
            return Some((StringId(u32::from(buf[0]) + 1), work));
        }
        return Some((strings.alloc_short_inline(buf, out_len as u8), work));
    }
    if out_len <= 256 {
        let boxed = if out_len == input.len() {
            let mut out = alloc::boxed::Box::<[u8]>::from(input);
            out[at..tail].copy_from_slice(with);
            out
        } else {
            let mut out = Vec::with_capacity(out_len);
            out.extend_from_slice(&input[..at]);
            out.extend_from_slice(with);
            out.extend_from_slice(&input[tail..]);
            out.into_boxed_slice()
        };
        let result = if both_ascii {
            strings.alloc_latin1_inline(boxed, true)
        } else {
            strings.intern_latin1(&boxed)
        };
        return Some((result, work));
    }
    let result = replace_first_long(strings, input_id, template, at, tail, out_len, both_ascii)?;
    Some((result, work))
}

#[inline(never)]
fn replace_first_long(
    strings: &mut StringArena,
    input_id: StringId,
    template: StringId,
    at: usize,
    tail: usize,
    out_len: usize,
    both_ascii: bool,
) -> Option<StringId> {
    let input = flat_latin1(strings, input_id)?;
    let with = flat_latin1(strings, template)?;
    let mut out = Vec::new();
    if out.try_reserve_exact(out_len).is_err() {
        return None;
    }
    out.extend_from_slice(&input[..at]);
    out.extend_from_slice(with);
    out.extend_from_slice(&input[tail..]);
    let result = if both_ascii && out_len > SHORT_ASCII {
        strings.adopt_ascii(out)
    } else {
        strings.adopt_latin1(out)
    };
    Some(result)
}

/// Replaces every match for flat Latin-1 inputs with no `$` in the replacement.
/// Short ASCII writes inline; longer outputs reserve once and copy directly.
pub(crate) fn replace_all_plain(
    strings: &mut StringArena,
    [input_id, search, template]: [StringId; 3],
) -> Option<(StringId, u64)> {
    let input = flat_latin1(strings, input_id)?;
    let needle = flat_latin1(strings, search)?;
    let with = flat_latin1(strings, template)?;
    if needle.is_empty() || with.contains(&(DOLLAR as u8)) {
        return None;
    }
    let limit = strings.max_string_units() as usize;
    if needle.len() == 1 && with.len() == 1 {
        let Some(first) = string_ops::find_byte(input, needle[0]) else {
            return Some((input_id, input.len() as u64));
        };
        let target = needle[0];
        let repl = with[0];
        let both_ascii = strings.is_ascii(input_id) && repl < 128;
        let work = (input.len() as u64) * 2;
        if input.len() <= SHORT_ASCII && both_ascii {
            let mut buf = [0u8; SHORT_ASCII];
            buf[..input.len()].copy_from_slice(input);
            for byte in &mut buf[first..input.len()] {
                if *byte == target {
                    *byte = repl;
                }
            }
            return Some((strings.alloc_short_ascii(buf, input.len() as u8), work));
        }
        let mut out = Vec::new();
        out.try_reserve_exact(input.len()).ok()?;
        out.extend_from_slice(input);
        for byte in &mut out[first..] {
            if *byte == target {
                *byte = repl;
            }
        }
        return Some((finish_latin1(strings, out, both_ascii), work));
    }
    let Some(mut at) = string_ops::find_bytes(input, needle) else {
        return Some((input_id, input.len() as u64));
    };
    let both_ascii = strings.is_ascii(input_id) && strings.is_ascii(template);
    let mut out = Vec::new();
    let capacity = if with.len() <= needle.len() {
        input.len()
    } else {
        input.len().saturating_add(with.len() - needle.len())
    };
    out.try_reserve(capacity.min(limit)).ok()?;
    let mut pos = 0usize;
    loop {
        let gap = at - pos;
        if out.len().saturating_add(gap).saturating_add(with.len()) > limit {
            return None;
        }
        out.try_reserve(gap + with.len()).ok()?;
        out.extend_from_slice(&input[pos..at]);
        out.extend_from_slice(with);
        pos = at + needle.len();
        let rest = &input[pos..];
        let Some(rel) = string_ops::find_bytes(rest, needle) else {
            break;
        };
        at = pos + rel;
    }
    let tail = &input[pos..];
    if out.len().saturating_add(tail.len()) > limit {
        return None;
    }
    out.try_reserve(tail.len()).ok()?;
    out.extend_from_slice(tail);
    let work = (input.len() + out.len()) as u64;
    if out.is_empty() {
        return Some((StringId::EMPTY, work));
    }
    if out.len() <= SHORT_ASCII && both_ascii {
        let mut buf = [0u8; SHORT_ASCII];
        buf[..out.len()].copy_from_slice(&out);
        return Some((strings.alloc_short_ascii(buf, out.len() as u8), work));
    }
    Some((finish_latin1(strings, out, both_ascii), work))
}

fn finish_latin1(strings: &mut StringArena, out: Vec<u8>, known_ascii: bool) -> StringId {
    if known_ascii {
        strings.adopt_latin1_chunk(out, true)
    } else {
        strings.adopt_latin1(out)
    }
}

struct Job {
    input: StringId,
    input_len: u32,
    search: StringId,
    search_len: u32,
}

impl Job {
    fn part(&self, template: StringId, piece: Piece, start: u32) -> (StringId, u32, u32) {
        let end = start + self.search_len;
        match piece {
            Piece::Literal { from, len } => (template, from, len),
            Piece::Matched => (self.search, 0, self.search_len),
            Piece::Before => (self.input, 0, start),
            Piece::After => (self.input, end, self.input_len - end),
        }
    }
}

/// Fails before anything is copied. A short template can ask for far more text than there is
/// memory, as `$'` stands for everything behind a match.
fn check_length(out: &TextBuilder, more: u64, limit: usize) -> R<()> {
    if out.len() as u64 + more > limit as u64 {
        return Err(err(ErrorKind::RangeError, "Invalid string length"));
    }
    Ok(())
}

fn call_replacer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    function: Value,
    job: &Job,
    start: u32,
) -> R<StringId> {
    let args = [
        Value::from_string(job.search),
        Value::from_u32(start),
        Value::from_string(job.input),
    ];
    let result = vm.call_value(function, Value::UNDEFINED, &args, host)?;
    with_roots(vm, |vm| {
        vm.root_temp(result);
        to_str(vm, host, result)
    })
}

/// The caller roots the strings and the replacement when that is a function.
/// Non-empty matches are found first, as the function must not influence the search; an empty
/// pattern yields fixed positions as it goes.
pub(super) fn replace(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    input: StringId,
    search: StringId,
    replacement: &Replacement,
    all: bool,
) -> R<StringId> {
    let job = Job {
        input,
        input_len: vm.heap.strings.len(input),
        search,
        search_len: vm.heap.strings.len(search),
    };
    vm.charge_work(u64::from(job.input_len))?;
    let string_limit = vm.heap.strings.max_string_units() as usize;
    let match_limit = if all { usize::MAX } else { 1 };
    let starts = string_ops::match_starts(&mut vm.heap, input, search, match_limit);
    if starts.is_empty() {
        return Ok(input);
    }
    let mut out = TextBuilder::default();
    let mut copied = 0;
    for start in starts {
        let written = out.len();
        check_length(&out, u64::from(start - copied), string_limit)?;
        out.push_range(&vm.heap.strings, input, copied, start - copied);
        match replacement {
            Replacement::Function(function) => {
                let id = call_replacer(vm, host, *function, &job, start)?;
                check_length(&out, u64::from(vm.heap.strings.len(id)), string_limit)?;
                out.push_string(&vm.heap.strings, id);
            }
            Replacement::Template(template, pieces) => {
                let parts = pieces
                    .iter()
                    .map(|&piece| job.part(*template, piece, start));
                check_length(
                    &out,
                    parts.clone().map(|(_, _, len)| u64::from(len)).sum(),
                    string_limit,
                )?;
                for (id, from, len) in parts {
                    out.push_range(&vm.heap.strings, id, from, len);
                }
            }
        }
        copied = start + job.search_len;
        vm.charge_work((out.len() - written) as u64)?;
    }
    let rest = job.input_len - copied;
    check_length(&out, u64::from(rest), string_limit)?;
    out.push_range(&vm.heap.strings, input, copied, rest);
    Ok(out.finish(&mut vm.heap.strings))
}

#[cfg(test)]
#[path = "replace_tests.rs"]
mod tests;
