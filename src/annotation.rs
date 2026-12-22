use crate::utils::{capture_bounds, crop_image, image_for_ui};
use crate::{Capture, InkLabel, Result};

use slint::{Color, ComponentHandle, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString};
use std::{cell::RefCell, fmt::Write, rc::Rc};
use xcap::image::{GenericImageView, ImageBuffer, Rgba, RgbaImage, imageops};

type Point = (f32, f32);
type Clip = [u32; 4];

struct Patch {
    x: u32,
    y: u32,
    before: RgbaImage,
    serial: Option<i32>,
}

struct Stroke {
    tool: i32,
    start: Point,
    last: Point,
    pencil: String,
    clip: Clip,
    serial: Option<i32>,
    working: Option<RgbaImage>,
    effect: Option<RgbaImage>,
}

pub struct Editor {
    // 第一次真正写入标注时才分离原图，长截图和橡皮擦始终读取原图。
    pub original: Rc<RgbaImage>,
    pub frame: Rc<RgbaImage>,
    history: Vec<Patch>,
    stroke: Option<Stroke>,
}

fn clear_ink(ui: &Capture) {
    ui.set_ink_path("".into());
    ui.set_ink_labels(ModelRc::default());
}

fn show_frame(ui: &Capture, image: &RgbaImage) {
    ui.set_snapshot(image_for_ui(image));
}

fn snapshot(
    ui: &Capture,
    frame: &RgbaImage,
    watermark: bool,
) -> Result<SharedPixelBuffer<Rgba8Pixel>> {
    ui.set_exporting(true);
    ui.set_watermark_mask(watermark);
    let pixels = ui.window().take_snapshot();
    // 出错时也要先恢复预览。
    ui.set_watermark_mask(false);
    ui.set_exporting(false);
    let pixels = pixels?;
    if (pixels.width(), pixels.height()) != frame.dimensions() {
        return Err("截图窗口像素尺寸与原图不一致，标注未提交".into());
    }
    Ok(pixels)
}

fn point(ui: &Capture, u: f32, v: f32) -> Point {
    (
        u.clamp(0., 1.) * ui.get_canvas_width(),
        v.clamp(0., 1.) * ui.get_canvas_height(),
    )
}

fn show_label(
    ui: &Capture,
    (x, y): Point,
    (width, height): (f32, f32),
    text: SharedString,
    size: f32,
    color: Color,
    serial: bool,
) {
    ui.set_ink_labels(ModelRc::from([InkLabel {
        x,
        y,
        width,
        height,
        text,
        color,
        size,
        center: serial,
        bold: serial || ui.get_text_bold(),
        italic: !serial && ui.get_text_italic(),
        family: ui.get_font_name(),
    }]));
}

fn serial_text(mut n: i32, letters: bool) -> String {
    n = n.max(1);

    if !letters {
        return n.to_string();
    }

    let mut chars = Vec::new();

    while n > 0 {
        n -= 1;
        chars.push((b'A' + (n % 26) as u8) as char);
        n /= 26;
    }

    chars.iter().rev().collect()
}

fn circle(cx: f32, cy: f32, rx: f32, ry: f32) -> String {
    let (left, right) = (cx - rx, cx + rx);
    format!("M {right} {cy} A {rx} {ry} 0 1 0 {left} {cy} A {rx} {ry} 0 1 0 {right} {cy} Z")
}

