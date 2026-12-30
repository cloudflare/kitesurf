use super::*;

#[test]
fn union_combines_masks() {
    let mut left = AncestorFilter::new();
    let mut right = AncestorFilter::new();
    let mut both = AncestorFilter::new();
    left.push_str("alpha");
    right.push_str("beta");
    both.push_str("alpha");
    both.push_str("beta");
    assert_eq!(left.union(right), both);
    assert_eq!(left.union(right), right.union(left));
}
