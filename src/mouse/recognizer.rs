use std::sync::LazyLock;

pub type Point = (f32, f32);
type Sample = [Point; 64];

// 识别和界面图例共用一条有方向的折线，屏幕坐标向下为正。
pub const SIGNS: &[(&str, &[(i8, i8)])] = &[
    ("UP", &[(50, 90), (50, 10)]),
    ("DOWN", &[(50, 10), (50, 90)]),
    ("LEFT", &[(90, 50), (10, 50)]),
    ("RIGHT", &[(10, 50), (90, 50)]),
    ("\\ UP", &[(87, 87), (13, 13)]),
    ("\\ DOWN", &[(13, 13), (87, 87)]),
    ("/ UP", &[(13, 87), (87, 13)]),
    ("/ DOWN", &[(87, 13), (13, 87)]),
    ("UP-DOWN", &[(39, 88), (50, 10), (61, 88)]),
    ("DOWN-UP", &[(39, 12), (50, 90), (61, 12)]),
    ("LEFT-RIGHT", &[(88, 39), (10, 50), (88, 61)]),
    ("RIGHT-LEFT", &[(12, 39), (90, 50), (12, 61)]),
    ("UP-LEFT", &[(84, 86), (84, 16), (14, 16)]),
    ("UP-RIGHT", &[(16, 86), (16, 16), (86, 16)]),
    ("DOWN-LEFT", &[(84, 14), (84, 84), (14, 84)]),
    ("DOWN-RIGHT", &[(16, 14), (16, 84), (86, 84)]),
    ("LEFT-UP", &[(86, 84), (16, 84), (16, 14)]),
    ("LEFT-DOWN", &[(86, 16), (16, 16), (16, 86)]),
    ("RIGHT-UP", &[(14, 84), (84, 84), (84, 14)]),
    ("RIGHT-DOWN", &[(14, 16), (84, 16), (84, 86)]),
    (
        "C",
        &[
            (70, 10),
            (60, 11),
            (50, 15),
            (42, 22),
            (35, 30),
            (31, 40),
            (30, 50),
            (31, 60),
            (35, 70),
            (42, 78),
            (50, 85),
            (60, 89),
            (70, 90),
        ],
    ),
    ("M", &[(10, 88), (27, 12), (50, 82), (73, 12), (90, 88)]),
    ("N", &[(16, 88), (16, 12), (84, 88), (84, 12)]),
    (
        "O",
        &[
            (46, 10),
            (26, 17),
            (13, 35),
            (11, 54),
            (17, 73),
            (34, 86),
            (54, 90),
            (74, 83),
            (87, 65),
            (89, 46),
            (83, 27),
            (66, 13),
        ],
    ),
    (
        "P",
        &[
            (24, 90),
            (24, 12),
            (60, 12),
            (75, 18),
            (80, 32),
            (75, 46),
            (60, 52),
            (28, 52),
        ],
    ),
    (
        "S",
        &[
            (82, 20),
            (63, 10),
            (35, 12),
            (20, 23),
            (21, 37),
            (34, 45),
            (65, 54),
            (79, 64),
            (78, 78),
            (64, 88),
            (36, 90),
            (17, 80),
        ],
    ),
    ("W", &[(10, 12), (27, 88), (50, 18), (73, 88), (90, 12)]),
    ("Z", &[(15, 14), (85, 14), (15, 86), (85, 86)]),
];

pub fn points(path: &[(i8, i8)]) -> Vec<Point> {
    path.iter().map(|&(x, y)| (x as f32, y as f32)).collect()
}

pub fn distance(a: Point, b: Point) -> f32 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

// 末端向前取一小段求切向，避免最后一个像素抖动改变箭头的朝向。
pub fn arrow(path: &[Point], size: f32) -> [Point; 3] {
    let &(x, y) = path.last().unwrap();
    let &(a, b) = path
        .iter()
        .rev()
        .find(|&&p| distance(p, (x, y)) >= size * 0.7)
        .unwrap_or_else(|| &path[path.len().saturating_sub(2)]);
    let k = size / distance((a, b), (x, y)).max(0.01);
    let (u, v) = ((a - x) * k, (b - y) * k);
    // 让线条的圆头落在三角形内部，避免尖端露出一截圆弧。
    [
        (x + u * 0.5 - v * 0.55, y + v * 0.5 + u * 0.55),
        (x - u * 0.5, y - v * 0.5),
        (x + u * 0.5 + v * 0.55, y + v * 0.5 - u * 0.55),
    ]
}

