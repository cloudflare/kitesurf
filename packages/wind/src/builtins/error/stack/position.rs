// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Line and column of the frames in a stack trace.

use crate::vm::{CallFrame, Vm};

/// Byte offset of what `frame` is running. The pc is the one after that instruction.
pub(super) fn source_offset(vm: &Vm, frame: &CallFrame) -> u32 {
    let Some(chunk) = vm.chunks.get(frame.chunk) else {
        return 0;
    };
    let Some(body) = chunk.as_resident() else {
        return 0;
    };
    let Some(span) = body.spans.get(frame.pc.saturating_sub(1) as usize) else {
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

/// Counts lines once for the frames that share a source, which can be megabytes long.
#[derive(Default)]
pub(super) struct Lines {
    source: Option<(*const u8, usize)>,
    starts: Vec<u32>,
}

impl Lines {
    /// The line and the column in UTF-16 units of byte `offset`, both from 1.
    pub(super) fn locate(&mut self, source: &str, offset: u32) -> (usize, usize) {
        let offset = offset as usize;
        let identity = Some((source.as_ptr(), source.len()));
        if self.source != identity {
            self.source = identity;
            self.starts.clear();
            self.starts.extend(line_starts(source));
        }
        let line = self
            .starts
            .partition_point(|&start| start as usize <= offset);
        let start = line
            .checked_sub(1)
            .and_then(|index| self.starts.get(index))
            .map_or(0, |&start| start as usize);
        let column = source
            .get(start..offset)
            .map_or(0, |text| text.encode_utf16().count());
        (line + 1, column + 1)
    }
}

/// Where each line after the first begins.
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
