// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

#[cfg(test)]
mod corpus_tests;
#[cfg(test)]
mod css_case_tests;
#[cfg(test)]
mod style_regression_tests;
pub mod coverage;
pub mod diff;
pub mod dom_adapter;
mod serialized;
pub mod layout_diff;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::Read;
use std::path::Path;
use std::time::Instant;

use flate2::read::GzDecoder;
use sand::cascade::DocumentIndex;
use sand::dom::FontMetrics;
use sand::limits::SandConfig;
use wave_dom::ua_css::HTML_UA_CSS;
use wave_dom::Document;

use crate::diff::diff_document;
pub use crate::diff::{format_report, MismatchSample, OracleReport, PropertyBucket};
use crate::dom_adapter::{WaveDomAdapter, WaveMediaEnv};

/// Font metrics matching wave-dom's stylo bridge (zero advance is 0.6em).
struct OracleFontMetrics;

impl FontMetrics for OracleFontMetrics {
    fn ch_ratio(&self) -> f32 {
        0.6
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MemStats {
    pub peak_bytes: usize,
    pub retained_bytes: usize,
    pub allocs: u64,
    pub alloc_bytes: u64,
}

pub trait MemHooks {
    fn begin(&self) -> (usize, u64, u64);
    fn end(&self, mark: (usize, u64, u64)) -> MemStats;
}

struct NoopMemHooks;

impl MemHooks for NoopMemHooks {
    fn begin(&self) -> (usize, u64, u64) {
        (0, 0, 0)
    }

    fn end(&self, _mark: (usize, u64, u64)) -> MemStats {
        MemStats::default()
    }
}

pub struct TimedComparison {
    pub report: OracleReport,
    pub stylo_us: u64,
    pub sand_us: u64,
    pub sand_index_us: u64,
    pub sand_resolve_us: u64,
    pub stylo_mem: MemStats,
    pub sand_mem: MemStats,
    pub sand_index_mem: MemStats,
    pub sand_resolve_mem: MemStats,
    pub rules: usize,
    pub universal: usize,
    pub by_attr: usize,
    pub flags: String,
}

/// Live bytes that each engine keeps for one page, without the DOM.
#[derive(Clone, Copy, Debug, Default)]
pub struct StyleMemory {
    /// Parsed page sheets, their selector maps and the computed styles.
    pub stylo_page: usize,
    pub sand_ua_rules: usize,
    /// All rules, those of the UA sheet included.
    pub sand_rules: usize,
    pub sand_styles: usize,
}

/// Live bytes of Stylo's UA sheets. They are built once, so call this before any other page.
pub fn stylo_ua_memory(mem: &dyn MemHooks) -> usize {
    let mark = mem.begin();
    Document::from_html("<p>").resolve_styles();
    mem.end(mark).retained_bytes
}

/// Stylo parses sheets while it builds the DOM, so its share is the page minus the same page
/// with each `style` element turned into `noframes`, which keeps the text and has no sheet.
pub fn style_memory(html: &str, mem: &dyn MemHooks) -> StyleMemory {
    let plain_html = html
        .replace("<style", "<noframes")
        .replace("</style", "</noframes");
    let mark = mem.begin();
    let plain = Document::from_html(&plain_html);
    let dom_bytes = mem.end(mark).retained_bytes;
    drop(plain);
    let mark = mem.begin();
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let page_bytes = mem.end(mark).retained_bytes;

    let adapter = WaveDomAdapter::new(&doc);
    let media = WaveMediaEnv::from_viewport(doc.viewport());
    let config = SandConfig {
        ua_stylesheet: HTML_UA_CSS.to_owned(),
        ..SandConfig::default()
    };
    let sheets = adapter.author_stylesheets();
    let author_refs: Vec<&str> = sheets.iter().map(String::as_str).collect();
    let mark = mem.begin();
    let ua_index = DocumentIndex::build(&adapter, &media, &config, &[]);
    let sand_ua_rules = mem.end(mark).retained_bytes;
    drop(ua_index);
    let mark = mem.begin();
    let index = DocumentIndex::build(&adapter, &media, &config, &author_refs);
    let sand_rules = mem.end(mark).retained_bytes;
    let mark = mem.begin();
    let _styles = index.resolve(&OracleFontMetrics);
    let sand_styles = mem.end(mark).retained_bytes;
    StyleMemory {
        stylo_page: page_bytes.saturating_sub(dom_bytes),
        sand_ua_rules,
        sand_rules,
        sand_styles,
    }
}

pub fn compare_html(html: &str) -> OracleReport {
    compare_html_timed(html).report
}

pub fn compare_html_timed(html: &str) -> TimedComparison {
    compare_html_timed_with_mem(html, &NoopMemHooks)
}

pub fn compare_html_timed_with_mem(html: &str, mem: &dyn MemHooks) -> TimedComparison {
    let mut doc = Document::from_html(html);
    let stylo_mark = mem.begin();
    let stylo_started = Instant::now();
    doc.resolve_styles();
    let stylo_us = elapsed_us(stylo_started);
    let stylo_mem = mem.end(stylo_mark);
    let adapter = WaveDomAdapter::new(&doc);
    let media = WaveMediaEnv::from_viewport(doc.viewport());
    let fonts = OracleFontMetrics;
    let config = SandConfig {
        ua_stylesheet: HTML_UA_CSS.to_owned(),
        ..SandConfig::default()
    };
    let sheets = adapter.author_stylesheets();
    let author_refs: Vec<&str> = sheets.iter().map(String::as_str).collect();
    let sand_mark = mem.begin();
    let idx_started = Instant::now();
    let index = DocumentIndex::build(&adapter, &media, &config, &author_refs);
    let sand_index_us = elapsed_us(idx_started);
    let sand_index_mem = mem.end(sand_mark);
    let stats = index.stats();
    let res_mark = mem.begin();
    let res_started = Instant::now();
    let styles = index.resolve(&fonts);
    let sand_resolve_us = elapsed_us(res_started);
    let sand_resolve_mem = mem.end(res_mark);
    let sand_mem = MemStats {
        peak_bytes: sand_index_mem.peak_bytes.max(
            sand_index_mem
                .retained_bytes
                .saturating_add(sand_resolve_mem.peak_bytes),
        ),
        retained_bytes: sand_index_mem
            .retained_bytes
            .saturating_add(sand_resolve_mem.retained_bytes),
        allocs: sand_index_mem
            .allocs
            .saturating_add(sand_resolve_mem.allocs),
        alloc_bytes: sand_index_mem
            .alloc_bytes
            .saturating_add(sand_resolve_mem.alloc_bytes),
    };
    let sand_us = sand_index_us.saturating_add(sand_resolve_us);
    let flags = format!(
        "{}{}{}{}",
        if stats.has_unscoped_structural {
            "U"
        } else {
            "-"
        },
        if stats.has_scope_rules { "S" } else { "-" },
        if stats.has_container_rules { "C" } else { "-" },
        if stats.has_pseudo_rules { "P" } else { "-" },
    );
    let rules = stats.rules;
    let universal = stats.universal_rules;
    let by_attr = stats.referenced_attrs;
    let report = diff_document(&doc, &adapter, &styles);
    TimedComparison {
        report,
        stylo_us,
        sand_us,
        sand_index_us,
        sand_resolve_us,
        stylo_mem,
        sand_mem,
        sand_index_mem,
        sand_resolve_mem,
        rules,
        universal,
        by_attr,
        flags,
    }
}

fn elapsed_us(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX)
}

pub fn read_html_file(path: &Path) -> Result<String, String> {
    let bytes =
        std::fs::read(path).map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    let gzipped = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gz"));
    if !gzipped {
        return String::from_utf8(bytes)
            .map_err(|err| format!("invalid utf-8 in {}: {err}", path.display()));
    }
    let mut text = String::new();
    GzDecoder::new(&bytes[..])
        .read_to_string(&mut text)
        .map_err(|err| format!("cannot gunzip {}: {err}", path.display()))?;
    Ok(text)
}

pub type BaselineCounts = BTreeMap<(String, String), usize>;

/// Parses sorted `<stem>\t<property>\t<count>` baseline lines.
pub fn parse_baseline(text: &str) -> Result<BaselineCounts, String> {
    let mut counts = BaselineCounts::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        let [stem, property, raw] = fields.as_slice() else {
            return Err(format!("error: malformed baseline line {}", index + 1));
        };
        let count: usize = raw
            .parse()
            .map_err(|_| format!("error: invalid baseline count on line {}", index + 1))?;
        counts.insert((stem.to_string(), property.to_string()), count);
    }
    Ok(counts)
}

