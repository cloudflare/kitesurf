// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Array.prototype.join` output kept as JS code units, with a reader that appends runs of
//! primitive dense elements without the property protocol or temporary heap strings.

use crate::heap::Heap;
use crate::string::{StringArena, StringKind};
use crate::value::{ObjectId, StringId, Value};
use crate::vm::ELEMENT_ACCESS_WORK;

/// Work a dense run does before returning to be charged, so a join overruns its fuel by at
/// most this much plus one element instead of the one element its per-element charge allowed.
const RUN_WORK: u64 = 4096;

#[derive(Clone, Copy)]
pub(super) enum Sep<'a> {
    Latin1(&'a [u8]),
    Utf16(&'a [u16]),
}

pub(super) const COMMA: Sep<'static> = Sep::Latin1(b",");

enum Units {
    Latin1(Vec<u8>),
    Utf16(Vec<u16>),
}

/// Join output in JS code units, one byte each until a unit above U+00FF arrives; nothing
/// round-trips through UTF-8, so lone surrogates survive.
pub(super) struct JoinText {
    units: Units,
    ropes: Vec<StringId>,
}

impl Default for JoinText {
    fn default() -> Self {
        Self {
            units: Units::Latin1(Vec::new()),
            ropes: Vec::new(),
        }
    }
}

impl JoinText {
    pub(super) fn len(&self) -> usize {
        match &self.units {
            Units::Latin1(bytes) => bytes.len(),
            Units::Utf16(units) => units.len(),
        }
    }

    pub(super) fn as_sep(&self) -> Sep<'_> {
        match &self.units {
            Units::Latin1(bytes) => Sep::Latin1(bytes),
            Units::Utf16(units) => Sep::Utf16(units),
        }
    }

    pub(super) fn push_sep(&mut self, sep: Sep<'_>) {
        match sep {
            Sep::Latin1(bytes) => self.push_latin1(bytes),
            Sep::Utf16(units) => self.push_utf16(units),
        }
    }

    pub(super) fn finish(self, strings: &mut StringArena) -> Value {
        let id = match &self.units {
            Units::Latin1(bytes) => strings.intern_latin1(bytes),
            Units::Utf16(units) => strings.intern_utf16(units),
        };
        Value::from_string(id)
    }

    pub(super) fn into_lossy_string(self) -> String {
        match self.units {
            Units::Latin1(bytes) => bytes.iter().map(|&byte| char::from(byte)).collect(),
            Units::Utf16(units) => String::from_utf16_lossy(&units),
        }
    }

    /// Appends `value` when its `ToString` runs no user code and allocates nothing; holes,
    /// objects, symbols and BigInts return false unwritten, and nullish values write nothing.
    pub(super) fn push_plain(&mut self, strings: &StringArena, value: Value) -> bool {
        if let Some(id) = value.as_string() {
            self.push_string(strings, id);
        } else if let Some(int) = value.as_i32() {
            self.push_i32(int);
        } else if value.is_f64() {
            let mut buffer = ryu_js::Buffer::new();
            self.push_latin1(buffer.format(value.as_f64_unchecked()).as_bytes());
        } else if let Some(flag) = value.as_bool() {
            let text: &[u8] = if flag { b"true" } else { b"false" };
            self.push_latin1(text);
        } else {
            return value.is_nullish();
        }
        true
    }

    pub(super) fn push_string(&mut self, strings: &StringArena, id: StringId) {
        let mut ropes = core::mem::take(&mut self.ropes);
        let mut next = Some(id);
        while let Some(current) = next {
            self.push_leaf(strings, current, &mut ropes);
            next = ropes.pop();
        }
        self.ropes = ropes;
    }

    fn push_leaf(&mut self, strings: &StringArena, id: StringId, ropes: &mut Vec<StringId>) {
        if !id.is_gc_managed() {
            if id != StringId::EMPTY {
                self.push_latin1(&[(id.0 - 1) as u8]);
            }
            return;
        }
        match strings.get(id).map(|data| &data.kind) {
            Some(StringKind::Ascii(text)) => self.push_latin1(text.as_bytes()),
            Some(StringKind::Latin1(bytes)) => self.push_latin1(bytes),
            Some(StringKind::Utf16(units)) => self.push_utf16(units),
            Some(&StringKind::Slice { parent, start, len }) => {
                let range = start as usize..(start as usize).saturating_add(len as usize);
                match strings.get(parent).map(|data| &data.kind) {
                    Some(StringKind::Ascii(text)) => {
                        self.push_latin1(clamp(text.as_bytes(), range));
                    }
                    Some(StringKind::Latin1(bytes)) => self.push_latin1(clamp(bytes, range)),
                    Some(StringKind::Utf16(units)) => self.push_utf16(clamp(units, range)),
                    _ => self.push_utf16(clamp(&strings.code_units(parent), range)),
                }
            }
            Some(&StringKind::Rope { left, right, .. }) => {
                ropes.push(right);
                ropes.push(left);
            }
            None => {}
        }
    }

    fn push_latin1(&mut self, bytes: &[u8]) {
        match &mut self.units {
            Units::Latin1(out) => out.extend_from_slice(bytes),
            Units::Utf16(out) => out.extend(bytes.iter().map(|&byte| u16::from(byte))),
        }
    }

    fn push_utf16(&mut self, units: &[u16]) {
        if let Units::Latin1(bytes) = &self.units {
            let mut wide = Vec::with_capacity(bytes.capacity().max(bytes.len() + units.len()));
            wide.extend(bytes.iter().map(|&byte| u16::from(byte)));
            self.units = Units::Utf16(wide);
        }
        if let Units::Utf16(out) = &mut self.units {
            out.extend_from_slice(units);
        }
    }

    fn push_i32(&mut self, value: i32) {
        let mut digits = [0u8; 11];
        let mut start = digits.len();
        let mut rest = value.unsigned_abs();
        loop {
            start -= 1;
            digits[start] = b'0' + (rest % 10) as u8;
            rest /= 10;
            if rest == 0 {
                break;
            }
        }
        if value < 0 {
            start -= 1;
            digits[start] = b'-';
        }
        self.push_latin1(&digits[start..]);
    }

    fn truncate(&mut self, len: usize) {
        match &mut self.units {
            Units::Latin1(bytes) => bytes.truncate(len),
            Units::Utf16(units) => units.truncate(len),
        }
    }
}

