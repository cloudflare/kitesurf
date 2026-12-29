// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Randomized growth checks over nested CSS wrappers and property chains.

use std::panic::{catch_unwind, AssertUnwindSafe};

use crate::cascade::resolve_document;
use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, TestDom};
use crate::limits::{SandConfig, StyleLimits};
use crate::test_support::{reset_work, with_work_limit, work};

use super::{random_dom, Rng};

const WORK_LIMIT: usize = 20_000_000;
const MAX_TEXT_BYTES: usize = 64 * 1024;
/// The depths of a real page, with little var() output so that doubling text stays small.
const GROWTH_LIMITS: StyleLimits = StyleLimits {
    max_nesting_depth: 256,
    max_selector_depth: 128,
    max_var_depth: 256,
    max_var_bytes: 1024,
};
const SELECTOR: u8 = 0;
const RULE: u8 = 1;
const VALUE: u8 = 2;
const CUSTOM_CHAIN: u8 = 3;
const ATTR_CHAIN: u8 = 4;

const WRAPPERS: [(u8, &str); 25] = [
    (SELECTOR, ":is(X, X)"),
    (SELECTOR, ":not(X)"),
    (SELECTOR, ":not(:not(X))"),
    (SELECTOR, ":where(.a X, .b X)"),
    (SELECTOR, ":has(X)"),
    (SELECTOR, ":nth-child(1 of X)"),
    (RULE, "&, & { X }"),
    (RULE, "&& { X }"),
    (RULE, ".a &, & .b { X }"),
    (RULE, "@media all { X }"),
    (RULE, "@supports (color: red) { X }"),
    (RULE, "@layer l { X }"),
    (RULE, "@scope (.a) { X }"),
    (RULE, "@container (width > 0px) { X }"),
    (VALUE, "calc(1px + X)"),
    (VALUE, "min(X, X)"),
    (VALUE, "max(1px, X)"),
    (VALUE, "clamp(X, X, X)"),
    (VALUE, "calc-size(X, size)"),
    (VALUE, "var(--none, X)"),
    (VALUE, "var(--none, X X)"),
    (VALUE, "color-mix(in srgb, X, X)"),
    (VALUE, "attr(data-none type(<length>), X)"),
    (CUSTOM_CHAIN, "--aN: var(--aN-1) var(--aN-1)"),
    (
        ATTR_CHAIN,
        "data-aN=\"attr(data-aN-1 type(<number>), 1) ...\"",
    ),
];

fn depth_guard(kind: u8) -> usize {
    let nesting = usize::from(GROWTH_LIMITS.max_nesting_depth);
    let var = usize::from(GROWTH_LIMITS.max_var_depth);
    match kind {
        SELECTOR => usize::from(GROWTH_LIMITS.max_selector_depth),
        RULE => nesting,
        VALUE => nesting.min(var),
        _ => var,
    }
}

fn nest(base: &str, wrappers: &[&str], levels: usize, cap: usize) -> String {
    let mut text = base.to_owned();
    for level in 0..levels {
        let wrapper = wrappers[level % wrappers.len()];
        let holes = wrapper.bytes().filter(|&byte| byte == b'X').count();
        let new_len = wrapper.len().saturating_sub(holes) + holes * text.len();
        if new_len > cap {
            break;
        }
        text = wrapper.replace('X', &text);
    }
    text
}

fn custom_chain(levels: usize) -> String {
    let mut css = String::from(":root { --a0: 1px; ");
    for level in 1..=levels {
        let p = level - 1;
        css.push_str(&format!("--a{level}: var(--a{p}) var(--a{p}); "));
    }
    format!("{css}}} .a {{ margin: var(--a{levels}); }}")
}

