// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Standalone entry point for sustained crash fuzzing and Stylo-vs-Sand
//! differential fuzzing. Prints a summary table and exits 0.

#![forbid(unsafe_code)]

use std::time::Instant;

use sand::fuzz::{
    fuzz_calc_and_var, fuzz_css_parser, fuzz_dynamic_restyle, fuzz_selector_match,
    structured_css_fuzz,
};
use sand_oracle::{compare_html, OracleReport};

const DEFAULT_CRASH: usize = 200_000;
const DEFAULT_DIFF: usize = 10_000;
const DEFAULT_SEED: u64 = 0x5A17_C0DE;
const DEFAULT_MAX_REPROS: usize = 15;

struct Options {
    crash: usize,
    diff: usize,
    seed: u64,
    max_repros: usize,
}

fn main() {
    let options = match parse_args(std::env::args().skip(1)) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("{message}");
            eprintln!("usage: fuzz_runner [--crash N] [--diff N] [--seed U64] [--max-repros N]");
            std::process::exit(2);
        }
    };
    let (crash, diff, seed) = (options.crash, options.diff, options.seed);
    println!("fuzz_runner: crash={crash} diff={diff} seed={seed:#x}");
    if crash > 0 {
        run_crash(&options);
    }
    if diff > 0 {
        run_diff(&options);
    }
}

fn parse_args<I: Iterator<Item = String>>(args: I) -> Result<Options, String> {
    let mut options = Options {
        crash: DEFAULT_CRASH,
        diff: DEFAULT_DIFF,
        seed: DEFAULT_SEED,
        max_repros: DEFAULT_MAX_REPROS,
    };
    let mut iter = args;
    while let Some(arg) = iter.next() {
        if !matches!(
            arg.as_str(),
            "--crash" | "--diff" | "--seed" | "--max-repros"
        ) {
            return Err(format!("error: unknown option {arg}"));
        }
        let raw = iter
            .next()
            .ok_or_else(|| format!("error: {arg} requires a value"))?;
        let count = |flag: &str| {
            raw.parse::<usize>()
                .map_err(|_| format!("error: invalid {flag} value {raw}"))
        };
        match arg.as_str() {
            "--crash" => options.crash = count(&arg)?,
            "--diff" => options.diff = count(&arg)?,
            "--seed" => options.seed = parse_seed(&raw)?,
            _ => options.max_repros = count(&arg)?,
        }
    }
    Ok(options)
}

fn parse_seed(raw: &str) -> Result<u64, String> {
    let digits = raw.trim_start_matches("0x").trim_start_matches("0X");
    let radix = if digits.len() == raw.len() { 10 } else { 16 };
    u64::from_str_radix(digits, radix).map_err(|_| format!("error: invalid --seed value {raw}"))
}

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, limit: usize) -> usize {
        (self.next_u64() % limit as u64) as usize
    }

    fn chance(&mut self, numerator: usize, denominator: usize) -> bool {
        self.below(denominator) < numerator
    }
}

const TOKENS: [&str; 77] = [
    "@layer",
    "@scope",
    "@media",
    "@supports",
    "@container",
    "@property",
    "@font-face",
    "@keyframes",
    "@import",
    "var(",
    "calc(",
    "min(",
    "max(",
    "clamp(",
    "color-mix(",
    "oklch(",
    "rgb(",
    "hsl(",
    "lab(",
    "lch(",
    "color(",
    "url(",
    "attr(",
    "env(",
    "grid-template:",
    "box-shadow:",
    "transform:",
    "clip-path:",
    ":is(",
    ":where(",
    ":not(",
    ":has(",
    ":nth-child(",
    "::before",
    "::after",
    ":root",
    ":hover",
    "!important",
    "inherit",
    "initial",
    "unset",
    "revert",
    "revert-layer",
    "/*",
    "*/",
    "\\0",
    "\\20",
    "{{{{",
    "((((",
    "}}}}",
    "))))",
    "\"",
    "'",
    ";",
    ":",
    ",",
    ">",
    "+",
    "~",
    "&",
    "[",
    "]",
    "#id",
    ".cls",
    "div",
    "{",
    "}",
    "(",
    ")",
    "--a:",
    "--b:",
    "0",
    "-1",
    "1e30px",
    "50%",
    "red",
    "!",
];

