use super::*;

#[test]
fn snap_rejects_only_occlusion_above_the_target() {
    let rect = |left, right| RECT {
        left,
        top: 0,
        right,
        bottom: 80,
    };
    let windows = [(1, rect(0, 40)), (2, rect(10, 100)), (3, rect(0, 120))];
    assert!(covered(&windows, 2, windows[1].1));
    assert!(covered(&windows, 2, rect(20, 30)));
    assert!(covered(&windows, 2, rect(39, 60)));
    assert!(!covered(&windows, 2, rect(40, 60)));
    assert!(!covered(&windows, 1, windows[0].1));
}

#[test]
fn snap_is_clipped_to_the_active_monitor() {
    let screen = RECT {
        left: -1920,
        top: -120,
        right: 0,
        bottom: 960,
    };
    let window = RECT {
        left: -300,
        top: -200,
        right: 600,
        bottom: 300,
    };
    let r = clip(window, screen);
    assert_eq!([r.left, r.top, r.right, r.bottom], [-300, -120, 0, 300]);
    assert!(contains(r, POINT { x: -300, y: -120 }));
    assert!(!contains(r, POINT { x: 0, y: 0 }));
}
