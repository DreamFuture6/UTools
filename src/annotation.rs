use crate::utils::{capture_bounds, crop_image, image_for_ui};
use crate::{Capture, InkLabel, Result};

use slint::{Color, ComponentHandle, Model, ModelRc, VecModel};
use std::{cell::RefCell, fmt::Write, rc::Rc};
use xcap::image::{RgbaImage, imageops};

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
    points: Vec<Point>,
    clip: Clip,
    serial: Option<i32>,
    working: Option<RgbaImage>,
    effect: Option<RgbaImage>,
}

#[derive(Default)]
pub struct Editor {
    original: Option<RgbaImage>,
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

fn point(ui: &Capture, u: f32, v: f32) -> Point {
    (
        u.clamp(0., 1.) * ui.get_canvas_width(),
        v.clamp(0., 1.) * ui.get_canvas_height(),
    )
}

fn labels(ui: &Capture, rows: Vec<InkLabel>) {
    ui.set_ink_labels(Rc::new(VecModel::from(rows)).into());
}

fn label(
    ui: &Capture,
    p: Point,
    width: f32,
    height: f32,
    text: String,
    size: f32,
    color: Color,
    center: bool,
) -> InkLabel {
    InkLabel {
        x: p.0,
        y: p.1,
        width,
        height,
        text: text.into(),
        color,
        size,
        center,
        bold: ui.get_text_bold(),
        italic: ui.get_text_italic(),
        family: ui.get_font_name(),
    }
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
    format!(
        "M {} {} A {rx} {ry} 0 1 0 {} {} \
         A {rx} {ry} 0 1 0 {} {} Z",
        cx + rx,
        cy,
        cx - rx,
        cy,
        cx + rx,
        cy
    )
}

fn path_preview(ui: &Capture, s: &Stroke, p: Point) {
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
        1 if w >= 0.5 && h >= 0.5 => {
            path = format!("M {x} {y} H {} V {} H {x} Z", x + w, y + h);

            if ui.get_filled() {
                ui.set_ink_fill(color);
                ui.set_ink_width(0.);
            }
        }

        2 if w >= 0.5 && h >= 0.5 => {
            path = circle(x + w / 2., y + h / 2., w / 2., h / 2.);

            if ui.get_filled() {
                ui.set_ink_fill(color);
                ui.set_ink_width(0.);
            }
        }

        3 => {
            let _ = write!(path, "M {} {}", a.0, a.1);

            // 单击也留下圆点。
            if s.points.len() == 1 {
                let _ = write!(path, " L {} {}", a.0 + 0.01, a.1);
            }

            for &(px, py) in s.points.iter().skip(1) {
                let _ = write!(path, " L {px} {py}");
            }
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

            let diameter = (size * 1.8).max(text.chars().count() as f32 * size * 0.7 + 12.);

            let style = ui.get_serial_style();

            if style != 2 {
                path = circle(a.0, a.1, diameter / 2., diameter / 2.);
            }

            if style == 0 {
                ui.set_ink_fill(color);
            }

            let ink = if style == 0 {
                Color::from_rgb_u8(255, 255, 255)
            } else {
                color
            };

            let mut item = label(
                ui,
                (a.0 - diameter / 2., a.1 - diameter / 2.),
                diameter,
                diameter,
                text,
                size,
                ink,
                true,
            );

            item.bold = true;
            item.italic = false;

            labels(ui, vec![item]);
        }

        _ => {}
    }

    ui.set_ink_path(path.into());
}

