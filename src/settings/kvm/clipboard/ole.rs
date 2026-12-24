//! OLE 延迟呈现。只在剪贴板变化时唤醒，所有 COM 对象都在独立 STA 上创建。
use super::{BLOCK, Hub, Item, Kind, Local, MAX_ITEMS, Offer, Origin, Request, Source};
use crate::Result as AppResult;
use std::{
    cell::Cell,
    ffi::{OsString, c_void},
    mem::ManuallyDrop,
    os::windows::ffi::OsStringExt,
    path::{Component, PathBuf, Prefix},
    ptr::{null_mut, write_unaligned},
    sync::{Arc, LazyLock, atomic::Ordering::Relaxed},
    thread,
    time::Duration,
};
use windows::Win32::{
    Foundation::*,
    System::{Com::*, DataExchange::*, Memory::*, Ole::*},
    UI::{
        Shell::{
            CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, CFSTR_PREFERREDDROPEFFECT, FD_ATTRIBUTES,
            FD_FILESIZE, FD_PROGRESSUI, FD_UNICODE, FILEDESCRIPTORW, SHCreateStdEnumFmtEtc,
        },
        WindowsAndMessaging::*,
    },
};
use windows_core::{BOOL, HRESULT, Interface, Ref, Result, implement, w};
use windows_sys::Win32::{
    System::{Ole::OleIsCurrentClipboard as is_current, Threading::GetCurrentThreadId},
    UI::Shell::DragQueryFileW,
};

struct Formats {
    text: [(Kind, u16); 3],
    group: u16,
    contents: u16,
    effect: u16,
    marker: u16,
    exclude: u16,
    history: u16,
}
static FORMATS: LazyLock<Formats> = LazyLock::new(|| unsafe {
    let register = |s| RegisterClipboardFormatW(s) as u16;
    Formats {
        text: [
            (Kind::Html, register(w!("HTML Format"))),
            (Kind::Rtf, register(w!("Rich Text Format"))),
            (Kind::Text, CF_UNICODETEXT.0),
        ],
        group: register(CFSTR_FILEDESCRIPTORW),
        contents: register(CFSTR_FILECONTENTS),
        effect: register(CFSTR_PREFERREDDROPEFFECT),
        marker: register(w!("ZhuoQue.KVM.Clipboard.1")),
        exclude: register(w!("ExcludeClipboardContentFromMonitorProcessing")),
        history: register(w!("CanIncludeInClipboardHistory")),
    }
});

fn available(format: u16) -> bool {
    format != 0 && unsafe { IsClipboardFormatAvailable(format.into()).is_ok() }
}

fn opened<T>(read: impl FnOnce() -> AppResult<T>) -> AppResult<T> {
    for _ in 0..6 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            let result = read();
            unsafe {
                CloseClipboard()?;
            }
            return result;
        }
        thread::sleep(Duration::from_millis(5));
    }
    Err("剪贴板正被占用".into())
}

fn memory<T>(format: u16, read: impl FnOnce(&[u8]) -> AppResult<T>) -> AppResult<T> {
    unsafe {
        let mem = HGLOBAL(GetClipboardData(format.into())?.0);
        let n = GlobalSize(mem);
        let p = GlobalLock(mem);
        if p.is_null() {
            return Err("无法读取剪贴板".into());
        }
        let result = read(std::slice::from_raw_parts(p.cast(), n));
        let _ = GlobalUnlock(mem);
        result
    }
}

pub(super) fn read_text(
    sequence: u32,
    item: &Item,
    offset: usize,
    buf: &mut [u8],
) -> AppResult<()> {
    opened(|| {
        if unsafe { GetClipboardSequenceNumber() } != sequence {
            return Err("剪贴板已被替换".into());
        }
        let &(_, format) = FORMATS
            .text
            .iter()
            .find(|(kind, _)| *kind == item.kind)
            .ok_or("剪贴板格式无效")?;
        memory(format, |bytes| {
            let chunk = bytes
                .get(offset..offset + buf.len())
                .ok_or("剪贴板长度已改变")?;
            buf.copy_from_slice(chunk);
            Ok(())
        })
    })
}

