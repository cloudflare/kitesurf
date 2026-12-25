// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::path::Path;
use std::process::ExitCode;

use sand_oracle::coverage::{
    baseline_counts, evaluate_guarded, format_show, format_summary, read_cases, summarize,
    CaseResult, Status,
};
use sand_oracle::{compare_baseline, format_baseline, parse_baseline, BaselineCounts};

#[derive(Default)]
struct Options {
    cases: Option<String>,
    baseline: Option<String>,
    write_baseline: Option<String>,
    show: Option<String>,
    failures: Option<String>,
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
    let Some(path) = options.cases.as_deref() else {
        return usage();
    };
    let cases = match read_cases(Path::new(path)) {
        Ok(cases) => cases,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(1);
        }
    };
    let results: Vec<_> = cases.iter().map(evaluate_guarded).collect();
    print!("{}", format_summary(&summarize(&results)));
    if let Some(show) = options.show.as_deref() {
        for result in &results {
            if result.case.property.as_deref() == Some(show) {
                println!("{}", format_show(result));
            }
        }
    }
    if let Some(path) = options.failures.as_deref() {
        let failed = |result: &&CaseResult| {
            matches!(
                result.status,
                Status::Wrong | Status::Missing | Status::Extra | Status::Crash
            )
        };
        let lines: Vec<String> = results
            .iter()
            .filter(failed)
            .map(|result| {
                let property = result.case.property.as_deref().unwrap_or("selector");
                format!("{property}\t{}", format_show(result))
            })
            .collect();
        if let Err(err) = std::fs::write(path, lines.join("\n")) {
            eprintln!("cannot write failures {path}: {err}");
            return ExitCode::from(1);
        }
    }
    let baseline = match options.baseline.as_deref().map(read_baseline).transpose() {
        Ok(counts) => counts,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(1);
        }
    };
    let counts = baseline_counts(&results);
    let mut regressed = false;
    if let Some(baseline) = &baseline {
        for ((property, status), before, after) in compare_baseline(&counts, baseline) {
            let label = if after > before {
                "REGRESSION"
            } else {
                "IMPROVED"
            };
            println!("{label}\t{property}\t{status}\t{before} -> {after}");
            regressed |= after > before;
        }
    }
    if let Some(path) = options.write_baseline.as_deref() {
        if let Err(err) = std::fs::write(path, format_baseline(&counts)) {
            eprintln!("cannot write baseline {path}: {err}");
            return ExitCode::from(1);
        }
    }
    if regressed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

fn read_baseline(path: &str) -> Result<BaselineCounts, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|err| format!("cannot read baseline {path}: {err}"))?;
    parse_baseline(&text)
}

fn usage() -> ExitCode {
    eprintln!("usage: sand_css_coverage <cases.jsonl> [--baseline <file>] [--write-baseline <file>] [--show <property>] [--failures <file>]");
    ExitCode::from(2)
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut options = Options::default();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--baseline" => options.baseline = Some(flag_value(&mut iter, "--baseline")?),
            "--write-baseline" => {
                options.write_baseline = Some(flag_value(&mut iter, "--write-baseline")?);
            }
            "--failures" => options.failures = Some(flag_value(&mut iter, "--failures")?),
            "--show" => options.show = Some(flag_value(&mut iter, "--show")?),
            other if other.starts_with("--") => {
                return Err(format!("error: unknown option {other}"))
            }
            other => {
                if options.cases.replace(other.to_owned()).is_some() {
                    return Err("error: only one cases file is accepted".to_owned());
                }
            }
        }
    }
    Ok(options)
}

fn flag_value(iter: &mut std::slice::Iter<'_, String>, flag: &str) -> Result<String, String> {
    iter.next()
        .cloned()
        .ok_or_else(|| format!("error: {flag} requires a value"))
}
