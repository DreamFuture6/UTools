use super::Result;
use flate2::{Compression, write::ZlibEncoder};
use image::{ImageFormat, RgbaImage, codecs::jpeg::JpegEncoder};
use std::{
    io::{BufWriter, Seek, Write},
    path::Path,
};

// 截图、长截图和贴图共用保存入口。
pub(crate) fn save_image_dialog(image: &RgbaImage) -> Result<()> {
    let Some(mut path) = rfd::FileDialog::new()
        .set_title("保存截图")
        .add_filter("PNG 图片", &["png"])
        .add_filter("WebP 图片", &["webp"])
        .add_filter("JPEG 图片", &["jpg", "jpeg"])
        .add_filter("BMP 图片", &["bmp"])
        .add_filter("PDF 文档", &["pdf"])
        .set_file_name(format!("screenshot_{}", super::local_timestamp()))
        .save_file()
    else {
        return Ok(());
    };
    // 部分平台不会自动添加扩展名。
    if path.extension().is_none() {
        path.set_extension("png");
    }
    save(image, &path)
}

fn save(image: &RgbaImage, path: &Path) -> Result<()> {
    let ext = path.extension().unwrap_or_default().to_ascii_lowercase();
    let temp = tempfile::NamedTempFile::new_in(path.parent().ok_or("无效的保存路径")?)?;
    let mut out = BufWriter::new(temp);
    match ext.to_str() {
        Some("png") => image.write_to(&mut out, ImageFormat::Png)?,
        Some("webp") => image.write_to(&mut out, ImageFormat::WebP)?,
        Some("bmp") => image.write_to(&mut out, ImageFormat::Bmp)?,
        Some("jpg" | "jpeg") => JpegEncoder::new_with_quality(&mut out, 92).encode_image(image)?,
        Some("pdf") => write_pdf(image, &mut out)?,
        _ => return Err("请选择 PNG、WebP、JPG、BMP 或 PDF 格式".into()),
    }
    out.into_inner()?.persist(path)?;
    Ok(())
}

// 单页 PDF 以截图宽高比建页。长截图只缩放纸面尺寸，不缩减原图像素。
fn write_pdf(image: &RgbaImage, out: &mut (impl Write + Seek)) -> Result<()> {
    let (w, h) = image.dimensions();
    let scale = 0.75_f64.min(14400. / f64::from(w.max(h)));
    let (pw, ph) = (f64::from(w) * scale, f64::from(h) * scale);
    let content = format!("q\n{pw:.4} 0 0 {ph:.4} 0 0 cm\n/Im Do\nQ\n");
    out.write_all(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n")?;
    let mut offsets = Vec::with_capacity(6);
    for body in [
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Count 1 /Kids [3 0 R] >>".into(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {pw:.4} {ph:.4}] /Resources << /XObject << /Im 5 0 R >> >> /Contents 4 0 R >>"
        ),
        format!(
            "<< /Length {} >>\nstream\n{content}endstream",
            content.len()
        ),
    ] {
        offsets.push(out.stream_position()?);
        writeln!(out, "{} 0 obj\n{body}\nendobj", offsets.len())?;
    }

    // 按行压缩 RGB，以间接对象记录流长度，无需缓存整张图片。
    offsets.push(out.stream_position()?);
    writeln!(
        out,
        "5 0 obj\n<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length 6 0 R >>\nstream"
    )?;
    let start = out.stream_position()?;
    let mut encoder = ZlibEncoder::new(&mut *out, Compression::fast());
    let mut rgb = Vec::with_capacity(w as usize * 3);
    for row in image.rows() {
        rgb.clear();
        for p in row {
            rgb.extend_from_slice(&p.0[..3]);
        }
        encoder.write_all(&rgb)?;
    }
    encoder.finish()?;
    let length = out.stream_position()? - start;
    writeln!(out, "\nendstream\nendobj")?;
    offsets.push(out.stream_position()?);
    writeln!(out, "6 0 obj\n{length}\nendobj")?;
    let xref = out.stream_position()?;
    writeln!(out, "xref\n0 7\n0000000000 65535 f ")?;
    for offset in offsets {
        writeln!(out, "{offset:010} 00000 n ")?;
    }
    writeln!(
        out,
        "trailer\n<< /Size 7 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF"
    )?;
    Ok(())
}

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