// $1 等弧长重采样。统一按最长边缩放，保留直线、斜线和折返的宽高比例。
fn normalize(path: &[Point]) -> Option<Sample> {
    let length: f32 = path.windows(2).map(|w| distance(w[0], w[1])).sum();
    if length < 0.01 {
        return None;
    }
    let mut samples = [path[0]; 64];
    let (mut i, mut start) = (1, 0.);
    for (k, p) in samples.iter_mut().enumerate().skip(1) {
        let d = length * k as f32 / 63.;
        loop {
            let (a, b) = (path[i - 1], path[i]);
            let segment = distance(a, b);
            if start + segment >= d || i + 1 == path.len() {
                let t = ((d - start) / segment.max(0.0001)).min(1.);
                *p = (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
                break;
            }
            start += segment;
            i += 1;
        }
    }
    let (mut xmin, mut ymin) = samples[0];
    let (mut xmax, mut ymax) = samples[0];
    let (mut x, mut y) = (0., 0.);
    for &(a, b) in &samples {
        xmin = xmin.min(a);
        xmax = xmax.max(a);
        ymin = ymin.min(b);
        ymax = ymax.max(b);
        x += a;
        y += b;
    }
    let size = (xmax - xmin).max(ymax - ymin);
    if size < 0.01 || length > 8. * size {
        return None;
    }
    for p in &mut samples {
        *p = ((p.0 - x / 64.) / size, (p.1 - y / 64.) / size);
    }
    Some(samples)
}

static TEMPLATES: LazyLock<Vec<(&str, Sample)>> = LazyLock::new(|| {
    let mut templates = Vec::new();
    for &(name, raw) in SIGNS {
        let mut path = points(raw);
        templates.push((name, normalize(&path).unwrap()));
        if name == "O" {
            // 圆圈没有固定起笔位置，允许顺逆时针。
            for _ in 0..2 {
                for _ in 0..path.len() {
                    let mut closed = path.clone();
                    closed.push(path[0]);
                    templates.push((name, normalize(&closed).unwrap()));
                    path.rotate_left(1);
                }
                path.reverse();
            }
        }
    }
    templates
});

// 点积求解最佳小角度旋转，限制到 ±10°，不消掉手势本身的方向。
// 同时比较点位置和局部切向，避免把曲线、回折误识别成相近直线。
fn error(a: &Sample, b: &Sample) -> f32 {
    let (mut dot, mut cross) = (0., 0.);
    for (&(x, y), &(u, v)) in a.iter().zip(b) {
        dot += x * u + y * v;
        cross += x * v - y * u;
    }
    let angle = cross.atan2(dot).clamp(-0.175, 0.175);
    let (s, c) = angle.sin_cos();
    let (mut pos, mut dir) = (0., 0.);
    let mut last = (0., 0.);
    for (i, (&(x, y), &(u, v))) in a.iter().zip(b).enumerate() {
        let p = (x * c - y * s - u, x * s + y * c - v);
        pos += p.0 * p.0 + p.1 * p.1;
        if i > 0 {
            dir += (p.0 - last.0).powi(2) + (p.1 - last.1).powi(2);
        }
        last = p;
    }
    (pos / 64.).sqrt() + 1.8 * (dir / 63.).sqrt() + angle.abs() * 0.12
}

pub fn recognize(path: &[Point], sensitivity: u8) -> Option<&'static str> {
    let sample = normalize(path)?;
    let (name, score) = TEMPLATES
        .iter()
        .map(|(name, t)| (*name, error(&sample, t)))
        .min_by(|a, b| a.1.total_cmp(&b.1))?;
    (score <= 0.085 + sensitivity as f32 * 0.0021).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_shapes_preserve_direction_and_scale() {
        assert_eq!(SIGNS.len(), 28);
        for &(name, raw) in SIGNS {
            let mut path = vec![];
            for w in points(raw).windows(2) {
                for i in 0..=7 {
                    let t = i as f32 / 7.;
                    let x = w[0].0 + (w[1].0 - w[0].0) * t;
                    let y = w[0].1 + (w[1].1 - w[0].1) * t;
                    path.push((
                        -410. + 1.4 * x - y * 0.09,
                        22. + 1.4 * y + x * 0.09 + (i as f32).sin(),
                    ));
                }
            }
            assert_eq!(recognize(&path, 50), Some(name), "{name}");
        }
        assert_eq!(
            recognize(&[(0., 0.), (0., -80.), (0., 0.)], 50),
            Some("UP-DOWN")
        );
        assert_eq!(recognize(&[(0., 0.); 3], 50), None);
        let mut circle = points(SIGNS.iter().find(|s| s.0 == "O").unwrap().1);
        circle.rotate_left(4);
        circle.reverse();
        assert_eq!(recognize(&circle, 50), Some("O"));
    }
}
