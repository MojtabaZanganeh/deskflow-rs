//! The hook thread owns the hider, its message pump and the ShowCursor counter.
//! Like Deskflow's MSWindowsDesks, keep the inactive pointer over a 1x1 window
//! on the primary monitor. The virtual desktop's midpoint can be between monitors.
use std::ptr;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::{get_cursor_pos, primary_screen_bounds, set_cursor_pos, HookMode};

const SET_HIDDEN: u32 = WM_APP + 37;
const WATCH_POINTER: usize = 1;
// Two i32 slots in the window's private storage, indexed in bytes.
const SERVER: i32 = 0;
const HIDE_COUNT: i32 = 4;

pub(super) unsafe fn create(mode: HookMode) -> HWND {
    let name: Vec<_> = "DeskflowRSCursorHider\0".encode_utf16().collect();
    let instance = GetModuleHandleW(ptr::null());
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        cbWndExtra: 8,
        lpszClassName: name.as_ptr(),
        ..std::mem::zeroed()
    };
    // The class is process-wide and is reused after a desktop switch.
    RegisterClassW(&class);
    let hwnd = CreateWindowExW(
        WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
        name.as_ptr(), name.as_ptr(), WS_POPUP, 0, 0, 1, 1,
        ptr::null_mut(), ptr::null_mut(), instance, ptr::null(),
    );
    if !hwnd.is_null() && mode == HookMode::Server {
        SetWindowLongW(hwnd, SERVER, 1);
    }
    hwnd
}

pub(super) fn set_hidden(handle: isize, hidden: bool) -> bool {
    // Wait for the owning thread before sending the next absolute mouse move.
    handle != 0 && unsafe { SendMessageW(handle as HWND, SET_HIDDEN, hidden as usize, 0) != 0 }
}

fn center() -> (i32, i32) {
    let b = primary_screen_bounds();
    (b.width / 2, b.height / 2)
}

unsafe fn park(hwnd: HWND) -> bool {
    let (x, y) = center();
    if SetWindowPos(hwnd, HWND_TOPMOST, x, y, 1, 1, SWP_NOACTIVATE | SWP_SHOWWINDOW) == 0 {
        return false;
    }
    set_cursor_pos(x, y);
    SetCursor(ptr::null_mut());
    get_cursor_pos() == (x, y)
}

unsafe fn restore(hwnd: HWND) {
    let count = SetWindowLongW(hwnd, HIDE_COUNT, 0);
    if count > 0 {
        KillTimer(hwnd, WATCH_POINTER);
        ShowWindow(hwnd, SW_HIDE);
        for _ in 0..count {
            ShowCursor(1);
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let hidden = GetWindowLongW(hwnd, HIDE_COUNT) > 0;
    match msg {
        SET_HIDDEN if wp == 0 => {
            restore(hwnd);
            return 1;
        }
        SET_HIDDEN => {
            if !hidden {
                let mut count = 1;
                while ShowCursor(0) >= 0 && count < 10 {
                    count += 1;
                }
                SetWindowLongW(hwnd, HIDE_COUNT, count);
                SetTimer(hwnd, WATCH_POINTER, 50, None);
            }
            if !park(hwnd) {
                restore(hwnd);
                return 0;
            }
            return 1;
        }
        WM_SETCURSOR if hidden => {
            SetCursor(ptr::null_mut());
            return 1;
        }
        WM_TIMER if hidden && wp == WATCH_POINTER => {
            // A local client mouse must immediately regain its own visible cursor.
            // On the server, physical input is captured, so correct external warps.
            if get_cursor_pos() != center() {
                if GetWindowLongW(hwnd, SERVER) == 0 || !park(hwnd) {
                    restore(hwnd);
                }
            }
            return 0;
        }
        WM_DISPLAYCHANGE if hidden => {
            if !park(hwnd) {
                restore(hwnd);
            }
        }
        WM_DESTROY => restore(hwnd),
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}
