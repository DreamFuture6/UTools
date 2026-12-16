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

#[test]
fn colored_codes() {
    use xcap::image::Rgba;
    // 内容为 UTools 的 21×21 纠错等级 H 样本，每行一个位图。
    let rows = [
        0x1fd67f, 0x105741, 0x175f5d, 0x17415d, 0x174c5d, 0x105541, 0x1fd57f, 0x001d00, 0x0758e7,
        0x070d2e, 0x045196, 0x02be3e, 0x1ec9d2, 0x001d2a, 0x1fc9ea, 0x104d1d, 0x1751a2, 0x175b18,
        0x175bc8, 0x1048ac, 0x1fcc12,
    ];
    let sample = |fg, bg| {
        RgbaImage::from_fn(145, 145, |x, y| {
            let (x, y) = (x / 5, y / 5);
            let dark = (4..25).contains(&x)
                && (4..25).contains(&y)
                && rows[y as usize - 4] & (1 << (24 - x)) != 0;
            Rgba(if dark { fg } else { bg })
        })
    };
    let mut styled = sample([0, 0, 0, 255], [255; 4]);
    for (x, y, pixel) in styled.enumerate_pixels_mut() {
        if (65..80).contains(&x) && (65..80).contains(&y) {
            *pixel = Rgba([255, 180, 20, 255]);
        } else if pixel[0] == 0 {
            *pixel = Rgba([(2 * x) as u8, (2 * y) as u8, 70, 255]);
        }
    }
    for image in [
        sample([0, 0, 0, 255], [255; 4]),
        sample([255, 0, 0, 255], [0, 131, 0, 255]),
        sample([255, 210, 30, 255], [20, 25, 60, 255]),
        crate::utils::crop_image(&styled, [20, 20, 125, 125]),
        styled,
    ] {
        assert_eq!(decode(&image).as_deref(), Some("UTools"));
    }
    assert_eq!(decode(&RgbaImage::new(50, 50)), None);
}
