use super::*;

fn quirks(name: &str, value: &str) -> String {
    let ctx = Context {
        quirks: true,
        resolve_url: None,
    };
    rewrite_decl(name, value, ctx).into_owned()
}

fn resolved(name: &str, value: &str) -> String {
    let resolve = |url: &str| Some(format!("https://ex.com/{url}"));
    let resolve: UrlResolver<'_> = &resolve;
    let ctx = Context {
        quirks: false,
        resolve_url: Some(resolve),
    };
    rewrite_decl(name, value, ctx).into_owned()
}

#[test]
fn unitless_lengths_become_px_for_listed_names_only() {
    assert_eq!(quirks("width", "10"), "10px");
    assert_eq!(quirks("margin", "0 10"), "0px 10px");
    assert_eq!(quirks("height", "-1.5e2"), "-1.5e2px");
    assert_eq!(quirks("font-size", "12"), "12px");
    assert_eq!(quirks("background-position", "10 20"), "10px 20px");
    assert_eq!(quirks("border-width", "2"), "2px");
    assert_eq!(quirks("border", "5 solid"), "5 solid");
    assert_eq!(quirks("line-height", "10"), "10");
    assert_eq!(quirks("margin-block", "10"), "10");
    assert_eq!(quirks("width", "10px"), "10px");
    assert_eq!(quirks("width", "10%"), "10%");
    assert_eq!(quirks("width", "calc(1 + 2)"), "calc(1 + 2)");
}

#[test]
fn clip_rewrites_only_rect_arguments() {
    assert_eq!(
        quirks("clip", "rect(0, 10, 20, 30)"),
        "rect(0px, 10px, 20px, 30px)"
    );
    assert_eq!(quirks("clip", "10"), "10");
    assert_eq!(
        quirks("clip", "rect(calc(1 + 2), 10, 20, 30)"),
        "rect(calc(1 + 2), 10px, 20px, 30px)"
    );
}

#[test]
fn hashless_colors_follow_chrome() {
    assert_eq!(quirks("color", "123"), "#000123");
    assert_eq!(quirks("color", "1234"), "#001234");
    assert_eq!(quirks("color", "1"), "#000001");
    assert_eq!(quirks("color", "12a"), "#00012a");
    assert_eq!(quirks("color", "0ff"), "#0000ff");
    assert_eq!(quirks("color", "abc"), "#aabbcc");
    assert_eq!(quirks("color", "000001"), "#000001");
    assert_eq!(quirks("border-color", "123 456"), "#000123 #000456");
    assert_eq!(quirks("background-color", "abc"), "#aabbcc");
    for rejected in ["12345678", "1e3", "1e3456", "12e456", "1.5", "fffff", "-12"] {
        assert_eq!(quirks("color", rejected), rejected, "{rejected}");
    }
    assert_eq!(quirks("background", "123"), "123");
}

#[test]
fn quirks_skip_substitution_values() {
    assert_eq!(quirks("width", "var(--w)"), "var(--w)");
    assert_eq!(quirks("color", "123 var(--c)"), "123 var(--c)");
    assert_eq!(quirks("color", "attr(data-c)"), "attr(data-c)");
}

#[test]
fn urls_resolve_in_tokens_and_image_set_strings() {
    assert_eq!(
        resolved("background-image", "url(a.png)"),
        "url(\"https://ex.com/a.png\")"
    );
    assert_eq!(
        resolved("background-image", "URL('a.png')"),
        "url(\"https://ex.com/a.png\")"
    );
    assert_eq!(resolved("background-image", "url()"), "url()");
    assert_eq!(resolved("background-image", "url(#x)"), "url(#x)");
    assert_eq!(
        resolved("background-image", "image-set(\"a.png\" 1x, url(b.png) 2x)"),
        "image-set(\"https://ex.com/a.png\" 1x, url(\"https://ex.com/b.png\") 2x)"
    );
    assert_eq!(
        resolved(
            "background-image",
            "image-set(\"a.png\" 1x type(\"image/png\"))"
        ),
        "image-set(\"https://ex.com/a.png\" 1x type(\"image/png\"))"
    );
    assert_eq!(
        resolved("--u", "url(a.png)"),
        "url(\"https://ex.com/a.png\")"
    );
    assert_eq!(resolved("content", "\"url(a.png)\""), "\"url(a.png)\"");
    assert_eq!(
        resolved("background-image", "url(a.png) /* url(b.png) */"),
        "url(\"https://ex.com/a.png\") /* url(b.png) */"
    );
}

#[test]
fn context_without_features_borrows() {
    let value = "url(a.png)";
    let borrowed = rewrite_decl("background-image", value, Context::default());
    assert!(matches!(borrowed, Cow::Borrowed(_)));
}
