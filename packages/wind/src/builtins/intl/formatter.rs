// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What formatters share. A formatter keeps its state as text in a hidden property, and this
//! module remembers what such texts mean, so that a call does not have to work it out again.

use core::any::Any;
use core::convert::Infallible;
use core::hash::Hasher;
use core::cell::RefCell;
use alloc::rc::Rc;
use alloc::borrow::ToOwned;
use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
#[cfg(test)]
use std::thread_local;

use rustc_hash::FxHasher;

use super::{
    BRAND_DATE_TIME_FORMAT, BRAND_NUMBER_FORMAT, BRAND_SLOT, Host, STATE_SLOT, hidden_value,
    is_construct_call, legacy_fallback_symbol, option_get, split_fields,
};
use crate::atom::Atom;
use crate::builtins::object::own_entry;
use crate::builtins::{R, err, to_str};
use crate::error::ErrorKind;
use crate::value::{ObjectId, StringId, Value};
use crate::vm::{NativeFnPtr, Vm, get_property};

/// Only unusual locale tags are longer. Remembering them as well would let a page decide how
/// much memory this takes.
const MAX_TEXT: usize = 512;
const SETS: usize = 32;

struct Entry {
    text: Box<str>,
    meaning: Rc<dyn Any>,
}

/// The two texts that were used last, the more recent one first. With a single place, two
/// formatters that a page uses in turn could keep replacing each other.
type Set = [Option<Entry>; 2];

crate::platform::wind_local! {
    static RECENT: RefCell<[Set; SETS]> =
        const { RefCell::new([const { [const { None }; 2] }; SETS]) };
}

#[cfg(test)]
thread_local! {
    static READS: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}

/// How many texts were read on this thread since the last call.
/// Results alone cannot show that a formatter works out its state only once.
#[cfg(test)]
pub(super) fn take_reads() -> usize {
    READS.with(|reads| reads.replace(0))
}

fn known<T: 'static>(set: &mut Set, text: &str) -> Option<Rc<T>> {
    let same = |entry: &Entry| *entry.text == *text && entry.meaning.is::<T>();
    let place = set
        .iter()
        .position(|entry| entry.as_ref().is_some_and(same))?;
    set.swap(0, place);
    let entry = set[0].as_ref()?;
    Rc::clone(&entry.meaning).downcast().ok()
}

/// Returns what `read` makes of `text`, from memory if it can. The result must depend on the
/// text alone, because all realms of a thread share it. Errors are not remembered.
pub(super) fn recall<T: 'static, E>(
    text: &str,
    read: impl FnOnce(&str) -> Result<T, E>,
) -> Result<Rc<T>, E> {
    let mut hasher = FxHasher::default();
    hasher.write(text.as_bytes());
    let set = hasher.finish() as usize % SETS;
    if let Some(meaning) = RECENT.with_borrow_mut(|recent| known(&mut recent[set], text)) {
        return Ok(meaning);
    }
    #[cfg(test)]
    READS.with(|reads| reads.set(reads.get() + 1));
    let meaning = Rc::new(read(text)?);
    if text.len() <= MAX_TEXT {
        let entry = Entry {
            text: text.into(),
            meaning: meaning.clone(),
        };
        RECENT.with_borrow_mut(|recent| {
            let [first, second] = &mut recent[set];
            *second = first.replace(entry);
        });
    }
    Ok(meaning)
}

/// `recall` for the state of a formatter, which the engine wrote itself.
/// There is no error to handle then.
pub(super) fn recall_state<T: 'static>(state: &str, read: fn(&str) -> T) -> Rc<T> {
    let Ok(meaning) = recall(state, |state| Ok::<T, Infallible>(read(state)));
    meaning
}

