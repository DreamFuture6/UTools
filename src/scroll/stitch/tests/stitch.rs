use super::*;

#[test]
fn matching_requires_a_clear_winner() {
    let pick = |costs: &[f32]| best_match(costs.iter().copied().enumerate());
    assert_eq!(pick(&[f32::INFINITY, MAX_ERROR]), Some(1));
    assert_eq!(pick(&[MAX_ERROR + 0.1]), None);
    assert_eq!(pick(&[1., 1.]), None);
    assert_eq!(pick(&[1., 2.3]), None);
    assert_eq!(pick(&[2.4, 1., 3.]), Some(1));
}

#[test]
fn scroll_size_limits() {
    for limit in [16_384, 32_768, 49_152] {
        assert_eq!(check_size(1024, limit, limit), Ok(limit));
        assert_eq!(check_size(2048, limit / 2, limit), Ok(limit / 2));
        assert_eq!(check_size(limit + 1, 1, limit), Err(LIMIT_REACHED));
        assert_eq!(check_size(1, limit + 1, limit), Err(LIMIT_REACHED));
        assert_eq!(check_size(limit, 1025, limit), Err(LIMIT_REACHED));
    }
}

#[test]
fn scroll_relocate_and_crop_on_both_axes() {
    let page = RgbaImage::from_fn(240, 240, |x, y| {
        xcap::image::Rgba([(x * y) as u8, (17 * x + 13 * y) as u8, y as u8, 255])
    });
    for horizontal in [false, true] {
        let frame = |start| section(&page, start, 96, horizontal);
        let narrow = |start| section(&frame(start), 0, 96, !horizontal);
        let mut capped = Stitcher::new(narrow(48), horizontal, 32, 120).unwrap();
        assert_eq!(capped.push(narrow(96)), Err(LIMIT_REACHED));
        assert_eq!(capped.image(), narrow(48));

        let mut s = Stitcher::new(frame(48), horizontal, 32, 240).unwrap();
        // 从末尾跳回首帧时没有相邻重叠，必须依靠全局定位。
        for start in [96, 144, 48, 0] {
            s.push(frame(start)).unwrap();
        }
        assert_eq!(s.image(), page);
        assert_eq!(s.take_preview().unwrap(), page);

        s.push(frame(24)).unwrap();
        assert!(s.take_preview().is_none());
        s.crop(true);
        assert_eq!(s.position(), 0);
        assert_eq!(s.image(), section(&page, 24, 216, horizontal));
        s.crop(false);
        assert_eq!(s.image(), frame(24));
        assert_eq!(s.take_preview().unwrap(), frame(24));
        s.crop(true);
        s.crop(false);
        assert!(s.take_preview().is_none());
    }
}
