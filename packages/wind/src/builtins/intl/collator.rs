// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Locale-sensitive string comparison and case mapping.

use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

use crate::builtins::intl::{
    BRAND_COLLATOR, DEFAULT_LOCALE, brand_state, canonicalize_locale_list, get_global_value,
    make_bound_function, split_fields,
};
use crate::builtins::object::add_accessor;
use crate::builtins::string_ops;
use crate::builtins::{R, arg, err, method, to_str, to_text, with_roots};
use crate::error::{ErrorKind, JsError};
use crate::heap::Heap;
use crate::host::HostHooks;
use crate::value::{StringId, Value};
use crate::vm::Vm;

const COLLATOR_SLOT: &str = "__ks_intl_collator";

pub(crate) enum TieBreak {
    Variant,
    Plain,
}

pub(crate) fn de_normalize(text: &str) -> String {
    icu_normalizer::DecomposingNormalizerBorrowed::new_nfd()
        .normalize(text)
        .into_owned()
}
pub(crate) fn is_mark(ch: char) -> bool {
    matches!(ch as u32, 0x300..=0x36F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}
pub(crate) fn strip_marks(text: &str) -> String {
    text.chars().filter(|ch| !is_mark(*ch)).collect()
}
pub(crate) fn strip_punctuation(text: &str) -> String {
    text.chars()
        .filter(|ch| ch.is_alphanumeric() || is_mark(*ch))
        .collect()
}
pub(crate) fn expand_umlauts(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            'ä' | 'Ä' => out.push_str("ae"),
            'ö' | 'Ö' => out.push_str("oe"),
            'ü' | 'Ü' => out.push_str("ue"),
            'ß' => out.push_str("ss"),
            other => out.push(other),
        }
    }
    out
}
pub(crate) fn primary_key(text: &str, config: &[String]) -> String {
    let mut raw = if config.get(2).map(String::as_str) == Some("true") {
        strip_punctuation(text)
    } else {
        text.to_owned()
    };
    let collation = config.get(3).map(String::as_str).unwrap_or("default");
    let usage = config.get(4).map(String::as_str).unwrap_or("sort");
    let language = config.get(6).map(String::as_str).unwrap_or("en");
    if collation == "phonebk" || (usage == "search" && language == "de") {
        raw = expand_umlauts(&raw);
    }
    strip_marks(&de_normalize(&raw)).to_lowercase()
}
pub(crate) fn compare_primary(a: &str, b: &str, numeric: bool) -> i32 {
    if !numeric {
        return match a.cmp(b) {
            core::cmp::Ordering::Less => -1,
            core::cmp::Ordering::Greater => 1,
            core::cmp::Ordering::Equal => 0,
        };
    }
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    let (mut i, mut j) = (0usize, 0usize);
    while i < ac.len() && j < bc.len() {
        if ac[i].is_ascii_digit() && bc[j].is_ascii_digit() {
            let mut i2 = i;
            while i2 < ac.len() && ac[i2].is_ascii_digit() {
                i2 += 1
            }
            let mut j2 = j;
            while j2 < bc.len() && bc[j2].is_ascii_digit() {
                j2 += 1
            }
            let an: u128 = ac[i..i2].iter().collect::<String>().parse().unwrap_or(0);
            let bn: u128 = bc[j..j2].iter().collect::<String>().parse().unwrap_or(0);
            if an != bn {
                return if an < bn { -1 } else { 1 };
            }
            i = i2;
            j = j2;
            continue;
        }
        if ac[i] != bc[j] {
            return if ac[i] < bc[j] { -1 } else { 1 };
        }
        i += 1;
        j += 1;
    }
    match i.cmp(&j) {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Greater => 1,
        core::cmp::Ordering::Equal => 0,
    }
}
fn variant_compare(a: &str, b: &str) -> i32 {
    let mut ai = a.chars();
    let mut bi = b.chars();
    loop {
        match (ai.next(), bi.next()) {
            (None, None) => return 0,
            (None, Some(_)) => return -1,
            (Some(_), None) => return 1,
            (Some(x), Some(y)) => {
                let lx = x.to_lowercase().next().unwrap_or(x);
                let ly = y.to_lowercase().next().unwrap_or(y);
                if lx != ly {
                    return if lx < ly { -1 } else { 1 };
                }
                let ux = x.is_uppercase();
                let uy = y.is_uppercase();
                if ux != uy {
                    return if ux { 1 } else { -1 };
                }
            }
        }
    }
}
/// Compares ASCII text by its letters and then by case, with lower case first.
/// The second result is the order when only case differs.
fn compare_ascii(a: &[u8], b: &[u8]) -> Option<(i32, i32)> {
    if !a.is_ascii() || !b.is_ascii() {
        return None;
    }
    let mut case = 0;
    for (&x, &y) in a.iter().zip(b) {
        if x == y {
            continue;
        }
        let (lower_x, lower_y) = (x.to_ascii_lowercase(), y.to_ascii_lowercase());
        if lower_x != lower_y {
            return Some((if lower_x < lower_y { -1 } else { 1 }, 0));
        }
        if case == 0 {
            case = if x.is_ascii_uppercase() { 1 } else { -1 };
        }
    }
    Some((a.len().cmp(&b.len()) as i32, case))
}
/// The order under the default locale and options, for text that is stored as ASCII.
fn compare_default(vm: &mut Vm, left: StringId, right: StringId) -> Option<i32> {
    let left = vm.heap.strings.as_latin1(left)?.to_vec();
    let (primary, case) = compare_ascii(&left, vm.heap.strings.as_latin1(right)?)?;
    Some(if primary == 0 { case } else { primary })
}
#[optimize(size)]
pub(crate) fn compare_strings_shared(
    a: &str,
    b: &str,
    config: &[String],
    fast_ascii: bool,
    tie_break: TieBreak,
) -> i32 {
    let sensitivity = config.get(1).map(String::as_str).unwrap_or("variant");
    let numeric = config.get(5).map(String::as_str) == Some("true");
    let ignores_punctuation = config.get(2).map(String::as_str) == Some("true");
    if fast_ascii
        && !numeric
        && !ignores_punctuation
        && sensitivity != "case"
        && let Some((primary, case)) = compare_ascii(a.as_bytes(), b.as_bytes())
    {
        return if primary == 0 && sensitivity == "variant" {
            case
        } else {
            primary
        };
    }
    let filtered_a;
    let filtered_b;
    let (a, b) = if config.get(2).map(String::as_str) == Some("true") {
        filtered_a = strip_punctuation(a);
        filtered_b = strip_punctuation(b);
        (filtered_a.as_str(), filtered_b.as_str())
    } else {
        (a, b)
    };
    let primary = compare_primary(&primary_key(a, config), &primary_key(b, config), numeric);
    if primary != 0 || sensitivity == "base" {
        return primary;
    }
    let an = de_normalize(a);
    let bn = de_normalize(b);
    if sensitivity == "accent" {
        return match an.to_lowercase().cmp(&bn.to_lowercase()) {
            core::cmp::Ordering::Less => -1,
            core::cmp::Ordering::Greater => 1,
            core::cmp::Ordering::Equal => 0,
        };
    }
    if sensitivity == "case" {
        let ac: String = strip_marks(&an)
            .chars()
            .map(|c| {
                if c.is_uppercase() {
                    'A'
                } else if c.is_lowercase() {
                    'a'
                } else {
                    c
                }
            })
            .collect();
        let bc: String = strip_marks(&bn)
            .chars()
            .map(|c| {
                if c.is_uppercase() {
                    'A'
                } else if c.is_lowercase() {
                    'a'
                } else {
                    c
                }
            })
            .collect();
        return match ac.cmp(&bc) {
            core::cmp::Ordering::Less => -1,
            core::cmp::Ordering::Greater => 1,
            core::cmp::Ordering::Equal => 0,
        };
    }
    match tie_break {
        TieBreak::Variant => variant_compare(&an, &bn),
        TieBreak::Plain => match an.cmp(&bn) {
            core::cmp::Ordering::Less => -1,
            core::cmp::Ordering::Greater => 1,
            core::cmp::Ordering::Equal => 0,
        },
    }
}
fn compare_strings(a: &str, b: &str, config: &[String]) -> i32 {
    compare_strings_shared(a, b, config, true, TieBreak::Variant)
}
fn collator_compare_call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_COLLATOR)?;
    let config = split_fields(&state);
    let a = to_text(vm, host, arg(args, 0))?;
    let b = to_text(vm, host, arg(args, 1))?;
    Ok(Value::from_i32(compare_strings(&a, &b, &config)))
}
fn collator_compare_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let (id, _) = brand_state(vm, host, this, BRAND_COLLATOR)?;
    make_bound_function(vm, id, collator_compare_call, 2)
}
fn intrinsic_collator(vm: &mut Vm) -> Option<Value> {
    let atom = vm.atoms.intern(COLLATOR_SLOT);
    vm.hidden_global(atom)
}
fn s_locale_compare(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    if this.is_nullish() {
        return Err(err(
            ErrorKind::TypeError,
            "String method called on null or undefined",
        ));
    }
    with_roots(vm, |vm| {
        let left = to_str(vm, host, this)?;
        let left_value = Value::from_string(left);
        vm.root_temp(left_value);
        let right = to_str(vm, host, arg(args, 0))?;
        let right_value = Value::from_string(right);
        vm.root_temp(right_value);
        let locales = arg(args, 1);
        let options = arg(args, 2);
        vm.root_temp(locales);
        vm.root_temp(options);
        if locales.is_undefined()
            && options.is_undefined()
            && let Some(order) = compare_default(vm, left, right)
        {
            return Ok(Value::from_i32(order));
        }
        let ctor = intrinsic_collator(vm)
            .ok_or_else(|| err(ErrorKind::InternalError, "Collator is missing"))?;
        vm.root_temp(ctor);
        let collator = crate::vm::construct_value_inner(vm, host, ctor, &[locales, options])?;
        vm.root_temp(collator);
        let compare_atom = vm.atoms.intern("compare");
        let compare = crate::vm::get_property(vm, &mut *host, collator, compare_atom)?;
        vm.root_temp(compare);
        vm.call_value(compare, collator, &[left_value, right_value], &mut *host)
    })
}