/// Checks the receiver of a method, and returns the object that has the state and the state.
/// The object is another one for formatters that were created without `new`.
pub(super) fn branded(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    brand: i32,
) -> R<(ObjectId, StringId)> {
    let has_brand =
        |vm: &Vm, id| hidden_value(vm, id, BRAND_SLOT).and_then(Value::as_i32) == Some(brand);
    let invalid = || err(ErrorKind::TypeError, "invalid receiver");
    let mut id = this.as_object().ok_or_else(invalid)?;
    if matches!(brand, BRAND_NUMBER_FORMAT | BRAND_DATE_TIME_FORMAT)
        && let Some(symbol) = legacy_fallback_symbol(vm)
    {
        let unwrapped = get_property(vm, host, this, Atom::from_symbol(symbol))?;
        id = unwrapped
            .as_object()
            .filter(|&unwrapped| has_brand(vm, unwrapped))
            .unwrap_or(id);
    }
    if !has_brand(vm, id) {
        return Err(invalid());
    }
    let state = hidden_value(vm, id, STATE_SLOT).and_then(Value::as_string);
    Ok((id, state.unwrap_or(StringId::EMPTY)))
}

/// The state of the receiver in the form in which its methods use it.
/// Code of the page can run while a method holds it, as it never changes.
pub(super) fn resolved<T: 'static>(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    brand: i32,
    read: fn(&str) -> T,
) -> R<Rc<T>> {
    let (_, state) = branded(vm, host, this, brand)?;
    let strings = &vm.heap.strings;
    Ok(strings.with_text(state, |state| recall_state(state, read)))
}

/// `resolved` for formatters whose state needs no more than to be split.
/// The fields are the ones that the constructor joined.
pub(super) fn fields(vm: &mut Vm, host: Host<'_>, this: Value, brand: i32) -> R<Rc<Vec<String>>> {
    resolved(vm, host, this, brand, split_fields)
}

/// Whether reading `format` from a new formatter with this prototype runs nothing but `getter`.
/// If so, `toLocaleString` can do without a formatter that it would use only once.
pub(super) fn has_builtin_format(vm: &mut Vm, proto: ObjectId, getter: NativeFnPtr) -> bool {
    let name = vm.atoms.intern("format");
    legacy_fallback_symbol(vm).is_none()
        && own_entry(vm, proto, name).is_some_and(|entry| {
            entry.flags.is_accessor() && is_construct_call(vm, entry.value, getter)
        })
}

/// Like `get_option_enum`, but returns the word from the list of allowed ones.
/// Constructors read a dozen options, and none of them needs a copy.
pub(super) fn choice(
    vm: &mut Vm,
    host: Host<'_>,
    options: Option<Value>,
    name: &str,
    allowed: &[&'static str],
) -> R<Option<&'static str>> {
    let value = option_get(vm, host, options, name)?;
    if value.is_undefined() {
        return Ok(None);
    }
    let text = to_str(vm, host, value)?;
    let find = |text: &str| allowed.iter().copied().find(|&word| word == text);
    let found = vm.heap.strings.with_text(text, find);
    let invalid = || {
        err(
            ErrorKind::RangeError,
            "value is out of range for the given option",
        )
    };
    found.map(Some).ok_or_else(invalid)
}

/// Reads `localeMatcher`, which no formatter keeps, where the spec reads it.
#[optimize(size)]
pub(super) fn locale_matcher(vm: &mut Vm, host: Host<'_>, options: Option<Value>) -> R<()> {
    let _ = choice(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    Ok(())
}

pub(super) const NOTATIONS: &[&str] = &["standard", "scientific", "engineering", "compact"];
pub(super) const ROUNDING_MODES: &[&str] = &[
    "ceil",
    "floor",
    "expand",
    "trunc",
    "halfCeil",
    "halfFloor",
    "halfExpand",
    "halfEven",
    "halfTrunc",
];
pub(super) const ROUNDING_PRIORITIES: &[&str] = &["auto", "morePrecision", "lessPrecision"];
pub(super) const TRAILING_ZEROS: &[&str] = &["auto", "stripIfInteger"];
const OTHER_WORDS: &[&str] = &[
    "decimal",
    "percent",
    "currency",
    "unit",
    "code",
    "symbol",
    "narrowSymbol",
    "name",
    "accounting",
    "short",
    "narrow",
    "long",
    "always",
    "min2",
    "false",
    "never",
    "exceptZero",
    "negative",
    "cardinal",
    "ordinal",
];

/// The constant for an option that was written into a state.
/// An option that was not given is empty there.
pub(super) fn word(text: &str) -> &'static str {
    let lists = [
        NOTATIONS,
        ROUNDING_MODES,
        ROUNDING_PRIORITIES,
        TRAILING_ZEROS,
        OTHER_WORDS,
    ];
    let mut words = lists.into_iter().flatten().copied();
    words.find(|&word| word == text).unwrap_or_default()
}

