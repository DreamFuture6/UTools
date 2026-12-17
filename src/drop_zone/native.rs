use super::{DropZone, Entry, Zone};
use slint::{ComponentHandle, winit_030::winit::window::Window};
use std::{
    cell::Cell,
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::Path,
    ptr::{null, null_mut},
    rc::{Rc, Weak},
};
use windows::Win32::{
    Foundation::{
        DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HGLOBAL, HWND, POINTL,
        S_OK,
    },
    System::{
        Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL},
        Memory::{GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
        Ole::*,
        SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS},
    },
    UI::Shell::{DROPFILES, SHCreateDataObject, SHDoDragDrop},
};
use windows_core::{Ref, Result, implement};
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows_sys::Win32::UI::{
    Input::KeyboardAndMouse::{GetAsyncKeyState, GetCapture, VK_LBUTTON},
    Shell::{DragQueryFileW, ShellExecuteW},
    WindowsAndMessaging::{
        GetCursorPos, IDC_SIZEALL, LoadCursorW, SendMessageW, SetCursor, SetPropW, WM_LBUTTONUP,
        WindowFromPoint,
    },
};

pub fn open(path: &Path) {
    let path = crate::utils::wide_path(path);
    unsafe {
        ShellExecuteW(null_mut(), null(), path.as_ptr(), null(), null(), 1);
    }
}

// winit 默认只逐个通知文件路径。替换当前窗口的接收器，在一次 Drop 中读取整组文件或文本。
pub fn register(window: &Window, ui: &DropZone, zone: &Rc<Zone>) -> crate::Result<()> {
    let hwnd = crate::utils::win32_handle(window)?;
    let target: IDropTarget = Target {
        ui: ui.as_weak(),
        zone: Rc::downgrade(zone),
        kind: Cell::new(0),
    }
    .into();
    unsafe {
        let _ = RevokeDragDrop(hwnd);
        RegisterDragDrop(hwnd, &target)?;
        SetPropW(hwnd.0, windows_sys::core::w!("UTools.DropZone"), hwnd.0);
    }
    let (zone, weak) = (zone.clone(), ui.as_weak());
    ui.on_drag_out(move |index| {
        let (zone, weak) = (zone.clone(), weak.clone());
        // 退出 Slint 的指针回调后再释放鼠标捕获。
        slint::Timer::single_shot(std::time::Duration::ZERO, move || {
            if let Some(ui) = weak.upgrade()
                && let Err(e) = drag_out(hwnd, &ui, &zone, index as usize)
            {
                crate::utils::notify("拖出失败", &e.to_string());
            }
        });
        true
    });
    Ok(())
}

fn format(kind: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: kind,
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
        ..Default::default()
    }
}

fn encode(entry: &Entry) -> (u16, Vec<u16>) {
    let (kind, mut words) = match entry {
        Entry::Text(text) => (CF_UNICODETEXT.0, text.encode_utf16().collect()),
        Entry::Files(paths) => {
            let mut words = Vec::new();
            for path in paths {
                words.extend(path.as_os_str().encode_wide().chain([0]));
            }
            (CF_HDROP.0, words)
        }
    };
    // 文本以单个 NUL 结束，文件列表中每个路径和列表本身各有一个 NUL。
    words.push(0);
    (kind, words)
}

fn data_object((kind, words): (u16, Vec<u16>)) -> Result<IDataObject> {
    let header = if kind == CF_HDROP.0 {
        size_of::<DROPFILES>()
    } else {
        0
    };
    unsafe {
        let data: IDataObject = SHCreateDataObject(None, None, None)?;
        let mem = GlobalAlloc(
            GMEM_MOVEABLE | GMEM_ZEROINIT,
            header + size_of_val(words.as_slice()),
        )?;
        let mut medium = STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: mem },
            ..Default::default()
        };
        let ptr = GlobalLock(mem).cast::<u8>();
        if ptr.is_null() {
            let error = windows_core::Error::from_thread();
            ReleaseStgMedium(&mut medium);
            return Err(error);
        }
        if header != 0 {
            ptr.cast::<DROPFILES>().write(DROPFILES {
                pFiles: header as u32,
                fWide: true.into(),
                ..Default::default()
            });
        }
        ptr.add(header)
            .cast::<u16>()
            .copy_from_nonoverlapping(words.as_ptr(), words.len());
        let _ = GlobalUnlock(mem);
        // SetData 成功后由 Shell 管理这块内存。
        if let Err(error) = data.SetData(&format(kind), &medium, true) {
            ReleaseStgMedium(&mut medium);
            return Err(error);
        }
        Ok(data)
    }
}

