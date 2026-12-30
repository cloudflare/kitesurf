use super::DEFAULT_HTML_UA_CSS;
use crate::limits::StyleLimits;
use crate::syntax::{parse_stylesheet, tokenize, TokenKind};

#[test]
fn default_ua_css_parses_without_bad_tokens() {
    let limits = StyleLimits::default();
    let sheet = parse_stylesheet(DEFAULT_HTML_UA_CSS, &limits);
    assert!(!sheet.rules.is_empty());
    assert!(!sheet.decls.is_empty());
    let tokens = tokenize(DEFAULT_HTML_UA_CSS, &limits);
    let bad = tokens
        .iter()
        .any(|token| matches!(token.kind, TokenKind::BadString | TokenKind::BadUrl));
    assert!(!bad);
}
