use super::*;

#[test]
fn each_sibling_template_serializes_its_own_content() {
    const TEMPLATES: usize = 5_000;
    let html = format!(
        "<!doctype html><div id=host>{}</div>",
        "<template><b>x</b></template>".repeat(TEMPLATES)
    );
    let doc = Document::from_html(&html);
    let host = doc
        .query_selector(doc.root(), "#host")
        .ok()
        .flatten()
        .expect("host");
    let out = serialize_inner_html(&doc, host);
    assert_eq!(out, "<template><b>x</b></template>".repeat(TEMPLATES));
}