// 根据线段到像素的距离计算连续圆头笔刷。
// 快速移动鼠标时，中间也会被覆盖。
fn raster_preview(
    ui: &Capture,
    original: Option<&RgbaImage>,
    frame: &RgbaImage,
    s: &mut Stroke,
    p: Point,
) {
    let sx = frame.width() as f32 / ui.get_canvas_width().max(1.);
    let sy = frame.height() as f32 / ui.get_canvas_height().max(1.);

    let to_pixel = |v: Point| (v.0 * sx, v.1 * sy);

    let rectangular = ui.get_effect_shape() == 1;

    let (a, b) = (
        to_pixel(if rectangular { s.start } else { s.last }),
        to_pixel(p),
    );

    let radius = if rectangular {
        0.
    } else {
        ui.get_brush_size().max(1) as f32 * (sx + sy) / 4.
    };

    let [left, top, right, bottom] = s.clip;

    let x0 = (a.0.min(b.0) - radius)
        .floor()
        .max(left as f32)
        .min(right as f32) as u32;

    let y0 = (a.1.min(b.1) - radius)
        .floor()
        .max(top as f32)
        .min(bottom as f32) as u32;

    let x1 = (a.0.max(b.0) + radius)
        .ceil()
        .max(left as f32)
        .min(right as f32) as u32;

    let y1 = (a.1.max(b.1) + radius)
        .ceil()
        .max(top as f32)
        .min(bottom as f32) as u32;

    let working = s.working.as_mut().unwrap();

    // 矩形拖动时从本次操作开始前的图像重新预览。
    if rectangular {
        working.clone_from(frame);
    }

    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let denom = dx * dx + dy * dy;

    for y in y0..y1 {
        for x in x0..x1 {
            if !rectangular {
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

            let pixel = if s.tool == 8 {
                *s.effect.as_ref().unwrap().get_pixel(x - left, y - top)
            } else {
                let Some(original) = original else {
                    continue;
                };

                *original.get_pixel(x, y)
            };

            working.put_pixel(x, y, pixel);
        }
    }

    show_frame(ui, working);
}

impl Editor {
    pub fn original(&self) -> Option<&RgbaImage> {
        self.original.as_ref()
    }

    pub fn start(&mut self, image: &RgbaImage) {
        self.clear();
        self.original = Some(image.clone());
    }

    pub fn clear(&mut self) {
        self.original = None;
        self.history.clear();
        self.stroke = None;
    }

    // 只保存真正变化区域的旧像素。
    fn apply(
        &mut self,
        ui: &Capture,
        frame: &mut RgbaImage,
        after: &RgbaImage,
        clip: Clip,
        serial: Option<i32>,
    ) {
        let [left, top, right, bottom] = clip;
        let (mut x0, mut y0, mut x1, mut y1) = (right, bottom, left, top);

        for y in top..bottom {
            for x in left..right {
                if frame.get_pixel(x, y) != after.get_pixel(x, y) {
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

        for y in y0..y1 {
            for x in x0..x1 {
                frame.put_pixel(x, y, *after.get_pixel(x, y));
            }
        }

        if let Some(n) = serial {
            ui.set_serial_next(n.saturating_add(1));
        }
    }

    // 将 Slint 的路径/文字预览合入当前图像。
    fn bake(
        &mut self,
        ui: &Capture,
        frame: &mut RgbaImage,
        clip: Clip,
        serial: Option<i32>,
    ) -> Result<()> {
        if ui.get_ink_path().is_empty() && ui.get_ink_labels().row_count() == 0 {
            return Ok(());
        }

        ui.set_exporting(true);
        let snapshot = ui.window().take_snapshot();

        // 必须先恢复，再处理可能出现的错误。
        ui.set_exporting(false);

        let pixels = snapshot?;

        if pixels.width() != frame.width() || pixels.height() != frame.height() {
            return Err("截图窗口像素尺寸与原图不一致，标注未提交".into());
        }

        let mut bytes = pixels.as_bytes().to_vec();

        // 屏幕截图保持不透明。
        for pixel in bytes.chunks_exact_mut(4) {
            pixel[3] = 255;
        }

        let after = RgbaImage::from_raw(pixels.width(), pixels.height(), bytes)
            .ok_or("无效的标注像素缓冲区")?;

        self.apply(ui, frame, &after, clip, serial);

        Ok(())
    }

    fn finish_preview(&self, ui: &Capture, frame: &RgbaImage) {
        clear_ink(ui);
        show_frame(ui, frame);
        ui.set_can_undo(!self.history.is_empty());
    }

    fn draw(&mut self, ui: &Capture, frame: &mut RgbaImage, kind: i32, u: f32, v: f32) {
        if kind == 3 {
            self.stroke = None;
            self.finish_preview(ui, frame);
            return;
        }

        let p = point(ui, u, v);

        if kind == 0 {
            self.stroke = None;
            self.finish_preview(ui, frame);

            let tool = ui.get_active_tool();

            if !matches!(tool, 1..=4 | 6 | 8 | 9) {
                return;
            }

            let clip = capture_bounds(ui, frame.dimensions());
            let [x0, y0, x1, y1] = clip;

            if x1 <= x0 || y1 <= y0 {
                return;
            }

            // 马赛克效果基于本次按下前的图像生成一次。
            // 拖动预览时不反复对已处理像素继续模糊。
            let effect = if tool == 8 {
                let region = crop_image(frame, clip);

                let scale = frame.width() as f32 / ui.get_canvas_width().max(1.);

                let strength = (ui.get_effect_strength().max(1) as f32 * scale).max(1.);

                Some(if ui.get_mosaic_mode() == 1 {
                    imageops::blur(&region, strength / 2.)
                } else {
                    let small = imageops::resize(
                        &region,
                        (region.width() as f32 / strength).ceil().max(1.) as u32,
                        (region.height() as f32 / strength).ceil().max(1.) as u32,
                        imageops::FilterType::Triangle,
                    );

                    imageops::resize(
                        &small,
                        region.width(),
                        region.height(),
                        imageops::FilterType::Nearest,
                    )
                })
            } else {
                None
            };

            self.stroke = Some(Stroke {
                tool,
                start: p,
                last: p,
                points: vec![p],
                clip,
                serial: (tool == 6).then(|| ui.get_serial_next().max(1)),
                working: (tool >= 8).then(|| frame.clone()),
                effect,
            });
        }

        let Some(s) = self.stroke.as_mut() else {
            return;
        };

        if s.tool == 3 {
            let previous = *s.points.last().unwrap();
            let distance = (p.0 - previous.0).hypot(p.1 - previous.1);

            if distance >= 0.25 || (kind == 2 && distance > 0.) {
                s.points.push(p);
            }
        }

        if s.tool >= 8 {
            raster_preview(ui, self.original.as_ref(), frame, s, p);
        } else {
            path_preview(ui, s, p);
        }

        s.last = p;

        if kind == 2 {
            let s = self.stroke.take().unwrap();

            if let Some(working) = s.working {
                self.apply(ui, frame, &working, s.clip, None);
            } else if let Err(_e) = self.bake(ui, frame, s.clip, s.serial) {
                debug_log!("提交标注失败：{_e}");
            }

            self.finish_preview(ui, frame);
        }
    }

    fn text(&mut self, ui: &Capture, frame: &mut RgbaImage, text: String, u: f32, v: f32) {
        self.stroke = None;
        self.finish_preview(ui, frame);

        if text.trim().is_empty() {
            return;
        }

        let p = point(ui, u, v);

        let width = (ui.get_crop_right() * ui.get_canvas_width() - p.0).max(1.);

        let height = (ui.get_crop_bottom() * ui.get_canvas_height() - p.1).max(1.);

        labels(
            ui,
            vec![label(
                ui,
                p,
                width,
                height,
                text,
                ui.get_text_size().max(8) as f32,
                ui.get_pen_color(),
                false,
            )],
        );

        let clip = capture_bounds(ui, frame.dimensions());

        if let Err(_e) = self.bake(ui, frame, clip, None) {
            debug_log!("提交文字失败：{_e}");
        }

        self.finish_preview(ui, frame);
    }

    fn watermark(&mut self, ui: &Capture, frame: &mut RgbaImage) {
        self.stroke = None;
        self.finish_preview(ui, frame);

        if ui.get_watermark_text().trim().is_empty() {
            return;
        }

        let clip = capture_bounds(ui, frame.dimensions());
        let [left, top, right, bottom] = clip;

        if right <= left || bottom <= top {
            return;
        }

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

        // 使用Slint生成白字黑底的文字遮罩
        ui.set_exporting(true);
        ui.set_watermark_mask(true);

        let snapshot = ui.window().take_snapshot();

        ui.set_watermark_mask(false);
        ui.set_exporting(false);

        let pixels = match snapshot {
            Ok(pixels) => pixels,
            Err(_e) => {
                debug_log!("水印渲染失败：{_e}");
                return;
            }
        };

        if pixels.width() != frame.width() || pixels.height() != frame.height() {
            return;
        }

        let bytes = pixels.as_bytes();
        let stride = pixels.width() as usize;

        // 获取文字遮罩的灰度值
        let sample = |x: i32, y: i32| -> f32 {
            if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
                return 0.;
            }
            let gray = bytes[(y as usize * stride + x as usize) * 4];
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
                let mut pixel = *frame.get_pixel(x, y);

                for c in 0..3 {
                    pixel[c] =
                        (pixel[c] as f32 * (1. - alpha) + rgb[c] as f32 * alpha).round() as u8;
                }

                after.put_pixel(x, y, pixel);
            }
        }

        // 沿用已有的撤销历史和图像更新逻辑
        self.apply(ui, frame, &after, clip, None);
        self.finish_preview(ui, frame);
    }
}

pub fn install(ui: &Capture, frame: Rc<RefCell<Option<RgbaImage>>>) -> Rc<RefCell<Editor>> {
    let editor = Rc::new(RefCell::new(Editor::default()));

    let (weak, f, e) = (ui.as_weak(), frame.clone(), editor.clone());
    ui.on_draw_event(move |kind, u, v| {
        let Some(ui) = weak.upgrade() else {
            return;
        };

        let mut frame = f.borrow_mut();

        if let Some(image) = frame.as_mut() {
            e.borrow_mut().draw(&ui, image, kind, u, v);
        }
    });

    let (weak, f, e) = (ui.as_weak(), frame.clone(), editor.clone());

    ui.on_commit_text(move |text, u, v| {
        let Some(ui) = weak.upgrade() else {
            return;
        };

        let mut frame = f.borrow_mut();

        if let Some(image) = frame.as_mut() {
            e.borrow_mut().text(&ui, image, text.to_string(), u, v);
        }
    });

    let (weak, f, e) = (ui.as_weak(), frame.clone(), editor.clone());

    ui.on_apply_watermark(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };

        let mut frame = f.borrow_mut();

        if let Some(image) = frame.as_mut() {
            e.borrow_mut().watermark(&ui, image);
        }
    });

    let (weak, f, e) = (ui.as_weak(), frame.clone(), editor.clone());

    ui.on_undo_edit(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };

        let (mut state, mut frame) = (e.borrow_mut(), f.borrow_mut());

        let Some(image) = frame.as_mut() else {
            return;
        };

        // 如果存在未完成笔画，只取消预览。
        if state.stroke.take().is_none() {
            if let Some(patch) = state.history.pop() {
                imageops::replace(image, &patch.before, patch.x as i64, patch.y as i64);

                if let Some(n) = patch.serial {
                    ui.set_serial_next(n);
                }
            }
        }

        state.finish_preview(&ui, image);
    });

    let (weak, f, e) = (ui.as_weak(), frame, editor.clone());

    ui.on_reset_edit(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };

        let mut state = e.borrow_mut();

        state.stroke = None;
        state.history.clear();

        if let Some(original) = &state.original {
            *f.borrow_mut() = Some(original.clone());
            show_frame(&ui, original);
        }

        clear_ink(&ui);
        ui.set_can_undo(false);
        ui.set_serial_next(1);
    });

    editor
}
