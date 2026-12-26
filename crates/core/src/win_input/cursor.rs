//! The hook thread owns the hider, its message pump and the ShowCursor counter.
//! The server needs room for motion, so park it on its primary monitor. On the
//! client, bring the 1x1 hider to the exit pixel without moving the pointer.
use std::ptr;
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::{get_cursor_pos, primary_screen_bounds, set_cursor_pos, sync_capture_flag, HookMode};

const SET_HIDDEN: u32 = WM_APP + 37;
const RETURN_AT: u32 = WM_APP + 38;
const WATCH_POINTER: usize = 1;
// Two i32 slots in the window's private storage, indexed in bytes.
const SERVER: i32 = 0;
const HIDE_COUNT: i32 = 4;

// Like the registered window class, this transparent cursor lives for the
// lifetime of the process. It also covers Windows resetting it on hit-testing.
unsafe fn blank_cursor() -> HCURSOR {
    static BLANK: OnceLock<usize> = OnceLock::new();
    *BLANK.get_or_init(|| {
        let w = GetSystemMetrics(SM_CXCURSOR).max(1);
        let h = GetSystemMetrics(SM_CYCURSOR).max(1);
        let bytes = ((w + 31) / 32 * 4 * h) as usize;
        let and_mask = vec![0xffu8; bytes];
        let xor_mask = vec![0u8; bytes];
        CreateCursor(GetModuleHandleW(ptr::null()), 0, 0, w, h,
            and_mask.as_ptr().cast(), xor_mask.as_ptr().cast()) as usize
    }) as HCURSOR
}