/// Renders counts as sorted baseline lines, sorted by stem then property.
pub fn format_baseline(counts: &BaselineCounts) -> String {
    let mut out = String::new();
    for ((stem, property), count) in counts {
        let _ = writeln!(out, "{stem}\t{property}\t{count}");
    }
    out
}

/// Compares counts against a baseline (missing = 0) as ((stem, property), before, after).
pub fn compare_baseline(
    current: &BaselineCounts,
    baseline: &BaselineCounts,
) -> Vec<((String, String), usize, usize)> {
    let keys: BTreeSet<&(String, String)> = current.keys().chain(baseline.keys()).collect();
    keys.into_iter()
        .filter_map(|key| {
            let before = baseline.get(key).copied().unwrap_or(0);
            let after = current.get(key).copied().unwrap_or(0);
            (before != after).then_some((key.clone(), before, after))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::{format_report, OracleReport};

    const FIXTURE: &str = r#"
<!doctype html>
<html>
<head>
<style>
body { margin: 8px; color: rgb(10, 20, 30); }
.card { padding: 4px 8px; display: flex; flex-direction: column; }
#hero { background-color: rgba(255, 0, 0, 0.5); font-size: 20px; }
</style>
</head>
<body>
<div id="hero" class="card" style="color: blue; width: 100px">
  <p class="note">hello</p>
  <span style="font-weight: 700">world</span>
</div>
</body>
</html>
"#;

    #[test]
    fn compares_fixture_elements_and_counts() {
        let report = compare_html(FIXTURE);
        assert!(report.elements_compared > 0);
        assert!(report.properties_compared > 0);
        let summed: usize = report.buckets.iter().map(|b| b.mismatch_count).sum();
        assert_eq!(report.total_mismatches, summed);
    }

    #[test]
    fn bucket_order_is_deterministic() {
        let first = compare_html(FIXTURE);
        let second = compare_html(FIXTURE);
        assert_eq!(first.buckets.len(), second.buckets.len());
        for (a, b) in first.buckets.iter().zip(second.buckets.iter()) {
            assert_eq!(a.property, b.property);
            assert_eq!(a.mismatch_count, b.mismatch_count);
            assert_eq!(a.sample, b.sample);
        }
        assert!(first.buckets.windows(2).all(|pair| {
            pair[0].mismatch_count > pair[1].mismatch_count
                || (pair[0].mismatch_count == pair[1].mismatch_count
                    && pair[0].property <= pair[1].property)
        }));
    }

    #[test]
    fn report_formatting_is_clean_ascii() {
        let report = compare_html(FIXTURE);
        let rendered = format_report(&report);
        for header in ["property", "mismatches", "expected", "actual", "element"] {
            assert!(rendered.contains(header));
        }
        assert!(rendered.is_ascii());
        let empty = OracleReport {
            elements_compared: 0,
            properties_compared: 0,
            total_mismatches: 0,
            buckets: Vec::new(),
        };
        assert!(format_report(&empty).contains("property"));
    }

    #[test]
    fn baseline_parse_and_format_round_trip() {
        let text = "page-a\tdisplay\t2\npage-b\twidth\t1\n";
        let parsed = parse_baseline(text).expect("parse baseline");
        let key = ("page-a".to_owned(), "display".to_owned());
        assert_eq!(parsed.get(&key), Some(&2));
        assert_eq!(format_baseline(&parsed), text);
        assert!(parse_baseline("page-a\tdisplay\n").is_err());
        assert!(parse_baseline("page-a\tdisplay\tmany\n").is_err());
    }

    #[test]
    fn baseline_compare_flags_regressions_and_improvements() {
        let baseline = parse_baseline("a\tdisplay\t2\na\twidth\t3\nb\theight\t1\n").expect("parse");
        let current = parse_baseline("a\tdisplay\t4\na\twidth\t1\nc\tcolor\t1\n").expect("parse");
        let deltas = compare_baseline(&current, &baseline);
        let labels: Vec<(&str, &str, bool)> = deltas
            .iter()
            .map(|((stem, property), before, after)| {
                (stem.as_str(), property.as_str(), after > before)
            })
            .collect();
        assert_eq!(
            labels,
            vec![
                ("a", "display", true),
                ("a", "width", false),
                ("b", "height", false),
                ("c", "color", true),
            ]
        );
        assert!(compare_baseline(&baseline, &baseline).is_empty());
    }
}
