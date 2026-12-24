use super::*;

#[test]
fn pin_window_commands() {
    use std::ptr::{null, null_mut};
    use windows_sys::{
        Win32::{Foundation::*, UI::WindowsAndMessaging::*},
        core::w,
    };
    unsafe {
        let h = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!("ZhuoQue pin test"),
            WS_POPUP,
            100,
            100,
            30,
            32,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        );
        assert!(!h.is_null());
        protect_hwnd(h, slint::PhysicalSize::new(30, 32));
        assert!(!GetPropW(h, w!("ZhuoQue.Pin")).is_null());
        let position = |x, y, width, height, flags| {
            SetWindowPos(
                h,
                null_mut(),
                x,
                y,
                width,
                height,
                flags | SWP_NOACTIVATE | SWP_NOZORDER,
            );
            let mut rect = RECT::default();
            GetWindowRect(h, &mut rect);
            (rect.left, rect.top, rect.right, rect.bottom)
        };
        assert_eq!(position(0, 0, 1920, 1080, 0), (100, 100, 130, 132));
        // 只移动、不改变尺寸时应放行。
        assert_eq!(position(40, 50, 0, 0, SWP_NOSIZE), (40, 50, 70, 82));
        SendMessageW(h, WM_SYSCOMMAND, SC_MINIMIZE as usize, 0);
        SendMessageW(h, WM_SYSCOMMAND, SC_MAXIMIZE as usize, 0);
        assert_eq!(IsZoomed(h) | IsIconic(h), 0);
        protect_hwnd(h, slint::PhysicalSize::new(60, 64));
        assert_eq!(position(20, 25, 60, 64, 0), (20, 25, 80, 89));
        DestroyWindow(h);
    }
}
