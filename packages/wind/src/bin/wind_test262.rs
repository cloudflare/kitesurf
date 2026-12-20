// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `wind_test262` CLI: `--eval <code>` and the Test262 JSON reporter.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use wind::error::{ErrorKind, JsError};
use wind::eval_fresh;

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
        let status = evaluate_case(&harness, &source);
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

fn evaluate_case(harness: &Path, source: &str) -> char {
    let meta = parse_meta(source);
    if meta
        .flags
        .iter()
        .any(|flag| flag == "module" || flag == "async")
    {
        return 'I';
    }
    let Some(prefix) = harness_source(harness, &meta.includes) else {
        return 'I';
    };
    let strict_variants: Vec<bool> = if meta.flags.iter().any(|flag| flag == "onlyStrict") {
        vec![true]
    } else if meta.flags.iter().any(|flag| flag == "noStrict") {
        vec![false]
    } else {
        vec![false, true]
    };
    for strict in strict_variants {
        let mut combined = String::with_capacity(prefix.len() + source.len() + 16);
        if strict {
            combined.push_str("\"use strict\";\n");
        }
        combined.push_str(&prefix);
        combined.push_str(source);
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| eval_fresh(&combined)));
        let status = match outcome {
            Err(_) => return 'P',
            Ok(Ok(_)) => {
                if meta.negative {
                    'F'
                } else {
                    'O'
                }
            }
            Ok(Err(error)) => {
                if meta.negative {
                    let expected = meta.negative_type.as_ref();
                    if matches_error(&error, expected) {
                        'O'
                    } else {
                        'F'
                    }
                } else {
                    'F'
                }
            }
        };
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
