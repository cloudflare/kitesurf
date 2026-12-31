// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct stack trace formatting for the common path where `Error.prepareStackTrace` is unset.
//! Formats straight into `TextBuilder` without `Vec<FrameInfo>`, `String` copies, or `fmt::write`.

use alloc::sync::Arc;

use smallvec::SmallVec;

use crate::atom::{Atom, AtomTable};
use crate::builtins::object::own_entry;
use crate::builtins::{R, to_str};
use crate::compiler::bytecode::{ChunkArena, ChunkStorage};
use crate::compiler::lazy_store::LazyStore;
use crate::heap::{ObjectKind, StackFrame, StackTraceData};
use crate::host::HostHooks;
use crate::string::{StringArena, Text, TextBuilder};
use crate::value::{ChunkId, ObjectId, ShapeId, StringId, Value};
use crate::vm::{Vm, get_property};

use super::position::SourceTables;
use super::{Frames, trace_of, trace_slot};

const SUPPRESSED_ERROR: &[u8] = b"SuppressedError";

fn is_proxy_or_host(vm: &Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    matches!(header.kind, ObjectKind::Proxy | ObjectKind::Host) || header.shape == ShapeId::PROXY
}

/// Reads `error.name` without `get_property` when it is an own or prototype data property.
/// Returns `None` on accessors, proxies, or missing names so callers run full lookup.
fn read_name_fast(vm: &Vm, id: ObjectId) -> Option<Value> {
    if let Some(entry) = own_entry(vm, id, Atom::NAME) {
        return (!entry.flags.is_accessor()).then_some(entry.value);
    }
    if is_proxy_or_host(vm, id) {
        return None;
    }
    let proto = vm.heap.header(id).proto?;
    if is_proxy_or_host(vm, proto) {
        return None;
    }
    let entry = own_entry(vm, proto, Atom::NAME)?;
    (!entry.flags.is_accessor()).then_some(entry.value)
}

/// Checks whether `Error.prepareStackTrace` may exist or trigger a proxy trap on `Error`.
/// Returns `false` when the chain is ordinary and none of its objects owns the key.
fn maybe_has_prepare(vm: &mut Vm) -> bool {
    if vm.proposals {
        return false;
    }
    let Some(ctor_id) = vm.intrinsics.error_ctor else {
        return false;
    };
    let atom = vm
        .source_tables
        .prepare_stack_trace_atom(&vm.atoms, vm.heap.gc_count());
    let mut cursor = Some(ctor_id);
    while let Some(id) = cursor {
        if is_proxy_or_host(vm, id) {
            return true;
        }
        if let Some(key) = atom
            && own_entry(vm, id, key).is_some()
        {
            return true;
        }
        cursor = vm.heap.header(id).proto;
    }
    false
}

fn is_suppressed_error(strings: &StringArena, name_id: Option<StringId>) -> bool {
    let Some(id) = name_id else {
        return false;
    };
    if strings.len(id) != SUPPRESSED_ERROR.len() as u32 {
        return false;
    }
    match strings.text(id) {
        Some(Text::Latin1(bytes)) => bytes == SUPPRESSED_ERROR,
        Some(Text::Utf16(units)) => units
            .iter()
            .zip(SUPPRESSED_ERROR)
            .all(|(&unit, &byte)| unit == u16::from(byte)),
        Some(Text::Wide(_)) | None => strings.name_text(id) == "SuppressedError",
    }
}

fn chunk_name_atom(chunks: &ChunkArena, lazy_store: &LazyStore, id: ChunkId) -> Atom {
    let Some(chunk) = chunks.get(id) else {
        return Atom::INVALID;
    };
    match &chunk.storage {
        ChunkStorage::Lazy(lazy_id) => lazy_store
            .entry(*lazy_id)
            .map_or(Atom::INVALID, |entry| entry.name()),
        _ => chunk.name(),
    }
}

