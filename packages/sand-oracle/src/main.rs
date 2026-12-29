// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use sand_oracle::{
    compare_baseline, compare_html_timed_with_mem, format_baseline, parse_baseline, read_html_file,
    BaselineCounts, MemHooks, MemStats, OracleReport,
};

const DEFAULT_TOP: usize = 30;

struct CountingAlloc;

static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);
static ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);
static ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn record_alloc(size: usize) {
    let prev = LIVE_BYTES.fetch_add(size, Ordering::Relaxed);
    let now = prev.saturating_add(size);
    PEAK_BYTES.fetch_max(now, Ordering::Relaxed);
    ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
    ALLOC_BYTES.fetch_add(size as u64, Ordering::Relaxed);
}

fn record_dealloc(size: usize) {
    LIVE_BYTES.fetch_sub(size, Ordering::Relaxed);
}

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            record_alloc(layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            record_alloc(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        record_dealloc(layout.size());
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let next = unsafe { System.realloc(ptr, layout, new_size) };
        if !next.is_null() {
            let old = layout.size();
            if new_size >= old {
                record_alloc(new_size - old);
            } else {
                record_dealloc(old - new_size);
                ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            }
        }
        next
    }
}

struct GlobalMemHooks;

impl MemHooks for GlobalMemHooks {
    fn begin(&self) -> (usize, u64, u64) {
        let live = LIVE_BYTES.load(Ordering::Relaxed);
        PEAK_BYTES.store(live, Ordering::Relaxed);
        let allocs = ALLOC_COUNT.load(Ordering::Relaxed);
        let bytes = ALLOC_BYTES.load(Ordering::Relaxed);
        (live, allocs, bytes)
    }

    fn end(&self, mark: (usize, u64, u64)) -> MemStats {
        let live = LIVE_BYTES.load(Ordering::Relaxed);
        let peak = PEAK_BYTES.load(Ordering::Relaxed);
        let allocs = ALLOC_COUNT.load(Ordering::Relaxed);
        let bytes = ALLOC_BYTES.load(Ordering::Relaxed);
        MemStats {
            peak_bytes: peak.saturating_sub(mark.0),
            retained_bytes: live.saturating_sub(mark.0),
            allocs: allocs.saturating_sub(mark.1),
            alloc_bytes: bytes.saturating_sub(mark.2),
        }
    }
}

struct Options {
    dual_check: bool,
    layout: bool,
    top: usize,
    baseline: Option<String>,
    write_baseline: Option<String>,
    paths: Vec<String>,
}

