// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Formatted text together with where each part of it ends. Most callers only want the text,
//! so the parts become strings of their own only for `formatToParts` and the like.

use core::ops::Range;

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::builtins::number_ops::{INT_DIGITS, int_digits};
use crate::builtins::{R, make_array_owned, with_roots};
use crate::heap::{ObjHeader, ObjectKind, SlabClass};
use crate::shape::PropertyFlags;
use crate::value::Value;
use crate::vm::{Vm, atom_key_value, object_with};

/// The digits of a numbering system, or `None` for the ASCII ones.
/// Those are the default nearly everywhere, and text in them can be copied as it is.
pub(super) type Digits = Option<[char; 10]>;

/// Finds the digits of `system` among entries such as `arab=٠١٢٣٤٥٦٧٨٩`.
/// Systems without an entry use ASCII digits.
pub(super) fn digits_of(table: &str, system: &str) -> Digits {
    if system == "latn" {
        return None;
    }
    let mut entries = table.split(' ').filter_map(|entry| entry.split_once('='));
    let (_, digits) = entries.find(|&(name, _)| name == system)?;
    let mut list = ['0'; 10];
    let mut digits = digits.chars();
    for place in &mut list {
        *place = digits.next()?;
    }
    digits.next().is_none().then_some(list)
}

