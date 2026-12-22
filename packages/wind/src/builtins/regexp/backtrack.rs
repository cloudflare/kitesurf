// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Small backtracking engine used when duplicate named groups need dynamic backrefs.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use super::super::regexp_cache::RegExpMatch;
use crate::heap::Heap;
use crate::parser::RegExpFlags;
use crate::value::StringId;

const MAX_REPEAT: u32 = 64;
const MAX_OWN_REGEX_INSTS: usize = 65_536;

const FLAG_HAS_INDICES: u16 = RegExpFlags::HAS_INDICES;
const FLAG_IGNORE_CASE: u16 = RegExpFlags::IGNORE_CASE;
const FLAG_MULTILINE: u16 = RegExpFlags::MULTILINE;
const FLAG_DOT_ALL: u16 = RegExpFlags::DOT_ALL;
const FLAG_UNICODE: u16 = RegExpFlags::UNICODE;
const FLAG_UNICODE_SETS: u16 = RegExpFlags::UNICODE_SETS;
const FLAG_STICKY: u16 = RegExpFlags::STICKY;

/// A parsed pattern with a backtracking program for duplicate named backrefs.
#[derive(Debug)]
pub struct OwnRegex {
    insts: Vec<Inst>,
    group_count: usize,
    named_groups: Rc<[(Box<str>, u32)]>,
    flags: RegExpFlags,
}

#[derive(Debug, Clone)]
enum Inst {
    Char(u16),
    Any,
    Start,
    End,
    SaveStart(usize),
    SaveEnd(usize),
    Clear(usize, usize),
    Split(usize, usize),
    Jmp(usize),
    Backref(Vec<usize>),
    Match,
}

#[derive(Debug)]
enum Node {
    Empty,
    Char(u16),
    Any,
    Start,
    End,
    Sequence(Vec<Node>),
    Alt(Vec<Node>),
    Group {
        index: Option<usize>,
        body: Box<Node>,
    },
    Quantifier {
        body: Box<Node>,
        min: u32,
        max: Option<u32>,
        greedy: bool,
        clear: Option<(usize, usize)>,
    },
    Backref(String),
}

impl OwnRegex {
    /// Parses a pattern and compiles it; returns `None` for syntax it does not handle.
    pub fn compile(units: &[u16], flags: RegExpFlags) -> Option<Self> {
        if flags.0 & (FLAG_UNICODE | FLAG_UNICODE_SETS | FLAG_IGNORE_CASE) != 0 {
            return None;
        }
        let mut parser = Parser {
            units,
            pos: 0,
            groups: 0,
            named: Vec::new(),
        };
        let root = parser.parse_pattern()?;
        if parser.pos != units.len() {
            return None;
        }
        let mut lookup: HashMap<&str, Vec<usize>> = HashMap::new();
        for (name, index) in &parser.named {
            lookup
                .entry(name.as_str())
                .or_default()
                .push(*index as usize);
        }
        let mut compiler = Compiler { insts: Vec::new() };
        compiler.emit(&root, &lookup)?;
        compiler.push(Inst::Match)?;
        let named_groups: Vec<(Box<str>, u32)> = parser
            .named
            .into_iter()
            .map(|(name, index)| (name.into_boxed_str(), index))
            .collect();
        Some(Self {
            insts: compiler.insts,
            group_count: parser.groups,
            named_groups: named_groups.into(),
            flags,
        })
    }

    /// Matches a heap string, returning UTF-16 indexed spans.
    #[allow(dead_code)]
    pub fn exec_heap(&self, heap: &mut Heap, input: StringId, start: u32) -> Option<RegExpMatch> {
        self.exec_heap_budget(heap, input, start, u64::MAX).0
    }

