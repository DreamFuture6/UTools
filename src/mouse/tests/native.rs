use super::*;

fn stroke() -> Stroke {
    Stroke {
        config: Arc::default(),
        target: Target::default(),
        group: None,
        screen: RECT::default(),
        points: vec![(100., 100.)],
        cursor: (100., 100.),
        length: 0.,
        last: Instant::now(),
        dirty: false,
        released: None,
    }
}

#[test]
fn shake_needs_quick_reversals() {
    let mut shake = Shake {
        anchor: POINT::default(),
        direction: 0,
        turns: 0,
        start: Instant::now(),
    };
    for x in [3, -2, 32, 64, 96, 64, 96] {
        assert!(!shake.moved(POINT { x, y: 0 }));
    }
    shake.start -= Duration::from_secs(1);
    for x in [64, 96, 64] {
        assert!(!shake.moved(POINT { x, y: 0 }));
    }
    assert!(shake.moved(POINT { x: 96, y: 0 }));
}

#[test]
fn edge_directions_and_corner_reentry() {
    let screen = RECT {
        left: -1920,
        top: -240,
        right: 0,
        bottom: 840,
    };
    let mut zones = Zones::default();
    for (edge, (x, y)) in [(-1920, 0), (-1, 0), (-50, -240), (-50, 839)]
        .into_iter()
        .enumerate()
    {
        let p = POINT { x, y };
        assert_eq!(zones.hit(screen, p, WM_MOUSEWHEEL, 120), Some((edge, 0)));
        assert_eq!(zones.hit(screen, p, WM_MOUSEWHEEL, -120), Some((edge, 1)));
        assert_eq!(zones.hit(screen, p, WM_MBUTTONDOWN, 0), Some((edge, 2)));
        assert_eq!(zones.hit(screen, p, WM_MOUSEMOVE, 0), None);
    }
    let inside = POINT { x: -6, y: -235 };
    assert_eq!(zones.hit(screen, inside, WM_MOUSEWHEEL, 120), None);
    for (i, (x, y)) in [(-1920, -240), (-1, -240), (-1920, 839), (-1, 839)]
        .into_iter()
        .enumerate()
    {
        let p = POINT { x, y };
        let near = POINT {
            x: x + if i % 2 == 0 { 2 } else { -2 },
            y: y + if i < 2 { 2 } else { -2 },
        };
        assert_eq!(zones.hit(screen, near, WM_MOUSEWHEEL, 120), None);
        let mut moved = |p| zones.hit(screen, p, WM_MOUSEMOVE, 0);
        assert_eq!(moved(near), Some((i + 4, 0)));
        assert_eq!(moved(p), None);
        assert_eq!(moved(near), None);
        assert_eq!(moved(inside), None);
        assert_eq!(moved(p), Some((i + 4, 0)));
    }
    assert_eq!(zones.ticks(0, 60), 0);
    assert_eq!(zones.ticks(1, 60), 0);
    assert_eq!(zones.ticks(1, 60), 1);
    assert_eq!(zones.ticks(1, -240), 2);
}

#[test]
fn window_commands_skip_shell_surfaces() {
    for class in [
        "Progman",
        "WorkerW",
        "Shell_TrayWnd",
        "Shell_SecondaryTrayWnd",
        "NotifyIconOverflowWindow",
        "TopLevelWindowForOverflowXamlIsland",
    ] {
        assert!(!is_app_window("Explorer.EXE", class), "{class}");
    }
    let core = "Windows.UI.Core.CoreWindow";
    assert!(!is_app_window("StartMenuExperienceHost.exe", core));
    assert!(!is_app_window("SearchHost.exe", core));
    assert!(!is_app_window("app.exe", "#32768"));
    assert!(is_app_window("explorer.exe", "CabinetWClass"));
    assert!(is_app_window("app.exe", core));
}

#[test]
fn only_click_through_overlays_allow_switching_over_fullscreen() {
    let screen = RECT {
        left: 0,
        top: 0,
        right: 100,
        bottom: 80,
    };
    for (style, blocked) in [
        (WS_EX_TOOLWINDOW, true),
        (WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT, false),
    ] {
        let window = unsafe {
            CreateWindowExW(
                style,
                w!("STATIC"),
                null(),
                WS_POPUP,
                0,
                0,
                100,
                80,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            )
        };
        assert!(!window.is_null());
        let actual = blocks_switch(window, screen);
        unsafe {
            DestroyWindow(window);
        }
        assert_eq!(actual, blocked);
    }
}

#[test]
fn own_window_uses_normal_program_rules() {
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            w!("STATIC"),
            w!("ZhuoQue"),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        )
    };
    assert!(!hwnd.is_null());
    let exe = program(hwnd);
    assert!(!ignores_mouse(hwnd));
    crate::utils::mark_window(
        windows::Win32::Foundation::HWND(hwnd),
        crate::utils::IGNORE_RESIZE,
    );
    assert!(!unsafe { GetPropW(hwnd, crate::utils::IGNORE_RESIZE) }.is_null());
    assert!(!ignores_mouse(hwnd));
    crate::utils::exclude_global_mouse(windows::Win32::Foundation::HWND(hwnd));
    assert!(ignores_mouse(hwnd));
    unsafe {
        DestroyWindow(hwnd);
    }
    let exe = exe.unwrap();
    let mut config = Config::default();
    assert!(config.allows(&exe, "ZhuoQue"));
    config.excluded.push(exe.clone());
    assert!(!config.allows(&exe, "ZhuoQue"));
}

