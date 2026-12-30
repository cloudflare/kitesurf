use super::*;
use crate::cascade::rule_index::{Origin, RuleIndex};
use crate::dom::DefaultMediaEnv;
use crate::limits::StyleLimits;

const SHEETS: &[&str] = &[
    "\u{feff}@charset \"utf-8\"; @import url(x); @namespace svg url(y); \
     @layer base, theme; @layer base { svg|a { fill: red } } .b { color: blue }",
    "@charset \"utf-8\"; @namespace svg url(y); svg|a { fill: red } .b { x: y }",
    "@layer theme, base; @layer base { p { color: red } } @layer theme { p { color: blue } }",
    ".a { color: red } .b { margin: 0 }",
    ".a { color: red; & .b { color: blue } } .c { x: y }",
    "@media screen { .a { color: red } } .b { color: blue }",
    "@media print { .a { color: red } } @supports (display: grid) { .b { color: blue } }",
    ".a { content: \"} ; {\"; /* { } ; */ color: red } .b { x: \"{\" }",
    ".a { background: url(a{b;c) } .b { color: red }",
    ".a { background: \\75 rl(a{b;c); } .b { color: red }",
    ".\\7b x { color: red } .b { content: \"\\7d\"; } .c { a\\;b: c }",
    ".a {\r\n color: red;\r\n}\r\n.b { content: \"\\41\r\n}\"; margin: 0 }",
    ".é { content: \"héllo }\"; color: red } .日本語 { x: y } /* é } */ .b { color: red }",
    "<!-- .a { color: red } --> .b { color: blue } <!--",
    ".a { content: \"open } .d { color: red }",
    ".a { color: red } /* open { }",
    ".a { color: red } .b { color: blue",
    "@property --p { syntax: \"<color>\"; inherits: false; initial-value: red } \
     p { color: var(--p) }",
];

fn whole_index(css: &str) -> RuleIndex {
    let media = DefaultMediaEnv::default();
    let limits = StyleLimits::default();
    let mut index = RuleIndex::default();
    index.append_sheet(css, Origin::Author, None, &media, &limits);
    index.publish();
    index
}

fn chunked_index(chunks: &[&[u8]]) -> RuleIndex {
    let media = DefaultMediaEnv::default();
    let limits = StyleLimits::default();
    let mut builder = SheetBuilder::new(limits);
    for chunk in chunks {
        builder.push(chunk);
    }
    let mut index = RuleIndex::default();
    index.append_sheet_index(builder.finish(), Origin::Author, None, &media, &limits);
    index.publish();
    index
}

fn normalize(text: &str) -> String {
    let zero_digits = |word: &str| {
        let mut out = String::new();
        let mut digits = false;
        for c in word.chars() {
            if c.is_ascii_digit() {
                if !digits {
                    out.push('0');
                    digits = true;
                }
            } else {
                out.push(c);
                digits = false;
            }
        }
        out
    };
    let mut mode = 0;
    text.split_whitespace()
        .map(|word| {
            if mode == 1 {
                mode = 0;
                return zero_digits(word);
            }
            if mode == 2 {
                let out = zero_digits(word);
                if word.contains(']') {
                    mode = 0;
                }
                return out;
            }
            if word.ends_with("seed:") || word.ends_with("hash:") {
                mode = 1;
            } else if word.ends_with("slots:") || word.ends_with("ctrl:") {
                mode = 2;
            }
            word.to_owned()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn signature(index: &RuleIndex) -> String {
    let rules: Vec<_> = index.rules.iter().collect();
    let raw = format!(
        "{rules:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
        index.rule_meta,
        index.rule_filters,
        index.decls,
        index.decl_arena,
        index.custom_names,
        index.lazy_decl_arena,
        index.sheets,
        index.scopes,
        index.normal,
        index.pseudo_buckets,
        index.scope_buckets,
        index.sheet_order,
    );
    normalize(&raw)
}

#[test]
fn splitting_at_every_byte_matches_the_whole_sheet() {
    for sheet in SHEETS {
        let expected = signature(&whole_index(sheet));
        let bytes = sheet.as_bytes();
        for split in 0..=bytes.len() {
            let got = chunked_index(&[&bytes[..split], &bytes[split..]]);
            assert_eq!(signature(&got), expected, "sheet {sheet:?} split {split}");
        }
        let singles: Vec<&[u8]> = bytes.chunks(1).collect();
        let got = chunked_index(&singles);
        assert_eq!(signature(&got), expected, "sheet {sheet:?} per byte");
    }
}

#[test]
fn a_large_media_block_in_chunks_is_scanned_once() {
    let mut sheet = String::from("@media screen {");
    while sheet.len() < 256 * 1024 {
        sheet.push_str(".a { color: red; x: y; } ");
    }
    sheet.push('}');
    let bytes = sheet.as_bytes();
    crate::test_support::reset_work();
    let mut builder = SheetBuilder::new(StyleLimits::default());
    for chunk in bytes.chunks(bytes.len() / 100 + 1) {
        builder.push(chunk);
    }
    let index = builder.finish();
    assert_eq!(index.len, bytes.len());
    let work = crate::test_support::work();
    assert!(work < 8 * bytes.len(), "work {work} for {}", bytes.len());
}