    /// Matches within `budget` steps, returning the match, steps spent, and exhaustion.
    pub fn exec_heap_budget(
        &self,
        heap: &mut Heap,
        input: StringId,
        start: u32,
        budget: u64,
    ) -> (Option<RegExpMatch>, u64, bool) {
        let units = heap.strings.code_units(input);
        let Ok(start_index) = usize::try_from(start) else {
            return (None, 0, false);
        };
        if start_index > units.len() {
            return (None, 0, false);
        }
        let mut remaining = budget;
        let mut used = 0u64;
        let end = if self.flags.0 & FLAG_STICKY != 0 {
            start_index
        } else {
            units.len()
        };
        for candidate in start_index..=end {
            let (matched, spent, exhausted) = self.run_at(&units, candidate, remaining);
            used = used.saturating_add(spent);
            remaining = remaining.saturating_sub(spent);
            if let Some(matched) = matched {
                return (Some(matched), used, false);
            }
            if exhausted {
                return (None, used, true);
            }
        }
        (None, used, false)
    }

    fn run_at(
        &self,
        input: &[u16],
        initial_pos: usize,
        budget: u64,
    ) -> (Option<RegExpMatch>, u64, bool) {
        let len = input.len();
        let multiline = self.flags.0 & FLAG_MULTILINE != 0;
        let dot_all = self.flags.0 & FLAG_DOT_ALL != 0;
        let mut caps: Vec<Option<(usize, usize)>> = vec![None; self.group_count];
        let mut trail: Vec<(usize, Option<(usize, usize)>)> = Vec::new();
        let mut choices: Vec<Choice> = Vec::new();
        let mut pc = 0usize;
        let mut pos = initial_pos;
        let mut remaining = budget;
        let mut used = 0u64;
        loop {
            if remaining == 0 {
                return (None, used, true);
            }
            remaining -= 1;
            used += 1;
            let Some(inst) = self.insts.get(pc) else {
                return (None, used, false);
            };
            let inst = inst.clone();
            let mut ok = true;
            match inst {
                Inst::Char(expected) => {
                    if pos < len && input[pos] == expected {
                        pos += 1;
                        pc += 1;
                    } else {
                        ok = false;
                    }
                }
                Inst::Any => {
                    if pos < len && (dot_all || !is_line_terminator(input[pos])) {
                        pos += 1;
                        pc += 1;
                    } else {
                        ok = false;
                    }
                }
                Inst::Start => {
                    if pos == 0 || (multiline && is_line_terminator(input[pos - 1])) {
                        pc += 1;
                    } else {
                        ok = false;
                    }
                }
                Inst::End => {
                    if pos == len || (multiline && is_line_terminator(input[pos])) {
                        pc += 1;
                    } else {
                        ok = false;
                    }
                }
                Inst::SaveStart(group) => {
                    let slot = group - 1;
                    trail.push((slot, caps[slot]));
                    caps[slot] = Some((pos, pos));
                    pc += 1;
                }
                Inst::SaveEnd(group) => {
                    let slot = group - 1;
                    let old = caps[slot];
                    trail.push((slot, old));
                    if let Some((begin, _)) = old {
                        caps[slot] = Some((begin, pos));
                    }
                    pc += 1;
                }
                Inst::Clear(first, last) => {
                    let extra = (last - first) as u64;
                    if remaining < extra {
                        return (None, used.saturating_add(remaining), true);
                    }
                    remaining -= extra;
                    used += extra;
                    for group in first..=last {
                        let slot = group - 1;
                        if caps[slot].is_some() {
                            trail.push((slot, caps[slot]));
                            caps[slot] = None;
                        }
                    }
                    pc += 1;
                }
                Inst::Split(first, second) => {
                    choices.push(Choice {
                        pc: second,
                        pos,
                        trail_len: trail.len(),
                    });
                    pc = first;
                }
                Inst::Jmp(target) => pc = target,
                Inst::Backref(groups) => {
                    let captured = groups
                        .iter()
                        .find_map(|&group| caps.get(group - 1).copied().flatten());
                    if let Some((begin, end)) = captured {
                        let end = if end == usize::MAX { begin } else { end };
                        let text = &input[begin.min(len)..end.min(len)];
                        let extra = text.len() as u64 / 8;
                        if remaining < extra {
                            return (None, used.saturating_add(remaining), true);
                        }
                        remaining -= extra;
                        used += extra;
                        if text.is_empty() {
                            pc += 1;
                        } else if pos + text.len() <= len && input[pos..pos + text.len()] == *text {
                            pos += text.len();
                            pc += 1;
                        } else {
                            ok = false;
                        }
                    } else {
                        pc += 1;
                    }
                }
                Inst::Match => {
                    return (Some(self.build_match(initial_pos, pos, caps)), used, false);
                }
            }
            if !ok {
                let Some(choice) = choices.pop() else {
                    return (None, used, false);
                };
                let restored = trail.len().saturating_sub(choice.trail_len) as u64;
                let cost = 1 + restored;
                if remaining < cost {
                    return (None, used.saturating_add(remaining), true);
                }
                remaining -= cost;
                used += cost;
                while trail.len() > choice.trail_len {
                    let (slot, old) = trail.pop().expect("trail length");
                    caps[slot] = old;
                }
                pc = choice.pc;
                pos = choice.pos;
            }
        }
    }