#[derive(Clone, Copy)]
enum Piece {
    Scalar(char),
    Lone(u16),
}
fn decode_pieces(units: &[u16]) -> Vec<Piece> {
    let mut out = Vec::with_capacity(units.len());
    let mut index = 0usize;
    while index < units.len() {
        match char::decode_utf16(units[index..].iter().copied()).next() {
            Some(Ok(ch)) => {
                out.push(Piece::Scalar(ch));
                index += ch.len_utf16();
            }
            _ => {
                out.push(Piece::Lone(units[index]));
                index += 1;
            }
        }
    }
    out
}
fn push_char(out: &mut Vec<u16>, ch: char) {
    out.extend_from_slice(&ch.encode_utf16(&mut [0u16; 2])[..]);
}
fn push_piece(out: &mut Vec<u16>, piece: &Piece) {
    match piece {
        Piece::Scalar(ch) => push_char(out, *ch),
        Piece::Lone(unit) => out.push(*unit),
    }
}
fn push_mapped(out: &mut Vec<u16>, piece: &Piece, lower: bool) {
    match piece {
        Piece::Scalar(ch) => {
            if lower {
                for mapped in ch.to_lowercase() {
                    push_char(out, mapped);
                }
            } else {
                for mapped in ch.to_uppercase() {
                    push_char(out, mapped);
                }
            }
        }
        Piece::Lone(unit) => out.push(*unit),
    }
}
fn combining_class(ch: char) -> u8 {
    use icu_properties::props::CanonicalCombiningClass;
    use icu_properties::CodePointMapData;
    CodePointMapData::<CanonicalCombiningClass>::new().get(ch).0
}
fn is_soft_dotted(ch: char) -> bool {
    icu_properties::CodePointSetData::new::<icu_properties::props::SoftDotted>().contains(ch)
}
fn lower_lithuanian(pieces: &[Piece], index: usize, out: &mut Vec<u16>) -> Option<usize> {
    let Piece::Scalar(ch) = pieces.get(index).copied()? else {
        return None;
    };
    let precomposed = match ch {
        '\u{00CC}' => Some("i\u{0307}\u{0300}"),
        '\u{00CD}' => Some("i\u{0307}\u{0301}"),
        '\u{0128}' => Some("i\u{0307}\u{0303}"),
        _ => None,
    };
    if let Some(text) = precomposed {
        out.extend_from_slice(&text.encode_utf16().collect::<Vec<u16>>());
        return Some(index + 1);
    }
    if !matches!(ch, 'I' | 'J' | '\u{012E}') {
        return None;
    }
    let base = match ch {
        'I' => 'i',
        'J' => 'j',
        _ => '\u{012F}',
    };
    push_char(out, base);
    let mut probe = index + 1;
    let mut has_above = false;
    while let Some(Piece::Scalar(mark)) = pieces.get(probe).copied() {
        let cls = combining_class(mark);
        if cls == 0 {
            break;
        }
        has_above |= cls == 230;
        probe += 1;
    }
    if has_above {
        push_char(out, '\u{0307}');
    }
    Some(index + 1)
}
fn lower_turkic(pieces: &[Piece], index: usize, out: &mut Vec<u16>) -> Option<usize> {
    let Piece::Scalar(ch) = pieces.get(index).copied()? else {
        return None;
    };
    match ch {
        '\u{0130}' => {
            push_char(out, 'i');
            Some(index + 1)
        }
        'I' => {
            let mut probe = index + 1;
            while let Some(Piece::Scalar(mark)) = pieces.get(probe).copied()
                && combining_class(mark) == 220
            {
                probe += 1;
            }
            if matches!(pieces.get(probe).copied(), Some(Piece::Scalar('\u{0307}'))) {
                push_char(out, 'i');
                for piece in &pieces[index + 1..probe] {
                    push_piece(out, piece);
                }
                Some(probe + 1)
            } else {
                push_char(out, '\u{0131}');
                Some(index + 1)
            }
        }
        _ => None,
    }
}
fn lower_locale(units: &[u16], language: &str) -> Option<Vec<u16>> {
    if !matches!(language, "tr" | "az" | "lt") {
        return None;
    }
    let pieces = decode_pieces(units);
    let mut out = Vec::with_capacity(units.len());
    let mut index = 0usize;
    while index < pieces.len() {
        let transformed = if language == "lt" {
            lower_lithuanian(&pieces, index, &mut out)
        } else {
            lower_turkic(&pieces, index, &mut out)
        };
        if let Some(next) = transformed {
            index = next;
            continue;
        }
        push_mapped(&mut out, &pieces[index], true);
        index += 1;
    }
    Some(out)
}
fn upper_locale(units: &[u16], language: &str) -> Option<Vec<u16>> {
    if !matches!(language, "tr" | "az" | "lt") {
        return None;
    }
    let pieces = decode_pieces(units);
    let mut out = Vec::with_capacity(units.len());
    if language == "lt" {
        let mut last_base: Option<char> = None;
        for piece in &pieces {
            if let Piece::Scalar('\u{0307}') = piece {
                if !last_base.is_some_and(is_soft_dotted) {
                    push_piece(&mut out, piece);
                }
                continue;
            }
            if let Piece::Scalar(ch) = piece
                && combining_class(*ch) == 0
            {
                last_base = Some(*ch);
            }
            push_mapped(&mut out, piece, false);
        }
        return Some(out);
    }
    for piece in &pieces {
        if let Piece::Scalar(ch) = piece
            && *ch == 'i'
        {
            push_char(&mut out, '\u{0130}');
            continue;
        }
        if let Piece::Scalar(ch) = piece
            && *ch == '\u{0131}'
        {
            push_char(&mut out, 'I');
            continue;
        }
        push_mapped(&mut out, piece, false);
    }
    Some(out)
}
fn units_of(heap: &mut Heap, id: StringId) -> Result<Vec<u16>, JsError> {
    if let Some(bytes) = heap.strings.try_as_latin1(id)? {
        Ok(bytes.iter().map(|&byte| u16::from(byte)).collect())
    } else {
        heap.strings.try_code_units(id)
    }
}
fn locale_case(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    lower: bool,
) -> R<Value> {
    if this.is_nullish() {
        return Err(err(
            ErrorKind::TypeError,
            "String method called on null or undefined",
        ));
    }
    let id = if let Some(id) = this.as_string() {
        id
    } else {
        to_str(vm, host, this)?
    };
    let requested = with_roots(vm, |vm| {
        vm.root_temp(Value::from_string(id));
        canonicalize_locale_list(vm, host, arg(args, 0))
    })?;
    let locale = requested
        .first()
        .cloned()
        .unwrap_or_else(|| DEFAULT_LOCALE.to_owned());
    let language = locale.split('-').next().unwrap_or("en");
    let units = units_of(&mut vm.heap, id)?;
    let mapped = if lower {
        lower_locale(&units, language)
    } else {
        upper_locale(&units, language)
    };
    let result = match mapped {
        Some(out) => vm.heap.strings.intern_utf16(&out),
        None if lower => string_ops::to_lower_case(&mut vm.heap, id)?,
        None => string_ops::to_upper_case(&mut vm.heap, id)?,
    };
    Ok(Value::from_string(result))
}
fn s_locale_lower(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    locale_case(vm, host, this, args, true)
}
fn s_locale_upper(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    locale_case(vm, host, this, args, false)
}
#[inline(never)]
pub(super) fn install(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: Value) {
    method(vm, host, proto, "localeCompare", s_locale_compare);
    method(vm, host, proto, "toLocaleLowerCase", s_locale_lower);
    method(vm, host, proto, "toLocaleUpperCase", s_locale_upper);
    let Some(intl) = get_global_value(vm, "Intl") else {
        return;
    };
    let collator_atom = vm.atoms.intern("Collator");
    let Ok(collator) = crate::vm::get_property(vm, host, intl, collator_atom) else {
        return;
    };
    if !collator.is_object() {
        return;
    }
    let atom = vm.atoms.intern(COLLATOR_SLOT);
    vm.declare_hidden(atom, collator);
    let proto_atom = crate::atom::Atom::PROTOTYPE;
    if let Ok(collator_proto) = crate::vm::get_property(vm, host, collator, proto_atom) {
        add_accessor(
            vm,
            collator_proto,
            "compare",
            Some(collator_compare_getter),
            None,
        );
    }
}

#[cfg(test)]
mod tests {
    use crate::Engine;

    #[test]
    fn locale_case_keeps_its_string_across_locale_getters() {
        let mut engine = Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        let atom = vm.intern("gc");
        let value = vm.register_native(atom, crate::builtins::error::gc_native);
        vm.declare_global(atom, value, true);
        let source = "var junk, text = { toString: function () { return String.fromCharCode(97, 98, 99); } }; \
                      var locales = { length: 1, get 0() { gc(); for (var i = 0; i < 64; i++) junk = 'j' + i; return 'en'; } }; \
                      String.prototype.toLocaleUpperCase.call(text, locales)";
        let out = engine.eval_script(source).expect("locale upper");
        assert_eq!(out, "ABC");
    }
}
