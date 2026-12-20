// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `wind_test262` CLI: `--eval <code>` and the Test262 JSON reporter.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

use wind::builtins::promise::drain_microtasks;
use wind::compiler::compile_script;
use wind::error::{ErrorKind, JsError};
use wind::eval_fresh;
use wind::heap::{ClosureData, FLAG_CALLABLE, ObjHeader};
use wind::host::HostHooks;
use wind::module::runtime::{ModuleRuntime, ModuleSource, ModuleSourceLoader};
use wind::parser::parse_script;
use wind::realm::Realm;
use wind::value::Value;
use wind::vm::{NativeFnPtr, Vm, get_property};
use wind::{Atom, DefaultHost, SlabClass};

const FUEL_PER_TEST: u64 = 5_000_000;
const MAX_MICROTASK_STEPS: usize = 4096;

const SETUP_SCRIPT: &str = r#"
function $DONE(error) {
  if (error) {
    __ks_report(false);
  } else {
    __ks_report(true);
  }
}
function __ks_make_global() {
  return new Proxy({}, {
    get: function(target, key) { return __ks_global_get(key); },
    set: function(target, key, value) { __ks_global_set(key, value); return true; },
    has: function(target, key) { return __ks_global_has(key); },
    getOwnPropertyDescriptor: function(target, key) {
      if (!__ks_global_has(key)) return undefined;
      return { value: __ks_global_get(key), writable: true, enumerable: true, configurable: true };
    }
  });
}
var globalThis = __ks_make_global();
var $262 = {};
$262.global = __ks_make_global();
$262.evalScript = __ks_eval_script;
$262.createRealm = function() {
  return { global: __ks_make_global(), evalScript: __ks_eval_script };
};
$262.detachArrayBuffer = __ks_detach_array_buffer;
$262.gc = __ks_gc;
"#;

#[derive(Default)]
struct Meta {
    flags: Vec<String>,
    includes: Vec<String>,
    negative: bool,
    negative_phase: String,
    negative_type: Option<String>,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--eval") {
        return match eval_fresh(&args.get(1).cloned().unwrap_or_default()) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        };
    }
    match args.first().map(String::as_str) {
        Some("run") => match run_test262(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => {
                eprintln!("{message}");
                ExitCode::FAILURE
            }
        },
        _ => {
            eprintln!(
                "usage: wind_test262 --eval <code> | run --test262-path <dir> --output <dir>"
            );
            ExitCode::FAILURE
        }
    }
}

fn option_value(args: &[String], index: &mut usize, name: &str) -> Option<String> {
    if args.get(*index).map(String::as_str) == Some(name) {
        *index += 1;
        return args.get(*index).cloned();
    }
    None
}

fn run_test262(args: &[String]) -> Result<(), String> {
    let mut root: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut filter: Option<String> = None;
    let mut index = 0usize;
    while index < args.len() {
        if let Some(value) = option_value(args, &mut index, "--test262-path") {
            root = Some(PathBuf::from(value));
        } else if let Some(value) = option_value(args, &mut index, "--output") {
            output = Some(PathBuf::from(value));
        } else if let Some(value) = option_value(args, &mut index, "--config") {
            let _ = value;
        } else if let Some(value) = option_value(args, &mut index, "--filter") {
            filter = Some(value);
        }
        index += 1;
    }
    let root = root.ok_or_else(|| "missing --test262-path".to_owned())?;
    let output = output.ok_or_else(|| "missing --output".to_owned())?;
    let mut files = Vec::new();
    collect_tests(&root.join("test"), &root.join("test"), &mut files)?;
    files.sort();
    let harness = root.join("harness");
    let mut cases: Vec<(String, char)> = Vec::with_capacity(files.len());
    for path in files {
        let relative = path
            .strip_prefix(root.join("test"))
            .map_err(|_| "test path escaped root".to_owned())?;
        let name = relative.to_string_lossy().replace('\\', "/");
        let case_name = name.trim_end_matches(".js").to_owned();
        if let Some(pattern) = &filter
            && !case_name.contains(pattern)
        {
            continue;
        }
        let source = match fs::read_to_string(&path) {
            Ok(source) => source,
            Err(_) => {
                cases.push((case_name, 'F'));
                continue;
            }
        };
        let status = evaluate_case(&harness, &path, &source);
        cases.push((case_name, status));
    }
    fs::create_dir_all(&output).map_err(|error| format!("cannot create output dir: {error}"))?;
    let json = render_report(&cases);
    fs::write(output.join("latest.json"), json)
        .map_err(|error| format!("cannot write latest.json: {error}"))?;
    Ok(())
}

