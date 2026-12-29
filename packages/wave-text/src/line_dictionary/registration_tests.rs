use super::*;

#[test]
fn duplicate_registration_keeps_epoch() {
    let slot = OnceLock::new();
    let epoch = AtomicU32::new(0);
    assert!(register_slot(
        &slot,
        SCRIPT_ALPHABETS[3].1,
        vec![1, 2, 3],
        &epoch
    ));
    assert_eq!(epoch.load(Ordering::Relaxed), 1);
    assert!(!register_slot(
        &slot,
        SCRIPT_ALPHABETS[3].1,
        vec![4, 5, 6],
        &epoch
    ));
    assert_eq!(epoch.load(Ordering::Relaxed), 1);
}
