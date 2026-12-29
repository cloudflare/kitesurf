use super::*;
#[test]
fn convert_spec_rows_match_space_ids() {
    for (index, spec) in CONVERT_SPECS.iter().enumerate() {
        assert_eq!(spec.space as usize, index, "row {index}");
    }
}
