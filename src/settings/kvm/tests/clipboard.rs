use super::super::link::tests::clipboard_pair;
use super::*;
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::{S_FALSE, S_OK},
    System::{
        Com::*,
        DataExchange::RegisterClipboardFormatW,
        Memory::{GlobalLock, GlobalUnlock},
        Ole::{CF_UNICODETEXT, OleInitialize, OleUninitialize, ReleaseStgMedium},
    },
    UI::Shell::{CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, FD_PROGRESSUI, FILEDESCRIPTORW},
};

fn item(kind: Kind, name: &str, size: u64) -> Item {
    Item {
        kind,
        name: name.into(),
        size,
    }
}
fn request(id: u64, item: u32, offset: u64, len: u32) -> Request {
    Request {
        id,
        item,
        offset,
        len,
    }
}

#[test]
fn validates_the_entire_offer_before_forwarding() {
    let mut offer = Offer {
        id: 1,
        items: vec![
            item(Kind::Text, "", 4),
            item(Kind::Rtf, "", 5),
            item(Kind::Html, "", 7),
        ],
    };
    assert_eq!(offer.size(16), Some(16));
    assert_eq!(offer.size(15), None);
    offer.items.push(item(Kind::Text, "", 2));
    assert_eq!(offer.size(20), None);
    for name in [
        "..",
        r"x\..\y",
        "/etc",
        "C:stream",
        "NUL.txt",
        "bad. ",
        "a/b",
        r"missing\leaf",
        "",
    ] {
        let bad = Offer {
            id: 1,
            items: vec![item(Kind::File, name, 0)],
        };
        assert_eq!(bad.size(100), None, "{name}");
    }
    let overflow = Offer {
        id: 2,
        items: vec![item(Kind::File, "x", u64::MAX), item(Kind::File, "y", 1)],
    };
    assert_eq!(overflow.size(u64::MAX), None);
    assert_eq!(Hub::new(true, 0).limit, 16 << 20);
    assert_eq!(Hub::new(true, u16::MAX).limit, 10240 << 20);
    assert_eq!(Hub::new(false, 16).limit, 10240 << 20);
}

