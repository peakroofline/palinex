//! Measurement only: keep the window of a test on top. Windows draws nothing for a covered or minimized window, so a
//! test would wait for a picture that never comes.

/// Does nothing without `PALINEX_BENCH_TOP` and on other systems than Windows.
pub fn on_top() {
    #[cfg(windows)]
    if std::env::var_os("PALINEX_BENCH_TOP").is_some() {
        std::thread::spawn(|| {
            loop {
                // SAFETY: `each` has the signature that `EnumWindows` asks for and keeps nothing.
                unsafe { win::EnumWindows(win::each, 0) };
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        });
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    type Window = *mut c_void;
    #[link(name = "user32")]
    unsafe extern "system" {
        pub fn EnumWindows(
            each: unsafe extern "system" fn(Window, isize) -> i32,
            extra: isize,
        ) -> i32;
        fn GetWindowThreadProcessId(window: Window, process: *mut u32) -> u32;
        fn IsWindowVisible(window: Window) -> i32;
        fn IsIconic(window: Window) -> i32;
        fn GetWindowTextLengthW(window: Window) -> i32;
        fn GetWindowLongW(window: Window, index: i32) -> i32;
        fn ShowWindowAsync(window: Window, how: i32) -> i32;
        fn SetWindowPos(
            window: Window,
            after: Window,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            flags: u32,
        ) -> i32;
    }

    pub unsafe extern "system" fn each(window: Window, _: isize) -> i32 {
        const STYLE: i32 = -16;
        const EX_STYLE: i32 = -20;
        const CAPTION: i32 = 0x00C0_0000;
        const TOPMOST: i32 = 8;
        const SHOW_WITHOUT_FOCUS: i32 = 4;
        // No size, no move, no focus, do not wait.
        const FLAGS: u32 = 0x0001 | 0x0002 | 0x0010 | 0x4000;
        let mut process = 0;
        // SAFETY: plain questions and orders about a window handle that Windows gave. A handle that just ended is refused.
        unsafe {
            GetWindowThreadProcessId(window, &mut process);
            let ours = process == std::process::id() && IsWindowVisible(window) != 0;
            // The window with the pages, not a helper of the tray or a tooltip.
            if !ours
                || GetWindowTextLengthW(window) == 0
                || GetWindowLongW(window, STYLE) & CAPTION == 0
            {
                return 1;
            }
            if IsIconic(window) != 0 {
                ShowWindowAsync(window, SHOW_WITHOUT_FOCUS);
            }
            if GetWindowLongW(window, EX_STYLE) & TOPMOST == 0 {
                SetWindowPos(window, -1isize as Window, 0, 0, 0, 0, FLAGS);
            }
        }
        1
    }
}