fn build_case(kind: u8, wrappers: &[&str], levels: usize, dom_seed: u64) -> (String, TestDom) {
    let mut built = random_dom(&mut Rng::new(dom_seed), 8);
    let element = built.elements[0];
    built.dom.set_attr(element, "class", "a");
    let css = match kind {
        SELECTOR => {
            let inner = nest(".a", wrappers, levels, MAX_TEXT_BYTES - 32);
            format!("{inner} {{ color: red; }}")
        }
        RULE => nest(".a { color: red; }", wrappers, levels, MAX_TEXT_BYTES),
        VALUE => {
            let inner = nest("1px", wrappers, levels, MAX_TEXT_BYTES - 64);
            format!(".a {{ width: {inner}; color: {inner}; }}")
        }
        CUSTOM_CHAIN => custom_chain(levels),
        _ => {
            built.dom.set_attr(element, "data-a0", "1");
            for level in 1..=levels {
                let prev = level - 1;
                let call = format!("attr(data-a{prev} type(<number>), 1)");
                let name = format!("data-a{level}");
                built
                    .dom
                    .set_attr(element, &name, &format!("{call} {call}"));
            }
            format!(".a {{ width: calc(attr(data-a{levels} type(<number>), 1) * 1px); }}")
        }
    };
    (css, built.dom)
}

fn check_samples(samples: &[(usize, usize)]) -> Result<(), String> {
    for pair in samples.windows(2) {
        let (prev_bytes, prev_work) = pair[0];
        let (next_bytes, next_work) = pair[1];
        let prev = prev_work as f64 / prev_bytes.max(1) as f64;
        let next = next_work as f64 / next_bytes.max(1) as f64;
        if next > prev * 3.0 + 128.0 {
            return Err(format!(
                "{prev_bytes}->{next_bytes}: {prev_work}->{next_work}"
            ));
        }
    }
    Ok(())
}

fn measure(css: &str, dom: &TestDom) -> Result<usize, String> {
    let config = SandConfig {
        limits: GROWTH_LIMITS,
        ..SandConfig::default()
    };
    let media = DefaultMediaEnv::default();
    let result = catch_unwind(AssertUnwindSafe(|| {
        with_work_limit(WORK_LIMIT, || {
            reset_work();
            let _ = resolve_document(dom, &media, &DefaultFontMetrics, &config, &[css]);
            work()
        })
    }));
    result.map_err(|payload| {
        payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
            .unwrap_or_else(|| String::from("non-string panic"))
    })
}

fn pick_wrappers(rng: &mut Rng, kind: u8) -> Vec<&'static str> {
    let mut pool: Vec<_> = WRAPPERS
        .iter()
        .filter(|w| w.0 == kind)
        .map(|w| w.1)
        .collect();
    let count = (1 + rng.below(3)).min(pool.len());
    let mut chosen = Vec::with_capacity(count);
    for _ in 0..count {
        chosen.push(pool.remove(rng.below(pool.len())));
    }
    chosen
}

pub fn fuzz_growth(data: &[u8]) {
    let seed = Rng::from_bytes(data).0;
    let mut rng = Rng::new(seed);
    let kind = [SELECTOR, RULE, VALUE, CUSTOM_CHAIN, ATTR_CHAIN][rng.below(5)];
    let wrappers = pick_wrappers(&mut rng, kind);
    let d = (4 + rng.below(21)).min((depth_guard(kind) / 4).max(1));
    let dom_seed = rng.next_u64();
    let levels = [d, d * 2, d * 4];
    let mut samples = Vec::with_capacity(3);
    let mut last_css = String::new();
    let mut outcome = Ok(());
    for level in levels {
        let (css, dom) = build_case(kind, &wrappers, level, dom_seed);
        let counted = measure(&css, &dom);
        last_css = css;
        match counted {
            Ok(counted) => samples.push((last_css.len(), counted)),
            Err(message) => {
                outcome = Err(format!("level={level} panic={message}"));
                break;
            }
        }
    }
    outcome = outcome.and_then(|_| check_samples(&samples));
    if let Err(message) = outcome {
        let snippet: String = last_css.chars().take(2000).collect();
        panic!("growth fuzz seed={seed:#x} wrappers={wrappers:?} css={snippet} {message}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(seed: u64) -> Vec<u8> {
        let mut rng = Rng::new(seed);
        (0..8).flat_map(|_| rng.next_u64().to_le_bytes()).collect()
    }

    #[test]
    fn growth_fuzz_runs_sixty_four_seeds() {
        for seed in 1..=64u64 {
            fuzz_growth(&stream(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15)));
        }
    }

    #[test]
    fn growth_check_reports_exponential_work() {
        let samples: Vec<_> = [4usize, 8, 16].iter().map(|&n| (n, 1usize << n)).collect();
        assert!(check_samples(&samples).is_err());
    }
}
