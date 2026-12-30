// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parses all 19 `scripts/hotpath/boa-cases.mjs` benchmark sources.

use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use std::eprintln;

use super::parse_program;

fn cases_path() -> String {
    format!(
        "{}/../../scripts/hotpath/boa-cases.mjs",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn extract_template(text: &str, marker: &str) -> Option<String> {
    let idx = text.find(marker)?;
    let body_start = idx + marker.len();
    let bytes = text.as_bytes();
    let mut i = body_start;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'`' {
            return Some(unescape_template(&text[body_start..i]));
        }
        i += 1;
    }
    None
}

fn unescape_template(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.peek().copied() {
            Some('\\') | Some('`') | Some('$') => {
                out.push(chars.next().unwrap_or('\\'));
            }
            Some('\n') => {
                chars.next();
            }
            Some(other) => {
                out.push('\\');
                out.push(other);
                chars.next();
            }
            None => out.push('\\'),
        }
    }
    out
}

fn compile_source(text: &str) -> Option<String> {
    let chunk = extract_template(text, "chunks.push(`")?;
    let footer = extract_template(text, "const footer = `")?;
    let mut out = String::new();
    for i in 0..80usize {
        let piece = chunk
            .replace("${i + 3}", &(i + 3).to_string())
            .replace("${i}", &i.to_string());
        out.push_str(&piece);
    }
    let makers = (0..80)
        .map(|i| format!("make{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let helpers = (0..80)
        .map(|i| format!("helper{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let footer_text = footer
        .replace("${makers.join(\", \")}", &makers)
        .replace("${helpers.join(\", \")}", &helpers);
    out.push_str(&footer_text);
    Some(out)
}

fn extracted_sources() -> Option<Vec<(&'static str, String)>> {
    let text = std::fs::read_to_string(cases_path()).ok()?;
    let names = [
        ("numeric", "const numericSource = `"),
        ("crypto", "const cryptoSource = `"),
        ("oop", "const oopSource = `"),
        ("splay", "const splaySource = `"),
        ("spa", "const spaSource = `"),
        ("aquarium", "const aquariumSource = `"),
        ("rxjs", "const rxjsSource = `"),
        ("deltablue", "const deltaBlueSource = `"),
        ("raytrace", "const raytraceSource = `"),
        ("earley", "const earleySource = `"),
        ("regexp", "const regexpSource = `"),
        ("mapset", "const mapsetSource = `"),
        ("proxy", "const proxySource = `"),
        ("dict", "const dictSource = `"),
        ("binary", "const binarySource = `"),
        ("sort", "const sortSource = `"),
        ("class_try", "const classTrySource = `"),
        ("aquarium_tdl", "const aquariumTdlSource = `"),
    ];
    let mut sources = Vec::new();
    for (name, marker) in names {
        sources.push((name, extract_template(&text, marker)?));
    }
    let compile = compile_source(&text)?;
    sources.push(("compile", compile));
    Some(sources)
}

#[test]
fn parses_all_boa_benchmark_sources() {
    let Some(sources) = extracted_sources() else {
        return;
    };
    assert_eq!(sources.len(), 19);
    for (name, source) in sources {
        let result = parse_program(&source, false);
        match result {
            Ok((program, _)) => {
                assert!(!program.body.is_empty(), "{name} parsed empty");
                let low = "boa.".to_owned() + name;
                assert!(!low.is_empty());
            }
            Err(err) => panic!("failed to parse boa.{name}: {err:?}"),
        }
    }
}

#[test]
fn timing_boa_sources() {
    let Some(sources) = extracted_sources() else {
        return;
    };
    let mut total_bytes = 0usize;
    let mut total_min_ns = 0u128;
    for (name, source) in &sources {
        let reps = 5u128;
        let mut best = u128::MAX;
        let mut sum = 0u128;
        for _ in 0..reps {
            let start = std::time::Instant::now();
            let result = parse_program(source, false);
            let elapsed = start.elapsed().as_nanos();
            assert!(result.is_ok(), "boa.{name} failed");
            best = best.min(elapsed);
            sum += elapsed;
        }
        eprintln!(
            "boa.{name}: bytes={} min_us={:.1} avg_us={:.1}",
            source.len(),
            best as f64 / 1000.0,
            (sum / reps) as f64 / 1000.0
        );
        total_bytes += source.len();
        total_min_ns += best;
    }
    eprintln!(
        "boa total: bytes={total_bytes} sum_min_us={:.1}",
        total_min_ns as f64 / 1000.0
    );
}

#[test]
fn parses_boa_generated_compile_chunk() {
    let snippet = r#"
const Model0 = class Model0 {
  constructor(seed) {
    this.seed = seed;
    this.items = [];
  }
  push(value) {
    this.items.push({ id: value, label: "m0:" + value, active: (value & 1) === 0 });
    return this;
  }
  matches(text) {
    return /^[a-z]+[0-9]+$/.test(text);
  }
};
const make0 = (count) => {
  const model = new Model0(0);
  for (let j = 0; j < count; j++) model.push((j * 3 + 7) & 0x3ff);
  return model;
};
function helper0(values) {
  const mapped = values.map((value) => ({ value: value, square: (value * value) | 0 }));
  const reduced = mapped.reduce((acc, item) => (acc + item.square) | 0, 0);
  return { reduced: reduced, tag: mapped.map((item) => "h0:" + item.value).join(",") };
}
"#;
    match parse_program(snippet, false) {
        Ok((program, _)) => assert!(!program.body.is_empty()),
        Err(err) => panic!("generated chunk failed: {err:?}"),
    }
}