/// Resolves a frame's display name from its chunk without allocating.
/// Script, module, and `new Function` chunks stay unnamed; `eval` and inferred names stay visible.
pub(super) fn stack_chunk_name<'a>(
    chunks: &'a ChunkArena,
    lazy_store: &'a LazyStore,
    atoms: &'a AtomTable,
    id: ChunkId,
) -> Option<&'a str> {
    let chunk = chunks.get(id)?;
    let declared = chunk_name_atom(chunks, lazy_store, id);
    let inferred = match &chunk.storage {
        ChunkStorage::Resident(body) => body.inferred_name,
        ChunkStorage::Swapped(meta) => meta.inferred_name,
        ChunkStorage::Lazy(lazy_id) => lazy_store
            .entry(*lazy_id)
            .map_or(Atom::INVALID, |entry| entry.inferred_name()),
        ChunkStorage::Freed(_) => Atom::INVALID,
    };
    if let Some(name) = atoms.resolve(declared) {
        if matches!(name, "script" | "module") {
            return None;
        }
        if !name.is_empty() {
            return Some(name);
        }
    }
    if chunks.is_anonymous_source(id) {
        return None;
    }
    atoms.resolve(inferred).filter(|name| !name.is_empty())
}

fn chunk_source_url<'a>(
    chunks: &'a ChunkArena,
    lazy_store: &'a LazyStore,
    id: ChunkId,
) -> Option<&'a str> {
    let chunk = chunks.get(id)?;
    match &chunk.storage {
        ChunkStorage::Lazy(lazy_id) => {
            let entry = lazy_store.entry(*lazy_id)?;
            let script = lazy_store.script_of(*lazy_id, entry);
            lazy_store.script_url_ref(script).map(Arc::as_ref)
        }
        _ => chunks
            .source_url_by_id(chunks.source_id_of(id))
            .map(Arc::as_ref),
    }
}

fn push_str_text(builder: &mut TextBuilder, text: &str) {
    if text.is_ascii() {
        builder.push_ascii(text.as_bytes());
        return;
    }
    let units: SmallVec<[u16; 32]> = text.encode_utf16().collect();
    builder.push_text(Text::Utf16(&units));
}