#[implement(IDropSource)]
struct Source(isize);

impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(
        &self,
        escape: windows_core::BOOL,
        keys: MODIFIERKEYS_FLAGS,
    ) -> windows_core::HRESULT {
        if escape.as_bool() {
            DRAGDROP_S_CANCEL
        } else if !keys.contains(MK_LBUTTON) {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _: DROPEFFECT) -> windows_core::HRESULT {
        // 回到拖拽区后仍使用移动光标，外部应用保留系统复制和禁止提示。
        let mut pt = Default::default();
        unsafe {
            if GetCursorPos(&mut pt) != 0 && WindowFromPoint(pt) as isize == self.0 {
                SetCursor(LoadCursorW(null_mut(), IDC_SIZEALL));
                return S_OK;
            }
        }
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

// 系统拖放期间只与本应用的前台线程共享鼠标输入，窗口仍可重绘并接收回拖。
fn system_drag(owner: u32, hwnd: isize, data: (u16, Vec<u16>)) -> Result<DROPEFFECT> {
    unsafe { OleInitialize(None)? };
    let result = data_object(data).and_then(|obj| unsafe {
        if GetAsyncKeyState(VK_LBUTTON as i32) >= 0 {
            return Ok(DROPEFFECT_NONE);
        }
        let thread = GetCurrentThreadId();
        if AttachThreadInput(thread, owner, 1) == 0 {
            return Err(windows_core::Error::from_thread());
        }
        let source: IDropSource = Source(hwnd).into();
        let result = SHDoDragDrop(None, &obj, &source, DROPEFFECT_COPY);
        AttachThreadInput(thread, owner, 0);
        result
    });
    unsafe { OleUninitialize() };
    result
}

fn drag_out(hwnd: HWND, ui: &DropZone, zone: &Zone, index: usize) -> crate::Result<()> {
    if unsafe { GetCapture() != hwnd.0 || GetAsyncKeyState(VK_LBUTTON as i32) >= 0 } {
        return Ok(());
    }
    // 系统会接管后续的鼠标事件，先让当前窗口结束按压并释放捕获。
    unsafe {
        SendMessageW(hwnd.0, WM_LBUTTONUP, 0, 0);
    }
    let mut grid = zone.grid.borrow_mut();
    let changed = grid.prune_at(index);
    let data = grid.0.get(index).and_then(Option::as_ref).map(encode);
    drop(grid);
    if changed {
        zone.refresh(ui);
    }
    if let Some(data) = data {
        let weak = ui.as_weak();
        let owner = unsafe { GetCurrentThreadId() };
        let hwnd = hwnd.0 as isize;
        std::thread::Builder::new().spawn(move || {
            let result = system_drag(owner, hwnd, data);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_outgoing(-1);
                ui.set_drag_index(-1);
                if let Err(e) = result {
                    crate::utils::notify("拖出失败", &e.to_string());
                }
            });
        })?;
        ui.set_outgoing(index as i32);
    }
    Ok(())
}