/// How one field of a formatter state is written to its text and read back.
pub(super) trait StateField: Sized {
    fn write(&self) -> String;
    fn read(text: &str) -> Self;
}
impl StateField for String {
    fn write(&self) -> String {
        self.clone()
    }
    fn read(text: &str) -> Self {
        text.to_owned()
    }
}
impl StateField for &'static str {
    fn write(&self) -> String {
        (*self).to_owned()
    }
    fn read(text: &str) -> Self {
        word(text)
    }
}
impl StateField for bool {
    fn write(&self) -> String {
        self.to_string()
    }
    fn read(text: &str) -> Self {
        text == "true"
    }
}
impl StateField for u32 {
    fn write(&self) -> String {
        self.to_string()
    }
    fn read(text: &str) -> Self {
        text.parse().unwrap_or(0)
    }
}

/// Generates `encode` and `decode` for a formatter state from a table of its fields.
/// Each field names its path in `self`, and `build` makes the value from the read fields.
macro_rules! state_fields {
    ($name:ident { $($field:ident : $type:ty = $($part:ident).+),+ $(,)? } build $build:expr) => {
        impl $name {
            fn encode(&self) -> ::alloc::string::String {
                let mut parts: ::alloc::vec::Vec<::alloc::string::String> = ::alloc::vec::Vec::new();
                $(
                    let value = <$type as $crate::builtins::intl::formatter::StateField>::write(
                        &self.$($part).+,
                    );
                    parts.push(value);
                )+
                join_fields(&parts)
            }
            fn decode(text: &str) -> Self {
                let fields = split_fields(text);
                let mut index = 0usize;
                let mut next = || {
                    let value = fields.get(index).map(::alloc::string::String::as_str).unwrap_or("");
                    index += 1;
                    value
                };
                $(
                    let $field = <$type as $crate::builtins::intl::formatter::StateField>::read(
                        next(),
                    );
                )+
                $build
            }
        }
    };
}
pub(super) use state_fields;

#[cfg(test)]
mod tests {
    use super::*;

    fn length(text: &str) -> Rc<usize> {
        recall_state(text, str::len)
    }

    #[test]
    fn a_text_is_read_once_for_each_meaning() {
        take_reads();
        let first = length("one");
        assert!(Rc::ptr_eq(&first, &length("one")));
        assert_eq!(take_reads(), 1);
        assert_eq!(*recall_state("one", str::to_owned), "one");
        assert_eq!(*length("one"), 3);
        assert_eq!(take_reads(), 1);
    }

    #[test]
    fn errors_and_long_texts_are_not_remembered() {
        take_reads();
        for _ in 0..2 {
            assert_eq!(recall("bad", |_| Err::<u8, _>("error")), Err("error"));
        }
        assert_eq!(take_reads(), 2);
        let long = "x".repeat(MAX_TEXT + 1);
        assert_eq!((*length(&long), *length(&long)), (513, 513));
        assert_eq!(take_reads(), 2);
        assert_eq!(*length(&long[1..]), *length(&long[1..]));
        assert_eq!(take_reads(), 1);
    }

    #[test]
    fn many_texts_replace_each_other() {
        let texts: Vec<String> = (0..1000)
            .map(|number| "y".repeat(number % 97) + "z")
            .collect();
        for text in texts.iter().chain(&texts) {
            assert_eq!(*length(text), text.len());
        }
        let kept = RECENT.with_borrow(|sets| sets.iter().flatten().flatten().count());
        assert!(kept <= 2 * SETS, "{kept}");
    }

    #[test]
    fn every_option_word_has_a_constant() {
        for list in [NOTATIONS, ROUNDING_MODES, OTHER_WORDS] {
            for text in list {
                assert_eq!(word(text), *text);
            }
        }
        assert_eq!(word(""), "");
        assert_eq!(word("decimals"), "");
    }
}
