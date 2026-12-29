use super::*;

fn kinds(src: &str) -> Vec<TokenKind> {
    let tokens = tokenize(src, &StyleLimits::default());
    tokens.iter().map(|t| t.kind).collect()
}

#[test]
fn unescapes_escapes_and_nul() {
    assert_eq!(unescape_css("a\\62 c"), "abc");
    assert_eq!(unescape_css("\\x"), "x");
    assert_eq!(unescape_css("a\\\r\nb"), "ab");
    assert_eq!(unescape_css("\\0"), "\u{FFFD}");
    assert_eq!(unescape_css("\\d800"), "\u{FFFD}");
    assert_eq!(unescape_css("\\110000"), "\u{FFFD}");
    assert_eq!(unescape_css("a\0b"), "a\u{FFFD}b");
    assert!(matches!(unescape_css("plain"), Cow::Borrowed(_)));
}

#[test]
fn tokenizes_strings() {
    assert_eq!(kinds("\"a\\\nb\""), vec![TokenKind::String, TokenKind::Eof]);
    assert_eq!(kinds("'a\n")[0], TokenKind::BadString);
}

#[test]
fn tokenizes_numbers_dimensions_percentages() {
    let toks = kinds("10px 50% -1.5e2 .5");
    assert_eq!(toks.len(), 8);
    assert_eq!(toks[2], TokenKind::Percentage(50.0));
    assert!(matches!(
        toks[0],
        TokenKind::Dimension { value, unit_start: 2, unit_end: 4 } if value == 10.0
    ));
    assert!(matches!(toks[4], TokenKind::Number { value, .. } if value == -150.0));
    assert!(matches!(toks[4], TokenKind::Number { is_int: false, .. }));
    assert!(matches!(toks[6], TokenKind::Number { value, .. } if value == 0.5));
}

#[test]
fn skips_comments_including_unclosed() {
    assert_eq!(
        kinds("a/*x*/b"),
        vec![TokenKind::Ident, TokenKind::Ident, TokenKind::Eof]
    );
    assert_eq!(kinds("a /* b")[2], TokenKind::Eof);
}

#[test]
fn tokenizes_urls() {
    assert_eq!(kinds("url(a.png)"), vec![TokenKind::Url, TokenKind::Eof]);
    assert_eq!(kinds("url(a b)"), vec![TokenKind::BadUrl, TokenKind::Eof]);
    let quoted = kinds("url(\"a b\")");
    assert_eq!(quoted[0], TokenKind::Function);
    assert_eq!(quoted[1], TokenKind::String);
}

#[test]
fn tokenizes_hash_at_cdo_cdc() {
    let hash = kinds("#id #1");
    assert!(matches!(hash[0], TokenKind::Hash { is_id: true }));
    assert!(matches!(hash[2], TokenKind::Hash { is_id: false }));
    assert_eq!(kinds("#"), vec![TokenKind::Delim('#'), TokenKind::Eof]);
    assert_eq!(kinds("# { }").len(), 6);
    let cdo = kinds("<!-- -->");
    assert_eq!(cdo[0], TokenKind::Cdo);
    assert_eq!(cdo[2], TokenKind::Cdc);
    assert_eq!(kinds("@media")[0], TokenKind::AtKeyword);
}

#[test]
fn scans_ident_escapes_and_non_ascii() {
    assert_eq!(kinds("a-b_c9"), vec![TokenKind::Ident, TokenKind::Eof]);
    assert_eq!(kinds("\u{e9}-x"), vec![TokenKind::Ident, TokenKind::Eof]);
    assert_eq!(kinds("a\\-b"), vec![TokenKind::Ident, TokenKind::Eof]);
    let tail = kinds("a\\");
    assert_eq!(tail[0], TokenKind::Ident);
    assert_eq!(tail[1], TokenKind::Delim('\\'));
}

#[test]
fn reuses_the_token_buffer() {
    let defaults = StyleLimits::default();
    let expected = tokenize("a b", &defaults);
    let mut buf = Vec::new();
    tokenize_into("a b", &defaults, &mut buf);
    assert_eq!(buf, expected);
    tokenize_into("a b c", &defaults, &mut buf);
    assert_eq!(buf.len(), 6);
    tokenize_into("x", &defaults, &mut buf);
    assert_eq!(buf.len(), 2);
    assert_eq!(buf[0].span, Span::new(0, 1));
    tokenize_into("", &defaults, &mut buf);
    assert_eq!(buf.len(), 1);
}

#[test]
fn tokenizes_over_the_old_token_cap() {
    let src = "a;".repeat(1_000_001);
    let tokens = tokenize(&src, &StyleLimits::default());
    assert_eq!(tokens.len(), 2_000_003);
}

#[test]
fn token_arena_shrinks_after_unwind() {
    let limits = StyleLimits::default();
    let big = "a ".repeat(10_000);
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_tokens(&big, &limits, |tokens| {
            assert!(tokens.len() > TOKEN_ARENA_CAP);
            panic!("simulated unwind");
        });
    }));
    assert!(panicked.is_err());
    let cap = TOKEN_ARENA.with(|cell| cell.borrow().capacity());
    assert!(
        cap <= TOKEN_ARENA_CAP,
        "capacity {cap} retained after unwind"
    );
    let count = with_tokens("a", &limits, |tokens| tokens.len());
    assert_eq!(count, 2);
}

#[test]
fn swar_fast_paths_match_the_byte_loop() {
    let ident = "background-color";
    assert_eq!(kinds(ident), vec![TokenKind::Ident, TokenKind::Eof]);
    let long = "a-very-long-ident_name9";
    assert_eq!(kinds(long), vec![TokenKind::Ident, TokenKind::Eof]);
    let non_ascii = "abcd\u{e9}fgh";
    assert_eq!(kinds(non_ascii), vec![TokenKind::Ident, TokenKind::Eof]);
    let tokens = tokenize("        a", &StyleLimits::default());
    assert_eq!(tokens[0].kind, TokenKind::Whitespace);
    assert_eq!(tokens[0].span, Span::new(0, 8));
    assert_eq!(tokens[1].span, Span::new(8, 9));
}