fn crash_case(rng: &mut Rng) -> Vec<u8> {
    let mut text = String::new();
    for _ in 0..1 + rng.below(12) {
        match rng.below(10) {
            0 => {
                let depth = 4 + rng.below(64);
                text.push_str(&format!("{}{}", ".a{".repeat(depth), "}".repeat(depth)));
            }
            1 => {
                let levels = 4 + rng.below(12);
                text.push_str(":root { --a0: x; ");
                for level in 1..=levels {
                    let previous = level - 1;
                    text.push_str(&format!(
                        "--a{level}: var(--a{previous}) var(--a{previous}); "
                    ));
                }
                text.push_str(&format!("}} .x {{ width: var(--a{levels}); }}"));
            }
            _ => text.push_str(TOKENS[rng.below(TOKENS.len())]),
        }
    }
    let mut bytes = text.into_bytes();
    mutate_bytes(rng, &mut bytes);
    bytes
}

fn mutate_bytes(rng: &mut Rng, bytes: &mut Vec<u8>) {
    if bytes.is_empty() {
        bytes.push(b'{');
        return;
    }
    for _ in 0..1 + rng.below(6) {
        let index = rng.below(bytes.len());
        bytes[index] ^= 1u8 << rng.below(8);
    }
    if rng.chance(1, 3) && bytes.len() < 4096 {
        let start = rng.below(bytes.len());
        let end = start + rng.below(bytes.len() - start + 1);
        let slice = bytes[start..end].to_vec();
        let at = rng.below(bytes.len());
        bytes.splice(at..at, slice);
    }
}

fn run_crash(options: &Options) {
    let mut rng = Rng(options.seed | 1);
    let started = Instant::now();
    let mut max_ms = 0.0f64;
    for iteration in 0..options.crash {
        let case_seed = rng.next_u64();
        let data = crash_case(&mut rng);
        let iter_started = Instant::now();
        fuzz_css_parser(&data);
        fuzz_selector_match(&data);
        fuzz_calc_and_var(&data);
        fuzz_dynamic_restyle(&data);
        structured_css_fuzz(case_seed);
        let ms = iter_started.elapsed().as_secs_f64() * 1000.0;
        max_ms = max_ms.max(ms);
        if ms > 250.0 {
            println!("slow iteration {iteration} seed {case_seed:#x}: {ms:.1} ms");
        }
    }
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
    println!(
        "crash fuzz: {} iterations, {total_ms:.1} ms, max {max_ms:.2} ms",
        options.crash
    );
}

const DIFF_TAGS: [&str; 12] = [
    "div", "span", "p", "section", "ul", "li", "a", "h1", "table", "td", "button", "input",
];
const DIFF_CLASSES: [&str; 6] = ["a", "b", "c", "d", "e", "f"];
const DIFF_IDS: [&str; 4] = ["i0", "i1", "i2", "i3"];
const ATTRS: [&str; 3] = ["dir=\"rtl\"", "hidden", "align=\"center\""];
const NESTED_SELECTORS: [&str; 4] = ["& .b", "& > span", "&:first-child", "& .a, & .b"];

