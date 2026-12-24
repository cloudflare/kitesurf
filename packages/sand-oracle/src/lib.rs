// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

#[cfg(test)]
mod corpus_tests;
#[cfg(test)]
mod style_regression_tests;
pub mod diff;
pub mod dom_adapter;
pub mod wave_bridge;

use std::io::Read;
use std::path::Path;
use std::time::Instant;

use flate2::read::GzDecoder;
use sand::cascade::resolve_document;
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

pub struct TimedComparison {
    pub report: OracleReport,
    pub stylo_us: u64,
    pub sand_us: u64,
}

pub fn compare_html(html: &str) -> OracleReport {
    compare_html_timed(html).report
}

pub fn compare_html_timed(html: &str) -> TimedComparison {
    let stylo_started = Instant::now();
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let stylo_us = elapsed_us(stylo_started);
    let sand_started = Instant::now();
    let adapter = WaveDomAdapter::new(&doc);
    let media = WaveMediaEnv::from_viewport(doc.viewport());
    let fonts = OracleFontMetrics;
    let config = SandConfig {
        ua_stylesheet: HTML_UA_CSS.to_owned(),
        quirks_mode: doc.is_quirks_mode(),
        ..SandConfig::default()
    };
    let sheets = adapter.author_stylesheets();
    let author_refs: Vec<&str> = sheets.iter().map(String::as_str).collect();
    let styles = resolve_document(&adapter, &media, &fonts, &config, &author_refs);
    let report = diff_document(&doc, &adapter, &styles);
    let sand_us = elapsed_us(sand_started);
    TimedComparison {
        report,
        stylo_us,
        sand_us,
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
}
