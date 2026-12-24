//! 剪贴板只公布清单。控制端保留源链路，按需转发指定条目的字节区间。
mod ole;
mod wire;

use crate::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, File},
    os::windows::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    },
    thread,
};
pub(super) use wire::Peer;

const BLOCK: usize = 60 * 1024;
const MAX_ITEMS: usize = 16384;
const MAX_LIST: usize = 4 * 1024 * 1024;
const REPARSE: u32 = 0x400; // FILE_ATTRIBUTE_REPARSE_POINT

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
enum Kind {
    Text,
    Rtf,
    Html,
    File,
    Folder,
}

impl Kind {
    fn is_path(self) -> bool {
        matches!(self, Self::File | Self::Folder)
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct Item {
    kind: Kind,
    size: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    name: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct Offer {
    id: u64,
    items: Vec<Item>,
}

#[derive(Deserialize, Serialize, Clone, Copy)]
struct Request {
    id: u64,
    item: u32,
    offset: u64,
    len: u32,
}

fn valid_name(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with([' ', '.'])
        || name.contains(['/', ':', '*', '?', '"', '<', '>', '|'])
        || name.chars().any(char::is_control)
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap()
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
    ) && !stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|n| matches!(n.as_bytes(), [b'0'..=b'9']) || matches!(n, "¹" | "²" | "³"))
}

impl Offer {
    // 独立核算各格式或整棵目录树的总字节数，不能信任发送端声明的合计。
    fn size(&self, limit: u64) -> Option<u64> {
        let paths = self.items.first()?.kind.is_path();
        if self.items.len() > MAX_ITEMS {
            return None;
        }
        let mut names = HashSet::new();
        let mut folders = HashSet::new();
        let mut formats = HashSet::new();
        let mut size = 0u64;
        for item in &self.items {
            size = size.checked_add(item.size)?;
            if size > limit || paths != item.kind.is_path() {
                return None;
            }
            if paths {
                let name = &item.name;
                let (parent, leaf) = name.rsplit_once('\\').unwrap_or(("", name));
                if name.starts_with('\\')
                    || !valid_name(leaf)
                    || name.encode_utf16().count() >= 260
                    || (!parent.is_empty() && !folders.contains(parent))
                    || !names.insert(name.to_lowercase())
                {
                    return None;
                }
                if item.kind == Kind::Folder {
                    if item.size != 0 {
                        return None;
                    }
                    folders.insert(name.as_str());
                }
            } else if !item.name.is_empty()
                || item.size == 0
                || !formats.insert(item.kind)
                || (item.kind == Kind::Text && item.size % 2 != 0)
            {
                return None;
            }
        }
        Some(size)
    }
}

// 绝对路径和文件句柄仅留在源机。读取请求只能引用当次复制的条目编号。
struct Local {
    sequence: u32,
    files: Vec<(PathBuf, u64)>,
    open: Mutex<Option<(usize, File)>>,
}

impl Local {
    fn collect(
        &mut self,
        path: &Path,
        base: &Path,
        items: &mut Vec<Item>,
        remaining: &mut u64,
    ) -> Result<()> {
        let name = path.strip_prefix(base)?.to_str().ok_or("文件名无效")?;
        if items.len() >= MAX_ITEMS || name.encode_utf16().count() >= 260 {
            return Err("超出虚拟文件描述范围".into());
        }
        let meta = fs::symlink_metadata(path)?;
        if meta.file_attributes() & REPARSE != 0 {
            return Err("不跟随重解析点".into());
        }
        let (kind, size) = if meta.is_dir() {
            (Kind::Folder, 0)
        } else {
            (Kind::File, meta.len())
        };
        *remaining = remaining.checked_sub(size).ok_or("超过剪贴板同步上限")?;
        items.push(Item {
            kind,
            size,
            name: name.into(),
        });
        self.files.push((path.to_owned(), meta.last_write_time()));
        if meta.is_dir() {
            for entry in fs::read_dir(path)? {
                self.collect(&entry?.path(), base, items, remaining)?;
            }
        }
        Ok(())
    }

    fn read(&self, index: usize, item: &Item, offset: u64, buf: &mut [u8]) -> Result<()> {
        if !item.kind.is_path() {
            return ole::read_text(self.sequence, item, offset as usize, buf);
        }
        let (path, modified) = &self.files[index];
        let mut open = self.open.lock().unwrap();
        if !matches!(&*open, Some((i,_)) if *i==index) {
            let file = File::options()
                .read(true)
                .custom_flags(0x00200000)
                .open(path)?; // FILE_FLAG_OPEN_REPARSE_POINT
            let meta = file.metadata()?;
            if meta.file_attributes() & REPARSE != 0
                || meta.len() != item.size
                || meta.last_write_time() != *modified
            {
                return Err("源文件已改变".into());
            }
            *open = Some((index, file));
        }
        let file = &open.as_ref().unwrap().1;
        let mut done = 0;
        while done < buf.len() {
            let n = file.seek_read(&mut buf[done..], offset + done as u64)?;
            if n == 0 {
                return Err("源文件已截断".into());
            }
            done += n;
        }
        if offset + done as u64 == item.size {
            open.take();
        }
        Ok(())
    }
}

enum Origin {
    Local(Local),
    Remote(Weak<Peer>),
}

struct Source {
    offer: Offer,
    origin: Origin,
}

impl Source {
    fn originates_at(&self, p: &Arc<Peer>) -> bool {
        matches!(&self.origin,Origin::Remote(w) if w.as_ptr()==Arc::as_ptr(p))
    }

