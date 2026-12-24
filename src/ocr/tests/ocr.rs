use super::*;

#[test]
fn recognize_with_cached_engine() -> Result<()> {
    let engine = load(std::path::Path::new("assets/ocr"), 2)?;
    let image = xcap::image::open("assets/ocr-result.png")?.into_rgba8();
    let first = recognize(image.clone(), &engine)?;
    assert!(first.iter().any(|(text, ..)| text.contains("截图文字识别")));
    assert_eq!(recognize(image, &engine)?.len(), first.len());
    Ok(())
}

#[test]
fn line_bounds_use_all_corners_and_clip_to_selection() {
    let points = [[20., 10.], [110., 5.], [90., 40.], [10., 55.]];
    let line = text_line("文字".into(), points, 100., 50.).unwrap();
    assert_eq!(line, ("文字".into(), 0.1, 0.1, 0.9, 0.9));
    assert!(text_line(" ".into(), points, 100., 50.).is_none());
    assert!(text_line("文字".into(), points, 8., 50.).is_none());
}
