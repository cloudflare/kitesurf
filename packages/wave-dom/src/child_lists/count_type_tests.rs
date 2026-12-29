use super::{Document, FxHashMap};

#[test]
fn count_type_counts_each_type_apart() {
    let doc = Document::from_html(
        "<!doctype html><body><p id=p1></p><div id=d1></div><p id=p2></p></body></html>",
    );
    let ids = ["p1", "d1", "p2"].map(|id| doc.get_element_by_id(id).expect(id));
    let mut types = FxHashMap::default();
    let counts: Vec<_> = ids
        .iter()
        .map(|&id| doc.count_type(&mut types, id))
        .collect();
    assert_eq!(counts, [1, 1, 2]);
}
