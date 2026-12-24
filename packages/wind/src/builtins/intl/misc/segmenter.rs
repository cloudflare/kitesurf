// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.Segmenter` segmentation, iterators, and resolved options.

use super::super::{
    BRAND_SEGMENTER, DEFAULT_LOCALE, Host, INPUT_SLOT, STATE_SLOT, add_method, brand_state,
    canonicalize_locale_list, canonicalize_tag, finish_instance, get_option_enum, hidden_value,
    install_constructor, join_fields, make_array_owned, new_object, object_proto,
    options_object_strict, receiver_for_call, set_data_prop,
};
use super::{split_state, supported_locales_of_common};
use crate::atom::Atom;
use crate::builtins::symbol::SYMBOL_ITERATOR;
use crate::builtins::{FALSE, R, TRUE, arg, err, sval, to_num, to_str, with_roots};
use crate::error::ErrorKind;
use crate::shape::PropertyFlags;
use crate::value::{StringId, Value};
use crate::vm::Vm;

fn segmenter_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = receiver_for_call(vm, host, this, segmenter_ctor, "Segmenter", false)?;
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?;
    let options = options_object_strict(vm, arg(args, 1))?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let granularity = get_option_enum(
        vm,
        host,
        options,
        "granularity",
        &["grapheme", "word", "sentence"],
    )?
    .unwrap_or_else(|| "grapheme".to_owned());
    let requested = locales
        .iter()
        .find(|tag| tag.split('-').next() != Some("xyz"))
        .cloned()
        .unwrap_or_else(|| DEFAULT_LOCALE.to_owned());
    let parsed = canonicalize_tag(&requested).unwrap_or_default();
    let state = join_fields(&[
        super::super::resolved_locale_id(&parsed).to_string(),
        granularity,
    ]);
    finish_instance(vm, receiver, BRAND_SEGMENTER, &state)
}
fn is_combining(ch: char) -> bool {
    matches!(ch as u32,
        0x300..=0x36F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE00..=0xFE2F
        | 0x0E31 | 0x0E34..=0x0E3A | 0x0E47..=0x0E4E | 0x0EB1 | 0x0EB4..=0x0EBC | 0x0EC8..=0x0ECD
        | 0x0F71..=0x0F84 | 0x0F86..=0x0F87 | 0x0F8D..=0x0FBC | 0x1F3FB..=0x1F3FF
        | 0x1100..=0x11FF | 0xA960..=0xA97F | 0xD7B0..=0xD7FF)
}
fn is_regional_indicator(ch: char) -> bool {
    matches!(ch as u32, 0x1F1E6..=0x1F1FF)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WordKind {
    Word,
    Space,
    Other,
}

impl WordKind {
    fn is_word_like(self) -> bool {
        self == Self::Word
    }
}

fn word_kind(ch: char, index: usize, chars: &[(usize, char)]) -> WordKind {
    if ch.is_alphanumeric()
        || ch == '_'
        || (ch == '.'
            && index > 0
            && index + 1 < chars.len()
            && chars[index - 1].1.is_ascii_digit()
            && chars[index + 1].1.is_ascii_digit())
    {
        WordKind::Word
    } else if ch == ' ' {
        WordKind::Space
    } else {
        WordKind::Other
    }
}

fn char_positions(text: &str) -> (Vec<(usize, char)>, usize) {
    let mut positions = Vec::new();
    let mut offset = 0usize;
    for ch in text.chars() {
        positions.push((offset, ch));
        offset += ch.len_utf16();
    }
    (positions, offset)
}

fn split_segments(text: &str, granularity: &str) -> Vec<(usize, usize, bool)> {
    let (chars, total) = char_positions(text);
    let mut out = Vec::new();
    match granularity {
        "grapheme" => {
            let mut start_index = 0usize;
            let mut start_utf16 = 0usize;
            let mut prev_zwj = false;
            let mut prev_cr = false;
            let mut ri_run = 0usize;
            for (index, &(at, ch)) in chars.iter().enumerate() {
                if index > start_index {
                    let join = is_combining(ch)
                        || prev_zwj
                        || ch == '\u{200d}'
                        || (prev_cr && ch == '\n')
                        || (is_regional_indicator(ch) && ri_run % 2 == 1);
                    if !join {
                        out.push((start_utf16, at, false));
                        start_utf16 = at;
                        start_index = index;
                    }
                }
                prev_zwj = ch == '\u{200d}';
                prev_cr = ch == '\r';
                if is_regional_indicator(ch) {
                    ri_run += 1;
                } else {
                    ri_run = 0;
                }
            }
            if start_index < chars.len() {
                out.push((start_utf16, total, false));
            }
        }
        "word" => {
            let mut start_index = 0usize;
            let mut start_utf16 = 0usize;
            let mut current_kind: Option<WordKind> = None;
            let mut leading_combining = false;
            let mut prev_zwj = false;
            let mut index = 0usize;
            while index < chars.len() {
                let (at, ch) = chars[index];
                let next_utf16 = at + ch.len_utf16();
                if ch == '\u{FFFD}' {
                    if index > start_index {
                        out.push((
                            start_utf16,
                            at,
                            current_kind.is_some_and(WordKind::is_word_like),
                        ));
                    }
                    out.push((at, next_utf16, false));
                    start_index = index + 1;
                    start_utf16 = next_utf16;
                    current_kind = None;
                    leading_combining = false;
                    prev_zwj = false;
                    index += 1;
                    continue;
                }
                let combining = is_combining(ch) || ch == '\u{200d}' || prev_zwj;
                if leading_combining && !combining && index > start_index {
                    out.push((start_utf16, at, false));
                    start_index = index;
                    start_utf16 = at;
                    current_kind = None;
                    leading_combining = false;
                }
                let kind = if combining {
                    current_kind.unwrap_or(WordKind::Other)
                } else {
                    word_kind(ch, index, &chars)
                };
                if let Some(prev) = current_kind {
                    if (prev != kind || (kind == WordKind::Other && !combining))
                        && index > start_index
                    {
                        out.push((start_utf16, at, prev.is_word_like()));
                        start_index = index;
                        start_utf16 = at;
                    }
                } else if combining {
                    leading_combining = true;
                }
                prev_zwj = ch == '\u{200d}';
                current_kind = Some(kind);
                index += 1;
            }
            if start_index < chars.len() {
                out.push((
                    start_utf16,
                    total,
                    current_kind.is_some_and(WordKind::is_word_like),
                ));
            }
        }
        _ => {
            let mut start_utf16 = 0usize;
            let mut index = 0usize;
            while index < chars.len() {
                let (_at, ch) = chars[index];
                if matches!(ch, '.' | '!' | '?') {
                    let mut next = index + 1;
                    while next < chars.len() && chars[next].1 == ' ' {
                        next += 1;
                    }
                    let end_utf16 = chars.get(next).map_or(total, |&(at, _)| at);
                    out.push((start_utf16, end_utf16, false));
                    start_utf16 = end_utf16;
                    index = next;
                    continue;
                }
                index += 1;
            }
            if start_utf16 < total {
                out.push((start_utf16, total, false));
            }
        }
    }
    out
}
fn segment_create(vm: &mut Vm, input_id: StringId, text: &str, granularity: &str) -> R<Value> {
    let raw = split_segments(text, granularity);
    with_roots(vm, |vm| {
        let input_value = Value::from_string(input_id);
        vm.root_temp(input_value);
        let mut values = Vec::with_capacity(raw.len());
        let is_word = granularity == "word";
        for (start, end, word_like) in raw {
            vm.charge_work(crate::vm::NATIVE_WORK_PER_STEP)?;
            let id = new_object(vm, object_proto(vm));
            let object = Value::from_object(id);
            vm.root_temp(object);
            let segment_id = vm
                .heap
                .strings
                .slice(input_id, start as u32, (end - start) as u32);
            let segment_value = Value::from_string(segment_id);
            vm.root_temp(segment_value);
            set_data_prop(vm, object, "segment", segment_value)?;
            set_data_prop(vm, object, "index", Value::from_i32(start as i32))?;
            set_data_prop(vm, object, "input", input_value)?;
            if is_word {
                set_data_prop(
                    vm,
                    object,
                    "isWordLike",
                    if word_like { TRUE } else { FALSE },
                )?;
            }
            values.push(object);
        }
        let array = make_array_owned(vm, values)?;
        vm.root_temp(array);
        let state = sval(vm, granularity);
        vm.root_temp(state);
        let array_id = array
            .as_object()
            .ok_or_else(|| err(ErrorKind::InternalError, "segments array missing"))?;
        super::super::define_hidden(vm, array_id, STATE_SLOT, state)?;
        super::super::define_hidden(vm, array_id, INPUT_SLOT, input_value)?;
        let containing = super::super::shared_native(vm, segment_containing, "containing", 1);
        vm.root_temp(containing);
        set_data_prop(vm, array, "containing", containing)?;
        let iterator =
            super::super::shared_native(vm, segment_symbol_iterator, "[Symbol.iterator]", 0);
        vm.root_temp(iterator);
        crate::builtins::object::define_data(
            vm,
            array_id,
            Atom::from_symbol(SYMBOL_ITERATOR),
            iterator,
            PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE),
        )?;
        Ok(array)
    })
}
fn segment_symbol_iterator(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let Some(id) = this.as_object() else {
        return Err(err(ErrorKind::TypeError, "invalid segments receiver"));
    };
    let Some(proto) = vm.heap.header(id).proto else {
        return Err(err(ErrorKind::TypeError, "invalid segments receiver"));
    };
    let method = crate::vm::get_property(
        vm,
        host,
        Value::from_object(proto),
        Atom::from_symbol(SYMBOL_ITERATOR),
    )?;
    vm.call_value(method, this, &[], host)
}
fn segment_containing(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let Some(id) = this.as_object() else {
        return Err(err(ErrorKind::TypeError, "invalid segments receiver"));
    };
    let state_value = hidden_value(vm, id, STATE_SLOT)
        .and_then(|value| value.as_string())
        .ok_or_else(|| err(ErrorKind::TypeError, "invalid segments receiver"))?;
    let input_value = hidden_value(vm, id, INPUT_SLOT)
        .ok_or_else(|| err(ErrorKind::TypeError, "invalid segments receiver"))?;
    let input_id = input_value
        .as_string()
        .ok_or_else(|| err(ErrorKind::TypeError, "invalid segments receiver"))?;
    let granularity = vm.heap.strings.to_rust_string_lossy(state_value);
    let text = vm.heap.strings.to_rust_string_lossy(input_id);
    let number = to_num(vm, host, arg(args, 0))?;
    if number.is_infinite() {
        return Ok(Value::UNDEFINED);
    }
    let index = if number.is_nan() {
        0
    } else {
        number.trunc() as i64
    };
    if index < 0 || index >= vm.heap.strings.len(input_id) as i64 {
        return Ok(Value::UNDEFINED);
    }
    for (start, end, word_like) in split_segments(&text, &granularity) {
        vm.charge_work(crate::vm::NATIVE_WORK_PER_STEP)?;
        if index >= start as i64 && index < end as i64 {
            return with_roots(vm, |vm| {
                let object_id = new_object(vm, object_proto(vm));
                let object = Value::from_object(object_id);
                vm.root_temp(object);
                vm.root_temp(input_value);
                let segment_id =
                    vm.heap
                        .strings
                        .slice(input_id, start as u32, (end - start) as u32);
                let segment_value = Value::from_string(segment_id);
                vm.root_temp(segment_value);
                set_data_prop(vm, object, "segment", segment_value)?;
                set_data_prop(vm, object, "index", Value::from_i32(start as i32))?;
                set_data_prop(vm, object, "input", input_value)?;
                if granularity == "word" {
                    set_data_prop(
                        vm,
                        object,
                        "isWordLike",
                        if word_like { TRUE } else { FALSE },
                    )?;
                }
                Ok(object)
            });
        }
    }
    Ok(Value::UNDEFINED)
}
fn segment_method(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_SEGMENTER)?;
    let fields = split_state(&state);
    let input_id = to_str(vm, host, arg(args, 0))?;
    let text = vm.heap.strings.to_rust_string_lossy(input_id);
    segment_create(
        vm,
        input_id,
        &text,
        fields.get(1).map(String::as_str).unwrap_or("grapheme"),
    )
}
fn segmenter_resolved(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_SEGMENTER)?;
    let fields = split_state(&state);
    with_roots(vm, |vm| {
        let id = new_object(vm, object_proto(vm));
        let object = Value::from_object(id);
        vm.root_temp(object);
        let put = |vm: &mut Vm, name: &str, text: &str| -> R<()> {
            let value = sval(vm, text);
            vm.root_temp(value);
            set_data_prop(vm, object, name, value)
        };
        put(
            vm,
            "locale",
            fields.first().map(String::as_str).unwrap_or("en"),
        )?;
        put(
            vm,
            "granularity",
            fields.get(1).map(String::as_str).unwrap_or("grapheme"),
        )?;
        Ok(object)
    })
}
pub(in super::super) fn install_segmenter(vm: &mut Vm, intl: Value) {
    let proto = crate::builtins::alloc_proto(vm, object_proto(vm));
    vm.root_temp(Value::from_object(proto));
    let ctor = install_constructor(vm, intl, "Segmenter", segmenter_ctor, proto, 0);
    super::super::define_proto_constructor(vm, proto, ctor);
    let pv = Value::from_object(proto);
    add_method(vm, pv, "segment", segment_method, 1);
    add_method(vm, pv, "resolvedOptions", segmenter_resolved, 0);
    add_method(
        vm,
        ctor,
        "supportedLocalesOf",
        supported_locales_of_common,
        1,
    );
    super::super::define_to_string_tag(vm, proto, "Intl.Segmenter");
}
