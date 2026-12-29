use super::SUPPORTED_SHORTHANDS;
use crate::properties::longhands_for;

#[test]
fn supported_shorthands_are_largest_first() {
    let sizes: Vec<usize> = SUPPORTED_SHORTHANDS
        .iter()
        .map(|shorthand| longhands_for(*shorthand).len())
        .collect();
    assert!(sizes.windows(2).all(|pair| pair[0] >= pair[1]));
}