    fn build_match(
        &self,
        start: usize,
        end: usize,
        caps: Vec<Option<(usize, usize)>>,
    ) -> RegExpMatch {
        let range = start as u32..end as u32;
        let captures: Vec<Option<Range<u32>>> = caps
            .into_iter()
            .map(|capture| capture.map(|(begin, finish)| begin as u32..finish as u32))
            .collect();
        let indices = if self.flags.0 & FLAG_HAS_INDICES != 0 {
            let mut spans = Vec::with_capacity(captures.len() + 1);
            spans.push(Some(range.clone()));
            spans.extend(captures.iter().cloned());
            Some(spans.into_boxed_slice())
        } else {
            None
        };
        RegExpMatch {
            range,
            captures,
            named_groups: Rc::clone(&self.named_groups),
            indices,
        }
    }
}

struct Choice {
    pc: usize,
    pos: usize,
    trail_len: usize,
}

fn is_line_terminator(unit: u16) -> bool {
    matches!(unit, 0x000A | 0x000D | 0x2028 | 0x2029)
}

struct Parser<'a> {
    units: &'a [u16],
    pos: usize,
    groups: usize,
    named: Vec<(String, u32)>,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u16> {
        self.units.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<u16> {
        let unit = self.peek()?;
        self.pos += 1;
        Some(unit)
    }

    fn parse_pattern(&mut self) -> Option<Node> {
        let node = self.parse_alt()?;
        if self.pos != self.units.len() {
            return None;
        }
        Some(node)
    }

    fn parse_alt(&mut self) -> Option<Node> {
        let mut alternatives = Vec::new();
        loop {
            alternatives.push(self.parse_seq()?);
            if self.peek() != Some(u16::from(b'|')) {
                break;
            }
            self.pos += 1;
        }
        if alternatives.len() == 1 {
            return alternatives.pop();
        }
        Some(Node::Alt(alternatives))
    }

    fn parse_seq(&mut self) -> Option<Node> {
        let mut items = Vec::new();
        while let Some(unit) = self.peek() {
            if unit == u16::from(b'|') || unit == u16::from(b')') {
                break;
            }
            items.push(self.parse_term()?);
        }
        match items.len() {
            0 => Some(Node::Empty),
            1 => items.pop(),
            _ => Some(Node::Sequence(items)),
        }
    }

    fn parse_term(&mut self) -> Option<Node> {
        let first_group = self.groups + 1;
        let atom = self.parse_atom()?;
        let last_group = self.groups;
        let Some(next_unit) = self.peek() else {
            return Some(atom);
        };
        let quantifier = match next_unit {
            unit if unit == u16::from(b'*') => {
                self.pos += 1;
                (0, None)
            }
            unit if unit == u16::from(b'+') => {
                self.pos += 1;
                (1, None)
            }
            unit if unit == u16::from(b'?') => {
                self.pos += 1;
                (0, Some(1))
            }
            unit if unit == u16::from(b'{') => self.parse_braces()?,
            _ => return Some(atom),
        };
        let greedy = if self.peek() == Some(u16::from(b'?')) {
            self.pos += 1;
            false
        } else {
            true
        };
        let (min, max) = quantifier;
        if max.is_some_and(|max| max < min) {
            return None;
        }
        let clear = if first_group <= last_group {
            Some((first_group, last_group))
        } else {
            None
        };
        Some(Node::Quantifier {
            body: Box::new(atom),
            min,
            max,
            greedy,
            clear,
        })
    }

    fn parse_braces(&mut self) -> Option<(u32, Option<u32>)> {
        self.pos += 1;
        let min = self.parse_decimal()?;
        if min > MAX_REPEAT {
            return None;
        }
        if self.peek() == Some(u16::from(b'}')) {
            self.pos += 1;
            return Some((min, Some(min)));
        }
        if self.peek() != Some(u16::from(b',')) {
            return None;
        }
        self.pos += 1;
        if self.peek() == Some(u16::from(b'}')) {
            self.pos += 1;
            return Some((min, None));
        }
        let max = self.parse_decimal()?;
        if max > MAX_REPEAT || self.peek() != Some(u16::from(b'}')) {
            return None;
        }
        self.pos += 1;
        Some((min, Some(max)))
    }

    fn parse_decimal(&mut self) -> Option<u32> {
        let mut value = 0u32;
        let mut digits = 0u8;
        while let Some(unit) = self.peek() {
            if !(u16::from(b'0')..=u16::from(b'9')).contains(&unit) {
                break;
            }
            digits = digits.checked_add(1)?;
            if digits > 3 {
                return None;
            }
            value = value * 10 + u32::from(unit - u16::from(b'0'));
            self.pos += 1;
        }
        (digits > 0).then_some(value)
    }

    fn parse_atom(&mut self) -> Option<Node> {
        let unit = self.bump()?;
        match unit {
            unit if unit == u16::from(b'^') => Some(Node::Start),
            unit if unit == u16::from(b'$') => Some(Node::End),
            unit if unit == u16::from(b'.') => Some(Node::Any),
            unit if unit == u16::from(b'(') => self.parse_group(),
            unit if unit == u16::from(b'\\') => self.parse_escape(),
            unit if unit == u16::from(b'[')
                || unit == u16::from(b'*')
                || unit == u16::from(b'+')
                || unit == u16::from(b'?')
                || unit == u16::from(b'{')
                || unit == u16::from(b')') =>
            {
                None
            }
            other => Some(Node::Char(other)),
        }
    }

    fn parse_group(&mut self) -> Option<Node> {
        if self.peek() != Some(u16::from(b'?')) {
            self.groups += 1;
            let index = self.groups;
            let body = self.parse_alt()?;
            if self.bump() != Some(u16::from(b')')) {
                return None;
            }
            return Some(Node::Group {
                index: Some(index),
                body: Box::new(body),
            });
        }
        self.pos += 1;
        match self.bump()? {
            unit if unit == u16::from(b':') => {
                let body = self.parse_alt()?;
                if self.bump() != Some(u16::from(b')')) {
                    return None;
                }
                Some(Node::Group {
                    index: None,
                    body: Box::new(body),
                })
            }
            unit if unit == u16::from(b'<') => {
                if matches!(self.peek(), Some(u) if u == u16::from(b'=') || u == u16::from(b'!')) {
                    return None;
                }
                let (name, next) = super::engine::read_group_name(self.units, self.pos);
                let name = name?;
                self.pos = next;
                self.groups += 1;
                let index = self.groups;
                self.named.push((name, index as u32));
                let body = self.parse_alt()?;
                if self.bump() != Some(u16::from(b')')) {
                    return None;
                }
                Some(Node::Group {
                    index: Some(index),
                    body: Box::new(body),
                })
            }
            _ => None,
        }
    }

    fn parse_escape(&mut self) -> Option<Node> {
        if self.peek() == Some(u16::from(b'k'))
            && self.units.get(self.pos + 1) == Some(&u16::from(b'<'))
        {
            let (name, next) = super::engine::read_group_name(self.units, self.pos + 2);
            let name = name?;
            self.pos = next;
            return Some(Node::Backref(name));
        }
        None
    }
}