fn path_preview(ui: &Capture, s: &mut Stroke, p: Point, released: bool) {
    let (a, mut b) = (s.start, p);

    if (s.tool == 1 || s.tool == 2) && ui.get_equal_sides() {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let side = dx.abs().min(dy.abs());

        b = (a.0 + dx.signum() * side, a.1 + dy.signum() * side);
    }

    let (x, y, w, h) = (
        a.0.min(b.0),
        a.1.min(b.1),
        (a.0 - b.0).abs(),
        (a.1 - b.1).abs(),
    );

    let color = ui.get_pen_color();

    ui.set_ink_stroke(color);
    ui.set_ink_fill(Color::from_argb_u8(0, 0, 0, 0));
    ui.set_ink_width(ui.get_line_width().max(1) as f32);

    let mut path = String::new();

    match s.tool {
        1 | 2 if w >= 0.5 && h >= 0.5 => {
            path = if s.tool == 1 {
                format!("M {x} {y} H {} V {} H {x} Z", x + w, y + h)
            } else {
                circle(x + w / 2., y + h / 2., w / 2., h / 2.)
            };
            if ui.get_filled() {
                ui.set_ink_fill(color);
                ui.set_ink_width(0.);
            }
        }

        3 => {
            // 只追加新线段，微小移动从上次采纳的点开始累计。
            let distance = (p.0 - s.last.0).hypot(p.1 - s.last.1);
            if distance >= 0.25 || (released && distance > 0.) {
                if s.pencil.is_empty() {
                    let _ = write!(s.pencil, "M {} {}", a.0, a.1);
                }
                let _ = write!(s.pencil, " L {} {}", p.0, p.1);
                s.last = p;
            }
            if !s.pencil.is_empty() {
                return ui.set_ink_path(s.pencil.as_str().into());
            }
            // 单击也留下圆点。
            path = format!("M {} {} L {} {}", a.0, a.1, a.0 + 0.01, a.1);
        }

        4 => {
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let len = dx.hypot(dy);

            if len >= 1. {
                let (ux, uy) = (dx / len, dy / len);

                let head = (ui.get_line_width() as f32 * 4.).max(10.).min(len * 0.6);

                let _ = write!(path, "M {} {} L {} {}", a.0, a.1, b.0, b.1);

                for (tip, sign) in [(b, 1.), (a, -1.)] {
                    if sign < 0. && !ui.get_double_arrow() {
                        continue;
                    }

                    let (cx, cy) = (tip.0 - sign * ux * head, tip.1 - sign * uy * head);

                    let _ = write!(
                        path,
                        " M {} {} L {} {} L {} {}",
                        cx - uy * head * 0.45,
                        cy + ux * head * 0.45,
                        tip.0,
                        tip.1,
                        cx + uy * head * 0.45,
                        cy - ux * head * 0.45
                    );
                }
            }
        }

        6 => {
            let size = ui.get_text_size().max(8) as f32;

            let text = serial_text(s.serial.unwrap_or(1), ui.get_serial_format() == 1);

            let diameter = (size * 1.8).max(text.len() as f32 * size * 0.7 + 12.);

            let style = ui.get_serial_style();

            if style != 2 {
                path = circle(a.0, a.1, diameter / 2., diameter / 2.);
            }

            let ink = if style == 0 {
                ui.set_ink_fill(color);
                Color::from_rgb_u8(255, 255, 255)
            } else {
                color
            };
            show_label(
                ui,
                (a.0 - diameter / 2., a.1 - diameter / 2.),
                (diameter, diameter),
                text.into(),
                size,
                ink,
                true,
            );
        }

        _ => {}
    }

    ui.set_ink_path(path.into());
}

