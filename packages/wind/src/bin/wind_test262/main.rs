// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `wind_test262` CLI: `--eval <code>` and the Test262 JSON reporter.

mod agent;
mod membrane;
mod module_session;
mod realms;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use wind::error::{ErrorKind, JsError};
use wind::eval_fresh_with_options;
use wind::module::runtime::take_thrown_value;
use wind::realm::Realm;
use wind::vm::{Vm, get_property};

use realms::{RealmHost, install_host, normalize_path, test262_options, value_text};

// Equals the production loop budget in packages/core/src/js/wind_bridge/security.rs.
const FUEL_PER_TEST: u64 = 50_000_000;
const AGENT_DRAIN_MS: u64 = 5_000;

#[derive(Default)]
struct Meta {
    flags: Vec<String>,
    includes: Vec<String>,
    negative: bool,
    negative_phase: String,
    negative_type: Option<String>,
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let lazy = args.iter().any(|arg| arg == "--lazy");
    args.retain(|arg| arg != "--lazy");
    if args.first().map(String::as_str) == Some("--eval") {
        return match eval_fresh_with_options(
            &args.get(1).cloned().unwrap_or_default(),
            test262_options(lazy),
        ) {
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
        Some("run") => match run_test262(&args[1..], lazy) {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => {
                eprintln!("{message}");
                ExitCode::FAILURE
            }
        },
        _ => {
            eprintln!(
                "usage: wind_test262 [--lazy] --eval <code> | \
                 run [--lazy] --test262-path <dir> --output <dir>"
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

fn run_test262(args: &[String], lazy: bool) -> Result<(), String> {
    agent::set_lazy(lazy);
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
        let status = evaluate_case(&harness, &path, &source, lazy);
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
    // One test ends its lines with CR alone, which `lines` takes for a single long line.
    for line in block.split(['\r', '\n']) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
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

fn matches_error(vm: &mut Vm, error: &JsError, expected: Option<&String>) -> bool {
    let Some(expected) = expected else {
        return true;
    };
    if kind_name(error.kind) == expected {
        return true;
    }
    let Some(value) = take_thrown_value(vm, error) else {
        return false;
    };
    vm.native_objects.push(value);
    let mut host = RealmHost;
    let ctor_atom = vm.atoms.intern("constructor");
    let Ok(ctor) = get_property(vm, &mut host, value, ctor_atom) else {
        return false;
    };
    let name_atom = vm.atoms.intern("name");
    get_property(vm, &mut host, ctor, name_atom)
        .ok()
        .and_then(|name| value_text(vm, name))
        .is_some_and(|name| name == *expected)
}

#[rustfmt::skip]
fn async_done_ok(vm: &mut wind::vm::Vm) -> bool {
    let called_atom = vm.atoms.intern("$ks_done_called");
    let failed_atom = vm.atoms.intern("$ks_done_failed");
    let called = vm.global_binding(called_atom).is_some_and(|b| b.defined && b.value.as_bool() == Some(true));
    let failed = vm.global_binding(failed_atom).is_some_and(|b| b.defined && b.value.as_bool() == Some(true));
    called && !failed
}
#[rustfmt::skip]
fn classify(vm: &mut Vm, result: Result<(), JsError>, meta: &Meta, async_ok: bool) -> char {
    match result {
        Ok(()) => if meta.negative { 'F' } else if async_ok { 'O' } else { 'F' },
        Err(error) => if meta.negative && matches_error(vm, &error, meta.negative_type.as_ref()) { 'O' } else { 'F' },
    }
}

fn entry_url_for(path: &Path) -> String {
    let entry_path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|dir| dir.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    normalize_path(&entry_path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// Detects Test262 cases that create extra realms so they switch to name-based globals
/// while the VM is idle, keeping global quickening active for single-realm tests.
fn uses_create_realm(prefix: &str, source: &str, path: &Path) -> bool {
    if prefix.contains("createRealm") || source.contains("createRealm") {
        return true;
    }
    if !source.contains("_FIXTURE") {
        return false;
    }
    let Some(dir) = path.parent() else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().contains("_FIXTURE") {
            continue;
        }
        if std::fs::read_to_string(entry.path()).is_ok_and(|text| text.contains("createRealm")) {
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn run_script_variant(
    prefix: &str,
    source: &str,
    path: &Path,
    strict: bool,
    is_async: bool,
    meta: &Meta,
    use_agent: bool,
    lazy: bool,
) -> char {
    let mut host = RealmHost;
    let mut realm = match Realm::with_options(test262_options(lazy)) {
        Ok(realm) => realm,
        Err(_) => return 'F',
    };
    if install_host(&mut realm, &mut host, use_agent, is_async).is_err() {
        return 'F';
    }
    if uses_create_realm(prefix, source, path) {
        realm.vm.resolve_globals_by_name();
    }
    realm.vm.fuel = FUEL_PER_TEST;
    realm.vm.can_block = !meta.flags.iter().any(|flag| flag == "CanBlockIsFalse");
    let mut combined = String::with_capacity(prefix.len() + source.len() + 32);
    if strict {
        combined.push_str("\"use strict\";\n");
    }
    combined.push_str(prefix);
    combined.push_str(source);
    agent::begin_module_session(entry_url_for(path), combined.clone());
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if realm.vm.eval_source(prefix, &mut host).is_err() {
            return None;
        }
        let mut test_source = String::with_capacity(source.len() + 16);
        if strict {
            test_source.push_str("\"use strict\";\n");
        }
        test_source.push_str(source);
        let mut result = realm.vm.eval_source(&test_source, &mut host).map(|_| ());
        if result.is_ok() {
            result = agent::run_jobs(&mut realm.vm, &mut host).map(|_| ());
        }
        if use_agent && is_async && result.is_ok() {
            let deadline = Instant::now() + Duration::from_millis(AGENT_DRAIN_MS);
            while result.is_ok() && !async_done_ok(&mut realm.vm) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
                result = agent::run_jobs(&mut realm.vm, &mut host).map(|_| ());
            }
        }
        let async_ok = if result.is_ok() && is_async {
            async_done_ok(&mut realm.vm)
        } else {
            true
        };
        Some((result, async_ok))
    }));
    agent::finish_test();
    agent::clear_module_session();
    match outcome {
        Err(_) => 'P',
        Ok(None) => 'F',
        Ok(Some((result, async_ok))) => classify(&mut realm.vm, result, meta, async_ok),
    }
}

const BYTES_ATTRIBUTE: &str = " with { type: 'bytes' }";

fn rewrite_bytes_imports(source: &str) -> String {
    if !source.contains(BYTES_ATTRIBUTE) {
        return source.to_owned();
    }
    let mut out = String::with_capacity(source.len() + 32);
    let mut rest = source;
    while let Some(index) = rest.find(BYTES_ATTRIBUTE) {
        let before = &rest[..index];
        let Some(quote_index) = before.rfind(['\'', '"']) else {
            out.push_str(&rest[..index + BYTES_ATTRIBUTE.len()]);
            rest = &rest[index + BYTES_ATTRIBUTE.len()..];
            continue;
        };
        out.push_str(&rest[..quote_index]);
        out.push_str("?ksbytes");
        out.push_str(&rest[quote_index..index]);
        rest = &rest[index + BYTES_ATTRIBUTE.len()..];
    }
    out.push_str(rest);
    out
}

fn run_module_variant(
    prefix: &str,
    source: &str,
    path: &Path,
    is_async: bool,
    meta: &Meta,
    lazy: bool,
) -> char {
    let mut host = RealmHost;
    let mut realm = match Realm::with_options(test262_options(lazy)) {
        Ok(realm) => realm,
        Err(_) => return 'F',
    };
    if install_host(&mut realm, &mut host, false, is_async).is_err() {
        return 'F';
    }
    if uses_create_realm(prefix, source, path) {
        realm.vm.resolve_globals_by_name();
    }
    realm.vm.fuel = FUEL_PER_TEST;
    let entry_url = entry_url_for(path);
    let entry_source = rewrite_bytes_imports(source);
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if realm.vm.eval_source(prefix, &mut host).is_err() {
            return None;
        }
        agent::begin_module_session(entry_url, entry_source);
        let mut result = agent::start_module_entry(&mut realm.vm, &mut host).map(|_| ());
        if result.is_ok() {
            result = agent::run_jobs(&mut realm.vm, &mut host).map(|_| ());
        }
        if result.is_ok() {
            result = match agent::take_entry_outcome() {
                Some(Ok(_)) => Ok(()),
                Some(Err(error)) => Err(error),
                None => Err(JsError::new(
                    ErrorKind::TypeError,
                    "module evaluation is still waiting",
                )),
            };
        }
        let async_ok = if result.is_ok() && is_async {
            async_done_ok(&mut realm.vm)
        } else {
            true
        };
        Some((result, async_ok))
    }));
    agent::finish_test();
    agent::clear_module_session();
    match outcome {
        Err(_) => 'P',
        Ok(None) => 'F',
        Ok(Some((result, async_ok))) => classify(&mut realm.vm, result, meta, async_ok),
    }
}

#[rustfmt::skip]
fn evaluate_case(harness: &Path, path: &Path, source: &str, lazy: bool) -> char {
    let meta = parse_meta(source);
    let raw = meta.flags.iter().any(|f| f == "raw");
    let prefix = if raw { String::new() } else { match harness_source(harness, &meta.includes) { Some(p) => p, None => return 'I' } };
    let is_async = meta.flags.iter().any(|f| f == "async");
    if meta.flags.iter().any(|f| f == "module") { return run_module_variant(&prefix, source, path, is_async, &meta, lazy); }
    let use_agent = meta.includes.iter().any(|i| i == "atomicsHelper.js" || i == "atomicsHelper") || source.contains("$262.agent");
    let strict_variants: Vec<bool> = if raw || meta.flags.iter().any(|f| f == "noStrict") { vec![false] } else if meta.flags.iter().any(|f| f == "onlyStrict") { vec![true] } else { vec![false, true] };
    for strict in strict_variants { let status = run_script_variant(&prefix, source, path, strict, is_async, &meta, use_agent, lazy); if status != 'O' { return status; } }
    'O'
}
#[rustfmt::skip]
fn escape_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    for ch in text.chars() { match ch { '"' => out.push_str("\\\""), '\\' => out.push_str("\\\\"), '\n' => out.push_str("\\n"), '\r' => out.push_str("\\r"), '\t' => out.push_str("\\t"), ch if ch < ' ' => out.push_str(&format!("\\u{:04x}", ch as u32)), ch => out.push(ch) } }
    out
}
#[rustfmt::skip]
fn render_report(cases: &[(String, char)]) -> String {
    let mut out = String::from("{\"r\":{\"n\":\"test\",\"t\":[");
    for (index, (name, status)) in cases.iter().enumerate() { if index > 0 { out.push(','); } out.push_str("{\"n\":\""); out.push_str(&escape_json(name)); out.push_str("\",\"r\":\""); out.push(*status); out.push_str("\"}"); }
    out.push_str("],\"s\":[],\"a\":{\"t\":"); out.push_str(&cases.len().to_string()); out.push_str("}}}"); out
}
