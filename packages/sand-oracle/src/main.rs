// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dual_check = args.iter().any(|arg| arg == "--dual-check");
    let paths: Vec<&String> = args.iter().filter(|arg| *arg != "--dual-check").collect();
    if paths.is_empty() {
        eprintln!("usage: sand_oracle_cli [--dual-check] <file>...");
        return ExitCode::from(2);
    }
    let mut mismatched = false;
    for path in paths {
        let Ok(html) = std::fs::read_to_string(path) else {
            eprintln!("error: cannot read {}", path);
            return ExitCode::from(1);
        };
        let report = sand_oracle::compare_html(&html);
        println!("== {} ==", path);
        print!("{}", sand_oracle::diff::format_report(&report));
        mismatched |= report.total_mismatches > 0;
    }
    if dual_check && mismatched {
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}