    fn read(&self, r: Request, buf: &mut [u8]) -> Result<()> {
        let index = r.item as usize;
        let item = self.offer.items.get(index).ok_or("剪贴板条目不存在")?;
        if self.offer.id != r.id
            || item.kind == Kind::Folder
            || r.len as usize != buf.len()
            || buf.is_empty()
            || buf.len() > BLOCK
            || r.offset
                .checked_add(u64::from(r.len))
                .is_none_or(|n| n > item.size)
        {
            return Err("无效的剪贴板范围".into());
        }
        match &self.origin {
            Origin::Local(local) => local.read(index, item, r.offset, buf),
            Origin::Remote(w) => w.upgrade().ok_or("源设备已断开")?.fetch(r, buf),
        }
    }
}

struct Hub {
    controller: bool,
    limit: u64,
    peers: Mutex<Vec<Weak<Peer>>>,
    current: Mutex<Option<Arc<Source>>>,
    incoming: Mutex<Option<Arc<Source>>>,
    thread: AtomicU32,
    stopped: AtomicBool,
}

impl Hub {
    fn new(controller: bool, mb: u16) -> Arc<Self> {
        let mb = if controller {
            mb.clamp(16, 10240)
        } else {
            10240
        };
        Arc::new(Self {
            controller,
            limit: u64::from(mb) << 20,
            peers: Mutex::default(),
            current: Mutex::default(),
            incoming: Mutex::default(),
            thread: AtomicU32::default(),
            stopped: AtomicBool::default(),
        })
    }

    // 会话期间上限不变，本机和远端清单都在这里校验一次。
    fn source(&self, offer: Offer, origin: Origin) -> Option<Arc<Source>> {
        offer.size(self.limit)?;
        Some(Arc::new(Source { offer, origin }))
    }

    fn receive(&self, peer: &Arc<Peer>, offer: Offer) {
        if let Some(source) = self.source(offer, Origin::Remote(Arc::downgrade(peer)))
            && self.incoming.lock().unwrap().replace(source).is_none()
        {
            ole::wake(self);
        }
    }

    fn publish(&self, source: Arc<Source>) -> Result<()> {
        let send = self.controller || matches!(source.origin, Origin::Local(_));
        let bytes = if send {
            serde_json::to_vec(&source.offer)?
        } else {
            Vec::new()
        };
        if bytes.len() > MAX_LIST {
            return Err("剪贴板清单超限".into());
        }
        self.current.lock().unwrap().replace(source.clone());
        if send {
            let peers = self.peers.lock().unwrap().clone();
            for peer in peers.iter().filter_map(Weak::upgrade) {
                if !source.originates_at(&peer) && peer.announce(&bytes).is_err() {
                    peer.close();
                }
            }
        }
        Ok(())
    }

    fn serve(&self, peer: &Arc<Peer>, request: Request, buf: &mut [u8]) -> Result<()> {
        let source = self.current.lock().unwrap().clone().ok_or("剪贴板已更新")?;
        if source.originates_at(peer)
            || (!self.controller && !matches!(source.origin, Origin::Local(_)))
        {
            return Err("不能回读此剪贴板".into());
        }
        source.read(request, buf)
    }
}

pub(super) struct Service(Arc<Hub>);

impl Service {
    pub fn new(controller: bool, mb: u16) -> Self {
        let hub = Hub::new(controller, mb);
        let worker = hub.clone();
        if let Err(e) = thread::Builder::new()
            .name("kvm-clipboard".into())
            .spawn(move || {
                if let Err(e) = ole::run(&worker) {
                    crate::utils::notify("剪贴板同步不可用", &e.to_string());
                }
            })
        {
            crate::utils::notify("剪贴板同步不可用", &e.to_string());
        }
        Self(hub)
    }

    pub fn attach(&self, peer: &Arc<Peer>) {
        let mut peers = self.0.peers.lock().unwrap();
        peers.retain(|p| p.strong_count() > 0);
        peers.push(Arc::downgrade(peer));
        let hub = self.0.clone();
        let link = peer.clone();
        if let Err(e) = thread::Builder::new()
            .name("kvm-data".into())
            .spawn(move || {
                let _ = link.listen(&hub);
                link.close();
                ole::wake(&hub);
            })
        {
            peer.close();
            crate::utils::notify("剪贴板连接失败", &e.to_string());
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.0.stopped.store(true, Relaxed);
        ole::wake(&self.0);
    }
}

#[cfg(test)]
#[path = "tests/clipboard.rs"]
mod tests;
