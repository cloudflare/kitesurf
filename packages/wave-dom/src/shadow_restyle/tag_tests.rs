use crate::{Document, NamespaceId};
use markup5ever::LocalName;

#[test]
fn slot_tag_list_matches_only_html_slots() {
    let mut doc = Document::new();
    for (ns, tag, want) in [
        (NamespaceId::Html, "slot", true),
        (NamespaceId::Html, "div", false),
        (NamespaceId::Svg, "slot", false),
    ] {
        let node = doc.create_element(LocalName::from(tag), ns, None);
        assert_eq!(doc.is_slot(node), want, "{tag} {ns:?}");
    }
}