fn push_usize(builder: &mut TextBuilder, mut value: usize) {
    let mut buf = [0u8; 20];
    let mut at = buf.len();
    loop {
        at -= 1;
        buf[at] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    builder.push_ascii(&buf[at..]);
}

fn push_header(
    builder: &mut TextBuilder,
    strings: &StringArena,
    name_id: Option<StringId>,
    msg_id: Option<StringId>,
) {
    let name_empty = name_id.is_some_and(|id| strings.len(id) == 0);
    if !name_empty {
        match name_id {
            Some(id) => builder.push_string(strings, id),
            None => builder.push_ascii(b"Error"),
        }
    }
    let Some(msg) = msg_id else {
        return;
    };
    if strings.len(msg) == 0 {
        return;
    }
    if !name_empty {
        builder.push_ascii(b": ");
    }
    builder.push_string(strings, msg);
}

fn append_frames_fast(
    builder: &mut TextBuilder,
    chunks: &ChunkArena,
    lazy_store: &LazyStore,
    atoms: &AtomTable,
    tables: &mut SourceTables,
    frames: &[StackFrame],
) {
    for frame in frames {
        let name = stack_chunk_name(chunks, lazy_store, atoms, frame.chunk);
        let (line, column, own_url) = tables.locate_frame(
            chunks,
            lazy_store,
            frame.chunk,
            frame.offset,
            frame.resolved,
        );
        let url = own_url
            .or_else(|| chunk_source_url(chunks, lazy_store, frame.chunk))
            .unwrap_or("<anonymous>");
        builder.push_ascii(b"\n    at ");
        if let Some(name) = name {
            if frame.construct {
                builder.push_ascii(b"new ");
            }
            push_str_text(builder, name);
            builder.push_ascii(b" (");
            push_str_text(builder, url);
            builder.push_ascii(b":");
            push_usize(builder, line);
            builder.push_ascii(b":");
            push_usize(builder, column);
            builder.push_ascii(b")");
        } else {
            push_str_text(builder, url);
            builder.push_ascii(b":");
            push_usize(builder, line);
            builder.push_ascii(b":");
            push_usize(builder, column);
        }
    }
}

#[cold]
#[inline(never)]
fn load_unresident_frames(vm: &mut Vm, slot: u32) {
    let frames: Frames = match vm.heap.stack_traces.get_raw(slot) {
        Some(StackTraceData::Frames(frames, _)) => frames.clone(),
        _ => return,
    };
    for frame in &frames {
        if !frame.resolved {
            let _ = vm.load_chunk(frame.chunk);
        }
    }
}

fn resolve_message(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    error: Value,
    id: ObjectId,
    name_id: Option<StringId>,
) -> R<Option<StringId>> {
    let constructed = trace_of(vm, id).and_then(|trace| match trace {
        StackTraceData::Frames(_, message) => *message,
        _ => None,
    });
    if let Some(sid) = constructed {
        return Ok((sid != StringId::EMPTY).then_some(sid));
    }
    let base = vm.enter_roots();
    if let Some(sid) = name_id {
        vm.root_temp(Value::from_string(sid));
    }
    let result = (|| -> R<Option<StringId>> {
        let val = get_property(vm, host, error, Atom::MESSAGE)?;
        if val.is_undefined() {
            return Ok(None);
        }
        Ok(Some(to_str(vm, host, val)?))
    })();
    vm.exit_roots(base);
    result
}

/// Formats an error's stack directly into `TextBuilder` on first read when no
/// `Error.prepareStackTrace` hook is present, falling back to `finish_with_prepare` if set.
pub(super) fn read(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: ObjectId) -> R<Value> {
    match trace_of(vm, id) {
        None => return Ok(Value::UNDEFINED),
        Some(&StackTraceData::Text(text)) => return Ok(Value::from_string(text)),
        Some(&StackTraceData::Override(value)) => return Ok(value),
        Some(StackTraceData::Frames(..)) => {}
    }
    let error = Value::from_object(id);
    let name_val = match read_name_fast(vm, id) {
        Some(value) => value,
        None => get_property(vm, host, error, Atom::NAME)?,
    };
    let name_id = if name_val.is_undefined() {
        None
    } else if let Some(sid) = name_val.as_string() {
        Some(sid)
    } else {
        Some(to_str(vm, host, name_val)?)
    };
    let msg_id = resolve_message(vm, host, error, id, name_id)?;
    let Some(slot) = trace_slot(vm, id) else {
        return Ok(Value::UNDEFINED);
    };
    if maybe_has_prepare(vm) {
        return super::finish_with_prepare(vm, host, id, name_id, msg_id);
    }
    let needs_load = match vm.heap.stack_traces.get_raw(slot) {
        Some(StackTraceData::Frames(frames, _)) => frames.iter().any(|frame| {
            !frame.resolved
                && vm
                    .chunks
                    .get(frame.chunk)
                    .is_none_or(|chunk| chunk.as_resident().is_none())
        }),
        Some(&StackTraceData::Text(text)) => return Ok(Value::from_string(text)),
        Some(&StackTraceData::Override(value)) => return Ok(value),
        None => return Ok(Value::UNDEFINED),
    };
    if needs_load {
        load_unresident_frames(vm, slot);
    }
    let with_frames = !is_suppressed_error(&vm.heap.strings, name_id);
    let builder = {
        let Vm {
            chunks,
            lazy_store,
            atoms,
            heap,
            source_tables,
            ..
        } = vm;
        let Some(StackTraceData::Frames(frames, _)) = heap.stack_traces.get_raw(slot) else {
            return Ok(Value::UNDEFINED);
        };
        let cap = if with_frames {
            32 + frames.len() * 48
        } else {
            32
        };
        let mut builder = TextBuilder::with_capacity(cap);
        push_header(&mut builder, &heap.strings, name_id, msg_id);
        if with_frames {
            append_frames_fast(
                &mut builder,
                chunks,
                lazy_store,
                atoms,
                source_tables,
                frames,
            );
        }
        builder
    };
    let text_id = builder.finish(&mut vm.heap.strings);
    if let Some(mut trace) = vm.heap.stack_traces.get_raw_mut(slot) {
        *trace = StackTraceData::Text(text_id);
    }
    Ok(Value::from_string(text_id))
}

#[cfg(test)]
mod tests {
    use alloc::string::String;

    use crate::{Engine, eval_fresh};

    fn eval(source: &str) -> String {
        eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn fast_format_covers_header_edges_unicode_and_suppressed() {
        let source = r#"(() => {
          function Ctor() { this.e = new Error("c"); }
          function \u03b1() { return new Error("x"); }
          const e1 = new Error("hello");
          const e2 = new Error("");
          const e3 = new Error("only"); e3.name = "";
          const e4 = new Error(""); e4.name = "";
          const e5 = new Error("sup"); e5.name = "SuppressedError";
          const e6 = new Error("caf\u00e9 \u{1F600} \uD800");
          const e7 = \u03b1();
          const e8 = new Ctor().e;
          let same1, same2;
          for (let i = 0; i < 3; i++) {
            const err = new Error("loop");
            if (i === 0) same1 = err.stack;
            if (i === 2) same2 = err.stack;
          }
          const p1 = new Error("p"), p2 = new Error("p");
          return [
            e1.stack.split("\n")[0],
            e1.stack.includes("\n    at "),
            e2.stack.split("\n")[0],
            e2.stack.includes("\n    at "),
            e3.stack.split("\n")[0],
            e3.stack.includes("\n    at "),
            e4.stack.startsWith("\n    at "),
            e5.stack,
            e6.stack.split("\n")[0].length + ":" + e6.stack.charCodeAt(15).toString(16),
            e7.stack.includes("\n    at \u03b1 ("),
            e8.stack.includes("\n    at new Ctor ("),
            same1 === same2,
            p1.stack !== p2.stack,
          ].join("|");
        })()"#;
        assert_eq!(
            eval(source),
            "Error: hello|true|Error|true|only|true|true|SuppressedError: sup|\
             16:d800|true|true|true|true"
        );
    }

    #[test]
    fn fast_format_bails_out_on_name_getters_proxies_and_prepare_stack_trace() {
        let source = r#"(() => {
          const log = [];
          const e1 = new Error("g");
          Error.prepareStackTrace = (err, sites) => "PREP:" + sites.length;
          const r1 = e1.stack;
          delete Error.prepareStackTrace;
          const r2 = new Error("after").stack.split("\n")[0];

          const origDesc = Object.getOwnPropertyDescriptor(Error.prototype, "name");
          Object.defineProperty(Error.prototype, "name", {
            get() { log.push("protoName"); return "DynProto"; },
            configurable: true,
          });
          const r3 = new Error("p").stack.split("\n")[0];
          Object.defineProperty(Error.prototype, "name", origDesc);

          Object.defineProperty(Error, "prepareStackTrace", {
            get() { log.push("prepGet"); return undefined; },
            configurable: true,
          });
          const r4 = new Error("q").stack.split("\n")[0];
          delete Error.prepareStackTrace;

          const origProto = Object.getPrototypeOf(Error);
          Object.setPrototypeOf(Error, new Proxy(origProto, {
            get(t, k, r) {
              if (k === "prepareStackTrace") log.push("prepProxy");
              return Reflect.get(t, k, r);
            },
          }));
          const r5 = new Error("pr").stack.split("\n")[0];
          Object.setPrototypeOf(Error, origProto);

          const obj = {
            name: { toString() { return "Boxed"; } },
            message: { toString() { return "Msg"; } },
          };
          Error.captureStackTrace(obj);
          const r6 = obj.stack.split("\n")[0];

          return [r1.startsWith("PREP:"), r2, r3, r4, r5, r6, log.join(",")].join("|");
        })()"#;
        assert_eq!(
            eval(source),
            "true|Error: after|DynProto: p|Error: q|Error: pr|Boxed: Msg|\
             protoName,prepGet,prepProxy"
        );
    }

    #[test]
    fn position_cache_survives_gc_eviction_and_reused_chunks() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script("function make() { return new Error('x').stack; }")
            .expect("setup");
        let first = engine.eval_script("make()").expect("first");
        let second = engine.eval_script("make()").expect("second");
        assert_eq!(first, second);
        assert!(first.contains("\n    at make (<anonymous>:1:"), "{first}");

        engine.realm_mut().vm.chunks.note_eviction();
        let after_evict = engine.eval_script("make()").expect("after evict");
        assert_eq!(after_evict, first);

        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        let custom = engine
            .eval_script(
                r#"eval("function f() {\n\nreturn new Error('y').stack;\n}\nconst a = f(), b = f(); [a.split('\\n')[1], b.split('\\n')[1]].join('|')\n//# sourceURL=custom.js")"#,
            )
            .expect("custom url");
        assert_eq!(custom, "    at f (custom.js:3:8)|    at f (custom.js:3:8)");
    }
}