fn collect_tests(dir: &Path, root: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries =
        fs::read_dir(dir).map_err(|error| format!("cannot read {}: {error}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("read_dir entry failed: {error}"))?;
        let path = entry.path();
        if path.is_dir() {
            collect_tests(&path, root, out)?;
        } else if path.extension().is_some_and(|ext| ext == "js") {
            let name = path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("");
            if !name.ends_with("FIXTURE.js") && path.starts_with(root) {
                out.push(path);
            }
        }
    }
    Ok(())
}

fn parse_meta(source: &str) -> Meta {
    let mut meta = Meta::default();
    let Some(start) = source.find("/*---") else {
        return meta;
    };
    let rest = &source[start + 5..];
    let Some(end) = rest.find("---*/") else {
        return meta;
    };
    let block = &rest[..end];
    let mut list_key: Option<&str> = None;
    for line in block.lines() {
        let trimmed = line.trim();
        if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("-"))
        {
            let item = item.trim().trim_matches('"').trim_matches('\'');
            match list_key {
                Some("flags") if !item.is_empty() => meta.flags.push(item.to_owned()),
                Some("includes") if !item.is_empty() => meta.includes.push(item.to_owned()),
                _ => {}
            }
            continue;
        }
        list_key = None;
        if let Some(rest) = trimmed.strip_prefix("flags:") {
            parse_list(rest, &mut meta.flags);
            if rest.trim().is_empty() {
                list_key = Some("flags");
            }
        } else if let Some(rest) = trimmed.strip_prefix("includes:") {
            parse_list(rest, &mut meta.includes);
            if rest.trim().is_empty() {
                list_key = Some("includes");
            }
        } else if trimmed.starts_with("negative:") {
            meta.negative = true;
        } else if let Some(rest) = trimmed.strip_prefix("phase:") {
            meta.negative_phase = rest.trim().to_owned();
        } else if let Some(rest) = trimmed.strip_prefix("type:")
            && (!meta.negative || meta.negative_type.is_none())
        {
            meta.negative_type = Some(rest.trim().to_owned());
        }
    }
    meta
}

fn parse_list(rest: &str, into: &mut Vec<String>) {
    let trimmed = rest.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(trimmed);
    for item in inner.split(',') {
        let item = item.trim().trim_matches('"').trim_matches('\'');
        if !item.is_empty() {
            into.push(item.to_owned());
        }
    }
}

fn harness_source(harness: &Path, includes: &[String]) -> Option<String> {
    let mut names = vec!["sta.js".to_owned(), "assert.js".to_owned()];
    names.extend(includes.iter().cloned());
    let mut combined = String::new();
    for name in names {
        let path = harness.join(&name);
        if let Ok(text) = fs::read_to_string(path) {
            combined.push_str(&text);
            combined.push('\n');
        } else if name != "sta.js" && name != "assert.js" {
            return None;
        }
    }
    Some(combined)
}

fn kind_name(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::Error => "Error",
        ErrorKind::SyntaxError => "SyntaxError",
        ErrorKind::TypeError => "TypeError",
        ErrorKind::ReferenceError => "ReferenceError",
        ErrorKind::RangeError => "RangeError",
        ErrorKind::UriError => "URIError",
        ErrorKind::EvalError => "EvalError",
        ErrorKind::AggregateError => "AggregateError",
        ErrorKind::InternalError => "InternalError",
    }
}

fn matches_error(error: &JsError, expected: Option<&String>) -> bool {
    let Some(expected) = expected else {
        return true;
    };
    kind_name(error.kind) == expected
}

