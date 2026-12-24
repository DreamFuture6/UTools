use super::*;

#[test]
fn precision_preserves_small_movements() {
    let mut remainder = 0;
    assert_eq!((0..15).map(|_| fifth(1, &mut remainder)).sum::<i32>(), 3);
    assert_eq!(fifth(-9, &mut remainder), -1);
    assert_eq!(fifth(-1, &mut remainder), -1);
}