const DECLS: [&str; 51] = [
    "display: block",
    "display: flex",
    "display: grid",
    "display: inline-block",
    "display: none",
    "position: relative",
    "position: absolute",
    "float: left",
    "float: right",
    "width: 50%",
    "width: calc(10px + 5%)",
    "width: auto",
    "height: 2em",
    "min-width: 4rem",
    "max-width: 10vw",
    "margin: 2px 4px",
    "padding: 1px 2px 3px",
    "border: 1px solid red",
    "margin-inline: 3px",
    "padding-block: 2px",
    "inset-inline-start: 5px",
    "flex: 1 1 auto",
    "flex-direction: column",
    "justify-content: center",
    "align-items: flex-end",
    "gap: 4px 8px",
    "grid-template-columns: 1fr 2fr",
    "grid-auto-flow: column",
    "grid-column: 1 / 2",
    "color: #123456",
    "color: rgb(10 20 30 / 50%)",
    "color: hsl(120deg 50% 50%)",
    "color: color-mix(in srgb, red 40%, blue)",
    "color: currentcolor",
    "background-color: transparent",
    "opacity: 0.5",
    "visibility: hidden",
    "overflow: auto",
    "font-size: 1.2em",
    "font-weight: 700",
    "line-height: 1.5",
    "text-align: center",
    "white-space: pre-wrap",
    "word-break: break-all",
    "box-shadow: 0 1px 2px rgba(0, 0, 0, 0.2)",
    "transform: translateX(4px)",
    "z-index: 3",
    "color: initial",
    "width: inherit",
    "margin: unset",
    "padding: revert",
];

const SELECTORS: [&str; 29] = [
    ".a",
    ".b",
    ".a.b",
    "#i0",
    "div",
    "span",
    "p",
    "section",
    "ul",
    "li",
    "a",
    "h1",
    "table",
    "td",
    "button",
    "input",
    ":is(.a, .b)",
    ":where(div)",
    ":not(.c)",
    ":nth-child(2n+1)",
    ":first-child",
    ":last-child",
    "[data-x=\"1\"]",
    ".a > span",
    ".a .b",
    "li + li",
    ".a ~ .b",
    "div > .b",
    "*",
];

const INLINE_STYLES: [&str; 10] = [
    "color: var(--c, red)",
    "padding: 2px 4px",
    "width: 50%",
    "display: grid",
    "margin-inline: 3px",
    "opacity: 0.5",
    "font-size: 1.2em",
    "border: 1px solid currentcolor",
    "background-color: color-mix(in srgb, red 40%, blue)",
    "flex: 1 1 auto",
];

const CUSTOM_VALUES: [&str; 6] = [
    "red",
    "10px",
    "var(--c, blue)",
    "var(--missing, var(--c, green))",
    "initial",
    "calc(var(--w, 4px) * 2)",
];

fn random_decls(rng: &mut Rng) -> String {
    let mut out = String::new();
    for _ in 0..1 + rng.below(4) {
        out.push_str(DECLS[rng.below(DECLS.len())]);
        if rng.chance(1, 8) {
            out.push_str(" !important");
        }
        out.push_str("; ");
    }
    out
}

fn random_css_rule(rng: &mut Rng) -> String {
    let selector = SELECTORS[rng.below(SELECTORS.len())];
    let mut body = random_decls(rng);
    if rng.chance(1, 4) {
        let nested = NESTED_SELECTORS[rng.below(NESTED_SELECTORS.len())];
        body.push_str(&format!("{nested} {{ {} }} ", random_decls(rng)));
    }
    let rule = format!("{selector} {{ {body}}}");
    match rng.below(8) {
        0 => format!("@layer l{} {{ {rule} }}", 1 + rng.below(2)),
        1 => format!("@media (min-width: 600px) {{ {rule} }}"),
        2 => format!("@media (max-width: 500px) {{ {rule} }}"),
        3 => format!("@supports (display: grid) {{ {rule} }}"),
        4 => format!("@scope (.a) to (.d) {{ {rule} }}"),
        _ => rule,
    }
}

fn random_css(rng: &mut Rng) -> String {
    let mut css = String::new();
    if rng.chance(1, 2) {
        css.push_str("@layer l1, l2; ");
    }
    if rng.chance(1, 2) {
        let value = CUSTOM_VALUES[rng.below(CUSTOM_VALUES.len())];
        css.push_str(&format!(":root {{ --c: {value}; --w: 4px; --t: ; }} "));
    }
    for _ in 0..3 + rng.below(10) {
        css.push_str(&random_css_rule(rng));
        css.push(' ');
    }
    css
}