fn receive(hub: &Hub) -> Arc<Source> {
    let start = Instant::now();
    loop {
        if let Some(source) = hub.incoming.lock().unwrap().take() {
            return source;
        }
        assert!(start.elapsed() < Duration::from_secs(4), "未收到清单");
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn encrypted_star_pulls_only_requested_blocks_and_never_echoes() -> Result<()> {
    let center = Service(Hub::new(true, 16));
    let left = Service(Hub::new(false, 1024));
    let right = Service(Hub::new(false, 1024));
    let (a, source) = clipboard_pair();
    let (b, dest) = clipboard_pair();
    for (hub, peer) in [
        (&center, &a),
        (&center, &b),
        (&left, &source),
        (&right, &dest),
    ] {
        hub.attach(peer);
    }
    let big = || Offer {
        id: 1,
        items: vec![item(Kind::File, "too.big", (16 << 20) + 1)],
    };
    center.0.receive(&a, big());
    assert!(center.0.incoming.lock().unwrap().is_none());
    assert!(center.0.current.lock().unwrap().is_none());

    let many = Offer {
        id: 21,
        items: (0..1500)
            .map(|i| item(Kind::File, &format!("资料{i}.bin"), 1))
            .collect(),
    };
    let bytes = serde_json::to_vec(&many)?;
    assert!(bytes.len() > BLOCK);
    source.announce(&bytes)?;
    assert_eq!(receive(&center.0).offer.items.len(), 1500);

    let tmp = tempfile::tempdir()?;
    let folder = tmp.path().join("目录");
    fs::create_dir_all(folder.join("空文件夹"))?;
    let bytes: Vec<_> = (0..BLOCK * 4 + 11).map(|n| (n % 251) as u8).collect();
    fs::write(folder.join("测试.bin"), &bytes)?;
    let mut files = Local {
        sequence: 1,
        files: vec![],
        open: Mutex::default(),
    };
    let mut offer = Offer {
        id: 42,
        items: Vec::new(),
    };
    let mut remaining = left.0.limit;
    files.collect(&folder, tmp.path(), &mut offer.items, &mut remaining)?;
    assert_eq!(offer.items.len(), 3);
    let index = offer
        .items
        .iter()
        .position(|v| v.kind == Kind::File)
        .unwrap() as u32;
    assert_eq!(offer.items[index as usize].name, r"目录\测试.bin");
    let local = left.0.source(offer, Origin::Local(files)).unwrap();
    left.0.publish(local.clone())?;
    let at_center = receive(&center.0);
    center.0.publish(at_center.clone())?;
    let at_right = receive(&right.0);
    right.0.publish(at_right.clone())?;
    let Origin::Local(files) = &local.origin else {
        unreachable!()
    };
    assert!(files.open.lock().unwrap().is_none());
    assert_eq!(at_right.offer.id, 42);
    let mut buf = vec![0; BLOCK];
    at_right.read(request(42, index, 7, BLOCK as u32), &mut buf)?;
    assert_eq!(buf, bytes[7..7 + BLOCK]);
    assert!(files.open.lock().unwrap().is_some());
    assert!(left.0.incoming.lock().unwrap().is_none());
    assert!(center.0.incoming.lock().unwrap().is_none());
    assert!(
        center
            .0
            .serve(&a, request(42, index, 0, 1), &mut [0])
            .is_err()
    );
    assert!(at_center.read(request(41, index, 0, 1), &mut [0]).is_err());
    assert!(
        at_right
            .read(request(42, index, u64::MAX, 1), &mut [0])
            .is_err()
    );
    assert!(at_right.read(request(42, 0, 0, 1), &mut [0]).is_err());

    // 真实 IDataObject 和 IStream，仅在进程内读取，不修改系统剪贴板。
    unsafe {
        OleInitialize(None)?;
        let object: IDataObject = ole::Data {
            source: at_right.clone(),
        }
        .into();
        let mut fmt = FORMATETC {
            cfFormat: RegisterClipboardFormatW(CFSTR_FILECONTENTS) as u16,
            dwAspect: DVASPECT_CONTENT.0,
            tymed: TYMED_ISTREAM.0 as u32,
            lindex: index as i32,
            ..Default::default()
        };
        let mut data = object.GetData(&fmt)?;
        let stream = data.u.pstm.as_ref().unwrap();
        let mut all = vec![0u8; bytes.len() + 5];
        let mut n = 0;
        assert_eq!(
            stream.Read(all.as_mut_ptr().cast(), all.len() as u32, Some(&mut n)),
            S_FALSE
        );
        assert_eq!(n as usize, bytes.len());
        assert_eq!(&all[..bytes.len()], &bytes);
        assert!(files.open.lock().unwrap().is_none());
        stream.Seek(-10, STREAM_SEEK_END, None)?;
        assert_eq!(stream.Read(all.as_mut_ptr().cast(), 10, Some(&mut n)), S_OK);
        assert_eq!(all[..10], bytes[bytes.len() - 10..]);
        ReleaseStgMedium(&mut data);
        fmt.lindex = 999;
        assert!(object.GetData(&fmt).is_err());
        drop(object);
        OleUninitialize();
    }
    // 只有新会话采用新的上限，原会话的剪贴板不能被超限清单替换。
    let next = Hub::new(true, 32);
    next.receive(&a, big());
    assert_eq!(receive(&next).offer.id, 1);
    center.0.receive(&a, big());
    assert!(center.0.incoming.lock().unwrap().is_none());
    assert_eq!(
        center.0.current.lock().unwrap().as_ref().unwrap().offer.id,
        42
    );
    assert!(right.0.incoming.lock().unwrap().is_none());

    left.0.current.lock().unwrap().take();
    assert!(at_right.read(request(42, index, 0, 1), &mut [0]).is_err());
    for p in [&a, &source, &b, &dest] {
        p.close();
    }
    Ok(())
}

#[test]
fn virtual_file_size_and_progress_do_not_require_body_or_disk_space() -> Result<()> {
    let size = (5u64 << 30) + 37;
    let offer = Offer {
        id: 7,
        items: vec![item(Kind::File, "大文件.dat", size)],
    };
    let source = Hub::new(true, 10240)
        .source(offer, Origin::Remote(Weak::new()))
        .unwrap();
    unsafe {
        OleInitialize(None)?;
        let object: IDataObject = ole::Data { source }.into();
        let mut fmt = FORMATETC {
            cfFormat: RegisterClipboardFormatW(CFSTR_FILEDESCRIPTORW) as u16,
            dwAspect: DVASPECT_CONTENT.0,
            tymed: TYMED_HGLOBAL.0 as u32,
            lindex: -1,
            ..Default::default()
        };
        let mut data = object.GetData(&fmt)?;
        let mem = data.u.hGlobal;
        let p = GlobalLock(mem).cast::<u8>();
        assert!(!p.is_null());
        let fd = p.add(4).cast::<FILEDESCRIPTORW>().read_unaligned();
        assert_ne!(fd.dwFlags & FD_PROGRESSUI.0 as u32, 0);
        assert_eq!(
            (u64::from(fd.nFileSizeHigh) << 32) | u64::from(fd.nFileSizeLow),
            size
        );
        let _ = GlobalUnlock(mem);
        ReleaseStgMedium(&mut data);
        fmt.cfFormat = CF_UNICODETEXT.0;
        assert_ne!(object.QueryGetData(&fmt), S_OK);
        drop(object);
        OleUninitialize();
    }
    Ok(())
}
