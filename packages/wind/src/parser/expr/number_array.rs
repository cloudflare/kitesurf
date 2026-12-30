// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast-scan constant numeric array literals straight from source bytes.
//! Falls back to the normal parser without mutating state on any mismatch.

use alloc::boxed::Box;
use alloc::vec::Vec;

use super::super::ast::{ArrayElem, ExprId, ExprKind};
use super::super::Parser;
use crate::compiler::bytecode::{CONST_ARRAY_MIN_LEN, ConstArray};
use crate::error::Span;
use crate::parser::PError as JsError;

pub(super) fn may_start_const_number_array(bytes: &[u8], pos: usize) -> Option<usize> {
    let mut i = pos;
    while matches!(bytes.get(i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        i += 1;
    }
    matches!(bytes.get(i), Some(b'0'..=b'9' | b'-' | b'+' | b'.' | b'[')).then_some(i)
}

enum NumBuf {
    Small { buf: [i32; 8], len: usize },
    I32(Vec<i32>),
    F64(Vec<f64>),
}

impl NumBuf {
    fn with_capacity(cap: usize) -> Self {
        if cap <= 8 {
            Self::Small {
                buf: [0; 8],
                len: 0,
            }
        } else {
            Self::I32(Vec::with_capacity(cap))
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Small { len, .. } => *len,
            Self::I32(values) => values.len(),
            Self::F64(values) => values.len(),
        }
    }

    fn push_i32(&mut self, value: i32) {
        match self {
            Self::Small { buf, len } => {
                if *len < 8 {
                    buf[*len] = value;
                    *len += 1;
                } else {
                    let mut values = Vec::with_capacity(16);
                    values.extend_from_slice(&buf[..*len]);
                    values.push(value);
                    *self = Self::I32(values);
                }
            }
            Self::I32(values) => values.push(value),
            Self::F64(values) => values.push(f64::from(value)),
        }
    }

    fn push_f64(&mut self, value: f64) {
        match self {
            Self::Small { buf, len } => {
                let mut promoted = Vec::with_capacity(16);
                promoted.extend(buf[..*len].iter().copied().map(f64::from));
                promoted.push(value);
                *self = Self::F64(promoted);
            }
            Self::I32(values) => {
                let mut promoted = Vec::with_capacity(values.capacity().max(values.len() + 1));
                promoted.extend(values.iter().copied().map(f64::from));
                promoted.push(value);
                *self = Self::F64(promoted);
            }
            Self::F64(values) => values.push(value),
        }
    }

    fn push_number(&mut self, value: f64) {
        let int = value as i32;
        if f64::from(int).to_bits() == value.to_bits() {
            self.push_i32(int);
        } else {
            self.push_f64(value);
        }
    }

    fn into_const_array(self) -> ConstArray {
        match self {
            Self::Small { buf, len } => ConstArray::I32(Box::from(&buf[..len])),
            Self::I32(values) => ConstArray::I32(values.into_boxed_slice()),
            Self::F64(values) => ConstArray::F64(values.into_boxed_slice()),
        }
    }
}

fn is_delim_or_ws(b: u8) -> bool {
    matches!(b, b',' | b']' | b' ' | b'\t' | b'\n' | b'\r' | b'/')
}

fn skip_ws_and_comments(bytes: &[u8], mut i: usize) -> Option<usize> {
    loop {
        while matches!(bytes.get(i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            i += 1;
        }
        if bytes.get(i) != Some(&b'/') || bytes.get(i + 1) != Some(&b'/') {
            return Some(i);
        }
        i += 2;
        while let Some(&b) = bytes.get(i) {
            if b == b'\n' || b == b'\r' {
                break;
            }
            if b >= 0x80 {
                return None;
            }
            i += 1;
        }
    }
}

fn scan_hex(bytes: &[u8], start: usize, neg: bool, buf: &mut NumBuf) -> Option<usize> {
    let mut i = start;
    let mut val = 0u64;
    let mut digits = 0usize;
    while let Some(&b) = bytes.get(i) {
        let digit = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => break,
        };
        if digits == 13 {
            return None;
        }
        val = (val << 4) | u64::from(digit);
        digits += 1;
        i += 1;
    }
    if digits == 0 || !bytes.get(i).is_some_and(|&b| is_delim_or_ws(b)) {
        return None;
    }
    if neg && val == 0 {
        buf.push_f64(-0.0);
    } else if !neg && val <= i32::MAX as u64 {
        buf.push_i32(val as i32);
    } else if neg && val <= 2_147_483_648 {
        buf.push_i32((0u32.wrapping_sub(val as u32)) as i32);
    } else {
        buf.push_f64(if neg { -(val as f64) } else { val as f64 });
    }
    Some(i)
}

fn scan_float(bytes: &[u8], start: usize, neg: bool, buf: &mut NumBuf) -> Option<usize> {
    if bytes[start] == b'0' && bytes.get(start + 1).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let mut i = start;
    let mut digits = 0usize;
    while bytes.get(i).is_some_and(u8::is_ascii_digit) {
        digits += 1;
        i += 1;
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            digits += 1;
            i += 1;
        }
    }
    if digits == 0 {
        return None;
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(bytes.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let exp_start = i;
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == exp_start {
            return None;
        }
    }
    if !bytes.get(i).is_some_and(|&b| is_delim_or_ws(b)) {
        return None;
    }
    let text = core::str::from_utf8(&bytes[start..i]).ok()?;
    let mut value = text.parse::<f64>().ok()?;
    if neg {
        value = -value;
    }
    buf.push_number(value);
    Some(i)
}

fn scan_number(bytes: &[u8], mut i: usize, buf: &mut NumBuf) -> Option<usize> {
    let neg = match bytes.get(i)? {
        b'-' => {
            i += 1;
            true
        }
        b'+' => {
            i += 1;
            false
        }
        _ => false,
    };
    match bytes.get(i)? {
        b'0' => {
            let next = bytes.get(i + 1).copied();
            if next.is_some_and(is_delim_or_ws) {
                if neg {
                    buf.push_f64(-0.0);
                } else {
                    buf.push_i32(0);
                }
                Some(i + 1)
            } else if matches!(next, Some(b'x' | b'X')) {
                scan_hex(bytes, i + 2, neg, buf)
            } else if matches!(next, Some(b'.' | b'e' | b'E')) {
                scan_float(bytes, i, neg, buf)
            } else {
                None
            }
        }
        b'1'..=b'9' => {
            let start = i;
            let mut val = 0u64;
            let mut count = 0usize;
            let mut j = i;
            while count < 10
                && let Some(&b) = bytes.get(j)
                && b.is_ascii_digit()
            {
                val = val * 10 + u64::from(b - b'0');
                count += 1;
                j += 1;
            }
            let next = *bytes.get(j)?;
            if is_delim_or_ws(next) {
                if !neg && val <= i32::MAX as u64 {
                    buf.push_i32(val as i32);
                } else if neg && val <= 2_147_483_648 {
                    buf.push_i32((0u32.wrapping_sub(val as u32)) as i32);
                } else {
                    buf.push_f64(if neg { -(val as f64) } else { val as f64 });
                }
                Some(j)
            } else if next.is_ascii_digit() || matches!(next, b'.' | b'e' | b'E') {
                scan_float(bytes, start, neg, buf)
            } else {
                None
            }
        }
        b'.' => scan_float(bytes, i, neg, buf),
        _ => None,
    }
}

fn scan_flat_array(
    bytes: &[u8],
    first: usize,
    min_len: usize,
    cap_hint: usize,
) -> Option<(ConstArray, usize)> {
    let max_len = crate::builtins::MAX_DENSE_ARRAY_LEN as usize;
    let mut buf = NumBuf::with_capacity(cap_hint);
    let mut i = first;
    let end = loop {
        i = scan_number(bytes, i, &mut buf)?;
        if buf.len() > max_len {
            return None;
        }
        let next = *bytes.get(i)?;
        if next == b',' {
            i += 1;
            let after = *bytes.get(i)?;
            if matches!(after, b'0'..=b'9' | b'-' | b'+' | b'.') {
                continue;
            }
            if after == b']' {
                break i + 1;
            }
            i = skip_ws_and_comments(bytes, i)?;
            if bytes.get(i) == Some(&b']') {
                break i + 1;
            }
            continue;
        }
        if next == b']' {
            break i + 1;
        }
        i = skip_ws_and_comments(bytes, i)?;
        match bytes.get(i) {
            Some(&b']') => break i + 1,
            Some(&b',') => {
                i = skip_ws_and_comments(bytes, i + 1)?;
                if bytes.get(i) == Some(&b']') {
                    break i + 1;
                }
            }
            _ => return None,
        }
    };
    if buf.len() < min_len {
        return None;
    }
    Some((buf.into_const_array(), end))
}

fn scan_nested_array(bytes: &[u8], first: usize) -> Option<(Vec<(ConstArray, Span)>, usize)> {
    let max_rows = crate::builtins::MAX_DENSE_ARRAY_LEN as usize;
    let mut rows = Vec::new();
    let mut total_elems = 0usize;
    let mut cap_hint = 0usize;
    let mut row_start = first;
    let end = loop {
        let row_first = skip_ws_and_comments(bytes, row_start + 1)?;
        let (row, row_end) = scan_flat_array(bytes, row_first, 1, cap_hint)?;
        cap_hint = row.len().min(4096);
        total_elems += row.len();
        rows.push((row, Span::new(row_start as u32, row_end as u32)));
        if rows.len() > max_rows {
            return None;
        }
        if bytes.get(row_end) == Some(&b',') && bytes.get(row_end + 1) == Some(&b'[') {
            row_start = row_end + 1;
            continue;
        }
        let i = skip_ws_and_comments(bytes, row_end)?;
        match bytes.get(i) {
            Some(&b',') => {
                let next = skip_ws_and_comments(bytes, i + 1)?;
                if bytes.get(next) == Some(&b']') {
                    break next + 1;
                }
                if bytes.get(next) != Some(&b'[') {
                    return None;
                }
                row_start = next;
            }
            Some(&b']') => break i + 1,
            _ => return None,
        }
    };
    if rows.is_empty() || total_elems < CONST_ARRAY_MIN_LEN {
        return None;
    }
    Some((rows, end))
}

impl Parser<'_> {
    #[inline(never)]
    pub(super) fn try_parse_const_number_array(
        &mut self,
        start: u32,
        first: usize,
    ) -> Result<Option<ExprId>, JsError> {
        if !crate::nesting::check_level(self.depth + 2) {
            return Ok(None);
        }
        let bytes = self.source.as_bytes();
        let (expr, end) = if bytes[first] == b'[' {
            let Some((rows, end)) = scan_nested_array(bytes, first) else {
                return Ok(None);
            };
            let mut elems = Vec::with_capacity(rows.len());
            for (row, row_span) in rows {
                let id = self.arena.push_const_array(row, row_span);
                elems.push(ArrayElem::Expr(id));
            }
            let range = self.arena.append_array_elems(elems);
            let outer = self.arena.push_expr(
                ExprKind::Array { elems: range },
                Span::new(start, end as u32),
            );
            (outer, end)
        } else {
            let Some((array, end)) = scan_flat_array(bytes, first, CONST_ARRAY_MIN_LEN, 0) else {
                return Ok(None);
            };
            let expr = self
                .arena
                .push_const_array(array, Span::new(start, end as u32));
            (expr, end)
        };
        self.lexer.seek(end as u32);
        self.prev_end = end as u32;
        self.lexer.next_token_into(&mut self.cur)?;
        Ok(Some(expr))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::String;
    use crate::atom::AtomTable;
    use crate::error::ErrorKind;
    use crate::heap::ElementsKind;
    use crate::parser::parse_script;

    fn eval(src: &str) -> String {
        crate::eval_fresh(src).unwrap_or_else(|error| panic!("{src}: {error}"))
    }

    fn error(src: &str) -> crate::error::JsError {
        crate::eval_fresh(src).expect_err(src)
    }

    #[test]
    fn fast_scans_flat_numeric_arrays_into_ast_const_arrays() {
        let src =
            "var a = [0, -1, +7, 2147483647, -2147483648, 0xff, -0x10, 2e4, 1.0,]; a.join(\",\")";
        let program = parse_script(src, &mut AtomTable::new(), false).unwrap();
        assert_eq!(program.arena.const_arrays.len(), 1);
        assert!(matches!(
            program.arena.const_arrays[0],
            ConstArray::I32(ref v)
                if v.as_ref()
                    == [
                        0, -1, 7, 2_147_483_647, -2_147_483_648, 255, -16, 20_000, 1,
                    ]
        ));
        assert_eq!(eval(src), "0,-1,7,2147483647,-2147483648,255,-16,20000,1");

        let src = "var b = [1, 2.5, -0, -0x0, .5, -1., 1.e2, 2147483648, -2147483649, 1e309, -1e-400]; [b.length, b[0], b[1], Object.is(b[2], -0), Object.is(b[3], -0), b[4], b[5], b[6], b[7], b[8], b[9] === Infinity, Object.is(b[10], -0)].join(\",\")";
        let program = parse_script(src, &mut AtomTable::new(), false).unwrap();
        assert_eq!(program.arena.const_arrays.len(), 1);
        assert!(matches!(
            program.arena.const_arrays[0],
            ConstArray::F64(ref v)
                if v.len() == 11
                    && v[2].to_bits() == (-0.0f64).to_bits()
                    && v[3].to_bits() == (-0.0f64).to_bits()
                    && v[10].to_bits() == (-0.0f64).to_bits()
        ));
        assert_eq!(
            eval(src),
            "11,1,2.5,true,true,0.5,-1,100,2147483648,-2147483649,true,true"
        );

        let program = parse_script("var s = [1, 2, 3];", &mut AtomTable::new(), false).unwrap();
        assert!(program.arena.const_arrays.is_empty());
    }

    #[test]
    fn fast_scans_nested_2d_numeric_arrays_and_inline_rows() {
        let src = "var c = [[0x4B, 0x212A], // comment\n [0x53, 0x17F],]; [c.length, c[0][0], c[0][1], c[1][0], c[1][1]].join(\",\")";
        let program = parse_script(src, &mut AtomTable::new(), false).unwrap();
        assert_eq!(program.arena.const_arrays.len(), 2);
        assert!(matches!(
            program.arena.const_arrays[0].to_elements_kind(),
            ElementsKind::InlineI32 {
                len: 2,
                data: [0x4B, 0x212A, 0]
            }
        ));
        assert_eq!(eval(src), "2,75,8490,83,383");

        let src = "var d = [[0, 0, 1.070466], [.7136442, 0, -.5773503]]; [d.length, d[0][2], d[1][0], d[1][2]].join(\",\")";
        let program = parse_script(src, &mut AtomTable::new(), false).unwrap();
        assert_eq!(program.arena.const_arrays.len(), 2);
        assert!(matches!(program.arena.const_arrays[0], ConstArray::F64(_)));
        assert!(matches!(program.arena.const_arrays[1], ConstArray::F64(_)));
        assert_eq!(eval(src), "2,1.070466,0.7136442,-0.5773503");

        let program = parse_script("var t = [[1, 2]];", &mut AtomTable::new(), false).unwrap();
        assert!(program.arena.const_arrays.is_empty());

        let src = "function mk() { return [[1, 2], [3, 4]]; } var x = mk(); x[0][0] = 99; x[0].push(5); var y = mk(); y[1][1] = 88; var z = mk(); [x[0].join(\":\"), y[0].join(\":\"), z[0].join(\":\"), z[1].join(\":\")].join(\",\")";
        let program = parse_script(src, &mut AtomTable::new(), false).unwrap();
        assert_eq!(program.arena.const_arrays.len(), 2);
        assert_eq!(eval(src), "99:2:5,1:2,1:2,3:4");
    }

    #[test]
    fn falls_back_cleanly_on_non_numeric_and_subtle_syntax() {
        let fallbacks = [
            (
                "var h = [1, , 3, 4]; [h.length, 1 in h, h[0], h[2], h[3]].join(\",\")",
                "4,false,1,3,4",
            ),
            (
                "var e = [1 + 2, 1/2, 1..toString(), 4]; e.join(\",\")",
                "3,0.5,1,4",
            ),
            ("[01, 2, 3, 4].join(\",\")", "1,2,3,4"),
            ("[0b10, 0o10, 1_000, 4].join(\",\")", "2,8,1000,4"),
            (
                "[0x123456789abcde, 1, 2, 3].join(\",\")",
                "5124095576030430,1,2,3",
            ),
            ("[1, /* c */ 2, 3, 4].join(\",\")", "1,2,3,4"),
            ("[1, // \u{2028} 2, 3, 4].join(\",\")", "1,2,3,4"),
        ];
        for (src, expected) in fallbacks {
            let program = parse_script(src, &mut AtomTable::new(), false).unwrap();
            assert!(program.arena.const_arrays.is_empty(), "{src}");
            assert_eq!(eval(src), expected, "{src}");
        }

        let src =
            "var p = [[], [1, 2, 3, 4]]; [p.length, p[0].length, p[1].join(\":\")].join(\",\")";
        let program = parse_script(src, &mut AtomTable::new(), false).unwrap();
        assert_eq!(program.arena.const_arrays.len(), 1);
        assert_eq!(eval(src), "2,0,1:2:3:4");

        let src = "[] = []; [[]] = [[]]; 'ok'";
        let program = parse_script(src, &mut AtomTable::new(), false).unwrap();
        assert!(program.arena.const_arrays.is_empty());
        assert_eq!(eval(src), "ok");

        let src = "var a; (a = [1, 2, 3, 4]); a.join(\",\")";
        let program = parse_script(src, &mut AtomTable::new(), false).unwrap();
        assert_eq!(program.arena.const_arrays.len(), 1);
        assert_eq!(eval(src), "1,2,3,4");

        for src in ["[-2 ** 2, 1, 2, 3]", "\"use strict\"; [01, 2, 3, 4]"] {
            assert_eq!(error(src).kind, ErrorKind::SyntaxError, "{src}");
        }
        for src in ["[1, 2, 3, 4] = 1", "[[1, 2], [3, 4]] = 1"] {
            let error = error(src);
            assert_eq!(error.kind, ErrorKind::SyntaxError, "{src}");
            assert_eq!(
                error.message, "Invalid destructuring assignment target",
                "{src}"
            );
        }
        for (src, message) in [
            ("[1, 2, 3, 4]()", "[1,2,3,4] is not a function"),
            ("[0x10, -0, 2e4, 4]()", "[16,0,20000,4] is not a function"),
            ("[[1, 2], [3, 4]]()", "[[1,2],[3,4]] is not a function"),
        ] {
            let error = error(src);
            assert_eq!(error.kind, ErrorKind::TypeError, "{src}");
            assert_eq!(error.message, message, "{src}");
        }
    }
}