fn preview_stroke(
    ui: &Capture,
    original: &RgbaImage,
    frame: &RgbaImage,
    s: &mut Stroke,
    p: Point,
    released: bool,
) {
    let Some(working) = &mut s.working else {
        return path_preview(ui, s, p, released);
    };
    let sx = frame.width() as f32 / ui.get_canvas_width().max(1.);
    let sy = frame.height() as f32 / ui.get_canvas_height().max(1.);
    let to_pixel = |v: Point| (v.0 * sx, v.1 * sy);

    let rectangular = ui.get_effect_shape() == 1;
    let a = to_pixel(if rectangular { s.start } else { s.last });
    let b = to_pixel(p);
    s.last = p;
    let radius = if rectangular {
        // 矩形拖动从笔画开始前的图像重新预览。
        working.clone_from(frame);
        0.
    } else {
        ui.get_brush_size().max(1) as f32 * (sx + sy) / 4.
    };

    let [left, top, right, bottom] = s.clip;

    let span = |a: f32, b: f32, lo: u32, hi: u32| {
        let start = ((a.min(b) - radius).floor() as u32).clamp(lo, hi);
        let end = ((a.max(b) + radius).ceil() as u32).clamp(lo, hi);
        start..end
    };
    let xs = span(a.0, b.0, left, right);
    let ys = span(a.1, b.1, top, bottom);

    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let denom = dx * dx + dy * dy;

    // 马赛克使用选区内坐标，橡皮擦使用原图坐标。
    let (source, ox, oy) = match &s.effect {
        Some(effect) => (effect, left, top),
        None => (original, 0, 0),
    };
    for y in ys {
        for x in xs.clone() {
            if !rectangular {
                // 按像素到线段的距离画连续圆头笔刷，快速移动也不会断线。
                let (px, py) = (x as f32 + 0.5 - a.0, y as f32 + 0.5 - a.1);

                let t = if denom > 0. {
                    ((px * dx + py * dy) / denom).clamp(0., 1.)
                } else {
                    0.
                };

                if (px - t * dx).powi(2) + (py - t * dy).powi(2) > radius * radius {
                    continue;
                }
            }

            working.put_pixel(x, y, *source.get_pixel(x - ox, y - oy));
        }
    }

    // 松开时由提交步骤显示最终图像。
    if !released {
        show_frame(ui, working);
    }
}

impl Editor {
    pub fn new(image: RgbaImage) -> Self {
        let original = Rc::new(image);
        Self {
            frame: original.clone(),
            original,
            history: Vec::new(),
            stroke: None,
        }
    }

    // 只保存真正变化区域的旧像素。
    fn apply(
        &mut self,
        ui: &Capture,
        after: &impl GenericImageView<Pixel = Rgba<u8>>,
        clip: Clip,
        serial: Option<i32>,
    ) {
        let frame = self.frame.as_ref();
        let [left, top, right, bottom] = clip;
        let (mut x0, mut y0, mut x1, mut y1) = (right, bottom, left, top);

        for y in top..bottom {
            for x in left..right {
                if *frame.get_pixel(x, y) != after.get_pixel(x, y) {
                    x0 = x0.min(x);
                    y0 = y0.min(y);
                    x1 = x1.max(x + 1);
                    y1 = y1.max(y + 1);
                }
            }
        }

        if x1 <= x0 || y1 <= y0 {
            return;
        }

        self.history.push(Patch {
            x: x0,
            y: y0,
            serial,
            before: crop_image(frame, [x0, y0, x1, y1]),
        });

        let changed = imageops::crop_imm(after, x0, y0, x1 - x0, y1 - y0);
        imageops::replace(
            Rc::make_mut(&mut self.frame),
            &*changed,
            x0.into(),
            y0.into(),
        );

        if let Some(n) = serial {
            ui.set_serial_next(n.saturating_add(1));
        }
    }

    // 将 Slint 的路径/文字预览合入当前图像。
    fn bake(&mut self, ui: &Capture, clip: Clip, serial: Option<i32>) -> Result<()> {
        if ui.get_ink_path().is_empty() && ui.get_ink_labels().row_count() == 0 {
            return Ok(());
        }

        let mut pixels = snapshot(ui, &self.frame, false)?;

        // 直接借用快照缓冲区，截图保持不透明。
        for pixel in pixels.make_mut_slice() {
            pixel.a = 255;
        }
        let after = ImageBuffer::from_raw(pixels.width(), pixels.height(), pixels.as_bytes())
            .ok_or("无效的标注像素缓冲区")?;
        self.apply(ui, &after, clip, serial);

        Ok(())
    }

    // 仅在前一笔被中断时恢复底图，避免每次按下都重新上传整张截图。
    fn begin(&mut self, ui: &Capture) -> Option<Clip> {
        if self.stroke.is_some() {
            self.finish_preview(ui);
        }
        let clip @ [left, top, right, bottom] = capture_bounds(ui, self.frame.dimensions());
        (left < right && top < bottom).then_some(clip)
    }

    fn finish_preview(&mut self, ui: &Capture) {
        self.stroke = None;
        clear_ink(ui);
        show_frame(ui, &self.frame);
        ui.set_can_undo(!self.history.is_empty());
    }