fn clamp<T>(items: &[T], range: core::ops::Range<usize>) -> &[T] {
    let end = range.end.min(items.len());
    &items[range.start.min(end)..end]
}

/// Appends array `id`'s stored primitives from `start`, where no user code can run, and returns
/// the next index and the work done; a hole or an object stops it for the `[[Get]]` path.
pub(super) fn push_dense_run(
    heap: &Heap,
    id: ObjectId,
    start: u64,
    len: u64,
    sep: Sep<'_>,
    out: &mut JoinText,
) -> (u64, u64) {
    let Some(elements) = heap.elements_of(id) else {
        return (start, 0);
    };
    let Some(kind) = heap.elements.get(elements) else {
        return (start, 0);
    };
    let end = len.min(u64::from(kind.len()));
    let mut index = start;
    let mut work = 0;
    while index < end && work < RUN_WORK {
        let before = out.len();
        if index > 0 {
            out.push_sep(sep);
        }
        let value = kind.get(index as u32).unwrap_or(Value::EMPTY);
        if !out.push_plain(&heap.strings, value) {
            out.truncate(before);
            break;
        }
        work += ELEMENT_ACCESS_WORK + (out.len() - before) as u64;
        index += 1;
    }
    (index, work)
}

#[cfg(test)]
mod tests {
    use crate::{Engine, eval_fresh};

