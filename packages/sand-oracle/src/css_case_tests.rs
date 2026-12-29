// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Small pages that each check one CSS rule against Stylo.

/// Cases where Sand still differs from Stylo. Remove a name when its bug is fixed.
const KNOWN_WRONG: &[&str] = &["ns-default-class"];

/// Name, style sheet and body of each case.
const CASES: &[(&str, &str, &str)] = &[
    (
        "svg-tag-case",
        r##"FoReIgNobject span { color: red }"##,
        r##"<svg><foreignObject><span>x</span></foreignObject></svg>"##,
    ),
    (
        "ns-default-universal",
        r##"@namespace url(http://www.w3.org/2000/svg); * { color: red }"##,
        r##"<div>x</div><svg><a>y</a></svg>"##,
    ),
    (
        "ns-default-class",
        r##"@namespace url(http://www.w3.org/2000/svg); .a { color: red }"##,
        r##"<div class=a>x</div><svg><a class=a>y</a></svg>"##,
    ),
    (
        "attr-escape",
        r##"[x="\61 bc"] { color: red }"##,
        r##"<div x='abc'>x</div>"##,
    ),
    (
        "border-inherit",
        r##"p { border-top-style: solid; border-top-width: inherit }"##,
        r##"<div style='border:0 solid red'><p>x</p></div>"##,
    ),
    (
        "calc-neg",
        r##"div { margin-left: calc(0 - 10px) }"##,
        r##"<div>x</div>"##,
    ),
    (
        "calc-neg2",
        r##"div { margin-left: calc(0px - 10px) }"##,
        r##"<div>x</div>"##,
    ),
    (
        "control-ok",
        r##".a > p { color: red; width: calc(10px + 5px) }"##,
        r##"<div class=a><p>x</p></div>"##,
    ),
    (
        "custom-fn-semicolon",
        r##"div { --x: fn(;); color: red }"##,
        r##"<div>x</div>"##,
    ),
    (
        "escaped-tag",
        r##"\64 iv { color: red }"##,
        r##"<div>x</div>"##,
    ),
    (
        "font-size-neg",
        r##"div { font-size: -50% }"##,
        r##"<div>x</div>"##,
    ),
    (
        "has-sibling-chain",
        r##".a:has(+ .b + .c) { color: red }"##,
        r##"<i class=a></i><i class=b></i><i class=c></i>"##,
    ),
    (
        "invalid-dead-branch",
        r##"div, .absent:unknown { color: red }"##,
        r##"<div>x</div>"##,
    ),
    (
        "is-all-invalid",
        r##".a, :is(:unknown) { color: red }"##,
        r##"<div class=a>x</div>"##,
    ),
    (
        "is-pseudo-element",
        r##"div:is(::before) { color: red }"##,
        r##"<div>x</div>"##,
    ),
    (
        "layer-nesting",
        r##"@layer a, b; @layer a { @layer s { div { color: red } } } @layer b { div { color: blue } }"##,
        r##"<div>x</div>"##,
    ),
    (
        "lh-order",
        r##"div { width: 2lh; line-height: 40px }"##,
        r##"<div>x</div>"##,
    ),
    (
        "media-comment",
        r##"@media /*c*/ screen { div { color: red } }"##,
        r##"<div>x</div>"##,
    ),
    (
        "media-not-unknown",
        r##"@media not (foo: bar) { div { color: red } }"##,
        r##"<div>x</div>"##,
    ),
    (
        "media-ratio",
        r##"@media (aspect-ratio >= 1 / 9) { div { color: red } }"##,
        r##"<div>x</div>"##,
    ),
    (
        "nested-media",
        r##".a { @media screen { color: red } }"##,
        r##"<div class=a>x</div>"##,
    ),
    (
        "nested-order",
        r##".a { & { color: red } color: blue }"##,
        r##"<div class=a>x</div>"##,
    ),
    (
        "ns-undeclared",
        r##"foo|div, .a { color: red }"##,
        r##"<div class=a>x</div>"##,
    ),
    (
        "ns-universal-spec",
        r##"@namespace h url(http://www.w3.org/1999/xhtml); h|div { color: blue } h|*:not(p) { color: red }"##,
        r##"<div class=a>x</div>"##,
    ),
    (
        "nth-of-nospace",
        r##":nth-child(2 of.x) { color: red }"##,
        r##"<p><i class=x>a</i><i class=x>b</i></p>"##,
    ),
    (
        "padding-neg",
        r##"div { padding-top: 7px; padding-top: -5px }"##,
        r##"<div>x</div>"##,
    ),
    (
        "revert-important",
        r##"div { color: red; color: revert !important }"##,
        r##"<div>x</div>"##,
    ),
    (
        "scope-donut",
        r##"@scope (.card) to (.card) { p { color: red } }"##,
        r##"<div class=card><p>a</p><div class=card><p>b</p></div></div>"##,
    ),
    (
        "scope-missing-limit",
        r##"@scope (.card) to (.stop) { p { color: red } }"##,
        r##"<div class=card><p>t</p></div>"##,
    ),
    (
        "scope-specificity",
        r##"@scope (.card) { #x { color: red } } span { color: blue }"##,
        r##"<div class=card><span id=x>t</span></div>"##,
    ),
    (
        "share-anc-style",
        r##"div[style] span { color: red }"##,
        r##"<div style='top:0'><span>a</span></div><div><span>b</span></div>"##,
    ),
    (
        "share-class-attr",
        r##"[class] { color: red }"##,
        r##"<p><span class=''>a</span><span>b</span></p>"##,
    ),
    (
        "share-lang",
        r##"div:lang(fr) { color: red }"##,
        r##"<div lang=fr>A</div><div lang=en>B</div>"##,
    ),
    (
        "share-namespace",
        r##"@namespace h url(http://www.w3.org/1999/xhtml); h|a { color: red }"##,
        r##"<div><a>x</a><svg><a>y</a></svg></div>"##,
    ),
    (
        "string-selector",
        r##""bad" div { color: red } div { width: 5px }"##,
        r##"<div>x</div>"##,
    ),
    (
        "supports-selector",
        r##"@supports (selector(div) and (display: grid)) { div { color: red } }"##,
        r##"<div>x</div>"##,
    ),
    (
        "url-comment",
        r##"div { background-image: url(a/*b); color: red } p { color: blue }"##,
        r##"<div>x</div>"##,
    ),
    (
        "var-chain-fallback",
        r##"div { --a: var(--missing); width: var(--a, 20px) }"##,
        r##"<div>x</div>"##,
    ),
    (
        "var-iacvt",
        r##"div { color: red; --x: 123px; color: var(--x) }"##,
        r##"<div>x</div>"##,
    ),
    (
        "var-inherit-resolved",
        r##".p { --a: 10px; --b: var(--a) } .c { --a: 20px; width: var(--b) }"##,
        r##"<div class=p><div class=c>x</div></div>"##,
    ),
    (
        "var-missing",
        r##"div { width: 10px; width: 10px var(--missing) }"##,
        r##"<div>x</div>"##,
    ),
    (
        "width-none",
        r##"div { width: 10px; width: none }"##,
        r##"<div>x</div>"##,
    ),
    (
        "calc-pct-stays-calc",
        r##"div { width: calc(100% - 32px); max-width: calc(100% - 32px); height: calc(100% - 8px); min-height: calc(100% - 8px); flex-basis: calc(100% - 32px); padding-left: calc(100% - 32px) }"##,
        r##"<div>x</div>"##,
    ),
    (
        "calc-pct-clamps-used",
        r##"div { max-width: calc(100% - 32px); margin-left: calc(100% - 32px); padding-left: calc(100% - 32px) }"##,
        r##"<div>x</div>"##,
    ),
    (
        "overflow-axis-pairing",
        r##".c{overflow:auto clip}.d{overflow:clip scroll}.g{overflow:hidden clip}.h{overflow:clip hidden}.a{overflow-x:clip;overflow-y:visible}.b{overflow-x:visible;overflow-y:clip}.e{overflow-x:visible;overflow-y:scroll}.f{overflow-x:hidden;overflow-y:visible}.i{overflow-x:visible;overflow-y:auto}.j{overflow-x:auto;overflow-y:visible}"##,
        r##"<div class=a>a</div><div class=b>b</div><div class=c>c</div><div class=d>d</div><div class=g>g</div><div class=h>h</div><div class=e>e</div><div class=f>f</div><div class=i>i</div><div class=j>j</div>"##,
    ),
    (
        "header-var-chain",
        r##":root{--base-size-8:.5rem;--base-size-12:.75rem;--base-size-16:1rem;--base-size-24:1.5rem;--brand-borderWidth-thin:max(1px,.0625rem);--brand-control-small-paddingInline-normal:var(--base-size-12);--brand-control-medium-gap:var(--base-size-12);--brand-text-size-100:.875rem;--brand-text-lineHeight-100:1.5;--brand-text-letterSpacing-100:.21px;--brand-text-weight-100:var(--base-text-weight-normal);--base-text-weight-normal:400}@property --tw-border-style{syntax:"*";inherits:false;initial-value:solid}.btn{border:solid var(--brand-borderWidth-thin) transparent;gap:var(--brand-control-medium-gap);padding-inline:var(--brand-control-small-paddingInline-normal);font-size:var(--brand-text-size-100);line-height:var(--brand-text-lineHeight-100);letter-spacing:var(--brand-text-letterSpacing-100);font-weight:var(--brand-text-weight-100);margin-left:var(--base-size-8)}"##,
        r##"<a class=btn>x</a>"##,
    ),
    (
        "values-regressions",
        r##":root{font-size:12px;line-height:20px}.lh{font-size:1lh}.vh{font-size:40vh}#imp{color:green;--a:red;color:var(--a) !important !important}#p{color:red;--a:var(--a,red);color:var(--a,green)}#rv{margin:1px;padding-left:1px}#rv{margin:var(--unknown,revert-rule);padding-left:var(--unknown,revert-rule)}.gap{display:flex;gap:calc(10% - 1rem / 2)}#reg{--registered-1-a:var(--registered-1-b,10px);--registered-1-b:var(--registered-1-a,20px);left:var(--registered-1-a,50px);top:var(--registered-1-b,60px)}"##,
        r##"<div class=lh>x</div><div class=vh>y</div><p id=imp>i</p><p id=p>z</p><div id=rv>r</div><div class=gap><div>a</div><div>b</div></div><div id=reg>g</div>"##,
    ),
    (
        "registered-var-dependency",
        r##"@property --t{syntax:"<length>";inherits:false;initial-value:5px}@property --u{syntax:"<length>";inherits:false;initial-value:9px}div{--t:var(--missing);--u:var(--t);width:var(--u)}"##,
        r##"<div>x</div>"##,
    ),
    (
        "monospace-line-height-em",
        r##"div{font-family:monospace;line-height:1em}"##,
        r##"<div>x</div>"##,
    ),
    (
        "var-cycle-late-member",
        r##".c { --a: var(--b) var(--c); --b: var(--a); --c: var(--b); width: var(--a, 11px); height: var(--b, 22px); margin-left: var(--c, 33px); }"##,
        r##"<div class=c>x</div>"##,
    ),
];

#[test]
fn css_cases_match_stylo_except_known_bugs() {
    let mut problems = Vec::new();
    for &(name, css, body) in CASES {
        let html = format!(
            "<!doctype html><html><head><style>{css}</style></head><body>{body}</body></html>"
        );
        let report = crate::compare_html(&html);
        assert!(report.elements_compared > 0, "{name}: no elements compared");
        let differs = report.unknown_mismatches() > 0;
        let known = KNOWN_WRONG.contains(&name);
        if differs && !known {
            problems.push(format!("{name}:\n{}", crate::format_report(&report)));
        } else if known && !differs {
            problems.push(format!("{name} is fixed: remove it from KNOWN_WRONG"));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn known_wrong_names_exist() {
    for name in KNOWN_WRONG {
        assert!(CASES.iter().any(|case| case.0 == *name), "{name}");
    }
}
