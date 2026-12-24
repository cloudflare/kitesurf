// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use smallvec::SmallVec;

use super::{AsciiSet, Kind, SeqStep};

pub(super) fn try_compile_literal_alt(pat: &[u8], icase: bool, sticky: bool) -> Option<Kind> {
    let mut slice = pat;
    let word_start = slice.starts_with(b"\\b");
    if word_start {
        slice = &slice[2..];
    }
    let word_end = slice.ends_with(b"\\b");
    if word_end {
        slice = &slice[..slice.len().checked_sub(2)?];
    }
    if slice.starts_with(b"(?:") && slice.ends_with(b")") {
        slice = &slice[3..slice.len() - 1];
    }
    if !slice.contains(&b'|') {
        return None;
    }
    let mut alts = Vec::new();
    let mut first_set = AsciiSet::default();
    for part in slice.split(|&b| b == b'|') {
        let lit = parse_plain_literal(part)?;
        if lit.is_empty() {
            return None;
        }
        first_set.insert_icase(lit[0], icase);
        alts.push(lit.into_boxed_slice());
    }
    if alts.len() < 2 || alts.len() > 64 {
        return None;
    }
    Some(Kind::LiteralAlt {
        alts: alts.into_boxed_slice(),
        first_set,
        word_start,
        word_end,
        icase,
        sticky,
    })
}

fn parse_plain_literal(part: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(part.len());
    let mut i = 0;
    while i < part.len() {
        let b = part[i];
        if b == b'\\' {
            let esc = *part.get(i + 1)?;
            out.push(decode_simple_escape(esc)?);
            i += 2;
            continue;
        }
        if matches!(
            b,
            b'^' | b'$'
                | b'.'
                | b'*'
                | b'+'
                | b'?'
                | b'('
                | b')'
                | b'['
                | b']'
                | b'{'
                | b'}'
                | b'|'
        ) {
            return None;
        }
        out.push(b);
        i += 1;
    }
    Some(out)
}

fn decode_simple_escape(b: u8) -> Option<u8> {
    match b {
        b'n' => Some(b'\n'),
        b'r' => Some(b'\r'),
        b't' => Some(b'\t'),
        b'f' => Some(0x0C),
        b'v' => Some(0x0B),
        b'0' => Some(0),
        b if b.is_ascii_punctuation() => Some(b),
        _ => None,
    }
}

pub(super) fn compile_seq(
    mut pat: &[u8],
    icase: bool,
    multiline: bool,
    dot_all: bool,
    sticky: bool,
) -> Option<Kind> {
    let anchor_start = pat.starts_with(b"^");
    if anchor_start {
        pat = &pat[1..];
    }
    let anchor_end = ends_with_unescaped_dollar(pat);
    if anchor_end {
        pat = &pat[..pat.len() - 1];
    }
    let steps = parse_steps(pat, icase, dot_all)?;
    if steps.is_empty() || !is_zero_backtrack(&steps) {
        return None;
    }
    if steps.len() == 1
        && let SeqStep::ClassRun { set, min, max } = steps[0]
    {
        if !anchor_start && !anchor_end && min == 1 && max == 1 {
            return Some(Kind::SingleChar { set, sticky });
        }
        return Some(Kind::CharClassRun {
            set,
            min,
            max,
            anchor_start,
            anchor_end,
            sticky,
            multiline,
        });
    }
    let first_set = if steps[0].min_len() > 0 {
        steps[0].first_set()
    } else {
        AsciiSet::default()
    };
    let min_len = steps.iter().map(SeqStep::min_len).sum();
    Some(Kind::DisjointSeq {
        steps: steps.into_boxed_slice(),
        first_set,
        min_len,
        anchor_start,
        anchor_end,
        sticky,
        multiline,
    })
}

fn ends_with_unescaped_dollar(pat: &[u8]) -> bool {
    if !pat.ends_with(b"$") {
        return false;
    }
    let mut slashes = 0usize;
    for &b in pat[..pat.len() - 1].iter().rev() {
        if b == b'\\' {
            slashes += 1;
        } else {
            break;
        }
    }
    slashes.is_multiple_of(2)
}