fn local(hub: &Hub) -> AppResult<Option<Arc<Source>>> {
    let mut paths = Vec::new();
    let mut items = Vec::new();
    let mut remaining = hub.limit;
    let sequence = opened(|| {
        if available(FORMATS.marker)
            || available(FORMATS.exclude)
            || (available(FORMATS.history)
                && memory(FORMATS.history, |b| Ok(b.starts_with(&[0; 4])))?)
        {
            return Ok(0);
        }
        if available(CF_HDROP.0) {
            unsafe {
                let handle = GetClipboardData(CF_HDROP.0.into())?;
                let count = DragQueryFileW(handle.0, u32::MAX, null_mut(), 0);
                if count > MAX_ITEMS as u32 {
                    return Err("文件太多".into());
                }
                for i in 0..count {
                    let n = DragQueryFileW(handle.0, i, null_mut(), 0);
                    if n == 0 || n > 32767 {
                        return Err("无效的文件路径".into());
                    }
                    let mut wide = vec![0; n as usize + 1];
                    if DragQueryFileW(handle.0, i, wide.as_mut_ptr(), n + 1) != n {
                        return Err("无法读取路径".into());
                    }
                    paths.push(PathBuf::from(OsString::from_wide(&wide[..n as usize])));
                }
            }
        } else {
            for (kind, format) in FORMATS.text {
                if available(format) {
                    // 只取有效长度，不复制 HGLOBAL 容量中的尾部填充字节。
                    let size = memory(format, |data| {
                        let within = &data[..remaining.min(data.len() as u64) as usize];
                        let end = if kind == Kind::Text {
                            within
                                .as_chunks::<2>()
                                .0
                                .iter()
                                .position(|&s| s == [0, 0])
                                .map(|i| (i + 1) * 2)
                        } else {
                            within.iter().position(|&b| b == 0).map(|i| i + 1)
                        };
                        Ok(end.unwrap_or(data.len()) as u64)
                    })?;
                    remaining = remaining.checked_sub(size).ok_or("超过剪贴板同步上限")?;
                    items.push(Item {
                        kind,
                        size,
                        name: String::new(),
                    });
                }
            }
        }
        Ok(unsafe { GetClipboardSequenceNumber() })
    })?;
    if sequence == 0 {
        return Ok(None);
    }
    let mut source = Local {
        sequence,
        files: Vec::new(),
        open: Default::default(),
    };
    for path in paths {
        if !path.is_absolute()
            || !matches!(path.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_)))
        {
            return Err("只同步本地文件".into());
        }
        source.collect(
            &path,
            path.parent().ok_or("不支持复制整个驱动器")?,
            &mut items,
            &mut remaining,
        )?;
    }
    if unsafe { GetClipboardSequenceNumber() } != sequence {
        return Ok(None);
    }
    let offer = Offer {
        id: getrandom::u64()?,
        items,
    };
    Ok(hub.source(offer, Origin::Local(source)))
}

pub(super) fn wake(hub: &Hub) {
    let id = hub.thread.load(Relaxed);
    if id != 0 {
        unsafe {
            let _ = PostThreadMessageW(id, WM_APP, WPARAM(0), LPARAM(0));
        }
    }
}

fn usable(source: &Source) -> bool {
    match &source.origin {
        Origin::Local(_) => true,
        Origin::Remote(w) => w.upgrade().is_some_and(|p| !p.closed.load(Relaxed)),
    }
}

fn clear(data: &mut Option<IDataObject>) {
    // 只撤销仍属本会话的延迟对象，绝不清空用户后来复制的内容。
    if let Some(object) = data.take()
        && unsafe { is_current(object.as_raw()) } == S_OK.0
    {
        unsafe {
            let _ = OleSetClipboard(None);
        }
    }
}

pub(super) fn run(hub: &Arc<Hub>) -> AppResult<()> {
    unsafe {
        OleInitialize(None)?;
    }
    let result = message_loop(hub);
    unsafe {
        OleUninitialize();
    }
    result
}

fn message_loop(hub: &Arc<Hub>) -> AppResult<()> {
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            None,
            Default::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )?
    };
    unsafe {
        AddClipboardFormatListener(hwnd)?;
    }
    let mut sequence = unsafe { GetClipboardSequenceNumber() };
    let mut installed = None;
    hub.thread.store(unsafe { GetCurrentThreadId() }, Relaxed);
    wake(hub);
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 && !hub.stopped.load(Relaxed) {
        match msg.message {
            WM_CLIPBOARDUPDATE if msg.hwnd == hwnd => {
                let next = unsafe { GetClipboardSequenceNumber() };
                if next == sequence || available(FORMATS.marker) {
                    continue;
                }
                sequence = next;
                installed.take();
                hub.current.lock().unwrap().take();
                if let Ok(Some(source)) = local(hub) {
                    sequence = unsafe { GetClipboardSequenceNumber() };
                    let _ = hub.publish(source);
                }
            }
            WM_APP if msg.hwnd.0.is_null() => {
                let expired = hub
                    .current
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|s| !usable(s));
                if expired {
                    hub.current.lock().unwrap().take();
                    clear(&mut installed);
                }
                let Some(source) = hub.incoming.lock().unwrap().take() else {
                    continue;
                };
                if !usable(&source)
                    || hub
                        .current
                        .lock()
                        .unwrap()
                        .as_ref()
                        .is_some_and(|s| s.offer.id == source.offer.id)
                {
                    continue;
                }
                let object: IDataObject = Data {
                    source: source.clone(),
                }
                .into();
                for _ in 0..6 {
                    if unsafe { OleSetClipboard(&object) }.is_ok() {
                        sequence = unsafe { GetClipboardSequenceNumber() };
                        installed = Some(object);
                        let _ = hub.publish(source);
                        break;
                    }
                    thread::sleep(Duration::from_millis(5));
                }
            }
            _ => unsafe {
                DispatchMessageW(&msg);
            },
        }
    }
    hub.thread.store(0, Relaxed);
    unsafe {
        let _ = RemoveClipboardFormatListener(hwnd);
        let _ = DestroyWindow(hwnd);
    }
    clear(&mut installed);
    Ok(())
}