fn localize(ch: char, digits: &Digits) -> char {
    match (ch.to_digit(10), digits) {
        (Some(digit), Some(digits)) => digits[digit as usize],
        _ => ch,
    }
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct Parts {
    text: String,
    ends: SmallVec<[(&'static str, u32); 8]>,
}

impl Parts {
    /// Has room for most results, which would otherwise move several times as they grow.
    /// The default has none, because many lists of parts stay empty.
    pub(super) fn roomy() -> Self {
        Self {
            text: String::with_capacity(32),
            ends: SmallVec::new(),
        }
    }

    pub(super) fn push(&mut self, kind: &'static str, text: &str) {
        self.text.push_str(text);
        self.ends.push((kind, self.text.len() as u32));
    }

    /// Adds text whose ASCII digits have to become those of a numbering system.
    /// Everything else in it stays.
    pub(super) fn push_localized(&mut self, kind: &'static str, text: &str, digits: &Digits) {
        let chars = text.chars().map(|ch| localize(ch, digits));
        self.text.extend(chars);
        self.push(kind, "");
    }

    pub(super) fn push_ascii(&mut self, kind: &'static str, text: &[u8], digits: &Digits) {
        let chars = text.iter().map(|&byte| localize(char::from(byte), digits));
        self.text.extend(chars);
        self.push(kind, "");
    }

    /// Adds a number with at least `width` digits. Dates consist of small numbers, for which
    /// the machinery behind `format!` takes longer than everything else.
    pub(super) fn push_number(
        &mut self,
        kind: &'static str,
        value: i64,
        width: usize,
        digits: &Digits,
    ) {
        let mut buffer = [0; INT_DIGITS];
        let written = int_digits(value as i32, 10, &mut buffer);
        let zeros = core::iter::repeat_n(b'0', width.saturating_sub(written.len()));
        let bytes = zeros.chain(written.iter().copied());
        let chars = bytes.map(|byte| localize(char::from(byte), digits));
        self.text.extend(chars);
        self.push(kind, "");
    }

    pub(super) fn append(&mut self, other: &Self) {
        let start = self.text.len() as u32;
        self.text.push_str(&other.text);
        let ends = other.ends.iter().map(|&(kind, end)| (kind, start + end));
        self.ends.extend(ends);
    }

    pub(super) fn len(&self) -> usize {
        self.ends.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    pub(super) fn text(&self) -> &str {
        &self.text
    }

    pub(super) fn get(&self, index: usize) -> (&'static str, &str) {
        let start = match index {
            0 => 0,
            _ => self.ends[index - 1].1,
        };
        let (kind, end) = self.ends[index];
        (kind, &self.text[start as usize..end as usize])
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&'static str, &str)> {
        (0..self.len()).map(|index| self.get(index))
    }

    /// The text as a string of the page. Text that is all ASCII, which most is, can hand over
    /// its memory.
    #[inline(never)]
    pub(super) fn into_value(self, vm: &mut Vm) -> Value {
        let strings = &mut vm.heap.strings;
        Value::from_string(if self.text.is_ascii() {
            strings.adopt_latin1(self.text.into_bytes())
        } else {
            strings.intern_str(&self.text)
        })
    }

    pub(super) fn to_array(&self, vm: &mut Vm) -> R<Value> {
        to_array(vm, self, "source", &[])
    }
}

/// Parts of which some have one more property, such as `unit` or `source`.
/// A tag is the value of that property.
#[derive(Debug, Default)]
pub(super) struct TaggedParts {
    parts: Parts,
    tags: SmallVec<[Option<&'static str>; 8]>,
}

impl TaggedParts {
    pub(super) fn push(&mut self, kind: &'static str, text: &str, tag: Option<&'static str>) {
        self.parts.push(kind, text);
        self.tags.push(tag);
    }

    pub(super) fn copy(&mut self, from: &Parts, range: Range<usize>, tag: Option<&'static str>) {
        for index in range {
            let (kind, text) = from.get(index);
            self.push(kind, text, tag);
        }
    }

    /// Gives all parts that `write` adds the same tag.
    /// That saves the copy that `copy` would make of a list of parts.
    pub(super) fn write(&mut self, tag: Option<&'static str>, write: impl FnOnce(&mut Parts)) {
        write(&mut self.parts);
        self.tags.resize(self.parts.len(), tag);
    }

    pub(super) fn append(&mut self, other: &Self) {
        self.parts.append(&other.parts);
        self.tags.extend_from_slice(&other.tags);
    }

    pub(super) fn text(&self) -> &str {
        self.parts.text()
    }

    pub(super) fn into_value(self, vm: &mut Vm) -> Value {
        self.parts.into_value(vm)
    }

    pub(super) fn to_array(&self, vm: &mut Vm, name: &str) -> R<Value> {
        to_array(vm, &self.parts, name, &self.tags)
    }
}

/// A string for one of the engine's own words. Results repeat a few of them all the time, so
/// this returns the one that the heap keeps for the property of that name.
pub(super) fn constant(vm: &mut Vm, word: &str) -> Value {
    let atom = vm.atoms.intern(word);
    atom_key_value(vm, atom)
}

#[inline(never)]
fn to_array(vm: &mut Vm, parts: &Parts, name: &str, tags: &[Option<&'static str>]) -> R<Value> {
    let kind_name = vm.atoms.intern("type");
    let tag_name = vm.atoms.intern(name);
    with_roots(vm, |vm| {
        let mut objects = Vec::with_capacity(parts.len());
        for (index, (kind, text)) in parts.iter().enumerate() {
            let kind = constant(vm, kind);
            let text = crate::builtins::sval(vm, text);
            vm.root_temp(kind);
            vm.root_temp(text);
            let both = [(kind_name, kind), (Atom::VALUE, text)];
            let object = match tags.get(index).copied().flatten() {
                Some(tag) => {
                    let tag = constant(vm, tag);
                    vm.root_temp(tag);
                    part_object(vm, [both[0], both[1], (tag_name, tag)])
                }
                None => part_object(vm, both),
            };
            vm.root_temp(object);
            objects.push(object);
        }
        make_array_owned(vm, objects)
    })
}

fn part_object<const N: usize>(vm: &mut Vm, properties: [(Atom, Value); N]) -> Value {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = vm.intrinsics.object_proto;
    let flags = PropertyFlags::DEFAULT;
    Value::from_object(object_with(
        vm,
        SlabClass::Class2,
        header,
        flags,
        properties,
    ))
}
