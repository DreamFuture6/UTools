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
