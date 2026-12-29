use super::*;

fn body_hints(attrs: &str) -> String {
    let doc = Document::from_html(&format!("<!doctype html><body id=b {attrs}>"));
    let body = doc.get_element_by_id("b").expect("body");
    hint_css(&doc, body, doc.element(body).expect("element")).unwrap_or_default()
}

#[test]
fn body_margin_attributes_map_like_chrome() {
    let attrs = r#"leftmargin="40" topmargin="10" rightmargin="20" bottommargin="30""#;
    let chrome = "margin-left:40px;margin-right:40px;margin-top:10px;margin-bottom:10px;";
    assert_eq!(body_hints(attrs), chrome);
    let attrs = r#"marginwidth="12" leftmargin="40" marginheight="6" topmargin="10""#;
    let wide = "margin-left:12px;margin-right:12px;margin-top:6px;margin-bottom:6px;";
    assert_eq!(body_hints(attrs), wide);
    assert_eq!(
        body_hints(r#"leftmargin="40""#),
        "margin-left:40px;margin-right:40px;"
    );
}
