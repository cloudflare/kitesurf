// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

use std::path::Path;
use std::process::ExitCode;

use sand_oracle::{compare_html_timed, read_html_file, OracleReport};

const DEFAULT_TOP: usize = 30;

struct Options {
    dual_check: bool,
    top: usize,
    paths: Vec<String>,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = match parse_args(&args) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("{message}");
            return usage();
        }
    };
    if options.paths.is_empty() {
        return usage();
    }
    let mut merged = OracleReport {
        elements_compared: 0,
        properties_compared: 0,
        total_mismatches: 0,
        buckets: Vec::new(),
    };
    let mut mismatched = false;
    for path in &options.paths {
        let html = match read_html_file(Path::new(path.as_str())) {
            Ok(html) => html,
            Err(message) => {
                eprintln!("{message}");
                return ExitCode::from(1);
            }
        };
        let timed = compare_html_timed(&html);
        let report = timed.report;
        println!(
            "{} | {} | {:.2}% | {} | {:.2} | {:.2} ({:.2}+{:.2}) | r={} u={} a={} {}",
            path,
            report.elements_compared,
            report.parity_pct(),
            report.total_mismatches,
            ms(timed.stylo_us),
            ms(timed.sand_us),
            ms(timed.sand_index_us),
            ms(timed.sand_resolve_us),
            timed.rules,
            timed.universal,
            timed.by_attr,
            timed.flags,
        );
        mismatched |= report.total_mismatches > 0;
        merged.merge(report);
    }
    merged.buckets.truncate(options.top);
    println!("== merged ==");
    print!("{}", sand_oracle::diff::format_report(&merged));
    if options.dual_check && mismatched {
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

fn usage() -> ExitCode {
    eprintln!("usage: sand_oracle_cli [--dual-check] [--top <N>] <file>...");
    ExitCode::from(2)
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut options = Options {
        dual_check: false,
        top: DEFAULT_TOP,
        paths: Vec::new(),
    };
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--dual-check" => options.dual_check = true,
            "--top" => {
                let raw = iter
                    .next()
                    .ok_or_else(|| "error: --top requires a value".to_owned())?;
                options.top = raw
                    .parse()
                    .map_err(|_| format!("error: invalid --top value {raw}"))?;
            }
            other if other.starts_with("--") => {
                return Err(format!("error: unknown option {other}"));
            }
            other => options.paths.push(other.to_owned()),
        }
    }
    Ok(options)
}

fn ms(micros: u64) -> f64 {
    micros as f64 / 1000.0
}
