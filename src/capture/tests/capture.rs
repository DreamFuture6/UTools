use super::*;

#[test]
fn moving_capture_overlay_keeps_guides_and_magnifier_edges() -> Result<()> {
    use slint::platform::{
        self, Platform, PlatformError, WindowAdapter, WindowEvent, software_renderer::*,
    };
    struct Offscreen(Rc<MinimalSoftwareWindow>);
    impl Platform for Offscreen {
        fn create_window_adapter(
            &self,
        ) -> std::result::Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(self.0.clone())
        }
    }
    let adapter = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    platform::set_platform(Box::new(Offscreen(adapter.clone())))?;
    let ui = Capture::new()?;
    ui.set_show_guides(true);
    ui.set_show_magnifier(true);
    ui.set_magnifier_image(image_for_ui(&image::RgbaImage::from_pixel(
        15,
        15,
        image::Rgba([255; 4]),
    )));
    ui.show()?;
    let window = ui.window();
    let mut pixels = vec![slint::Rgb8Pixel::default(); 540 * 540];
    for scale_factor in [1., 1.25, 1.5, 1.75, 2.] {
        window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
        window.set_size(slint::PhysicalSize::new(540, 540));
        let px = |n: f32| (n * scale_factor).round() as usize;
        // 同一帧接收多次移动，交替跨越水平、垂直换边位置。
        for (x, y) in [
            (10., 10.),
            (510.6, 20.6),
            (31., 521.),
            (524., 526.6),
            (57., 66.6),
        ] {
            for (u, v) in [(270., 270.), (x, y)] {
                window.dispatch_event(WindowEvent::PointerMoved {
                    position: slint::LogicalPosition::new(u / scale_factor, v / scale_factor),
                });
            }
            platform::update_timers_and_animations();
            adapter.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, 540);
            });
            let at = |x: usize, y: usize| pixels[y * 540 + x];
            let (x, y) = (x.round() as usize, y.round() as usize);
            for d in 0..px(1.) {
                assert!(at(x + d, 5).b > 60 && at(5, y + d).b > 60);
            }
            let left = if x < 270 {
                x + px(18.)
            } else {
                x - px(18.) - px(151.)
            } + px(7.);
            let top = if y < 270 {
                y + px(18.)
            } else {
                y - px(18.) - px(213.)
            } + px(7.);
            let last = px(135.) + 2 * px(1.) - 1;
            for d in 0..=last {
                for edge in [0, last] {
                    assert_eq!(at(left + edge, top + d).r, 136);
                    assert_eq!(at(left + d, top + edge).r, 136);
                }
            }
        }
    }
    // 隐藏后不得再由图像控件持有原截图。若仍共享，写入会触发整帧复制。
    let mut frame = SharedPixelBuffer::<Rgba8Pixel>::new(540, 540);
    let ptr = frame.as_bytes().as_ptr();
    ui.set_snapshot(Image::from_rgba8(frame.clone()));
    let _ = window.take_snapshot()?;
    ui.hide()?;
    ui.set_snapshot(Image::default());
    assert_eq!(frame.make_mut_bytes().as_ptr(), ptr);
    Ok(())
}