fn is_zero_backtrack(steps: &[SeqStep]) -> bool {
    for i in 0..steps.len().saturating_sub(1) {
        let next = &steps[i + 1];
        let (set, min, max) = match &steps[i] {
            SeqStep::ClassRun { set, min, max } => (*set, *min, *max),
            SeqStep::Group {
                first_set,
                min,
                max,
                ..
            } => (*first_set, *min, *max),
            SeqStep::Literal { .. } => continue,
        };
        if min == max {
            continue;
        }
        if next.min_len() == 0 && !matches!(next, SeqStep::Group { min: 0, .. }) {
            return false;
        }
        if !set.is_disjoint(&next.first_set()) {
            return false;
        }
    }
    true
}

fn parse_steps(pat: &[u8], icase: bool, dot_all: bool) -> Option<SmallVec<[SeqStep; 8]>> {
    let mut steps = SmallVec::<[SeqStep; 8]>::new();
    let mut i = 0;
    while i < pat.len() {
        if pat[i..].starts_with(b"(?:") {
            let end = find_group_end(pat, i + 3)?;
            let inner = parse_steps(&pat[i + 3..end], icase, dot_all)?;
            let (min, max, after_q) = parse_quantifier(pat, end + 1)?;
            i = after_q;
            push_group(&mut steps, inner, min, max)?;
            continue;
        }
        let (atom, next_i) = parse_atom(pat, i, icase, dot_all)?;
        let (min, max, after_q) = parse_quantifier(pat, next_i)?;
        i = after_q;
        push_step(&mut steps, atom, min, max, icase)?;
    }
    Some(steps)
}

