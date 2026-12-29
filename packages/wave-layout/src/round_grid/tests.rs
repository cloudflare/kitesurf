use super::DenseBits;

#[test]
fn id_bits_trim_to_the_ids_that_were_set() {
    let mut bits = DenseBits::default();
    bits.insert(3);
    bits.insert(1000);
    assert_eq!(bits.last_set(), 1001);
    bits.remove(1000);
    assert_eq!(bits.last_set(), 4);
    bits.trim_to(4);
    assert!(!bits.contains(1000));
    assert!(bits.contains(3));
}
