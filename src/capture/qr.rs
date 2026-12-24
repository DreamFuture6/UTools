use crate::{Result, utils::notify};
use xcap::image::RgbaImage;

pub(super) fn copy(image: RgbaImage) -> Result<()> {
    std::thread::Builder::new().spawn(move || {
        let text = decode(&image);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(text) = text else {
                return notify("未识别到二维码", "请框选完整的二维码后重试");
            };
            match arboard::Clipboard::new().and_then(|mut c| c.set_text(text.as_str())) {
                Ok(()) => notify("二维码内容已复制", &text),
                Err(e) => notify("复制二维码内容失败", &e.to_string()),
            }
        });
    })?;
    Ok(())
}

fn decode(image: &RgbaImage) -> Option<String> {
    let (w, h) = image.dimensions();
    if w.min(h) < 21 {
        return None;
    }
    // 吸附图片时选区可能紧贴定位图案，补一圈白边供解码器检测明暗跳变。
    let (w, h) = (w as usize + 4, h as usize + 4);
    let mut decoder = quircs::Quirc::default();
    let mut gray = vec![255; w * h];
    // 常规灰度失败后再增强浅底彩码、深底反色码及亮度接近的彩色前景和背景。
    let [r0, g0, b0, _] = image.get_pixel(0, 0).0;
    for mode in 0..4 {
        for (row, pixels) in gray.chunks_exact_mut(w).skip(2).zip(image.rows()) {
            for (v, p) in row[2..].iter_mut().zip(pixels) {
                let [r, g, b, _] = p.0;
                *v = match mode {
                    0 => ((77 * r as u16 + 150 * g as u16 + 29 * b as u16) >> 8) as u8,
                    1 => r.min(g).min(b),
                    2 => 255 - r.max(g).max(b),
                    _ => 255 - r.abs_diff(r0).max(g.abs_diff(g0)).max(b.abs_diff(b0)),
                };
            }
        }
        for code in decoder.identify(w, h, &gray).flatten() {
            if let Ok(data) = code.decode()
                && let Ok(text) = String::from_utf8(data.payload)
                && !text.is_empty()
            {
                return Some(text);
            }
        }
    }
    None
}

#[cfg(test)]
#[path = "tests/qr.rs"]
mod tests;
