use super::*;

#[test]
fn sc_rgb_preserves_sdr_gray_and_highlights() {
    let standard = srgb_table(1.);
    let boosted = srgb_table(3.5);
    // 线性 0.25、0.5、1.0 在 80 和 280 尼特的桌面上应得到相同的 sRGB。
    for (normal, bright, expected) in [
        (0x3400, 0x3b00, 137),
        (0x3800, 0x3f00, 188),
        (0x3c00, 0x4300, 255),
    ] {
        assert_eq!(standard[normal], expected);
        assert_eq!(boosted[bright], expected);
    }
    assert_eq!(boosted[0xbc00], 0);
    assert_eq!(boosted[0x4400], 255);
}
