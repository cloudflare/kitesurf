use super::InlineStyle;
use sand::limits::StyleLimits;
use style::context::QuirksMode;
use style::properties::declaration_block::{parse_style_attribute, Importance};
use style::properties::PropertyId;
use style::stylesheets::{CssRuleType, UrlExtraData};
use url::Url;
#[derive(Clone, Copy, Debug)]
enum Edit {
    Set(&'static str, &'static str, bool),
    Remove(&'static str),
    Text(&'static str),
}
fn parse(css: &str, url: &UrlExtraData) -> style::properties::PropertyDeclarationBlock {
    parse_style_attribute(css, url, None, QuirksMode::NoQuirks, CssRuleType::Style)
}
fn stylo_css(css: &str, edit: Edit, url: &UrlExtraData) -> String {
    let mut block = parse(css, url);
    match edit {
        Edit::Text(css) => block = parse(css, url),
        Edit::Set(name, value, important) => {
            let parsed = parse(&format!("{name}: {value}"), url);
            let importance = if important {
                Importance::Important
            } else {
                Importance::Normal
            };
            for declaration in parsed.declarations() {
                block.push(declaration.clone(), importance);
            }
        }
        Edit::Remove(name) => match PropertyId::parse_enabled_for_all_content(name) {
            Ok(id) => {
                if let Some(first) = block.first_declaration_to_remove(&id) {
                    block.remove_property(&id, first);
                }
            }
            Err(()) => {}
        },
    }
    let mut text = String::new();
    let _ = block.to_css(&mut text);
    text
}
#[test]
fn edits_match_the_stylo_path() {
    crate::init_style_prefs();
    let limits = StyleLimits::default();
    let url = UrlExtraData::from(Url::parse("about:blank").expect("url"));
    use Edit::*;
    let cases: &[(&str, Edit)] = &[
        ("width:10px", Set("height", "20px", false)),
        ("height:20px;width:10px", Set("width", "30px", false)),
        ("width:10px;height:20px", Remove("width")),
        ("height:20px;width:10px", Set("width", "10px", false)),
        ("width:10px", Set("width", "nope", false)),
        ("display:block", Set("display", "none", false)),
        ("display:block;position:relative", Remove("display")),
        ("opacity:0.5", Set("opacity", "1", false)),
        ("opacity:0.5", Set("opacity", "0.5", true)),
        ("opacity:0.5 !important", Remove("opacity")),
        ("--x:1", Set("--x", "2", false)),
        ("width:10px", Set("--x", "2", false)),
        ("--x:1", Remove("--x")),
        ("--x:1", Set("--X", "2", false)),
        ("margin:1px 2px", Set("margin-left", "3px", false)),
        ("margin:1px 2px", Remove("margin-left")),
        ("margin:1px 2px", Set("margin", "3px 4px", false)),
        ("padding:1px 2px", Set("padding", "1px 2px", false)),
        ("padding:1px 2px", Remove("padding-right")),
        ("padding:1px", Set("padding-left", "2px", false)),
        ("inset:1px 2px", Set("left", "3px", false)),
        ("gap:1px 2px", Set("column-gap", "3px", false)),
        ("border-radius:5px", Set("border-radius", "6px", false)),
        ("gap:1px", Remove("row-gap")),
        ("overflow:hidden auto", Set("overflow-y", "scroll", false)),
        ("flex:1", Set("flex-basis", "10px", false)),
        ("flex:1 1 10px", Remove("flex-basis")),
        ("margin-inline-start:1px", Remove("margin-inline-start")),
        ("margin-inline:1px", Remove("margin-inline-end")),
        ("width:10px", Text("height:20px;display:block")),
        ("width:1px;height:2px", Text("width:1px;height:2px")),
        ("width:10px", Text("bogus:1;width:20px")),
        ("width:10px", Text("")),
        ("width:10px", Remove("height")),
        ("width:10px", Set("not-a-property", "1px", false)),
        ("width:10px", Set("width", "10px", true)),
        ("width:10px !important", Set("width", "10px", true)),
        ("position:absolute;top:1px", Remove("position")),
    ];
    for &(css, edit) in cases {
        let mut style = InlineStyle::from_text(css);
        match edit {
            Set(name, value, important) => {
                let _ = style.set(name, value, important, &limits);
            }
            Remove(name) => {
                let _ = style.remove(name, &limits);
            }
            Text(css) => {
                let _ = style.set_css_text(css, &limits);
            }
        }
        assert_eq!(
            style.css_text(&limits),
            stylo_css(css, edit, &url),
            "{css} {edit:?}"
        );
    }
}
#[test]
fn no_change_keeps_text() {
    let limits = StyleLimits::default();
    let mut style = InlineStyle::from_text("width:10px");
    assert!(!style.set("width", "nope", false, &limits));
    assert!(!style.set("width", "10px", false, &limits));
    assert!(matches!(style, InlineStyle::Text(_)));
    assert!(style.set("width", "20px", false, &limits));
    assert_eq!(style.text(), "width: 20px;");
}