fn format(id: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: id,
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: if id == FORMATS.contents {
            TYMED_ISTREAM.0
        } else {
            TYMED_HGLOBAL.0
        } as u32,
        ..Default::default()
    }
}

fn global(size: usize, fill: impl FnOnce(&mut [u8]) -> Result<()>) -> Result<STGMEDIUM> {
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, size)?;
        let ptr = GlobalLock(mem);
        if ptr.is_null() {
            let _ = GlobalFree(Some(mem));
            return Err(E_OUTOFMEMORY.into());
        }
        let result = fill(std::slice::from_raw_parts_mut(ptr.cast(), size));
        let _ = GlobalUnlock(mem);
        if let Err(e) = result {
            let _ = GlobalFree(Some(mem));
            return Err(e);
        }
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: mem },
            ..Default::default()
        })
    }
}

fn descriptors(items: &[Item]) -> Result<STGMEDIUM> {
    // 文件夹和文件共用一张有序清单，资源管理器按 lindex 请求虚拟文件流。
    global(4 + items.len() * size_of::<FILEDESCRIPTORW>(), |buf| {
        buf[..4].copy_from_slice(&(items.len() as u32).to_le_bytes());
        let start = buf[4..].as_mut_ptr().cast::<FILEDESCRIPTORW>();
        for (i, item) in items.iter().enumerate() {
            let mut name = [0u16; 260];
            for (slot, c) in name.iter_mut().zip(item.name.encode_utf16()) {
                *slot = c;
            }
            let descriptor = FILEDESCRIPTORW {
                dwFlags: (FD_ATTRIBUTES.0 | FD_FILESIZE.0 | FD_PROGRESSUI.0 | FD_UNICODE.0) as u32,
                dwFileAttributes: if item.kind == Kind::Folder {
                    0x10
                } else {
                    0x80
                },
                cFileName: name,
                nFileSizeHigh: (item.size >> 32) as u32,
                nFileSizeLow: item.size as u32,
                ..Default::default()
            };
            unsafe {
                write_unaligned(start.add(i), descriptor);
            }
        }
        Ok(())
    })
}

#[implement(IDataObject)]
pub(super) struct Data {
    pub(super) source: Arc<Source>,
}

impl Data {
    fn formats(&self) -> Vec<FORMATETC> {
        let f = &*FORMATS;
        let items = &self.source.offer.items;
        let mut formats = Vec::with_capacity(5);
        if items[0].kind.is_path() {
            formats.extend([f.group, f.contents, f.effect].map(format));
        } else {
            formats.extend(
                f.text
                    .iter()
                    .filter(|(k, _)| items.iter().any(|item| item.kind == *k))
                    .map(|&(_, id)| format(id)),
            );
        }
        formats.extend([f.marker, f.exclude].map(format));
        formats
    }
}

impl IDataObject_Impl for Data_Impl {
    fn GetData(&self, p: *const FORMATETC) -> Result<STGMEDIUM> {
        self.QueryGetData(p).ok()?;
        let request = unsafe { &*p };
        let id = request.cfFormat;
        let f = &*FORMATS;
        let items = &self.source.offer.items;
        if id == f.group {
            return descriptors(items);
        }
        if id == f.contents {
            let index = request.lindex as usize;
            if !items.get(index).is_some_and(|v| v.kind == Kind::File) {
                return Err(DV_E_LINDEX.into());
            }
            let stream: IStream = Stream {
                source: self.source.clone(),
                index,
                position: Cell::new(0),
            }
            .into();
            return Ok(STGMEDIUM {
                tymed: TYMED_ISTREAM.0 as u32,
                u: STGMEDIUM_0 {
                    pstm: ManuallyDrop::new(Some(stream)),
                },
                ..Default::default()
            });
        }
        if id == f.marker || id == f.exclude || id == f.effect {
            return global(4, |buf| {
                buf[0] = 1;
                Ok(())
            });
        }
        let &(kind, _) = f
            .text
            .iter()
            .find(|(_, n)| *n == id)
            .ok_or(DV_E_FORMATETC)?;
        let index = items
            .iter()
            .position(|v| v.kind == kind)
            .ok_or(DV_E_FORMATETC)?;
        let n = usize::try_from(items[index].size).map_err(|_| E_OUTOFMEMORY)?;
        global(n.checked_add(2).ok_or(E_OUTOFMEMORY)?, |buf| {
            fill(&self.source, index, 0, &mut buf[..n])
        })
    }