unsafe fn read_memory(mem: HGLOBAL, kind: u16) -> Option<Entry> {
    if kind == CF_HDROP.0 {
        let mut paths = Vec::new();
        let mut buf = Vec::new();
        for i in 0..unsafe { DragQueryFileW(mem.0, u32::MAX, null_mut(), 0) } {
            let n = unsafe { DragQueryFileW(mem.0, i, null_mut(), 0) } + 1;
            buf.resize(n as usize, 0);
            let len = unsafe { DragQueryFileW(mem.0, i, buf.as_mut_ptr(), n) };
            if len > 0 {
                paths.push(OsString::from_wide(&buf[..len as usize]).into());
            }
        }
        return (!paths.is_empty()).then_some(Entry::Files(paths));
    }
    unsafe {
        let size = GlobalSize(mem) / 2;
        let ptr = GlobalLock(mem).cast::<u16>();
        if ptr.is_null() {
            return None;
        }
        let words = std::slice::from_raw_parts(ptr, size);
        let text = String::from_utf16_lossy(words.split(|&c| c == 0).next().unwrap_or_default());
        let _ = GlobalUnlock(mem);
        (!text.is_empty()).then_some(Entry::Text(text))
    }
}

#[implement(IDropTarget)]
struct Target {
    ui: slint::Weak<DropZone>,
    zone: Weak<Zone>,
    kind: Cell<u16>,
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        self.kind.set(
            [CF_HDROP.0, CF_UNICODETEXT.0]
                .into_iter()
                .find(|&kind| {
                    // Shell 对不支持的格式也可能返回 S_FALSE。
                    data.as_ref()
                        .is_some_and(|obj| unsafe { obj.QueryGetData(&format(kind)) == S_OK })
                })
                .unwrap_or(0),
        );
        self.DragOver(keys, pt, effect)
    }

    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let copy = unsafe { (*effect).0 & DROPEFFECT_COPY.0 != 0 };
        unsafe {
            *effect = DROPEFFECT_NONE;
        }
        if !copy || self.kind.get() == 0 {
            return self.DragLeave();
        }
        if let Some(ui) = self.ui.upgrade()
            && super::hover(&ui, pt.x, pt.y, self.kind.get() == CF_HDROP.0) >= 0
        {
            unsafe { *effect = DROPEFFECT_COPY };
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_external(-1);
            ui.set_drag_index(-1);
        }
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        self.DragOver(keys, pt, effect)?;
        let Some(ui) = self.ui.upgrade() else {
            return Ok(());
        };
        if ui.get_drag_index() >= 0 {
            ui.invoke_finish_drag();
            return Ok(());
        }
        unsafe {
            *effect = DROPEFFECT_NONE;
        }
        let kind = self.kind.get();
        if let (Some(zone), Some(data)) = (self.zone.upgrade(), data.as_ref())
            && ui.get_external() >= 0
            && let Ok(mut medium) = unsafe { data.GetData(&format(kind)) }
        {
            let entry = unsafe { read_memory(medium.u.hGlobal, kind) };
            unsafe {
                ReleaseStgMedium(&mut medium);
            }
            if let Some(entry) = entry
                && zone.receive(&ui, entry)
            {
                unsafe {
                    *effect = DROPEFFECT_COPY;
                }
            }
        }
        self.DragLeave()
    }
}

#[test]
fn drag_data_round_trip() -> Result<()> {
    unsafe {
        OleInitialize(None)?;
    }
    for (kind, entry) in [
        (CF_UNICODETEXT, Entry::Text("中文 📝\r\nsecond line".into())),
        (CF_HDROP, Entry::Files(vec![r"C:\资料\表格 1.xlsx".into()])),
        (
            CF_HDROP,
            Entry::Files(vec![r"C:\a b.txt".into(), r"D:\图片\示例.png".into()]),
        ),
    ] {
        let data = data_object(encode(&entry))?;
        let format = format(kind.0);
        unsafe {
            assert_eq!(data.QueryGetData(&format), S_OK);
            let mut medium = data.GetData(&format)?;
            let decoded = read_memory(medium.u.hGlobal, kind.0);
            ReleaseStgMedium(&mut medium);
            assert_eq!(decoded, Some(entry));
        }
    }
    unsafe {
        OleUninitialize();
    }
    Ok(())
}