#[test]
fn sampling_depends_on_distance_not_event_rate() {
    let mut a = stroke();
    let mut b = stroke();
    for x in 101..=142 {
        a.move_to((x as f32, 100.));
    }
    b.move_to((142., 100.));
    assert_eq!(a.points, b.points);
    assert_eq!(a.points.len(), 11);
    assert_eq!(a.action().unwrap().sign, "RIGHT");

    a.dirty = false;
    let last = a.last;
    a.move_to((142., 100.));
    assert_eq!(a.last, last);
    assert!(!a.dirty);
    a.move_to((142., 101.));
    assert!(!a.dirty);
    a.move_to((142., 102.));
    assert_eq!(a.points.last(), Some(&(142., 102.)));
    assert!(a.dirty);
}

#[test]
fn short_trigger_keeps_the_same_grid() {
    let mut s = stroke();
    Arc::make_mut(&mut s.config).distance = 1;
    s.move_to((101., 100.));
    assert_eq!(s.points.last(), Some(&(101., 100.)));
    s.move_to((109., 100.));
    assert_eq!(&s.points[2..], &[(104., 100.), (108., 100.)]);
}

#[test]
fn long_strokes_keep_their_prefix_and_stop_at_the_limit() {
    let mut s = stroke();
    s.move_to((1100., 100.));
    let prefix = s.points.clone();
    for _ in 0..2 {
        s.move_to((100., 100.));
        s.move_to((1100., 100.));
    }
    assert_eq!(s.length, MAX_LENGTH);
    assert!(s.points.starts_with(&prefix));
    assert_eq!(s.points.last(), Some(&(196., 100.)));
    assert_eq!(s.points.len(), (MAX_LENGTH / SAMPLE_STEP) as usize + 1);
    s.dirty = false;
    s.move_to((1500., 400.));
    assert!(!s.dirty);
    assert_eq!(s.points.last(), Some(&(196., 100.)));
}

fn state() -> State {
    let s = stroke();
    State {
        config: s.config.clone(),
        dispatch: Arc::new(|_| {}),
        zones: Default::default(),
        stroke: Some(s),
        timer: 0,
        cancelled: false,
        selecting: false,
    }
}

#[test]
fn selection_cancels_drag_and_never_replays_a_pending_click() {
    let pt = POINT { x: 130, y: 100 };
    let mut drag = state();
    drag.input(WM_MOUSEMOVE, pt, 0);
    assert!(matches!(drag.tick(), Event::Draw(_)));
    drag.selecting(true);
    assert!(matches!(drag.tick(), Event::Idle));
    assert!(drag.input(WM_RBUTTONUP, pt, 0));
    // 选区内新按下的右键必须原样交给窗口。
    assert!(!drag.input(WM_RBUTTONDOWN, pt, 0));
    assert!(!drag.input(WM_MOUSEMOVE, pt, 0));
    assert!(!drag.input(WM_RBUTTONUP, pt, 0));
    assert!(drag.stroke.is_none());
    drag.selecting(false);
    assert!(!drag.cancelled && !drag.selecting);

    let mut click = state();
    click.stroke.as_mut().unwrap().released = Some(Instant::now());
    click.selecting(true);
    click.selecting(false);
    assert!(matches!(click.tick(), Event::Idle));
    assert!(!click.cancelled);
}

#[test]
fn click_drag_and_timeout_are_distinct() {
    let mut click = state();
    let s = click.stroke.as_mut().unwrap();
    s.move_to((106., 103.));
    s.released = Some(Instant::now());
    assert!(matches!(click.tick(), Event::Click(true)));

    let mut drag = state();
    drag.input(WM_MOUSEMOVE, POINT { x: 100, y: 20 }, 0);
    assert!(matches!(drag.tick(), Event::Draw(_)));
    let s = drag.stroke.as_mut().unwrap();
    let timeout = Duration::from_millis(s.config.timeout as u64);
    s.last -= timeout * 2;
    s.released = Some(s.last + timeout - Duration::from_millis(1));
    assert!(matches!(drag.tick(),Event::End(Some((_,a))) if a.sign=="UP"));

    let mut paused = state();
    paused.input(WM_MOUSEMOVE, POINT { x: 125, y: 100 }, 0);
    paused.stroke.as_mut().unwrap().last -= timeout;
    assert!(matches!(paused.tick(), Event::End(None)));
    assert!(paused.input(WM_RBUTTONUP, POINT { x: 125, y: 100 }, 0));
    assert!(matches!(paused.tick(), Event::Idle));
}