pub(super) unsafe fn create(mode: HookMode) -> HWND {
    let name: Vec<_> = "DeskflowRSCursorHider\0".encode_utf16().collect();
    let instance = GetModuleHandleW(ptr::null());
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        hCursor: blank_cursor(),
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

pub(super) fn return_at(handle: isize, x: i32, y: i32) -> bool {
    handle != 0 && unsafe { SendMessageW(handle as HWND, RETURN_AT, x as usize, y as isize) != 0 }
}

fn center() -> (i32, i32) {
    let b = primary_screen_bounds();
    (b.width / 2, b.height / 2)
}

unsafe fn park(hwnd: HWND, server: bool) -> bool {
    let (x, y) = if server { center() } else { get_cursor_pos() };
    if SetWindowPos(hwnd, HWND_TOPMOST, x, y, 1, 1, SWP_NOACTIVATE | SWP_SHOWWINDOW) == 0 {
        return false;
    }
    if server {
        set_cursor_pos(x, y);
    }
    SetCursor(blank_cursor());
    get_cursor_pos() == (x, y)
}

unsafe fn restore(hwnd: HWND) {
    let count = SetWindowLongW(hwnd, HIDE_COUNT, 0);
    if count > 0 {
        KillTimer(hwnd, WATCH_POINTER);
        SetCursor(LoadCursorW(ptr::null_mut(), IDC_ARROW));
        ShowWindow(hwnd, SW_HIDE);
        for _ in 0..count {
            ShowCursor(1);
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let hidden = GetWindowLongW(hwnd, HIDE_COUNT) > 0;
    let server = GetWindowLongW(hwnd, SERVER) != 0;
    match msg {
        RETURN_AT if server => {
            // Position the pointer before letting physical events through. A
            // delayed worker warp could otherwise undo the next mouse move.
            let ok = SetCursorPos(wp as i32, lp as i32);
            restore(hwnd);
            sync_capture_flag(false);
            return ok as LRESULT;
        }
        SET_HIDDEN if wp == 0 => {
            restore(hwnd);
            if server { sync_capture_flag(false); }
            return 1;
        }
        SET_HIDDEN => {
            if server { sync_capture_flag(true); }
            if !hidden {
                let mut count = 1;
                while ShowCursor(0) >= 0 && count < 10 {
                    count += 1;
                }
                SetWindowLongW(hwnd, HIDE_COUNT, count);
                if SetTimer(hwnd, WATCH_POINTER, 32, None) == 0 {
                    restore(hwnd);
                    if server { sync_capture_flag(false); }
                    return 0;
                }
            }
            if !park(hwnd, server) {
                restore(hwnd);
                if server { sync_capture_flag(false); }
                return 0;
            }
            return 1;
        }
        WM_SETCURSOR if hidden => {
            SetCursor(blank_cursor());
            return 1;
        }
        WM_TIMER if hidden && wp == WATCH_POINTER => {
            // A local client mouse must immediately regain its own visible cursor.
            // On the server, physical input is captured, so correct external warps.
            let mut rect: RECT = std::mem::zeroed();
            if GetWindowRect(hwnd, &mut rect) == 0 || get_cursor_pos() != (rect.left, rect.top) {
                if !server || !park(hwnd, true) {
                    restore(hwnd);
                }
            }
            return 0;
        }
        WM_DISPLAYCHANGE if hidden => {
            if !server || !park(hwnd, true) {
                restore(hwnd);
            }
        }
        WM_DESTROY => restore(hwnd),
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win_input::{ensure_dpi_aware, start_hooks, InjectAction, InputInjector};
    use std::sync::{atomic::AtomicBool, mpsc, Arc};
    use std::time::{Duration, Instant};

    fn wait_for(check: impl Fn() -> bool) {
        let start = Instant::now();
        while !check() {
            assert!(start.elapsed() < Duration::from_secs(2), "cursor at {:?}", get_cursor_pos());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn hidden() -> bool {
        unsafe {
            let mut info: CURSORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<CURSORINFO>() as u32;
            assert_ne!(GetCursorInfo(&mut info), 0);
            info.flags & CURSOR_SHOWING == 0 || info.hCursor == blank_cursor()
        }
    }

    #[test]
    #[ignore = "moves the pointer on an isolated Windows desktop"]
    fn windows_cursor_round_trips() {
        assert_eq!(std::env::var("RUNNER_ENVIRONMENT").as_deref(), Ok("github-hosted"));
        ensure_dpi_aware();
        let original = get_cursor_pos();
        let b = primary_screen_bounds();
        let (tx, rx) = mpsc::channel();
        let mut client = start_hooks(HookMode::ClientPassive, tx.clone(), Arc::new(AtomicBool::new(false)));
        let (mut input, _) = InputInjector::new();
        for i in 0..12 {
            let right = i % 2 == 1;
            let x = if right { b.width - 1 } else { 0 };
            let y = b.height / 3 + i;
            input.send(InjectAction::MouseAbs {
                norm_x: if right { 1.0 } else { 0.0 },
                norm_y: (y as f32 + 0.5) / b.height as f32,
            });
            input.flush();
            assert!(client.set_cursor_hidden(false));
            wait_for(|| get_cursor_pos() == (x, y) && !hidden());
            assert!(client.set_cursor_hidden(true));
            wait_for(hidden);
            std::thread::sleep(Duration::from_millis(60));
            assert_eq!(get_cursor_pos(), (x, y));
            assert!(hidden());
        }
        // A local mouse movement must dismiss the client hider on its own.
        set_cursor_pos(100, 150);
        wait_for(|| !hidden());
        assert_eq!(get_cursor_pos(), (100, 150));
        client.stop();
        let server = start_hooks(HookMode::Server, tx, Arc::new(AtomicBool::new(false)));
        for i in 0..12 {
            assert!(server.set_capturing(true));
            wait_for(hidden);
            let back = (b.width - 2, b.height / 3 + i);
            assert!(server.return_at(back.0, back.1));
            wait_for(|| get_cursor_pos() == back && !hidden());
        }
        drop(server);
        set_cursor_pos(original.0, original.1);
        for event in rx.try_iter() {
            assert!(!matches!(event, crate::win_input::RawInputEvent::MouseDelta { .. }),
                "A cursor warp produced remote motion: {event:?}");
        }
    }
}
