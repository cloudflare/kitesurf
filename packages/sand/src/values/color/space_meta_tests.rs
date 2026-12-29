use super::*;
#[test]
fn space_meta_rows_match_space_ids() {
    for (index, meta) in SPACE_META.iter().enumerate() {
        assert_eq!(meta.space as usize, index, "row {index} for {}", meta.name);
        assert_eq!(ColorSpace::parse(meta.name), Some(meta.space));
        assert_eq!(meta.space.name(), meta.name);
    }
    assert_eq!(ColorSpace::parse("xyz"), Some(ColorSpace::XyzD65));
}
