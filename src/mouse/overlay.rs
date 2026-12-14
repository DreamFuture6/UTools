use super::*;
use std::sync::atomic::{AtomicU32, Ordering};
use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, PixmapMut, Transform};

pub(super) static COLOR: AtomicU32 = AtomicU32::new(0xff7700);

pub(super) struct Frame {
    screen: RECT,
    config: Arc<Config>,
    path: Vec<Point>,
    name: Option<String>,
}

impl Frame {
    pub fn new(stroke: &Stroke) -> Self {
        Self {
            screen: stroke.screen,
            config: stroke.config.clone(),
            path: stroke.points.clone(),
            name: stroke.action().map(|a| a.name.clone()),
        }
    }
}

// 两个穿透鼠标的透明图层分别紧贴轨迹和文字，不截取桌面，也不分配整屏画布。
struct Layer {
    hwnd: HWND,
    dc: HDC,
    bitmap: HBITMAP,
    bits: *mut u8,
    bounds: RECT,
}

impl Layer {
    fn new() -> Self {
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT,
                w!("STATIC"),
                null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            Self {
                hwnd,
                dc: CreateCompatibleDC(null_mut()),
                bitmap: null_mut(),
                bits: null_mut(),
                bounds: RECT::default(),
            }
        }
    }

    fn resize(&mut self, r: RECT) -> bool {
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if self.hwnd.is_null() || self.dc.is_null() || w <= 0 || h <= 0 {
            return false;
        }
        if w != self.bounds.right - self.bounds.left || h != self.bounds.bottom - self.bounds.top {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            unsafe {
                let mut bits = null_mut();
                let bitmap =
                    CreateDIBSection(self.dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
                if bitmap.is_null() {
                    return false;
                }
                if SelectObject(self.dc, bitmap).is_null() {
                    DeleteObject(bitmap);
                    return false;
                }
                if !self.bitmap.is_null() {
                    DeleteObject(self.bitmap);
                }
                self.bitmap = bitmap;
                self.bits = bits.cast();
            }
        }
        self.bounds = r;
        true
    }

    // DIB 自顶向下存储，直接在需要刷新的行中绘制预乘 BGRA 像素。
    fn rows(&mut self, top: i32, bottom: i32) -> &mut [u8] {
        let r = self.bounds;
        let stride = (r.right - r.left) as usize * 4;
        let len = (r.bottom - r.top) as usize * stride;
        let pixels = unsafe { std::slice::from_raw_parts_mut(self.bits, len) };
        &mut pixels[(top - r.top) as usize * stride..(bottom - r.top) as usize * stride]
    }

    fn present(&self, mut dirty: RECT) -> bool {
        let r = self.bounds;
        unsafe {
            OffsetRect(&mut dirty, -r.left, -r.top);
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let ok = UpdateLayeredWindowIndirect(
                self.hwnd,
                &UPDATELAYEREDWINDOWINFO {
                    cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
                    pptDst: &POINT {
                        x: r.left,
                        y: r.top,
                    },
                    psize: &SIZE {
                        cx: r.right - r.left,
                        cy: r.bottom - r.top,
                    },
                    hdcSrc: self.dc,
                    pptSrc: &POINT::default(),
                    pblend: &blend,
                    dwFlags: ULW_ALPHA,
                    prcDirty: &dirty,
                    ..Default::default()
                },
            );
            if ok != 0 && IsWindowVisible(self.hwnd) == 0 {
                ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
            ok != 0
        }
    }
}

impl Drop for Layer {
    fn drop(&mut self) {
        unsafe {
            if !self.hwnd.is_null() {
                DestroyWindow(self.hwnd);
            }
            DeleteDC(self.dc);
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
        }
    }
}

pub(super) struct Overlay {
    trail: Layer,
    label: Layer,
    font: HFONT,
    color: [u8; 3],
    drawn: usize,
    name: Option<String>,
}

impl Overlay {
    pub fn new(frame: &Frame) -> Self {
        let [r, g, b, _] = COLOR.load(Ordering::Relaxed).to_le_bytes();
        let font = unsafe {
            CreateFontW(
                -frame.config.font,
                0,
                0,
                0,
                FW_SEMIBOLD as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                0,
                0,
                ANTIALIASED_QUALITY as u32,
                0,
                w!("Microsoft YaHei UI"),
            )
        };
        Self {
            trail: Layer::new(),
            label: Layer::new(),
            font,
            color: [b, g, r],
            drawn: 0,
            name: None,
        }
    }

    pub fn paint(&mut self, frame: &Frame) {
        self.paint_trail(frame);
        if self.label.bitmap.is_null() || self.name != frame.name {
            self.paint_label(frame);
            self.name.clone_from(&frame.name);
        }
    }

    fn paint_trail(&mut self, frame: &Frame) {
        let path = &frame.path;
        let width = frame.config.width;
        let arrow = frame.config.arrow;
        // 轨迹只追加，更新范围从上一帧的箭头延伸到最新采样点。
        let start = self.drawn.saturating_sub(1);
        let (x, y) = path[start];
        let mut dirty = RECT {
            left: x as i32,
            top: y as i32,
            right: x as i32 + 1,
            bottom: y as i32 + 1,
        };
        for &(x, y) in &path[start + 1..] {
            dirty.left = dirty.left.min(x as i32);
            dirty.top = dirty.top.min(y as i32);
            dirty.right = dirty.right.max(x as i32 + 1);
            dirty.bottom = dirty.bottom.max(y as i32 + 1);
        }
        let margin = if arrow { 12 + 2 * width } else { width + 2 };
        let old = self.trail.bounds;
        let resize;
        unsafe {
            InflateRect(&mut dirty, margin, margin);
            let area = dirty;
            if IntersectRect(&mut dirty, &area, &frame.screen) == 0 {
                return;
            }
            resize = dirty.left < old.left
                || dirty.top < old.top
                || dirty.right > old.right
                || dirty.bottom > old.bottom;
            if resize {
                let mut expanded = dirty;
                InflateRect(&mut expanded, 96, 96);
                let mut area = RECT::default();
                UnionRect(&mut area, &expanded, &old);
                IntersectRect(&mut dirty, &area, &frame.screen);
            }
        }
        // 移动可见的分层窗口时系统可能先在新位置合成旧图。扩容时先绘好新层。
        let mut replacement = (resize && self.drawn != 0).then(Layer::new);
        let trail = replacement.as_mut().unwrap_or(&mut self.trail);
        if resize && !trail.resize(dirty) {
            return;
        }
        let r = trail.bounds;
        let rows = trail.rows(dirty.top, dirty.bottom);
        rows.fill(0);
        let mut canvas = PixmapMut::from_bytes(
            rows,
            (r.right - r.left) as u32,
            (dirty.bottom - dirty.top) as u32,
        )
        .unwrap();
        let mut paint = Paint::default();
        let [b, g, red] = self.color;
        paint.set_color_rgba8(b, g, red, 255);
        let shift = (width % 2) as f32 * 0.5;
        let tr = Transform::from_translate(shift - r.left as f32, shift - dirty.top as f32);
        let (x, y) = path[0];
        let mut line = PathBuilder::new();
        line.move_to(x, y);
        for &(a, b) in &path[1..] {
            line.line_to(a, b);
        }
        let pen = tiny_skia::Stroke {
            width: width as f32,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        if let Some(line) = line.finish() {
            canvas.stroke_path(&line, &paint, &pen, tr, None);
        }
        if arrow {
            let [a, b, c] = recognizer::arrow(path, (10 + 2 * width) as f32);
            let mut marks = PathBuilder::new();
            marks.push_circle(x, y, 2. + width as f32);
            marks.move_to(a.0, a.1);
            marks.line_to(b.0, b.1);
            marks.line_to(c.0, c.1);
            marks.close();
            if let Some(marks) = marks.finish() {
                canvas.fill_path(&marks, &paint, FillRule::Winding, tr, None);
            }
        }
        if trail.present(dirty) {
            if let Some(layer) = replacement {
                self.trail = layer;
            }
            self.drawn = path.len();
        }
    }

    fn paint_label(&mut self, frame: &Frame) {
        let text: Vec<_> = frame
            .name
            .as_deref()
            .unwrap_or("手势无匹配")
            .encode_utf16()
            .collect();
        let n = text.len() as i32;
        let dc = self.label.dc;
        let mut size = SIZE::default();
        unsafe {
            let prev = SelectObject(dc, self.font);
            GetTextExtentPoint32W(dc, text.as_ptr(), n, &mut size);
            let s = frame.screen;
            let w = (size.cx + 2).min(s.right - s.left);
            let left = s.left + (s.right - s.left - w) / 2;
            let top = (s.bottom - frame.config.offset - size.cy).max(s.top);
            let area = RECT {
                left,
                top,
                right: left + w,
                bottom: top + size.cy,
            };
            if self.label.resize(area) {
                self.label.rows(area.top, area.bottom).fill(0);
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(dc, 0xffffff);
                let mut bounds = RECT {
                    left: 0,
                    top: 0,
                    right: w,
                    bottom: size.cy,
                };
                DrawTextW(
                    dc,
                    text.as_ptr(),
                    n,
                    &mut bounds,
                    DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
                );
                GdiFlush();
                // GDI 只提供字形灰度，用它作为透明度，字形之外完全透明。
                let color = if frame.name.is_some() {
                    self.color
                } else {
                    [166; 3]
                };
                let (pixels, _) = self.label.rows(area.top, area.bottom).as_chunks_mut::<4>();
                for pixel in pixels {
                    let a = pixel[0];
                    for i in 0..3 {
                        pixel[i] = ((color[i] as u16 * a as u16 + 127) / 255) as u8;
                    }
                    pixel[3] = a;
                }
                self.label.present(area);
            }
            SelectObject(dc, prev);
        }
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.font);
        }
    }
}