    fn QueryGetData(&self, p: *const FORMATETC) -> HRESULT {
        let Some(q) = (unsafe { p.as_ref() }) else {
            return E_POINTER;
        };
        if self
            .formats()
            .iter()
            .any(|f| f.cfFormat == q.cfFormat && f.tymed & q.tymed != 0 && f.dwAspect == q.dwAspect)
        {
            S_OK
        } else {
            DV_E_FORMATETC
        }
    }

    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        unsafe { SHCreateStdEnumFmtEtc(&self.formats()) }
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        if let Some(f) = unsafe { out.as_mut() } {
            f.ptd = null_mut();
        }
        DATA_S_SAMEFORMATETC
    }
    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

// 文本写入请求方的 HGLOBAL，文件直接填充调用者的 Read 缓冲区。
fn fill(source: &Source, index: usize, mut offset: u64, buf: &mut [u8]) -> Result<()> {
    for part in buf.chunks_mut(BLOCK) {
        let req = Request {
            id: source.offer.id,
            item: index as u32,
            offset,
            len: part.len() as u32,
        };
        source.read(req, part).map_err(|_| STG_E_READFAULT)?;
        offset += part.len() as u64;
    }
    Ok(())
}

#[implement(IStream)]
struct Stream {
    source: Arc<Source>,
    index: usize,
    position: Cell<u64>,
}

impl Stream {
    fn size(&self) -> u64 {
        self.source.offer.items[self.index].size
    }
    fn read(&self, buf: &mut [u8]) -> Result<usize> {
        let offset = self.position.get();
        let n = self.size().saturating_sub(offset).min(buf.len() as u64) as usize;
        fill(&self.source, self.index, offset, &mut buf[..n])?;
        self.position.set(offset + n as u64);
        Ok(n)
    }
}

impl ISequentialStream_Impl for Stream_Impl {
    fn Read(&self, p: *mut c_void, cb: u32, count: *mut u32) -> HRESULT {
        if !count.is_null() {
            unsafe { *count = 0 };
        }
        if cb == 0 {
            return S_OK;
        }
        if p.is_null() {
            return E_POINTER;
        }
        let buf = unsafe { std::slice::from_raw_parts_mut(p.cast(), cb as usize) };
        match self.read(buf) {
            Ok(n) => {
                if !count.is_null() {
                    unsafe { *count = n as u32 };
                }
                if n == buf.len() { S_OK } else { S_FALSE }
            }
            Err(e) => e.code(),
        }
    }
    fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for Stream_Impl {
    fn Seek(&self, delta: i64, origin: STREAM_SEEK, out: *mut u64) -> Result<()> {
        let base = match origin {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => self.position.get(),
            STREAM_SEEK_END => self.size(),
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        let pos = base
            .checked_add_signed(delta)
            .ok_or(STG_E_INVALIDFUNCTION)?;
        self.position.set(pos);
        if !out.is_null() {
            unsafe { *out = pos };
        }
        Ok(())
    }
    fn Stat(&self, p: *mut STATSTG, _: &STATFLAG) -> Result<()> {
        if p.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            p.write(STATSTG {
                r#type: STGTY_STREAM.0 as u32,
                cbSize: self.size(),
                ..Default::default()
            });
        }
        Ok(())
    }
    fn CopyTo(&self, to: Ref<IStream>, cb: u64, read: *mut u64, written: *mut u64) -> Result<()> {
        let dest = to.as_ref().ok_or(E_POINTER)?;
        let mut buf = vec![0; BLOCK];
        let mut copied = 0;
        while copied < cb {
            let n = self.read(&mut buf[..(cb - copied).min(BLOCK as u64) as usize])?;
            if n == 0 {
                break;
            }
            let mut actual = 0;
            unsafe {
                dest.Write(buf.as_ptr().cast(), n as u32, Some(&mut actual))
                    .ok()?;
            }
            if actual != n as u32 {
                return Err(STG_E_WRITEFAULT.into());
            }
            copied += n as u64;
        }
        if !read.is_null() {
            unsafe { *read = copied };
        }
        if !written.is_null() {
            unsafe { *written = copied };
        }
        Ok(())
    }
    fn Clone(&self) -> Result<IStream> {
        Ok(Stream {
            source: self.source.clone(),
            index: self.index,
            position: self.position.clone(),
        }
        .into())
    }
    fn SetSize(&self, _: u64) -> Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }
    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }
    fn Revert(&self) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
}