    fn undo(&mut self, ui: &Capture) {
        // 未完成的笔画只取消预览，不消耗撤销记录。
        if self.stroke.is_none()
            && let Some(patch) = self.history.pop()
        {
            imageops::replace(
                Rc::make_mut(&mut self.frame),
                &patch.before,
                patch.x.into(),
                patch.y.into(),
            );
            if let Some(n) = patch.serial {
                ui.set_serial_next(n);
            }
        }
        self.finish_preview(ui);
    }

    fn draw(&mut self, ui: &Capture, kind: i32, u: f32, v: f32) {
        if kind == 3 {
            return self.finish_preview(ui);
        }

        let p = point(ui, u, v);

        if kind == 0 {
            let Some(clip) = self.begin(ui) else { return };
            let tool = ui.get_active_tool();

            if !matches!(tool, 1..=4 | 6 | 8 | 9) {
                return;
            }

            let frame = self.frame.as_ref();

            // 每次按下只生成一次马赛克，拖动时复用。
            let effect = (tool == 8).then(|| {
                let region = crop_image(frame, clip);
                let scale = frame.width() as f32 / ui.get_canvas_width().max(1.);
                let strength = (ui.get_effect_strength().max(1) as f32 * scale).max(1.);
                if ui.get_mosaic_mode() == 1 {
                    return imageops::blur(&region, strength / 2.);
                }
                let (w, h) = region.dimensions();
                let shrink = |n: u32| (n as f32 / strength).ceil().max(1.) as u32;
                let small = imageops::resize(
                    &region,
                    shrink(w),
                    shrink(h),
                    imageops::FilterType::Triangle,
                );
                imageops::resize(&small, w, h, imageops::FilterType::Nearest)
            });

            self.stroke = Some(Stroke {
                tool,
                start: p,
                last: p,
                pencil: String::new(),
                clip,
                serial: (tool == 6).then(|| ui.get_serial_next().max(1)),
                working: (tool >= 8).then(|| frame.clone()),
                effect,
            });
        }

        let Some(s) = self.stroke.as_mut() else {
            return;
        };

        preview_stroke(ui, &self.original, &self.frame, s, p, kind == 2);
        if kind == 2 {
            let (clip, serial) = (s.clip, s.serial);
            if let Some(working) = s.working.take() {
                self.apply(ui, &working, clip, None);
            } else if let Err(_e) = self.bake(ui, clip, serial) {
                debug_log!("提交标注失败：{_e}");
            }

            self.finish_preview(ui);
        }
    }

    fn text(&mut self, ui: &Capture, text: SharedString, u: f32, v: f32) {
        let Some(clip) = self.begin(ui) else { return };
        if text.trim().is_empty() {
            return;
        }

        let p = point(ui, u, v);
        let width = (ui.get_crop_right() * ui.get_canvas_width() - p.0).max(1.);
        let height = (ui.get_crop_bottom() * ui.get_canvas_height() - p.1).max(1.);

        show_label(
            ui,
            p,
            (width, height),
            text,
            ui.get_text_size().max(8) as f32,
            ui.get_pen_color(),
            false,
        );

        if let Err(_e) = self.bake(ui, clip, None) {
            debug_log!("提交文字失败：{_e}");
        }

        self.finish_preview(ui);
    }

    fn watermark(&mut self, ui: &Capture) {
        let Some(clip @ [left, top, right, bottom]) = self.begin(ui) else {
            return;
        };
        if ui.get_watermark_text().trim().is_empty() {
            return;
        }

        let frame = self.frame.as_ref();

        // 逻辑坐标到物理像素的缩放比例
        let sx = frame.width() as f32 / ui.get_canvas_width().max(1.);
        let sy = frame.height() as f32 / ui.get_canvas_height().max(1.);

        // 单个水印文字区域的尺寸，四周保留2px
        let w = ((ui.get_watermark_text_width() + 4.) * sx).ceil().max(1.) as u32;
        let h = ((ui.get_watermark_text_height() + 4.) * sy).ceil().max(1.) as u32;

        if w > frame.width() || h > frame.height() {
            debug_log!("水印文字尺寸超出截图窗口");
            return;
        }

        // 黑字白底，按灰度反算文字覆盖率。
        let pixels = match snapshot(ui, frame, true) {
            Ok(pixels) => pixels,
            Err(_e) => {
                debug_log!("水印渲染失败：{_e}");
                return;
            }
        };

        let mask = pixels.as_slice();
        let stride = pixels.width() as usize;

        // 获取文字遮罩的灰度值
        let sample = |x: i32, y: i32| -> f32 {
            if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
                return 0.;
            }
            let gray = mask[y as usize * stride + x as usize].r;
            (255 - gray) as f32 / 255.
        };

