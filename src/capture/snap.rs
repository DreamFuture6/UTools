//! 在截图层显示前保存窗口 Z 序。UIA 从目标句柄向下查找，避免命中截图层本身。
use crate::Capture;
use slint::ComponentHandle;
use std::sync::{
    Arc, Weak,
    atomic::{AtomicUsize, Ordering::Relaxed},
    mpsc,
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT},
    Graphics::Dwm::*,
    System::{Com::*, WinRT::RO_INIT_MULTITHREADED},
    UI::{Accessibility::*, WindowsAndMessaging::*},
};

fn contains(r: RECT, p: POINT) -> bool {
    r.left <= p.x && p.x < r.right && r.top <= p.y && p.y < r.bottom
}

fn clip(r: RECT, bounds: RECT) -> RECT {
    RECT {
        left: r.left.max(bounds.left),
        top: r.top.max(bounds.top),
        right: r.right.min(bounds.right),
        bottom: r.bottom.min(bounds.bottom),
    }
}

unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> windows_core::BOOL {
    unsafe {
        let mut cloaked = 0u32;
        if IsWindowVisible(hwnd).as_bool()
            && !IsIconic(hwnd).as_bool()
            && GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0 == 0
            && hwnd != GetShellWindow()
        {
            let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
            let mut r = RECT::default();
            if cloaked == 0
                && (DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_EXTENDED_FRAME_BOUNDS,
                    (&raw mut r).cast(),
                    size_of::<RECT>() as u32,
                )
                .is_ok()
                    || GetWindowRect(hwnd, &mut r).is_ok())
            {
                (*(data.0 as *mut Vec<(isize, RECT)>)).push((hwnd.0 as isize, r));
            }
        }
    }
    true.into()
}

pub(super) struct Picker {
    windows: Vec<(isize, RECT)>,
    tx: Option<mpsc::Sender<Query>>,
    serial: AtomicUsize,
}

struct Query {
    picker: Weak<Picker>,
    ui: slint::Weak<Capture>,
    screen: RECT,
    target: isize,
    bounds: RECT,
    point: POINT,
    serial: usize,
}

// 只检查目标上方的窗口。整窗被遮挡时，仍可吸附其中完整可见的控件。
fn covered(windows: &[(isize, RECT)], target: isize, r: RECT) -> bool {
    windows
        .iter()
        .take_while(|(id, _)| *id != target)
        .any(|(_, rect)| {
            let overlap = clip(*rect, r);
            overlap.left < overlap.right && overlap.top < overlap.bottom
        })
}

fn preview(ui: &Capture, picker: &Picker, target: isize, screen: RECT, r: RECT) {
    let r = clip(r, screen);
    if covered(&picker.windows, target, r) {
        return ui.invoke_preview(0., 0., 0., 0.);
    }
    let x = |v| (v - screen.left) as f32 / (screen.right - screen.left) as f32;
    let y = |v| (v - screen.top) as f32 / (screen.bottom - screen.top) as f32;
    ui.invoke_preview(x(r.left), y(r.top), x(r.right), y(r.bottom));
}

impl Picker {
    pub fn new(elements: bool) -> Arc<Self> {
        let mut windows = Vec::new();
        unsafe {
            let _ = EnumWindows(Some(collect), LPARAM(&raw mut windows as isize));
        }
        let tx = elements.then(|| {
            let (tx, rx) = mpsc::channel();
            let _ = std::thread::Builder::new().spawn(move || {
                if let Err(_e) = inspect(rx) {
                    debug_log!("控件吸附不可用：{_e}");
                }
            });
            tx
        });
        Arc::new(Self {
            windows,
            tx,
            serial: AtomicUsize::new(0),
        })
    }

