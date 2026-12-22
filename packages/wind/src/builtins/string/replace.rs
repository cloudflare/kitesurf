// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `replace` and `replaceAll` for a pattern that is text. A plain search needs no regular
//! expression, and the parts of the result are copied directly from where they are.

use smallvec::SmallVec;

use super::string_ops;
use crate::builtins::{R, err, to_str, with_roots};
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::string::{MAX_STRING_UNITS, StringArena, Text, TextBuilder};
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

/// Longer results leave the buffer that lies on the stack.
const SHORT_RESULT: usize = 64;

/// Replaces the first match when all texts are short and `$` has no part in it, which needs
/// neither a list of matches nor a template. Also returns the work that this was.
pub(super) fn replace_first(
    strings: &mut StringArena,
    [input_id, search, template]: [StringId; 3],
) -> Option<(StringId, u64)> {
    let text = |id| match strings.text(id)? {
        Text::Latin1(bytes) => Some(bytes),
        Text::Utf16(_) => None,
    };
    let (input, search, with) = (text(input_id)?, text(search)?, text(template)?);
    if input.len() + with.len() > SHORT_RESULT || with.contains(&(DOLLAR as u8)) {
        return None;
    }
    let Some(at) = string_ops::find_bytes(input, search) else {
        return Some((input_id, input.len() as u64));
    };
    let work = (input.len() + at + with.len()) as u64;
    let mut out = TextBuilder::default();
    for part in [&input[..at], with, &input[at + search.len()..]] {
        out.push_text(Text::Latin1(part));
    }
    Some((out.finish(strings), work))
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
fn check_length(out: &TextBuilder, more: u64) -> R<()> {
    if out.len() as u64 + more > u64::from(MAX_STRING_UNITS) {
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
/// All matches are found first, as the function must not influence the search.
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
    let limit = if all { usize::MAX } else { 1 };
    let starts = string_ops::match_starts(&mut vm.heap, input, search, limit);
    if starts.is_empty() {
        return Ok(input);
    }
    let mut out = TextBuilder::default();
    let mut copied = 0;
    for start in starts {
        let written = out.len();
        check_length(&out, u64::from(start - copied))?;
        out.push_range(&vm.heap.strings, input, copied, start - copied);
        match replacement {
            Replacement::Function(function) => {
                let id = call_replacer(vm, host, *function, &job, start)?;
                check_length(&out, u64::from(vm.heap.strings.len(id)))?;
                out.push_string(&vm.heap.strings, id);
            }
            Replacement::Template(template, pieces) => {
                let parts = pieces
                    .iter()
                    .map(|&piece| job.part(*template, piece, start));
                check_length(&out, parts.clone().map(|(_, _, len)| u64::from(len)).sum())?;
                for (id, from, len) in parts {
                    out.push_range(&vm.heap.strings, id, from, len);
                }
            }
        }
        copied = start + job.search_len;
        vm.charge_work((out.len() - written) as u64)?;
    }
    let rest = job.input_len - copied;
    check_length(&out, u64::from(rest))?;
    out.push_range(&vm.heap.strings, input, copied, rest);
    Ok(out.finish(&mut vm.heap.strings))
}

#[cfg(test)]
#[path = "replace_tests.rs"]
mod tests;
