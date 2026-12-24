use crate::Result;

pub const GITHUB_REPO: &str = concat!("/DreamFuture6/", env!("CARGO_PKG_NAME"));

pub fn get(
    host: &str,
    path: &str,
    limit: u64,
    mut write: impl FnMut(&[u8], u64, Option<u64>) -> Result<()>,
) -> Result<u64> {
    use std::{
        ffi::c_void,
        ptr::{null, null_mut},
    };
    use windows::{
        Win32::Networking::WinHttp::*,
        core::{Error, HSTRING, w},
    };

    struct Handle(*mut c_void);
    impl Handle {
        fn new(p: *mut c_void) -> Result<Self> {
            if p.is_null() {
                return Err(Error::from_thread().into());
            }
            Ok(Self(p))
        }
    }
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }

    let session = unsafe {
        Handle::new(WinHttpOpen(
            w!("ZhuoQue"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            None,
            None,
            0,
        ))?
    };
    let server = unsafe {
        WinHttpSetTimeouts(session.0, 10000, 15000, 15000, 30000)?;
        Handle::new(WinHttpConnect(session.0, &HSTRING::from(host), 443, 0))?
    };

    let mut buf = [0u8; 65536];
    let url = HSTRING::from(path);
    let (request, expected) = unsafe {
        let req = Handle::new(WinHttpOpenRequest(
            server.0,
            w!("GET"),
            &url,
            None,
            None,
            null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        WinHttpSendRequest(req.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(req.0, null_mut())?;
        let mut status = 0u32;
        let mut len = 4;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            None,
            Some((&raw mut status).cast()),
            &mut len,
            null_mut(),
        )?;
        if status != 200 {
            return Err(format!("{path}：HTTP {status}").into());
        }
        let mut size = 0u32;
        let length = WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
            None,
            Some((&raw mut size).cast()),
            &mut len,
            null_mut(),
        )
        .map(|_| u64::from(size))
        .ok();
        (req, length)
    };

    let mut received = 0;
    loop {
        let mut n = 0;
        unsafe {
            WinHttpReadData(request.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n)?;
        }
        if n == 0 {
            break;
        }
        received += u64::from(n);

        if received > limit {
            return Err("下载内容超过预期大小".into());
        }
        write(&buf[..n as usize], received, expected)?;
    }
    if expected.is_some_and(|n| n != received) || (path.ends_with(".exe") && expected.is_none()) {
        return Err("下载文件长度不符".into());
    }
    Ok(received)
}
