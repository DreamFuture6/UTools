use super::*;

#[test]
fn export_formats() -> Result<()> {
    use std::io::Read;
    let dir = tempfile::tempdir()?;
    let image = RgbaImage::from_fn(31, 17, |x, y| {
        image::Rgba([x as u8 * 8, y as u8 * 15, 90, 255])
    });
    for ext in ["png", "WebP", "bmp", "JPG", "jpeg"] {
        let path = dir.path().join(format!("shot.{ext}"));
        save(&image, &path)?;
        let decoded = image::open(path)?.to_rgba8();
        assert_eq!(decoded.dimensions(), image.dimensions());
        if ext != "JPG" && ext != "jpeg" {
            assert_eq!(decoded, image);
        }
    }
    let path = dir.path().join("shot.pdf");
    save(&image, &path)?;
    let pdf = std::fs::read(&path)?;
    let text = String::from_utf8_lossy(&pdf);
    let offset: usize = text.lines().rev().nth(1).unwrap().parse()?;
    assert!(pdf[offset..].starts_with(b"xref\n"));
    let marker = b"6 0 R >>\nstream\n";
    let start = pdf.windows(marker.len()).position(|s| s == marker).unwrap() + marker.len();
    let mut rgb = Vec::new();
    flate2::read::ZlibDecoder::new(&pdf[start..]).read_to_end(&mut rgb)?;
    assert!(rgb.iter().eq(image.pixels().flat_map(|p| &p.0[..3])));
    Ok(())
}