fn install_native(vm: &mut Vm, name: &str, func: NativeFnPtr) {
    let atom = vm.atoms.intern(name);
    let value = vm.register_native(atom, func);
    vm.declare_global(atom, value, true);
}

fn install_host(realm: &mut Realm, host: &mut dyn HostHooks<Vm>) -> Result<(), JsError> {
    let vm = &mut realm.vm;
    install_native(vm, "__ks_report", report_native);
    install_native(vm, "__ks_eval_script", eval_script_native);
    install_native(vm, "__ks_global_get", global_get_native);
    install_native(vm, "__ks_global_set", global_set_native);
    install_native(vm, "__ks_global_has", global_has_native);
    install_native(vm, "__ks_detach_array_buffer", detach_array_buffer_native);
    install_native(vm, "__ks_gc", gc_native);
    vm.eval_source(SETUP_SCRIPT, host).map(|_| ())
}

fn arg(args: &[Value], index: usize) -> Value {
    args.get(index).copied().unwrap_or(Value::UNDEFINED)
}

fn value_text(vm: &Vm, value: Value) -> Option<String> {
    let id = value.as_string()?;
    let units = vm.heap.string_code_units(id);
    Some(String::from_utf16_lossy(&units))
}

fn string_arg(vm: &Vm, args: &[Value], index: usize) -> Result<String, JsError> {
    let value = arg(args, index);
    value_text(vm, value)
        .ok_or_else(|| JsError::new(ErrorKind::TypeError, "expected a string argument"))
}

fn key_atom(vm: &mut Vm, key: Value) -> Option<Atom> {
    if let Some(text) = value_text(vm, key) {
        return Some(vm.atoms.intern(&text));
    }
    if let Some(int) = key.as_i32() {
        return Some(vm.atoms.intern(&int.to_string()));
    }
    None
}

fn report_native(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let called = vm.atoms.intern("$ks_done_called");
    vm.declare_global(called, Value::TRUE, true);
    if arg(args, 0).as_bool() != Some(true) {
        let failed = vm.atoms.intern("$ks_done_failed");
        vm.declare_global(failed, Value::TRUE, true);
    }
    Ok(Value::UNDEFINED)
}

fn eval_script_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let source = string_arg(vm, args, 0)?;
    let program = parse_script(&source, &mut vm.atoms, false)?;
    let chunk = compile_script(&program, &mut vm.heap, &mut vm.atoms, &mut vm.chunks, false)?;
    let index = vm.heap.alloc_closure(ClosureData {
        chunk: Some(chunk),
        env: None,
        upvalues: Vec::new(),
    });
    let mut header = ObjHeader::new(wind::ObjectKind::Closure);
    header.proto = vm.intrinsics.function_proto;
    header.flags |= FLAG_CALLABLE;
    let id = vm.heap.alloc_object(SlabClass::Class0, header);
    let callee = Value::from_object(id);
    vm.heap.keep_alive_until_job_end(callee);
    let mut patched = vm.heap.header(id);
    patched.payload = u64::from(index);
    vm.heap.set_header(id, &patched);
    let this_atom = vm.atoms.intern("globalThis");
    let this = vm
        .global_binding(this_atom)
        .filter(|binding| binding.defined)
        .map_or(Value::UNDEFINED, |binding| binding.value);
    vm.call_value(callee, this, &[], host)
}

fn global_get_native(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let key = arg(args, 0);
    let Some(atom) = key_atom(vm, key) else {
        return Ok(Value::UNDEFINED);
    };
    let value = vm
        .global_binding(atom)
        .filter(|binding| binding.defined)
        .map_or(Value::UNDEFINED, |binding| binding.value);
    Ok(value)
}

fn global_set_native(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let key = arg(args, 0);
    let value = arg(args, 1);
    if let Some(atom) = key_atom(vm, key) {
        vm.declare_global(atom, value, true);
    }
    Ok(Value::UNDEFINED)
}

fn global_has_native(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let key = arg(args, 0);
    let present = key_atom(vm, key).is_some_and(|atom| {
        vm.global_binding(atom)
            .is_some_and(|binding| binding.defined)
    });
    Ok(if present { Value::TRUE } else { Value::FALSE })
}