    pub fn bind(self: &Arc<Self>, ui: &Capture, left: i32, top: i32, w: u32, h: u32) {
        let screen = RECT {
            left,
            top,
            right: left + w as i32,
            bottom: top + h as i32,
        };
        let picker = self.clone();
        let weak = ui.as_weak();
        let last = std::cell::Cell::new(0);
        ui.on_probe(move |u, v| {
            let Some(ui) = weak.upgrade() else { return };
            let serial = picker.serial.fetch_add(1, Relaxed) + 1;
            let point = POINT {
                x: left + (u * w as f32).round() as i32,
                y: top + (v * h as f32).round() as i32,
            };
            let Some(&(target, r)) = picker.windows.iter().find(|(_, r)| contains(*r, point))
            else {
                last.set(0);
                ui.invoke_preview(0., 0., 0., 0.);
                return;
            };
            // 窗口立即可选，控件查询只细化当前鼠标下的区域。
            if last.replace(target) != target || !ui.get_over_preview() {
                preview(&ui, &picker, target, screen, r);
            }
            let Some(tx) = &picker.tx else { return };
            let _ = tx.send(Query {
                picker: Arc::downgrade(&picker),
                ui: weak.clone(),
                screen,
                target,
                bounds: r,
                point,
                serial,
            });
        });
    }
}

// 只缓存当前窗口内鼠标经过的分支，按钮和输入框保留整个控件的边界。
struct Node {
    rect: RECT,
    element: IUIAutomationElement,
    children: Option<Vec<Node>>,
}

impl Node {
    fn hit(&mut self, pt: POINT, cache: &IUIAutomationCacheRequest, depth: u8) -> RECT {
        if depth == 0 {
            return self.rect;
        }
        let children = self.children.get_or_insert_with(|| unsafe {
            let Ok(list) = self
                .element
                .BuildUpdatedCache(cache)
                .and_then(|e| e.GetCachedChildren())
            else {
                return Vec::new();
            };
            (0..list.Length().unwrap_or_default())
                .filter_map(|i| {
                    let element = list.GetElement(i).ok()?;
                    let rect = clip(element.CachedBoundingRectangle().ok()?, self.rect);
                    if rect.left >= rect.right || rect.top >= rect.bottom {
                        return None;
                    }
                    let leaf = [
                        UIA_ButtonControlTypeId,
                        UIA_EditControlTypeId,
                        UIA_ComboBoxControlTypeId,
                        UIA_CheckBoxControlTypeId,
                        UIA_RadioButtonControlTypeId,
                        UIA_HyperlinkControlTypeId,
                    ]
                    .contains(&element.CachedControlType().ok()?);
                    Some(Node {
                        rect,
                        element,
                        children: leaf.then(Vec::new),
                    })
                })
                .collect()
        });
        // 浏览器的合成层可能与网页树重叠，取命中分支中最小的可见区域。
        children
            .iter_mut()
            .filter(|c| contains(c.rect, pt))
            .map(|c| c.hit(pt, cache, depth - 1))
            .min_by_key(|r| i64::from(r.right - r.left) * i64::from(r.bottom - r.top))
            .unwrap_or(self.rect)
    }
}

fn inspect(rx: mpsc::Receiver<Query>) -> crate::Result<()> {
    let _runtime = crate::utils::WinRt::new(RO_INIT_MULTITHREADED)?;
    unsafe {
        let automation: IUIAutomation2 =
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        automation.SetConnectionTimeout(300)?;
        automation.SetTransactionTimeout(300)?;
        let cache = automation.CreateCacheRequest()?;
        cache.SetTreeScope(TreeScope_Children)?;
        cache.AddProperty(UIA_BoundingRectanglePropertyId)?;
        cache.AddProperty(UIA_ControlTypePropertyId)?;
        let mut current = 0;
        let mut root = None;
        while let Ok(first) = rx.recv() {
            let q = rx.try_iter().last().unwrap_or(first);
            if q.picker.strong_count() == 0 {
                break;
            }
            if current != q.target {
                current = q.target;
                root = automation
                    .ElementFromHandle(HWND(current as _))
                    .ok()
                    .map(|element| Node {
                        rect: q.bounds,
                        element,
                        children: None,
                    });
            }
            if let Some(root) = &mut root {
                let r = root.hit(q.point, &cache, 32);
                let _ = q.ui.upgrade_in_event_loop(move |ui| {
                    if let Some(picker) = q.picker.upgrade()
                        && picker.serial.load(Relaxed) == q.serial
                    {
                        preview(&ui, &picker, q.target, q.screen, r);
                    }
                });
            }
        }
    }
    Ok(())
}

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
