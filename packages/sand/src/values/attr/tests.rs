use super::*;
use crate::cssom::property_reg::SyntaxType;

#[test]
fn parses_heads_and_rejects_bad_grammar() {
    let head = parse_head("data-x").unwrap();
    assert_eq!((head.name, head.ty), ("data-x", AttrType::String));
    assert_eq!(
        parse_head(" data-x raw-string ").unwrap().ty,
        AttrType::String
    );
    assert_eq!(parse_head("data-x px").unwrap().ty, AttrType::Unit("px"));
    assert_eq!(parse_head("data-x %").unwrap().ty, AttrType::Unit("%"));
    assert_eq!(parse_head("data-x deg").unwrap().ty, AttrType::Unit("deg"));
    assert_eq!(
        parse_head("data-x TYPE(<length>)").unwrap().ty,
        AttrType::Syntax(PropertySyntax::Simple(SyntaxType::Length))
    );
    assert!(parse_head("data-x type(<url>)").is_none());
    assert_eq!(
        parse_head("data-x type( <length> )").unwrap().ty,
        AttrType::Syntax(PropertySyntax::Simple(SyntaxType::Length))
    );
    assert_eq!(
        parse_head("data-x bogus").unwrap().ty,
        AttrType::Unit("bogus")
    );
    for bad in ["", "   ", "1x", "data-x type(<bogus>)", "data-x px em"] {
        assert!(parse_head(bad).is_none(), "{bad}");
    }
}

#[test]
fn attr_type_forbids_url_in_unions_and_multipliers() {
    assert!(parse_head("data-x type(<url> | <color>)").is_none());
    assert!(parse_head("data-x type(<url>+)").is_none());
    assert!(parse_head("data-x type(<url>)").is_none());
    assert_eq!(
        parse_head("data-x type(<color> | <length>)").unwrap().ty,
        AttrType::Syntax(parse_syntax_text("<color> | <length>").unwrap())
    );
}

#[test]
fn attr_head_ignores_comments() {
    assert_eq!(parse_head("/*c*/ data-x").unwrap().name, "data-x");
    assert_eq!(parse_head("data-x/*c*/").unwrap().ty, AttrType::String);
    assert_eq!(
        parse_head("data-x/*c*/ bogus").unwrap().ty,
        AttrType::Unit("bogus")
    );
    assert!(parse_head("data-x/*c*/ 5").is_none());
    assert!(parse_head("-1").is_none());
    assert_eq!(parse_head("café").unwrap().name, "café");
}

#[test]
fn validates_and_collects_calls() {
    assert!(validate_calls("10px solid red"));
    assert!(validate_calls("attr(data-x type(<length>), 10px)"));
    assert!(validate_calls("attr( data-a ) attr(data-b, 1px)"));
    assert!(!validate_calls("attr()"));
    assert!(validate_calls("attr(data-x bogus)"));
    assert!(!validate_calls("attr(data-x type(<url>))"));
    assert!(!validate_calls("attr(data-x"));
    assert!(validate_calls("\"attr(bogus)\""));
    let mut names = Vec::new();
    collect_names("attr(DATA-A) attr(data-b type(<length>))", &mut names);
    assert_eq!(names, ["DATA-A", "data-b"]);
    for hit in ["attr(x)", "ATTR(x)", "calc(1px + attr(x))", "a,attr(x)"] {
        assert!(contains_call(hit), "{hit}");
    }
    assert!(contains_call("a\\74 tr(x)"));
    assert!(validate_calls("a\\74 tr(x)"));
    collect_names("a\\74 tr(data-q)", &mut names);
    assert!(names.iter().any(|name| name == "data-q"));
    for miss in ["xattr(x)", "-attr(x)", "attr (x)", "(", "", "var(--x)"] {
        assert!(!contains_call(miss), "{miss}");
    }
}

#[test]
fn collect_names_keeps_each_name_once() {
    let mut names = Vec::new();
    collect_names(
        "attr(data-b) attr(data-a) attr(data-b, attr(data-c))",
        &mut names,
    );
    collect_names("attr(data-a)", &mut names);
    assert_eq!(names.first().map(String::as_str), Some("data-a"));
    assert_eq!(names.iter().filter(|name| *name == "data-b").count(), 1);
    assert_eq!(names.iter().filter(|name| *name == "data-a").count(), 1);
}

#[test]
fn converts_values_by_type() {
    let limits = StyleLimits::default();
    let out = |ty, value| {
        let limit = OutputLimit::new(0, limits.max_var_bytes);
        let mut text = String::new();
        match push_value(&ty, value, &limits, &limit, &mut text) {
            Ok(true) => Some(text),
            _ => None,
        }
    };
    assert_eq!(
        out(AttrType::String, "a\"b\\c\nd").unwrap(),
        "\"a\\\"b\\\\c\\a d\""
    );
    assert_eq!(out(AttrType::Unit("px"), "20").unwrap(), "20px");
    assert_eq!(out(AttrType::Unit("%"), "50").unwrap(), "50%");
    assert_eq!(out(AttrType::Unit("px"), "20px"), None);
    assert_eq!(
        out(
            AttrType::Syntax(PropertySyntax::Simple(SyntaxType::Length)),
            "20px"
        )
        .unwrap(),
        "20px"
    );
    assert_eq!(
        out(
            AttrType::Syntax(PropertySyntax::Simple(SyntaxType::Length)),
            "abc"
        ),
        None
    );
    assert_eq!(
        out(
            AttrType::Syntax(PropertySyntax::Simple(SyntaxType::Color)),
            "red"
        )
        .unwrap(),
        "red"
    );
    assert_eq!(out(AttrType::Unit("bogus"), "20"), None);
}

