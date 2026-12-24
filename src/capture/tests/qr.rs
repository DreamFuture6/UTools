use super::*;

#[test]
fn colored_codes() {
    use xcap::image::Rgba;
    // 内容为 ZhuoQue 的 21×21 纠错等级 H 样本，每行一个位图。
    let rows = [
        0x1fd57f, 0x105641, 0x174e5d, 0x175a5d, 0x175f5d, 0x105541, 0x1fd57f, 0x000600, 0x02443b,
        0x0f30ef, 0x07f345, 0x00beca, 0x1d5c78, 0x001ea2, 0x1fca36, 0x104541, 0x174e21, 0x17569f,
        0x174379, 0x104d90, 0x1fcc56,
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
        assert_eq!(decode(&image).as_deref(), Some("ZhuoQue"));
    }
    assert_eq!(decode(&RgbaImage::new(50, 50)), None);
}