fn append_attrs(rng: &mut Rng, out: &mut String) {
    out.push_str(" class=\"");
    for _ in 0..1 + rng.below(3) {
        out.push_str(DIFF_CLASSES[rng.below(DIFF_CLASSES.len())]);
        out.push(' ');
    }
    out.push('"');
    if rng.chance(1, 3) {
        out.push_str(&format!(" id=\"{}\"", DIFF_IDS[rng.below(DIFF_IDS.len())]));
    }
    if rng.chance(1, 3) {
        let value = if rng.chance(1, 2) { "1" } else { "2" };
        out.push_str(&format!(" data-x=\"{value}\""));
    }
    if rng.chance(1, 4) {
        out.push_str(ATTRS[rng.below(ATTRS.len())]);
    }
    if rng.chance(1, 3) {
        let style = INLINE_STYLES[rng.below(INLINE_STYLES.len())];
        out.push_str(&format!(" style=\"{style}\""));
    }
}

fn random_element(rng: &mut Rng) -> String {
    let tag = DIFF_TAGS[rng.below(DIFF_TAGS.len())];
    let (open, close) = match tag {
        "td" => (
            "<table><tr><td".to_owned(),
            ">x</td></tr></table>".to_owned(),
        ),
        "li" => ("<ul><li".to_owned(), ">x</li></ul>".to_owned()),
        "input" => ("<input".to_owned(), ">".to_owned()),
        _ => (format!("<{tag}"), format!(">x</{tag}>")),
    };
    let mut out = open;
    append_attrs(rng, &mut out);
    out.push_str(&close);
    out
}

fn random_html(rng: &mut Rng) -> String {
    let css = random_css(rng);
    let mut html = format!("<!doctype html><html><head><style>{css}</style></head><body>");
    for _ in 0..6 + rng.below(11) {
        html.push_str(&random_element(rng));
    }
    html.push_str("</body></html>");
    html
}

fn run_diff(options: &Options) {
    let mut rng = Rng((options.seed ^ 0x9E37_79B9_7F4A_7C15) | 1);
    let mut merged = OracleReport {
        elements_compared: 0,
        properties_compared: 0,
        total_mismatches: 0,
        buckets: Vec::new(),
    };
    let mut repros: Vec<(String, String)> = Vec::new();
    let started = Instant::now();
    for _ in 0..options.diff {
        let html = random_html(&mut rng);
        let report = compare_html(&html);
        for bucket in &report.buckets {
            let known = repros
                .iter()
                .any(|(property, _)| property.as_str() == bucket.property.as_str());
            if !known && repros.len() < options.max_repros {
                repros.push((bucket.property.clone(), html.clone()));
            }
        }
        merged.merge(report);
    }
    print_diff_summary(
        &merged,
        options.diff,
        &repros,
        started.elapsed().as_secs_f64() * 1000.0,
    );
}

fn print_diff_summary(
    merged: &OracleReport,
    documents: usize,
    repros: &[(String, String)],
    elapsed_ms: f64,
) {
    println!("\n== differential summary ==");
    println!(
        "documents:  {documents}\nelements:   {}",
        merged.elements_compared
    );
    println!("properties: {}", merged.properties_compared);
    println!(
        "mismatches: {} ({:.3}% parity)",
        merged.total_mismatches,
        merged.parity_pct()
    );
    println!("elapsed:    {elapsed_ms:.1} ms");
    println!("\n-- top buckets --");
    for bucket in merged.buckets.iter().take(25) {
        let (expected, actual) = (&bucket.sample.expected, &bucket.sample.actual);
        println!(
            "{:<30} {:>8} expected={expected} actual={actual}",
            bucket.property, bucket.mismatch_count
        );
    }
    println!("\n-- repros ({}) --", repros.len());
    for (property, html) in repros {
        println!("[{property}]\n{html}");
    }
}