fn find_group_end(pat: &[u8], mut i: usize) -> Option<usize> {
    let mut depth = 1usize;
    let mut in_class = false;
    while i < pat.len() {
        let b = pat[i];
        if b == b'\\' {
            i += 2;
            continue;
        }
        if in_class {
            if b == b']' {
                in_class = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'[' => in_class = true,
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

enum Atom {
    Byte(u8),
    Class(AsciiSet),
}

fn parse_atom(pat: &[u8], i: usize, icase: bool, dot_all: bool) -> Option<(Atom, usize)> {
    match pat[i] {
        b'^' | b'$' | b'|' | b'(' | b')' | b'*' | b'+' | b'?' | b'{' | b'}' => None,
        b'.' => Some((Atom::Class(AsciiSet::dot(dot_all)), i + 1)),
        b'[' => parse_bracket_class(pat, i + 1, icase),
        b'\\' => parse_escape_atom(pat, i + 1, icase),
        b => Some((Atom::Byte(b), i + 1)),
    }
}

fn parse_escape_atom(pat: &[u8], i: usize, icase: bool) -> Option<(Atom, usize)> {
    let b = *pat.get(i)?;
    let set = match b {
        b'd' => AsciiSet::digits(),
        b'D' => {
            let mut s = AsciiSet::digits();
            s.invert_ascii();
            s
        }
        b'w' => AsciiSet::word(),
        b'W' => {
            let mut s = AsciiSet::word();
            s.invert_ascii();
            s
        }
        b's' => AsciiSet::space(),
        b'S' => {
            let mut s = AsciiSet::space();
            s.invert_ascii();
            s
        }
        _ => {
            let decoded = decode_simple_escape(b)?;
            let _ = icase;
            return Some((Atom::Byte(decoded), i + 1));
        }
    };
    Some((Atom::Class(set), i + 1))
}

fn parse_bracket_class(pat: &[u8], mut i: usize, icase: bool) -> Option<(Atom, usize)> {
    let negated = pat.get(i) == Some(&b'^');
    if negated {
        i += 1;
    }
    let mut set = AsciiSet::default();
    let mut prev: Option<u8> = None;
    let mut in_range = false;
    while i < pat.len() {
        let b = pat[i];
        if b == b']' && !in_range {
            if negated {
                set.invert_ascii();
            }
            return Some((Atom::Class(set), i + 1));
        }
        if b == b'-' && prev.is_some() && !in_range && pat.get(i + 1) != Some(&b']') {
            in_range = true;
            i += 1;
            continue;
        }
        let (ch, next_i) = parse_class_item(pat, i, &mut set)?;
        i = next_i;
        if in_range {
            let lo = prev?;
            let hi = ch?;
            if lo > hi {
                return None;
            }
            set.insert_range(lo, hi, icase);
            prev = None;
            in_range = false;
        } else if let Some(c) = ch {
            set.insert_icase(c, icase);
            prev = Some(c);
        } else {
            prev = None;
        }
    }
    None
}

fn parse_class_item(pat: &[u8], i: usize, set: &mut AsciiSet) -> Option<(Option<u8>, usize)> {
    if pat[i] != b'\\' {
        return Some((Some(pat[i]), i + 1));
    }
    let b = *pat.get(i + 1)?;
    match b {
        b'd' => set.union(AsciiSet::digits()),
        b'w' => set.union(AsciiSet::word()),
        b's' => set.union(AsciiSet::space()),
        b'D' | b'W' | b'S' => return None,
        _ => return Some((Some(decode_simple_escape(b)?), i + 2)),
    }
    Some((None, i + 2))
}

fn parse_quantifier(pat: &[u8], i: usize) -> Option<(u32, u32, usize)> {
    let Some(&b) = pat.get(i) else {
        return Some((1, 1, i));
    };
    let (min, max, next) = match b {
        b'*' => (0, u32::MAX, i + 1),
        b'+' => (1, u32::MAX, i + 1),
        b'?' => (0, 1, i + 1),
        b'{' => parse_brace_quantifier(pat, i + 1)?,
        _ => return Some((1, 1, i)),
    };
    if pat.get(next) == Some(&b'?') {
        return None;
    }
    Some((min, max, next))
}

fn parse_brace_quantifier(pat: &[u8], mut i: usize) -> Option<(u32, u32, usize)> {
    let (min, next) = parse_u32(pat, i)?;
    i = next;
    match *pat.get(i)? {
        b'}' => Some((min, min, i + 1)),
        b',' => {
            i += 1;
            if pat.get(i) == Some(&b'}') {
                return Some((min, u32::MAX, i + 1));
            }
            let (max, end) = parse_u32(pat, i)?;
            if pat.get(end) != Some(&b'}') || max < min {
                return None;
            }
            Some((min, max, end + 1))
        }
        _ => None,
    }
}

fn parse_u32(pat: &[u8], mut i: usize) -> Option<(u32, usize)> {
    let start = i;
    let mut v = 0u32;
    while let Some(&b) = pat.get(i) {
        if !b.is_ascii_digit() {
            break;
        }
        v = v.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
        i += 1;
    }
    (i > start).then_some((v, i))
}

fn seq_first_set(steps: &[SeqStep]) -> AsciiSet {
    let mut set = AsciiSet::default();
    for step in steps {
        set.union(step.first_set());
        if step.min_len() > 0 {
            break;
        }
    }
    set
}

fn push_group(
    steps: &mut SmallVec<[SeqStep; 8]>,
    inner: SmallVec<[SeqStep; 8]>,
    min: u32,
    max: u32,
) -> Option<()> {
    if inner.is_empty() {
        return None;
    }
    if min == max {
        if min != 1 {
            return None;
        }
        for step in inner {
            steps.push(step);
            if steps.len() > 8 {
                return None;
            }
        }
        return Some(());
    }
    if !is_zero_backtrack(&inner) {
        return None;
    }
    let min_len: usize = inner.iter().map(SeqStep::min_len).sum();
    if min_len == 0 {
        return None;
    }
    let first_set = seq_first_set(&inner);
    steps.push(SeqStep::Group {
        steps: inner.into_boxed_slice(),
        first_set,
        min_len,
        min,
        max,
    });
    (steps.len() <= 8).then_some(())
}

fn push_step(
    steps: &mut SmallVec<[SeqStep; 8]>,
    atom: Atom,
    min: u32,
    max: u32,
    icase: bool,
) -> Option<()> {
    match atom {
        Atom::Byte(b) if min == 1 && max == 1 => {
            if let Some(SeqStep::Literal { bytes, .. }) = steps.last_mut()
                && bytes.len() < 8
            {
                bytes.push(b);
                return Some(());
            }
            let mut bytes = SmallVec::new();
            bytes.push(b);
            steps.push(SeqStep::Literal { bytes, icase });
        }
        Atom::Byte(b) => {
            let mut set = AsciiSet::default();
            set.insert_icase(b, icase);
            steps.push(SeqStep::ClassRun { set, min, max });
        }
        Atom::Class(set) => {
            if set.is_empty() {
                return None;
            }
            steps.push(SeqStep::ClassRun { set, min, max });
        }
    }
    (steps.len() <= 8).then_some(())
}
