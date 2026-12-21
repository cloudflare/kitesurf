// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Error` stack traces: frames kept from construction, text rendered on the first read.

use smallvec::SmallVec;

use crate::builtins::{R, sval, to_text};
use crate::heap::{FLAG_EXOTIC, StackTraceData, payload_index};
use crate::host::HostHooks;
use crate::value::{ChunkId, ObjectId, Value};
use crate::vm::{Vm, get_property};

const MAX_STACK_FRAMES: usize = 64;

/// Marks `id` as an error and keeps the running frames on it. Chunk ids are never reused and
/// their names and URLs outlive eviction, so an error nobody inspects costs no text.
pub(crate) fn capture(vm: &mut Vm, id: ObjectId) {
    let trace = StackTraceData::Frames(running_frames(vm));
    if let Some(slot) = trace_slot(vm, id) {
        vm.heap.stack_traces.free_raw(slot);
    }
    let mut header = vm.heap.header(id);
    header.payload = u64::from(vm.heap.stack_traces.alloc_raw(trace));
    header.flags |= FLAG_EXOTIC;
    vm.heap.set_header(id, &header);
}

fn running_frames(vm: &Vm) -> SmallVec<[ChunkId; 8]> {
    let innermost = vm.frames.iter().rev().map(|frame| frame.chunk);
    let page = innermost.filter(|&chunk| !vm.chunks.is_builtin(chunk));
    page.take(MAX_STACK_FRAMES).collect()
}

/// Returns the stack text of error `id`, fixing it on the first read. The header is read then
/// and not at construction, so a name assigned by a subclass constructor still leads it.
pub(super) fn read(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: ObjectId) -> R<Value> {
    if let Some(&StackTraceData::Text(text)) = trace_of(vm, id) {
        return Ok(Value::from_string(text));
    }
    let error = Value::from_object(id);
    let name = header_part(vm, host, error, "name", "Error")?;
    let message = header_part(vm, host, error, "message", "")?;
    let running;
    let frames = match trace_of(vm, id) {
        Some(StackTraceData::Frames(frames)) => frames,
        // A name getter may have read the stack itself; that read already fixed the
        // text and dropped the frames, so rendering again would lose them.
        Some(&StackTraceData::Text(text)) => return Ok(Value::from_string(text)),
        None => {
            running = running_frames(vm);
            &running
        }
    };
    let with_frames = name != "SuppressedError";
    let mut text = name;
    if !message.is_empty() {
        text.push_str(": ");
        text.push_str(&message);
    }
    if with_frames {
        append_frames(vm, frames, &mut text);
    }
    let value = sval(vm, &text);
    if let Some(slot) = trace_slot(vm, id)
        && let Some(trace) = vm.heap.stack_traces.get_raw_mut(slot)
        && let Some(text) = value.as_string()
    {
        *trace = StackTraceData::Text(text);
    }
    Ok(value)
}

fn trace_slot(vm: &Vm, id: ObjectId) -> Option<u32> {
    let header = vm.heap.header(id);
    (header.flags & FLAG_EXOTIC != 0).then(|| payload_index(&header))
}

fn trace_of(vm: &Vm, id: ObjectId) -> Option<&StackTraceData> {
    vm.heap.stack_traces.get_raw(trace_slot(vm, id)?)
}

fn header_part(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    error: Value,
    key: &str,
    missing: &str,
) -> R<String> {
    let atom = vm.atoms.intern(key);
    let value = get_property(vm, host, error, atom)?;
    if value.is_undefined() {
        return Ok(missing.to_owned());
    }
    to_text(vm, value)
}