#[derive(Default)]
struct Totals {
    stylo_us: u64,
    sand_us: u64,
    stylo_peak: usize,
    sand_peak: usize,
    stylo_live: usize,
    sand_live: usize,
    stylo_allocs: u64,
    sand_allocs: u64,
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
    let baseline = match options.baseline.as_deref().map(read_baseline).transpose() {
        Ok(counts) => counts,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(1);
        }
    };
    let mut counts = BaselineCounts::new();
    let mut merged = OracleReport {
        elements_compared: 0,
        properties_compared: 0,
        total_mismatches: 0,
        buckets: Vec::new(),
    };
    let mut mismatched = false;
    let mut totals = Totals::default();
    let hooks = GlobalMemHooks;
    let stylo_ua = sand_oracle::stylo_ua_memory(&hooks);
    println!("== style memory == stylo ua sheets {:.0}K", kb(stylo_ua));
    for path in &options.paths {
        let html = match read_html_file(Path::new(path.as_str())) {
            Ok(html) => html,
            Err(message) => {
                eprintln!("{message}");
                return ExitCode::from(1);
            }
        };
        if options.layout {
            let report = sand_oracle::layout_diff::compare_layout_styles(&html);
            println!("{path} | elements {}", report.elements);
            print!(
                "{}",
                sand_oracle::layout_diff::format_layout_report(&report)
            );
            mismatched |= report.total_differences() > 0;
            continue;
        }
        let style = sand_oracle::style_memory(&html, &hooks);
        println!(
            "{path} | style memory | stylo page {:.0}K | sand rules {:.0}K (ua {:.0}K) + styles {:.0}K",
            kb(style.stylo_page),
            kb(style.sand_rules),
            kb(style.sand_ua_rules),
            kb(style.sand_styles),
        );
        let timed = compare_html_timed_with_mem(&html, &hooks);
        let report = timed.report;
        println!(
            "{} | {} | {:.2}% | {} | {:.2} | {:.2} ({:.2}+{:.2}) | mem pk {:.0}K/{:.0}K lv {:.0}K/{:.0}K al {}/{} | r={} u={} a={} {}",
            path,
            report.elements_compared,
            report.parity_pct(),
            report.total_mismatches,
            ms(timed.stylo_us),
            ms(timed.sand_us),
            ms(timed.sand_index_us),
            ms(timed.sand_resolve_us),
            kb(timed.stylo_mem.peak_bytes),
            kb(timed.sand_mem.peak_bytes),
            kb(timed.stylo_mem.retained_bytes),
            kb(timed.sand_mem.retained_bytes),
            timed.stylo_mem.allocs,
            timed.sand_mem.allocs,
            timed.rules,
            timed.universal,
            timed.by_attr,
            timed.flags,
        );
        totals.stylo_us += timed.stylo_us;
        totals.sand_us += timed.sand_us;
        totals.stylo_peak += timed.stylo_mem.peak_bytes;
        totals.sand_peak += timed.sand_mem.peak_bytes;
        totals.stylo_live += timed.stylo_mem.retained_bytes;
        totals.sand_live += timed.sand_mem.retained_bytes;
        totals.stylo_allocs += timed.stylo_mem.allocs;
        totals.sand_allocs += timed.sand_mem.allocs;
        for bucket in &report.buckets {
            let key = (page_stem(path), bucket.property.clone());
            *counts.entry(key).or_insert(0) += bucket.mismatch_count;
        }
        mismatched |= report.total_mismatches > 0;
        merged.merge(report);
    }
    if options.layout {
        if options.dual_check && mismatched {
            return ExitCode::from(1);
        }
        return ExitCode::SUCCESS;
    }
    println!(
        "== totals == time {:.2}/{:.2}ms ({:.2}x) | peak {:.1}M/{:.1}M ({:.2}x) | live {:.1}M/{:.1}M ({:.2}x) | allocs {}/{} ({:.2}x)",
        ms(totals.stylo_us),
        ms(totals.sand_us),
        ratio(totals.stylo_us as f64, totals.sand_us as f64),
        mb(totals.stylo_peak),
        mb(totals.sand_peak),
        ratio(totals.stylo_peak as f64, totals.sand_peak as f64),
        mb(totals.stylo_live),
        mb(totals.sand_live),
        ratio(totals.stylo_live as f64, totals.sand_live as f64),
        totals.stylo_allocs,
        totals.sand_allocs,
        ratio(totals.stylo_allocs as f64, totals.sand_allocs as f64),
    );
    merged.buckets.truncate(options.top);
    println!("== merged ==");
    print!("{}", sand_oracle::diff::format_report(&merged));
    let mut regressed = false;
    if let Some(baseline) = &baseline {
        println!("== baseline ==");
        for ((stem, property), before, after) in compare_baseline(&counts, baseline) {
            let label = if after > before {
                "REGRESSION"
            } else {
                "IMPROVED"
            };
            println!("{label}\t{stem}\t{property}\t{before} -> {after}");
            regressed |= after > before;
        }
    }
    if let Some(path) = &options.write_baseline {
        if let Err(err) = std::fs::write(path, format_baseline(&counts)) {
            eprintln!("cannot write baseline {path}: {err}");
            return ExitCode::from(1);
        }
    }
    if regressed || (options.dual_check && mismatched) {
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

fn read_baseline(path: &str) -> Result<BaselineCounts, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|err| format!("cannot read baseline {path}: {err}"))?;
    parse_baseline(&text)
}

fn page_stem(path: &str) -> String {
    let stem = Path::new(path).file_stem().and_then(|stem| stem.to_str());
    stem.unwrap_or(path).to_owned()
}

fn usage() -> ExitCode {
    eprintln!("usage: sand_oracle_cli [--dual-check] [--layout] [--top <N>] [--baseline <file>] [--write-baseline <file>] <file>...");
    ExitCode::from(2)
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut options = Options {
        dual_check: false,
        layout: false,
        top: DEFAULT_TOP,
        baseline: None,
        write_baseline: None,
        paths: Vec::new(),
    };
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--dual-check" => options.dual_check = true,
            "--layout" => options.layout = true,
            "--top" => {
                let raw = flag_value(&mut iter, "--top")?;
                options.top = raw
                    .parse()
                    .map_err(|_| format!("error: invalid --top value {raw}"))?;
            }
            "--baseline" => options.baseline = Some(flag_value(&mut iter, "--baseline")?),
            "--write-baseline" => {
                options.write_baseline = Some(flag_value(&mut iter, "--write-baseline")?);
            }
            other if other.starts_with("--") => {
                return Err(format!("error: unknown option {other}"));
            }
            other => options.paths.push(other.to_owned()),
        }
    }
    Ok(options)
}

fn flag_value(iter: &mut std::slice::Iter<'_, String>, flag: &str) -> Result<String, String> {
    iter.next()
        .cloned()
        .ok_or_else(|| format!("error: {flag} requires a value"))
}

fn ms(micros: u64) -> f64 {
    micros as f64 / 1000.0
}

fn kb(bytes: usize) -> f64 {
    bytes as f64 / 1024.0
}

fn mb(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn ratio(stylo: f64, sand: f64) -> f64 {
    if sand <= 0.0 {
        0.0
    } else {
        stylo / sand
    }
}
