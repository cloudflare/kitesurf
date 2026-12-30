use super::{MAX_STUDY_OPS, take_study_op};

#[test]
fn study_op_budget_fails_closed() {
    let mut ops = 1usize;
    assert_eq!(take_study_op(&mut ops), Some(()));
    assert_eq!(take_study_op(&mut ops), None);
    assert_eq!(take_study_op(&mut ops), None);
    const { assert!(MAX_STUDY_OPS > 1) };
}
