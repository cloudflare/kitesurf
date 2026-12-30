use super::align;

#[test]
fn aligns_only_rules_that_kept_their_order() {
    assert_eq!(
        align(&[7, 1, 2, 3], &[7, 7, 7, 7]),
        [Some(0), None, None, None]
    );
    assert_eq!(align(&[1, 2, 3], &[2, 3]), [Some(1), Some(2)]);
}
