use super::*;

fn stream(seed: u64, len: usize) -> Vec<u8> {
    let mut rng = Rng::new(seed);
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        out.extend_from_slice(&rng.next_u64().to_le_bytes());
    }
    out.truncate(len);
    out
}

fn run_all(data: &[u8]) {
    fuzz_css_parser(data);
    fuzz_selector_match(data);
    fuzz_calc_and_var(data);
    fuzz_dynamic_restyle(data);
}

#[test]
fn xorshift_streams_cover_all_targets() {
    for seed in 1..=256u64 {
        let len = 32 + (seed as usize % 224);
        run_all(&stream(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15), len));
    }
}

fn billion_laughs_css() -> Vec<u8> {
    let mut css = String::from(":root { --a0: x;");
    for level in 1..12 {
        let previous = level - 1;
        let rule = format!("--a{level}: var(--a{previous}) var(--a{previous});");
        css.push_str(&rule);
    }
    css.push_str("} .x { width: var(--a11); }");
    css.into_bytes()
}

#[test]
fn adversarial_seeds_do_not_panic() {
    let mut cases: Vec<Vec<u8>> = vec![
        vec![b'{'; 1000],
        vec![b'}'; 1000],
        billion_laughs_css(),
        vec![0u8; 64],
        b"a { content: \"unterminated".to_vec(),
        b"a { content: 'unterminated".to_vec(),
        b"a { width: calc(1px + (2px".to_vec(),
        b"\xff\xfe\x00{color:red}".to_vec(),
    ];
    for depth in [10u16, 100, 1000] {
        let open = ".a{".repeat(depth as usize);
        let close = "}".repeat(depth as usize);
        cases.push(format!("{open}{close}").into_bytes());
    }
    for data in &cases {
        run_all(data);
    }
}

fn parse_env_u64(name: &str, default: u64) -> u64 {
    let text = std::env::var(name).unwrap_or_else(|_| default.to_string());
    let text = text.trim();
    let hex = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"));
    let parsed = hex.map_or_else(|| text.parse::<u64>(), |h| u64::from_str_radix(h, 16));
    parsed.unwrap_or_else(|_| panic!("invalid {name}: {text}"))
}

fn derive_seed(base: u64, index: u64) -> u64 {
    base ^ index.wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

fn run_sustained_iteration(seed: u64) {
    fuzz_css_parser(&stream(derive_seed(seed, 1), 256));
    fuzz_selector_match(&stream(derive_seed(seed, 2), 256));
    fuzz_calc_and_var(&stream(derive_seed(seed, 3), 512));
    fuzz_dynamic_restyle(&stream(derive_seed(seed, 4), 256));
    structured_css_fuzz(derive_seed(seed, 5));
    fuzz_growth(&stream(derive_seed(seed, 6), 64));
}

#[test]
#[ignore]
fn sustained() {
    let base = parse_env_u64("SAND_FUZZ_SEED", 1);
    let iters = parse_env_u64("SAND_FUZZ_ITERS", 2000);
    let mut failures = 0;
    for iter in 0..iters {
        let seed = base.wrapping_add(iter.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        if let Err(payload) = std::panic::catch_unwind(|| run_sustained_iteration(seed)) {
            eprintln!("sustained iteration {iter} seed {seed:#x} failed");
            eprintln!("repeat with SAND_FUZZ_SEED={seed:#x} SAND_FUZZ_ITERS=1");
            failures += 1;
            if failures == 10 {
                std::panic::resume_unwind(payload);
            }
        }
    }
    assert_eq!(failures, 0, "failing iterations");
}

#[test]
fn structured_css_fuzz_covers_thousand_seeds() {
    for seed in 1..=1000u64 {
        structured_css_fuzz(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    }
}

#[test]
fn billion_laughs_var_is_bounded() {
    let props = var_props(20);
    let lookup = |name: &str| lookup_in(&props, name);
    let input = "var(--laugh19)";
    let result = substitute_vars(input, &lookup, &FUZZ_LIMITS);
    check_var_result(input, &result);
    assert!(matches!(result, Err(VarError::LimitExceeded)));
}

#[test]
fn restyle_oracle_compares_custom_properties_and_pseudo_styles() {
    let mut dom = TestDom::new();
    let div = dom.create_element("div");
    dom.append_child(dom.root(), div);
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let cfg = SandConfig::default();
    let names = custom_names("div { --x: 1; }");
    let one = resolve_document(&dom, &media, &fonts, &cfg, &["div { --x: 1; }"]);
    let two = resolve_document(&dom, &media, &fonts, &cfg, &["div { --x: 2; }"]);
    let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert_styles_equal(&dom, &one, &two, &names)
    }))
    .is_err();
    assert!(
        rejected,
        "restyle oracle accepted styles with different custom properties"
    );
    let p1 = resolve_document(
        &dom,
        &media,
        &fonts,
        &cfg,
        &["div::before { content: \"a\"; }"],
    );
    let p2 = resolve_document(
        &dom,
        &media,
        &fonts,
        &cfg,
        &["div::before { content: \"b\"; }"],
    );
    assert!(p1
        .pseudo_style_for(div.as_usize(), PseudoElement::Before)
        .is_some());
    let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert_styles_equal(&dom, &p1, &p2, &names)
    }))
    .is_err();
    assert!(
        rejected,
        "restyle oracle accepted styles with different pseudo-element styles"
    );
}