    fn eval(source: &str) -> String {
        eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    fn fuel_after(engine: &mut Engine, fuel: u64, source: &str) -> (String, u64) {
        engine.realm_mut().vm.reset_fuel(fuel);
        let text = match engine.eval_script(source) {
            Ok(text) => text,
            Err(error) => format!("{:?}", error.kind),
        };
        (text, engine.realm().vm.fuel)
    }

    #[test]
    fn primitives_format_like_to_string() {
        let ints = "[1,-2,2147483647,-2147483648,0].join()";
        assert_eq!(eval(ints), "1,-2,2147483647,-2147483648,0");
        let doubles = "[0.5,-0,1e21,NaN,-Infinity,1.5e-7,123456789.125].join(';')";
        assert_eq!(
            eval(doubles),
            "0.5;0;1e+21;NaN;-Infinity;1.5e-7;123456789.125"
        );
        assert_eq!(eval("[1.5,2,3].join('/')"), "1.5/2/3");
        let mixed = "[true,false,null,undefined,'s',10n].join('')";
        assert_eq!(eval(mixed), "truefalses10");
        let edges = "[].join()+'|'+[7].join('xyz')+'|'+[,].join()+'|'+[1,2].join(undefined)";
        assert_eq!(eval(edges), "|7||1,2");
        assert_eq!(eval("[1,2,3].join(12)"), "1122123");
        let nested = "[[1,[2,3]],4].join(';')+'|'+String([1,[2]])";
        assert_eq!(eval(nested), "1,2,3;4|1,2");
    }

    #[test]
    fn strings_ropes_and_slices_keep_their_units() {
        let ropes = "(function(){var a=[]; for(var i=0;i<3;i++) a.push('<'+i+'>'+'é'); \
                     return a.join('|')})()";
        assert_eq!(eval(ropes), "<0>é|<1>é|<2>é");
        let slices = "['abcdefgh'.slice(2,5),'xyz'.substring(1),'é€'.slice(1)].join('+')";
        assert_eq!(eval(slices), "cde+yz+€");
        assert_eq!(eval("['α','b','€'].join('–')"), "α–b–€");
        let widened = "(function(){var s=['é','x','€','ÿ'].join(''); return s+s.length})()";
        assert_eq!(eval(widened), "éx€ÿ4");
        let deep = "(function(){var s=''; for(var i=0;i<200;i++) s+='ab'; \
                    return [s,s].join('-')})()";
        assert_eq!(eval(deep), format!("{0}-{0}", "ab".repeat(200)));
    }

    #[test]
    fn lone_surrogates_survive_join() {
        let source = r#"(function(){
            var a = ['\uD83D', '\uDE00'].join(''), b = ['a', '\uD800'].join();
            var c = [1, 2].join('\uDC00'), d = [['\uD800']].join();
            var e = ['\uD800'].toLocaleString();
            return [a === '\uD83D\uDE00', b.charCodeAt(2), c.charCodeAt(1), d.charCodeAt(0),
                e.charCodeAt(0)].join();
        })()"#;
        assert_eq!(eval(source), "true,55296,56320,55296,55296");
    }

    #[test]
    fn holes_and_accessors_use_property_semantics() {
        let proto = "(function(){var a=[1,,3]; Array.prototype[1]='p'; return a.join()})()";
        assert_eq!(eval(proto), "1,p,3");
        let getter = "(function(){Object.defineProperty(Object.prototype,'1',\
                      {get:function(){return 'g'},configurable:true}); return [1,,3].join()})()";
        assert_eq!(eval(getter), "1,g,3");
        let own = "(function(){var a=[1,2,3]; Object.defineProperty(a,1,\
                   {get:function(){return 'G'}}); return a.join()})()";
        assert_eq!(eval(own), "1,G,3");
        let longer = "(function(){var a=[1,2,3]; a.length=5; return a.join('-')})()";
        assert_eq!(eval(longer), "1-2-3--");
        let like = "Array.prototype.join.call({length:3,0:'a',2:'c'},'+')";
        assert_eq!(eval(like), "a++c");
        let sparse = "(function(){var a=new Array(4); a[2]=7; return a.join('.')})()";
        assert_eq!(eval(sparse), "..7.");
        assert_eq!(eval("[undefined,null,,'x'].join('-')"), "---x");
    }

    #[test]
    fn reentrant_conversions_see_live_state() {
        let shrink = "(function(){var a=[1,{toString:function(){a.length=1; a.push('x'); \
                      return 'o'}},3,4]; return a.join()})()";
        assert_eq!(eval(shrink), "1,o,,");
        let retype = "(function(){var a=[{toString:function(){a[1]=2.5; a[2]='s'; \
                      return 'o'}},1,2]; return a.join()})()";
        assert_eq!(eval(retype), "o,2.5,s");
        let inherit = "(function(){var a=[{toString:function(){Array.prototype[2]='q'; \
                       return 'o'}},1,,4]; return a.join()})()";
        assert_eq!(eval(inherit), "o,1,q,4");
        let cycle = "(function(){var a=[1]; a.push(a,[a,2]); return a.join('-')})()";
        assert_eq!(eval(cycle), "1--,2");
        let fallback = "[{toString:function(){return {}},valueOf:function(){return 9}}].join()";
        assert_eq!(eval(fallback), "9");
        let locale = "[1,,'a',{toLocaleString:function(){return 'L'}}].toLocaleString()";
        assert_eq!(eval(locale), "1,,a,L");
    }

    #[test]
    fn conversion_errors_propagate() {
        for value in ["Symbol()", "Object.create(null)"] {
            let source = format!(
                "var r; try {{ [1, {value}].join() }} catch (e) {{ r = e instanceof TypeError }} r"
            );
            assert_eq!(eval(&source), "true", "{source}");
        }
        let thrown = "(function(){try{[1,{toString:function(){throw 7}}].join()}\
                      catch(e){return 'caught '+e}})()";
        assert_eq!(eval(thrown), "caught 7");
        let order = "(function(){var log=[]; var o={get length(){log.push('len'); return 1}}; \
                     try{Array.prototype.join.call(o,{toString:function(){log.push('sep'); \
                     throw 1}})}catch(e){log.push('threw')} return log.join()})()";
        assert_eq!(eval(order), "len,sep,threw");
        let hole = "(function(){var a=[1,,3]; Object.defineProperty(Array.prototype,1,\
                    {get:function(){throw 'g'},configurable:true}); \
                    try{a.join()}catch(e){return e}})()";
        assert_eq!(eval(hole), "g");
    }

    #[test]
    fn collections_during_conversion_keep_separator_and_receiver() {
        let grow = "var o={toString:function(){var t=[]; for(var i=0;i<8;i++) t.push({i:i}); \
                    return 'a'}}; var sep={toString:function(){return 'x'+'y'}};";
        assert_eq!(eval(&format!("{grow} [o,'b',o].join(12)")), "a12b12a");
        assert_eq!(eval(&format!("{grow} [o,'b'].join(sep)")), "axyb");
        let receiver = "Object.defineProperty(Boolean.prototype,'length',{value:2}); \
                        Boolean.prototype[0]=o; Boolean.prototype[1]='y'; \
                        Array.prototype.join.call(true,'-')";
        assert_eq!(eval(&format!("{grow} {receiver}")), "a-y");
    }

    #[test]
    fn fuel_charges_each_access_and_output_unit() {
        let mut engine = Engine::new().expect("engine");
        let setup = "var a='x'.repeat(640).split(''); var n=[]; \
                     for(var i=0;i<300;i++) n.push(i*7);";
        engine.eval_script(setup).expect("setup");
        let strings = fuel_after(&mut engine, 10_000, "a.join('ab').length");
        assert_eq!(strings, ("1918".to_owned(), 10_000 - 219));
        let numbers = fuel_after(&mut engine, 10_000, "n.join().length");
        assert_eq!(numbers, ("1339".to_owned(), 10_000 - 116));
        let exhausted = fuel_after(&mut engine, 100, "a.join('ab')");
        assert_eq!(exhausted, ("InternalError".to_owned(), 0));
    }
}