fn custom_prop_value(css: &str) -> Option<String> {
    use crate::cascade::resolve_document;
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
    let mut dom = TestDom::new();
    let root = dom.root();
    let node = dom.create_element("div");
    dom.set_attr(node, "data-x", "5");
    dom.set_attr(node, "title", "t");
    dom.append_child(root, node);
    let media = DefaultMediaEnv::default();
    let config = crate::SandConfig::default();
    let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
    let id = styles.style_for(node.as_usize());
    let atom = styles.pool.lookup_atom("--t")?;
    let custom = styles.pool.get(id).custom_props;
    styles.pool.get_custom_prop(custom, atom).map(str::to_owned)
}

#[test]
fn attr_failures_happen_at_computed_value_time() {
    let get = |decl: &str| custom_prop_value(&format!("div {{ {decl} }}"));
    assert_eq!(get("--t: old; --t: attr(data-x foo)"), None);
    assert_eq!(get("--t: attr(data-x foo, 5px)").as_deref(), Some("5px"));
    assert_eq!(get("--t: attr(nope foo, 5px)").as_deref(), Some("5px"));
    assert_eq!(
        get("--t: attr(nope foo, var(--zz, 1px))").as_deref(),
        Some("1px")
    );
    assert_eq!(
        get("--t: old; --t: attr(title type(<url>), 5px)").as_deref(),
        Some("old")
    );
}

#[test]
fn output_limit_rejects_before_writing() {
    let limits = StyleLimits::default();
    let long = "x".repeat(1000);
    let limit = OutputLimit::new(0, 64);
    let mut out = String::new();
    let got = push_value(&AttrType::String, &long, &limits, &limit, &mut out);
    assert_eq!(got, Err(VarError::LimitExceeded));
    assert!(out.is_empty());
    let limit = OutputLimit::new(0, 64);
    let mut out = String::new();
    let number = AttrType::Syntax(PropertySyntax::Simple(SyntaxType::Number));
    let got = push_value(&number, &long, &limits, &limit, &mut out);
    assert_eq!(got, Ok(false));
    assert!(out.is_empty());
    let limit = OutputLimit::new(0, 64);
    let mut out = String::new();
    let got = push_value(&AttrType::Unit("px"), "20", &limits, &limit, &mut out);
    assert_eq!(got, Ok(true));
    assert_eq!(out, "20px");
}

#[test]
fn typed_syntax_text_is_one_declaration_value() {
    let limits = StyleLimits::default();
    fn push(
        ty: &AttrType<'_>,
        value: &str,
        limits: &StyleLimits,
        limit: &OutputLimit,
    ) -> Option<String> {
        let mut text = String::new();
        match push_value(ty, value, limits, limit, &mut text) {
            Ok(true) => Some(text),
            _ => None,
        }
    }
    let limit = OutputLimit::new(0, limits.max_var_bytes);
    let star = AttrType::Syntax(PropertySyntax::Universal);
    assert_eq!(push(&star, "a; b", &limits, &limit), None);
    assert_eq!(push(&star, ")", &limits, &limit), None);
    assert_eq!(push(&star, "(a", &limits, &limit).as_deref(), Some("(a)"));
    let string = AttrType::Syntax(PropertySyntax::Simple(SyntaxType::String));
    assert_eq!(
        push(&string, "\"x\"; } .b { color: red }", &limits, &limit),
        None
    );
    assert_eq!(
        push(&string, "\"x\"", &limits, &limit).as_deref(),
        Some("\"x\"")
    );
}

#[test]
fn nested_attr_scan_steps_grow_linearly() {
    let steps = |k: usize| {
        let text = format!("{}a{}", "attr(a,".repeat(k), ")".repeat(k));
        SCAN_STEPS.with(|steps| steps.set(0));
        assert!(validate_calls(&text));
        SCAN_STEPS.with(|steps| steps.get())
    };
    let (small, large) = (steps(256), steps(512));
    assert!(large <= small * 2 + 1024, "steps=({small},{large})");
    assert!(!validate_calls("attr(a, attr(b)"));
    assert!(validate_calls("attr(a, attr(b))"));
    let mut order = Vec::new();
    append_names("attr(b, attr(a)) attr(c)", &mut order);
    assert_eq!(order, ["b", "a", "c"]);
}

#[test]
fn plain_calls_skip_the_full_scan() {
    for (text, plain) in [
        ("1px solid", true),
        ("var(--a)", true),
        ("calc(var(--a) * 2) var(--b-1, rgb(1 2 3 / 4))", true),
        ("var(--a, var(--b))", true),
        ("var(a)", false),
        ("var(--)", false),
        ("var(--a b)", false),
        ("calc(1px) var(--a", false),
        ("v\\61 r(a)", false),
        ("env(a)", false),
        ("rgb(0 0 0) attr(a b c)", false),
        ("rgb(0 0 0 /* ( */) var(--a)", false),
    ] {
        assert_eq!(has_only_plain_calls(text.as_bytes()), plain, "{text}");
    }
}