fn append_frames(vm: &Vm, frames: &[ChunkId], text: &mut String) {
    for chunk in frames.iter().filter_map(|&id| vm.chunks.get(id)) {
        let name = vm.atoms.resolve(chunk.name()).unwrap_or("");
        let main = matches!(name, "" | "script" | "module");
        text.push_str("\n    at ");
        text.push_str(if main { "<main>" } else { name });
        if let Some(url) = chunk.source_url.as_deref() {
            text.push_str(" (");
            text.push_str(url);
            text.push_str(":1:1)");
        }
    }
    if frames.is_empty() {
        text.push_str("\n    at <main>");
    }
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;

    use crate::Engine;
    use crate::compiler::evict_chunk;
    use crate::host::CodeStore;
    use crate::value::ChunkId;

    /// Runs `setup` as its own job, so its frames are gone once `read` evaluates.
    /// A stack rendered from live frames would then only name `<main>`.
    fn after(setup: &str, read: &str) -> String {
        let mut engine = Engine::new().expect("engine");
        let source = format!("var saved; {setup}");
        run(&mut engine, &source);
        run(&mut engine, read)
    }

    fn run(engine: &mut Engine, source: &str) -> String {
        engine
            .eval_script(source)
            .unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    fn assert_frames(text: &str, header: &str, expected: &[&str]) {
        let mut lines = text.split("\n    at ");
        assert_eq!(lines.next(), Some(header), "{text}");
        let frames: Vec<&str> = lines.collect();
        assert_eq!(frames.first(), expected.first(), "{text}");
        let mut rest = frames.iter();
        for name in expected {
            assert!(rest.any(|frame| frame == name), "{name} in order: {text}");
        }
    }

    fn assert_saved(setup: &str, header: &str, expected: &[&str]) {
        assert_frames(&after(setup, "saved.stack"), header, expected);
    }

    #[test]
    fn returned_and_caught_errors_keep_their_frames() {
        let source = "function innerFunction() { return new Error('m') } \
                      function o() { return innerFunction() } o().stack";
        let text = crate::eval_fresh(source).expect("returned");
        assert_eq!(
            text,
            "Error: m\n    at innerFunction\n    at o\n    at <main>"
        );
        let thrown = "function a() { throw new RangeError('deep') } function b() { a() } \
                      function c() { b() } \
                      function d() { try { c() } catch (e) { saved = e } } d()";
        let names = ["a", "b", "c", "d", "<main>"];
        assert_saved(thrown, "RangeError: deep", &names);
        let method = "const obj = { m: function method() { return new Error('m') } }; \
                      saved = obj.m()";
        assert_saved(method, "Error: m", &["method", "<main>"]);
        let bare = "function plain() { return Error('m') } saved = plain()";
        assert_saved(bare, "Error: m", &["plain", "<main>"]);
        let many = "function agg() { return new AggregateError([1], 'm') } saved = agg()";
        assert_saved(many, "AggregateError: m", &["agg", "<main>"]);
    }

    #[test]
    fn engine_errors_keep_their_frames() {
        for (body, kind) in [
            ("null.x", "TypeError"),
            ("undefined.y = 1", "TypeError"),
            ("var u; u()", "TypeError"),
            ("missingName", "ReferenceError"),
            ("const c = 1; c = 2", "TypeError"),
            ("t; let t = 1", "ReferenceError"),
            ("JSON.parse('{')", "SyntaxError"),
            ("new Array(-1)", "RangeError"),
            ("Object.defineProperty(1, 'x', {})", "TypeError"),
            ("try { null.x } finally { saved = 1 }", "TypeError"),
        ] {
            let setup = format!(
                "function inner() {{ {body} }} function outer() {{ inner() }} \
                 try {{ outer() }} catch (e) {{ saved = e }}"
            );
            let header = after(&setup, "String(saved)");
            assert!(header.starts_with(kind), "{body}: {header}");
            let text = after(&setup, "saved.stack");
            assert_frames(&text, &header, &["inner", "outer", "<main>"]);
        }
        let callback = "function each() { [1].map(function cb() { null.x }) } \
                        try { each() } catch (e) { saved = e }";
        let text = after(callback, "saved.stack.replace(/^[^]*?\\n/, 'E\\n')");
        assert_frames(&text, "E", &["cb", "each", "<main>"]);
    }

    #[test]
    fn subclasses_keep_their_frames_and_read_name_on_first_read() {
        let default = "class Plain extends Error {} \
                       function make() { return new Plain('m') } saved = make()";
        assert_saved(default, "Error: m", &["make", "<main>"]);
        let explicit = "class Named extends TypeError { constructor(m) { super(m); \
                        this.name = 'Named' } } function make() { return new Named('m') } \
                        saved = make()";
        let text = after(explicit, "saved.stack");
        assert!(text.starts_with("Named: m\n    at "), "{text}");
        assert!(text.ends_with("\n    at make\n    at <main>"), "{text}");
        let proto = "class Proto extends Error { get name() { return 'Getter' } } \
                     function make() { return new Proto('m') } saved = make()";
        assert_saved(proto, "Getter: m", &["make", "<main>"]);
        let legacy = "function Old(m) { Error.call(this, m) } \
                      Old.prototype = Object.create(Error.prototype); \
                      function make() { return new Old('m') } saved = make()";
        assert_saved(legacy, "Error: m", &["Old", "make", "<main>"]);
        let reflect = "function make() { return Reflect.construct(Error, ['m'], RangeError) } \
                       saved = make()";
        assert_saved(reflect, "RangeError: m", &["make", "<main>"]);
    }

    #[test]
    fn generators_async_functions_and_jobs_keep_their_frames() {
        let generator = "function* gen() { yield 1; yield new Error('g') } \
                         function drain() { var it = gen(); it.next(); return it.next().value } \
                         saved = drain()";
        assert_saved(generator, "Error: g", &["gen", "drain", "<main>"]);
        let eager = "async function load() { throw new Error('a') } \
                     function start() { load().catch(function (e) { saved = e }) } start()";
        assert_saved(eager, "Error: a", &["load", "start", "<main>"]);
        let resumed = "async function late() { await 1; null.x } \
                       late().catch(function (e) { saved = e })";
        let read = "saved.name + saved.stack.slice(saved.stack.indexOf('\\n'))";
        let text = after(resumed, read);
        assert_eq!(text, "TypeError\n    at late");
        let job = "Promise.resolve().then(function job() { saved = new Error('j') })";
        assert_eq!(after(job, "saved.stack"), "Error: j\n    at job");
        let native = "Promise.resolve('{').then(JSON.parse).catch(function (e) { saved = e })";
        let text = after(native, "saved.stack");
        assert!(text.starts_with("SyntaxError: "), "{text}");
    }

    #[test]
    fn evaluated_code_keeps_its_frames() {
        let direct = "function viaEval() { return eval(\"new Error('e')\") } saved = viaEval()";
        let text = after(direct, "saved.stack");
        assert_eq!(text, "Error: e\n    at eval\n    at viaEval\n    at <main>");
        let nested = "var code = \"(function named() { return Error('e') })()\"; \
                      function viaEval() { return eval(code) } saved = viaEval()";
        assert_saved(nested, "Error: e", &["named", "viaEval", "<main>"]);
        let dynamic = "var made = new Function(\"return new Error('f')\"); \
                       function callMade() { return made() } saved = callMade()";
        let text = after(dynamic, "saved.stack");
        assert!(text.contains("\n    at callMade\n    at <main>"), "{text}");
    }

    #[test]
    fn stack_stays_hidden_settable_and_fixed_after_the_first_read() {
        let caught = "try { null.x } catch (e) { saved = e }";
        for make in ["saved = new Error('m')", caught] {
            let hidden = "Object.keys(saved).length + '|' + JSON.stringify(saved) + '|' + \
                          ('stack' in saved) + '|' + typeof saved.stack + '|' + \
                          Error.isError(saved)";
            assert_eq!(after(make, hidden), "0|{}|true|string|true", "{make}");
            let replaced = "saved.stack = 'mine'; saved.stack";
            assert_eq!(after(make, replaced), "mine", "{make}");
            let renamed = "saved.name = 'ConfigError'; saved.message = 'n'; \
                           saved.stack.split('\\n')[0]";
            assert_eq!(after(make, renamed), "ConfigError: n", "{make}");
        }
        let fixed = "var first = saved.stack; saved.message = 'later'; saved.stack === first";
        assert_eq!(after("saved = new Error('m')", fixed), "true");
        let throwing = "Object.defineProperty(saved, 'name', { configurable: true, \
                        get() { throw 7 } }); var seen; try { saved.stack } catch (e) { seen = e } \
                        delete saved.name; seen + saved.stack.split('\\n')[0]";
        assert_eq!(after("saved = new Error('m')", throwing), "7Error: m");
        let nested = "class Nested extends Error { get name() { \
                      if (!this.seen) { this.seen = 1; this.stack } return 'Nested' } } \
                      function make() { return new Nested('m') } saved = make()";
        assert_saved(nested, "Nested: m", &["make", "<main>"]);
    }

    #[test]
    fn urls_of_unwound_frames_still_appear() {
        let mut realm = crate::realm::Realm::new().expect("realm");
        let mut host = crate::DefaultHost;
        let script = "function inner() { return new Error('boom') } var saved = inner();";
        let url = Some("https://example.test/app.js");
        let vm = &mut realm.vm;
        vm.eval_source_named(&mut host, script, url).expect("setup");
        let value = vm.eval_source(" saved.stack", &mut host).expect("read");
        let text = crate::builtins::to_text(vm, value).expect("text");
        assert_eq!(
            text,
            "Error: boom\n    at inner (https://example.test/app.js:1:1)\
             \n    at <main> (https://example.test/app.js:1:1)"
        );
    }

    #[derive(Default)]
    struct MemStore(RefCell<Vec<Vec<u8>>>);

    impl CodeStore for MemStore {
        fn min_bytes(&self) -> usize {
            1
        }

        fn put(&self, bytes: &[u8]) -> Option<u32> {
            let mut entries = self.0.borrow_mut();
            entries.push(bytes.to_vec());
            Some(entries.len() as u32)
        }

        fn read(&self, _key: u32, _offset: usize, _len: usize, _out: &mut Vec<u8>) -> bool {
            false
        }

        fn release(&self, _key: u32, _len: usize) {}
    }

    #[test]
    fn frames_outlive_chunk_eviction_atom_reclaim_and_collection() {
        let mut engine = Engine::new().expect("engine");
        let setup = "var saved = (function evictedOuter() { \
                     return (function evictedInner() { return new Error('m') })() })(); 0";
        run(&mut engine, setup);
        let vm = &mut engine.realm_mut().vm;
        let store = MemStore::default();
        let last = vm.chunks.len() as u32;
        for raw in last - 2..=last {
            let id = ChunkId(core::num::NonZeroU32::new(raw).expect("chunk"));
            assert!(evict_chunk(&mut vm.chunks, id, &store).expect("evict"));
        }
        vm.reclaim_atoms(0);
        vm.collect_garbage(&mut crate::DefaultHost);
        let text = run(&mut engine, "saved.stack");
        let names = ["evictedInner", "evictedOuter", "<main>"];
        assert_frames(&text, "Error: m", &names);
        let vm = &mut engine.realm_mut().vm;
        vm.collect_garbage(&mut crate::DefaultHost);
        assert_eq!(run(&mut engine, "saved.stack"), text);
    }

    #[test]
    fn a_foreign_payload_is_never_taken_for_a_trace() {
        let source = "var saved = new Error('kept'); saved.stack; \
                      var t = new Temporal.PlainTime(1, 2); \
                      Object.setPrototypeOf(t, Error.prototype); \
                      var made = Error.call(t, 'x'); \
                      Object.setPrototypeOf(t, Temporal.PlainTime.prototype); \
                      [made === t, t.hour, saved.stack.split('\\n')[0]].join('|')";
        let text = crate::eval_fresh(source).expect("foreign payload");
        assert_eq!(text, "false|1|Error: kept");
    }

    #[test]
    fn dead_errors_release_their_traces() {
        let mut engine = Engine::new().expect("engine");
        let live = |engine: &mut Engine| {
            let vm = &mut engine.realm_mut().vm;
            vm.collect_garbage(&mut crate::DefaultHost);
            vm.heap.stack_traces.live_len()
        };
        let before = live(&mut engine);
        let churn = "var saved = new Error('kept'); for (var i = 0; i < 100; i++) { \
                     new Error(i).stack; Error.call(saved, 'again'); \
                     try { null.x } catch (e) { e.message } } saved.stack; i";
        assert_eq!(run(&mut engine, churn), "100");
        assert_eq!(live(&mut engine), before + 1);
    }

    #[test]
    fn deep_stacks_keep_the_innermost_frames() {
        let recurse = "function leaf() { return new Error('m') } \
                       function down(n) { return n ? down(n - 1) : leaf() } saved = down(300)";
        let count = "saved.stack.split('\\n').length - 1 + saved.stack.slice(8, 32)";
        assert_eq!(after(recurse, count), "64\n    at leaf\n    at down");
        let overflow = "function forever() { forever() } \
                        try { forever() } catch (e) { saved = e }";
        let read = "saved.name + '|' + (saved.stack.split('\\n    at forever').length - 1)";
        assert_eq!(after(overflow, read), "RangeError|64");
    }
}