        // 设置水印旋转角度
        let angle = match ui.get_watermark_position() {
            0 => -std::f32::consts::FRAC_PI_4,
            1 => std::f32::consts::FRAC_PI_4,
            _ => 0.,
        };

        let (sin, cos) = angle.sin_cos();

        // 水印平铺周期
        let gap = ui.get_watermark_spacing().max(1) as f32;
        let period_x = w as f32 + gap * sx;
        let period_y = h as f32 + gap * sy;

        // 颜色与不透明度
        let color = ui.get_pen_color();
        let rgb = [color.red(), color.green(), color.blue()];
        let opacity = ui.get_watermark_opacity().clamp(0, 100) as f32 / 100.;
        let mut after = frame.clone();

        for y in top..bottom {
            for x in left..right {
                let dx = (x - left) as f32;
                let dy = (y - top) as f32;

                // 逆向旋转，计算平铺水印中的采样位置
                let u = (cos * dx + sin * dy).rem_euclid(period_x);
                let v = (-sin * dx + cos * dy).rem_euclid(period_y);

                if u >= w as f32 || v >= h as f32 {
                    continue;
                }

                // 双线性插值，减小旋转后的文字锯齿
                let ix = u.floor() as i32;
                let iy = v.floor() as i32;

                let fx = u - ix as f32;
                let fy = v - iy as f32;

                let coverage = sample(ix, iy) * (1. - fx) * (1. - fy)
                    + sample(ix + 1, iy) * fx * (1. - fy)
                    + sample(ix, iy + 1) * (1. - fx) * fy
                    + sample(ix + 1, iy + 1) * fx * fy;

                let alpha = coverage * opacity;

                if alpha <= 0. {
                    continue;
                }

                // 将水印颜色合成到原截图
                let pixel = after.get_pixel_mut(x, y);
                for c in 0..3 {
                    pixel[c] =
                        (pixel[c] as f32 * (1. - alpha) + rgb[c] as f32 * alpha).round() as u8;
                }
            }
        }

        self.apply(ui, &after, clip, None);
        self.finish_preview(ui);
    }
}

pub fn install(ui: &Capture) -> Rc<RefCell<Option<Editor>>> {
    let editor = Rc::new(RefCell::new(None));

    let edit = {
        let (weak, editor) = (ui.as_weak(), editor.clone());
        move |action: &dyn Fn(&mut Editor, &Capture)| {
            if let Some(ui) = weak.upgrade()
                && let Some(e) = editor.borrow_mut().as_mut()
            {
                action(e, &ui);
            }
        }
    };

    let draw = edit.clone();
    ui.on_draw_event(move |kind, u, v| draw(&|e, ui| e.draw(ui, kind, u, v)));
    let commit = edit.clone();
    ui.on_commit_text(move |text, u, v| commit(&|e, ui| e.text(ui, text.clone(), u, v)));
    let watermark = edit.clone();
    ui.on_apply_watermark(move || watermark(&Editor::watermark));
    ui.on_undo_edit(move || edit(&Editor::undo));

    // 打开截图窗口时，reset 先于新图到达。
    let (weak, state) = (ui.as_weak(), editor.clone());
    ui.on_reset_edit(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };

        if let Some(e) = state.borrow_mut().as_mut() {
            e.stroke = None;
            e.history.clear();
            e.frame = e.original.clone();
            show_frame(&ui, &e.frame);
        }
        clear_ink(&ui);
        ui.set_can_undo(false);
        ui.set_serial_next(1);
    });

    editor
}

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
