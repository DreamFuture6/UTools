use super::*;

#[test]
fn undo_and_reset_annotations() -> Result<()> {
    use slint::platform::{
        self, Platform, PlatformError, WindowAdapter, WindowEvent, software_renderer::*,
    };

    struct Offscreen;
    impl Platform for Offscreen {
        fn create_window_adapter(
            &self,
        ) -> std::result::Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
        }
    }

    platform::set_platform(Box::new(Offscreen))?;
    let ui = Capture::new()?;
    let editor = install(&ui);
    ui.set_serial_next(7);
    ui.set_can_undo(true);
    ui.invoke_reset();
    assert_eq!(ui.get_serial_next(), 1);
    assert!(!ui.get_can_undo());

    let original = RgbaImage::from_pixel(320, 240, Rgba([255; 4]));
    editor.replace(Some(Editor::new(original)));
    let original = editor.borrow().as_ref().unwrap().original.clone();
    let current = || editor.borrow().as_ref().unwrap().frame.clone();
    show_frame(&ui, &original);
    ui.show()?;
    ui.window().set_size(slint::PhysicalSize::new(320, 240));
    let drag = |x, y, end_x, end_y| {
        let button = platform::PointerEventButton::Left;
        ui.window().dispatch_event(WindowEvent::PointerPressed {
            position: slint::LogicalPosition::new(x, y),
            button,
        });
        ui.window().dispatch_event(WindowEvent::PointerReleased {
            position: slint::LogicalPosition::new(end_x, end_y),
            button,
        });
        capture_bounds(&ui, original.dimensions())
    };
    // 反向框选、拖动下边框、从右下角缩放，松开时即使没有移动事件也应更新。
    assert_eq!(drag(285., 200., 5., 5.), [5, 5, 285, 200]);
    assert_eq!(drag(55., 200., 70., 215.), [20, 20, 300, 215]);
    assert_eq!(drag(300., 215., 300., 220.), [20, 20, 300, 220]);

    // 窄屏时工具栏贴在左上角。先进入编辑，再点放大后的第二个按钮。
    let theme = ui.global::<crate::Theme>();
    theme.set_appearance(ModelRc::from([0, 0, 150]));
    assert_eq!(theme.get_toolbar_height(), 60.);
    assert_eq!(drag(30., 30., 30., 30.), [20, 20, 300, 220]);
    assert_eq!(ui.get_active_tool(), 0);
    drag(84., 30., 84., 30.);
    assert_eq!(ui.get_active_tool(), 2);
    ui.invoke_reset();
    theme.set_appearance(ModelRc::from([0, 0, 100]));
    drag(20., 20., 300., 220.);
    drag(20., 20., 20., 20.);
    assert_eq!(ui.get_active_tool(), 0);
    drag(20., 20., 20., 20.);
    assert_eq!(ui.get_active_tool(), 1);

    // 空笔画不应复制底图或增加撤销项。
    ui.invoke_draw_event(0, 0.5, 0.5);
    ui.invoke_draw_event(2, 0.5, 0.5);
    assert!(Rc::ptr_eq(&current(), &original));
    assert!(!ui.get_can_undo());

    ui.set_active_tool(6);
    ui.invoke_draw_event(0, 0.5, 0.5);
    ui.invoke_draw_event(2, 0.5, 0.5);
    assert!(*current() != *original);
    ui.invoke_draw_event(0, 0.3, 0.3);
    ui.invoke_undo_edit();
    assert!(ui.get_can_undo());
    assert_eq!(ui.get_serial_next(), 2);
    ui.invoke_undo_edit();
    assert!(!ui.get_can_undo());
    assert_eq!(ui.get_serial_next(), 1);
    assert!(*current() == *original);
    ui.invoke_reset();
    assert!(Rc::ptr_eq(&current(), &original));

    // 快速 OCR 松手后紧接的右键不能再取消本次识别。
    ui.set_quick(true);
    let actions = Rc::new(RefCell::new(Vec::new()));
    let log = actions.clone();
    ui.on_done(move |action| log.borrow_mut().push(action));
    drag(5., 5., 285., 200.);
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: slint::LogicalPosition::new(285., 200.),
        button: platform::PointerEventButton::Right,
    });
    assert_eq!(actions.take(), [5]);
    ui.hide()?;
    Ok(())
}