struct Compiler {
    insts: Vec<Inst>,
}

impl Compiler {
    fn push(&mut self, inst: Inst) -> Option<()> {
        if self.insts.len() >= MAX_OWN_REGEX_INSTS {
            return None;
        }
        self.insts.push(inst);
        Some(())
    }

    fn emit(&mut self, node: &Node, lookup: &HashMap<&str, Vec<usize>>) -> Option<()> {
        match node {
            Node::Empty => {}
            Node::Char(unit) => self.push(Inst::Char(*unit))?,
            Node::Any => self.push(Inst::Any)?,
            Node::Start => self.push(Inst::Start)?,
            Node::End => self.push(Inst::End)?,
            Node::Sequence(items) => {
                for item in items {
                    self.emit(item, lookup)?;
                }
            }
            Node::Alt(alternatives) => {
                let mut jumps = Vec::new();
                for (index, alternative) in alternatives.iter().enumerate() {
                    if index + 1 == alternatives.len() {
                        self.emit(alternative, lookup)?;
                        break;
                    }
                    let split = self.insts.len();
                    self.push(Inst::Split(0, 0))?;
                    let first = self.insts.len();
                    self.emit(alternative, lookup)?;
                    let jump = self.insts.len();
                    self.push(Inst::Jmp(0))?;
                    jumps.push(jump);
                    let second = self.insts.len();
                    self.insts[split] = Inst::Split(first, second);
                }
                let end = self.insts.len();
                for jump in jumps {
                    self.insts[jump] = Inst::Jmp(end);
                }
            }
            Node::Group { index, body } => {
                if let Some(group) = index {
                    self.push(Inst::SaveStart(*group))?;
                }
                self.emit(body, lookup)?;
                if let Some(group) = index {
                    self.push(Inst::SaveEnd(*group))?;
                }
            }
            Node::Quantifier {
                body,
                min,
                max,
                greedy,
                clear,
            } => {
                if *min > MAX_REPEAT || max.is_some_and(|max| max > MAX_REPEAT) {
                    return None;
                }
                for _ in 0..*min {
                    self.emit_clear(*clear)?;
                    self.emit(body, lookup)?;
                }
                match max {
                    Some(max) => {
                        for _ in *min..*max {
                            let split = self.insts.len();
                            self.push(Inst::Split(0, 0))?;
                            let body_start = self.insts.len();
                            self.emit_clear(*clear)?;
                            self.emit(body, lookup)?;
                            let after = self.insts.len();
                            self.insts[split] = if *greedy {
                                Inst::Split(body_start, after)
                            } else {
                                Inst::Split(after, body_start)
                            };
                        }
                    }
                    None => {
                        let loop_start = self.insts.len();
                        self.push(Inst::Split(0, 0))?;
                        let body_start = self.insts.len();
                        self.emit_clear(*clear)?;
                        self.emit(body, lookup)?;
                        self.push(Inst::Jmp(loop_start))?;
                        let after = self.insts.len();
                        self.insts[loop_start] = if *greedy {
                            Inst::Split(body_start, after)
                        } else {
                            Inst::Split(after, body_start)
                        };
                    }
                }
            }
            Node::Backref(name) => {
                let groups = lookup.get(name.as_str())?;
                self.push(Inst::Backref(groups.clone()))?;
            }
        }
        Some(())
    }

    fn emit_clear(&mut self, clear: Option<(usize, usize)>) -> Option<()> {
        if let Some((first, last)) = clear {
            self.push(Inst::Clear(first, last))?;
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_repeat_expansion_hits_instruction_budget() {
        let pattern = "(((a{64}){64}){64}){64}(?:(?<x>a)|(?<x>b))\\k<x>";
        let units: Vec<u16> = pattern.encode_utf16().collect();
        assert!(OwnRegex::compile(&units, RegExpFlags(0)).is_none());
    }
}
