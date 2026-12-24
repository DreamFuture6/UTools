use super::*;

#[test]
#[ignore = "从 GitHub 下载完整 OCR 模型"]
fn download_and_recognize() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    fs::write(dir.join("dict.txt"), "partial")?;
    download(dir, |p| {
        if p % 20 == 0 {
            println!("{p}%")
        }
    })?;
    assert!(installed(dir));
    for (name, _) in FILES {
        assert!(
            fs::read(dir.join(name))? == fs::read(Path::new("assets/ocr").join(name))?,
            "{name}"
        );
    }
    let image = xcap::image::open("assets/ocr-result.png")?.into_rgba8();
    let lines = crate::ocr::recognize(image, &crate::ocr::load(dir, 2)?)?;
    assert!(lines.iter().any(|(text, ..)| text.contains("截图文字识别")));
    remove(dir)?;
    assert!(!installed(dir));
    Ok(())
}