fn detach_array_buffer_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let buffer = arg(args, 0);
    let Some(id) = buffer.as_object() else {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "detachArrayBuffer requires an ArrayBuffer",
        ));
    };
    if vm.heap.kind_of(id) != wind::ObjectKind::ArrayBuffer {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "detachArrayBuffer requires an ArrayBuffer",
        ));
    }
    let transfer_atom = vm.atoms.intern("transfer");
    let transfer = get_property(vm, host, buffer, transfer_atom)?;
    if transfer.is_undefined() {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "ArrayBuffer has no transfer method",
        ));
    }
    vm.call_value(transfer, buffer, &[], host)?;
    Ok(Value::UNDEFINED)
}

fn gc_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let _ = vm.collect_garbage(host);
    Ok(Value::UNDEFINED)
}

fn async_done_ok(vm: &mut Vm) -> bool {
    let called_atom = vm.atoms.intern("$ks_done_called");
    let called = vm
        .global_binding(called_atom)
        .is_some_and(|binding| binding.defined && binding.value.as_bool() == Some(true));
    let failed_atom = vm.atoms.intern("$ks_done_failed");
    let failed = vm
        .global_binding(failed_atom)
        .is_some_and(|binding| binding.defined && binding.value.as_bool() == Some(true));
    called && !failed
}

fn classify(result: Result<(), JsError>, meta: &Meta, async_ok: bool) -> char {
    match result {
        Ok(()) => {
            if meta.negative {
                'F'
            } else if async_ok {
                'O'
            } else {
                'F'
            }
        }
        Err(error) => {
            if meta.negative && matches_error(&error, meta.negative_type.as_ref()) {
                'O'
            } else {
                'F'
            }
        }
    }
}

fn run_script_variant(
    prefix: &str,
    source: &str,
    strict: bool,
    is_async: bool,
    meta: &Meta,
) -> char {
    let mut host = DefaultHost;
    let mut realm = match Realm::new() {
        Ok(realm) => realm,
        Err(_) => return 'F',
    };
    if install_host(&mut realm, &mut host).is_err() {
        return 'F';
    }
    realm.vm.fuel = FUEL_PER_TEST;
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut combined = String::with_capacity(prefix.len() + source.len() + 32);
        if strict {
            combined.push_str("\"use strict\";\n");
        }
        combined.push_str(prefix);
        combined.push_str(source);
        let mut result = realm.vm.eval_source(&combined, &mut host).map(|_| ());
        if result.is_ok() {
            result = drain_microtasks(&mut realm.vm, &mut host, MAX_MICROTASK_STEPS).map(|_| ());
        }
        let async_ok = if result.is_ok() && is_async {
            async_done_ok(&mut realm.vm)
        } else {
            true
        };
        (result, async_ok)
    }));
    match outcome {
        Err(_) => 'P',
        Ok((result, async_ok)) => classify(result, meta, async_ok),
    }
}

fn run_module_variant(
    prefix: &str,
    source: &str,
    path: &Path,
    is_async: bool,
    meta: &Meta,
) -> char {
    let mut host = DefaultHost;
    let mut realm = match Realm::new() {
        Ok(realm) => realm,
        Err(_) => return 'F',
    };
    if install_host(&mut realm, &mut host).is_err() {
        return 'F';
    }
    realm.vm.fuel = FUEL_PER_TEST;
    let entry_path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|dir| dir.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let entry_url = normalize_path(&entry_path)
        .to_string_lossy()
        .replace('\\', "/");
    let mut combined = String::with_capacity(prefix.len() + source.len() + 1);
    combined.push_str(prefix);
    combined.push_str(source);
    let mut loader = FsModuleLoader {
        entry_url: entry_url.clone(),
        entry_source: combined,
    };
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut runtime = ModuleRuntime::new();
        let mut result = runtime
            .load_and_evaluate(&mut realm, &mut loader, &entry_url)
            .map(|_| ());
        if result.is_ok() {
            result = drain_microtasks(&mut realm.vm, &mut host, MAX_MICROTASK_STEPS).map(|_| ());
        }
        let async_ok = if result.is_ok() && is_async {
            async_done_ok(&mut realm.vm)
        } else {
            true
        };
        (result, async_ok)
    }));
    match outcome {
        Err(_) => 'P',
        Ok((result, async_ok)) => classify(result, meta, async_ok),
    }
}

