use super::*;

#[test]
fn scaled_toolbar_stays_outside_capture() -> Result<()> {
    let area = [100., 60., 700., 580.];
    let normal = place(1000., 600., area, 240., 48.)?;
    assert!(!normal.side && normal.bar[1] + 40. < area[1]);
    let large = place(1000., 600., area, 240., 68.)?;
    assert!(large.side && large.bar[0] > area[2]);
    assert!(large.bar[1] + 60. < area[3] + BORDER - large.preview[2]);
    for height in [100., 600.] {
        let error = place(1000., height, [0., 0., 700., 70.], 240., 48.)
            .err()
            .unwrap();
        assert_eq!(error.to_string(), "屏幕高度不足以显示长截图预览");
    }
    let fractional = [162.85715, 0., 305.71432, 1765.7144];
    let error = place(818.5715, 1765.7144, fractional, 493.85718, 88.)
        .err()
        .unwrap();
    assert_eq!(error.to_string(), "选区侧面没有足够的工具栏空间");
    Ok(())
}