struct FsModuleLoader {
    entry_url: String,
    entry_source: String,
}

impl ModuleSourceLoader for FsModuleLoader {
    fn resolve_specifier(
        &mut self,
        specifier: &str,
        referrer: Option<&str>,
        _mod_type: Option<&str>,
    ) -> Result<String, JsError> {
        if !is_relative_specifier(specifier) {
            return Ok(specifier.to_owned());
        }
        let base = if specifier.starts_with('/') {
            PathBuf::new()
        } else {
            referrer
                .and_then(|url| Path::new(url).parent())
                .map(Path::to_path_buf)
                .unwrap_or_default()
        };
        let resolved = normalize_path(&base.join(specifier));
        Ok(resolved.to_string_lossy().replace('\\', "/"))
    }

    fn load_source(&mut self, url: &str, mod_type: Option<&str>) -> Result<ModuleSource, JsError> {
        if url == self.entry_url && mod_type.is_none() {
            return Ok(ModuleSource::Source(self.entry_source.clone()));
        }
        let text = fs::read_to_string(url).map_err(|_| {
            JsError::new(ErrorKind::SyntaxError, format!("cannot load module {url}"))
        })?;
        Ok(module_source_for(url, mod_type, text))
    }
}

fn is_relative_specifier(specifier: &str) -> bool {
    specifier == "."
        || specifier == ".."
        || specifier.starts_with("./")
        || specifier.starts_with("../")
        || specifier.starts_with('/')
}

fn module_source_for(url: &str, mod_type: Option<&str>, text: String) -> ModuleSource {
    match mod_type {
        Some("json") => ModuleSource::Json(text),
        Some("text") => ModuleSource::Text(text),
        Some(_) => ModuleSource::Source(text),
        None => {
            let extension = Path::new(url).extension().and_then(|ext| ext.to_str());
            if extension == Some("json") {
                ModuleSource::Json(text)
            } else if extension == Some("txt") {
                ModuleSource::Text(text)
            } else {
                ModuleSource::Source(text)
            }
        }
    }
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn evaluate_case(harness: &Path, path: &Path, source: &str) -> char {
    let meta = parse_meta(source);
    let raw = meta.flags.iter().any(|flag| flag == "raw");
    let prefix = if raw {
        String::new()
    } else {
        match harness_source(harness, &meta.includes) {
            Some(prefix) => prefix,
            None => return 'I',
        }
    };
    let is_async = meta.flags.iter().any(|flag| flag == "async");
    if meta.flags.iter().any(|flag| flag == "module") {
        return run_module_variant(&prefix, source, path, is_async, &meta);
    }
    let strict_variants: Vec<bool> = if meta.flags.iter().any(|flag| flag == "onlyStrict") {
        vec![true]
    } else if meta.flags.iter().any(|flag| flag == "noStrict") {
        vec![false]
    } else {
        vec![false, true]
    };
    for strict in strict_variants {
        let status = run_script_variant(&prefix, source, strict, is_async, &meta);
        if status != 'O' {
            return status;
        }
    }
    'O'
}

fn escape_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch < ' ' => {
                out.push_str(&format!("\\u{:04x}", ch as u32));
            }
            ch => out.push(ch),
        }
    }
    out
}

fn render_report(cases: &[(String, char)]) -> String {
    let mut out = String::from("{\"r\":{\"n\":\"test\",\"t\":[");
    for (index, (name, status)) in cases.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str("{\"n\":\"");
        out.push_str(&escape_json(name));
        out.push_str("\",\"r\":\"");
        out.push(*status);
        out.push_str("\"}");
    }
    out.push_str("],\"s\":[],\"a\":{\"t\":");
    out.push_str(&cases.len().to_string());
    out.push_str("}}}");
    out
}
