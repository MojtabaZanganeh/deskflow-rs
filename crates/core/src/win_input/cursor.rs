//! The hook thread owns the hider, its message pump and the ShowCursor counter.
//! On both PCs keep the pointer at its exit pixel. The server hook eats
//! movements while the 1x1 hider owns this pixel.
use std::ptr;
use std::sync::OnceLock;
use std::time::Duration;
#[cfg(test)]
use std::time::Instant;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::{get_cursor_pos, inject_mouse_rel, sync_capture_flag, virtual_screen_bounds, HookMode};

const SET_HIDDEN: u32 = WM_APP + 37;
const RETURN_AT: u32 = WM_APP + 38;
const HIDE_AFTER_MOVE: u32 = WM_APP + 39;
const CHECK_HIDDEN: u32 = WM_APP + 40;
const WATCH_POINTER: usize = 1;
// Window-private i32 slots, indexed in bytes.
const SERVER: i32 = 0;
const HIDE_COUNT: i32 = 4;
const EXIT_X: i32 = 8;
const EXIT_Y: i32 = 12;
const REFRESHES: i32 = 16;

// The window underneath either exit pixel can still have a WM_SETCURSOR
// pending. Give it a bounded chance to settle while the hook queues input.
// The timer keeps repairing visibility independently. A late paint must
// never undo a successful change of input ownership.
unsafe fn settle_cursor(hwnd: HWND) {
    let mut stable = 0;
    for _ in 0..6 {
        std::thread::sleep(Duration::from_millis(8));
        match SendMessageW(hwnd, CHECK_HIDDEN, 0, 0) {
            0 => break,
            1 => stable = 0,
            _ => stable += 1,
        }
        if stable == 2 {
            return;
        }
    }
    #[cfg(test)]
    describe_cursor(hwnd);
}

#[cfg(test)]
unsafe fn describe_cursor(hwnd: HWND) {
    let name = |w| {
        let mut buf = [0u16; 128];
        let n = GetClassNameW(w, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..n as usize])
    };
    let mut info: CURSORINFO = std::mem::zeroed();
    info.cbSize = std::mem::size_of::<CURSORINFO>() as u32;
    GetCursorInfo(&mut info);
    let mut rect: RECT = std::mem::zeroed();
    GetWindowRect(hwnd, &mut rect);
    let pos = get_cursor_pos();
    let hit = WindowFromPoint(POINT { x: pos.0, y: pos.1 });
    let above = GetWindow(hwnd, GW_HWNDPREV);
    eprintln!("hider styles={:#x} ex={:#x} above={above:?} {:?} hit ex={:#x} dpi bounds={:?}",
        GetWindowLongW(hwnd, GWL_STYLE), GetWindowLongW(hwnd, GWL_EXSTYLE), name(above),
        GetWindowLongW(hit, GWL_EXSTYLE), virtual_screen_bounds());
    eprintln!("pointer={pos:?} rect={:?} hider={hwnd:?} count={} visible={} hit={hit:?} {:?} fg={:?} flags={} cursor={:?} blank={:?} refreshes={}",
        (rect.left, rect.top, rect.right, rect.bottom), GetWindowLongW(hwnd, HIDE_COUNT),
        IsWindowVisible(hwnd), name(hit), name(GetForegroundWindow()), info.flags,
        info.hCursor, blank_cursor(), GetWindowLongW(hwnd, REFRESHES));
}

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
        cbWndExtra: 20,
        lpszClassName: name.as_ptr(),
        ..std::mem::zeroed()
    };
    // The class is process-wide and is reused after a desktop switch.
    RegisterClassW(&class);
    let hwnd = CreateWindowExW(
        WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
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
    handle != 0 && unsafe {
        let ok = SendMessageW(handle as HWND, SET_HIDDEN, hidden as usize, 0) != 0;
        if ok && hidden {
            settle_cursor(handle as HWND);
        }
        ok
    }
}

pub(super) fn return_at(handle: isize, x: i32, y: i32) -> bool {
    handle != 0 && unsafe { SendMessageW(handle as HWND, RETURN_AT, x as usize, y as isize) != 0 }
}

pub(super) fn hide_after_move(handle: isize, x: f32, y: f32) -> bool {
    // Match the 16-bit MOUSEEVENTF_VIRTUALDESK coordinates sent by the injector.
    let pixel = |norm, size: i32| (super::absolute_units(norm) as i64 * size as i64 / 65536) as i32;
    let b = virtual_screen_bounds();
    let x = b.x + pixel(x, b.width);
    let y = b.y + pixel(y, b.height);
    handle != 0 && unsafe {
        let ok = SendMessageW(handle as HWND, HIDE_AFTER_MOVE, x as usize, y as isize) != 0;
        if ok { settle_cursor(handle as HWND); }
        ok
    }
}

pub(super) unsafe fn pointer_hidden() -> bool {
    let mut info: CURSORINFO = std::mem::zeroed();
    info.cbSize = std::mem::size_of::<CURSORINFO>() as u32;
    GetCursorInfo(&mut info) != 0 && (info.flags & CURSOR_SHOWING == 0
        || (!info.hCursor.is_null() && info.hCursor == blank_cursor()))
}

unsafe fn cover(hwnd: HWND, (x, y): (i32, i32)) -> bool {
    // A click-through window leaves the cursor shape up to the app beneath it.
    // HWND_TOPMOST selects the topmost group. HWND_TOP also raises the
    // existing window within that group when a different window got focus.
    let top = if GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST == 0 {
        HWND_TOPMOST
    } else {
        HWND_TOP
    };
    if SetWindowPos(hwnd, top, x, y, 1, 1, SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOOWNERZORDER) == 0 {
        return false;
    }
    // Like Deskflow's deskLeave, keep the cursor owned by the hider while
    // it is over this pixel. There is no clipping of local movement.
    if GetCapture() != hwnd {
        SetCapture(hwnd);
    }
    SetCursor(blank_cursor());
    refresh_hit_test(hwnd);
    true
}

unsafe fn refresh_hit_test(hwnd: HWND) {
    // Once captured the server eats every physical move. Windows may still
    // associate the cursor with the window below us until a move is accepted.
    // A tagged zero-delta move refreshes hit testing with no warp or feedback.
    let attempts = GetWindowLongW(hwnd, REFRESHES);
    if attempts < 3 {
        SetWindowLongW(hwnd, REFRESHES, attempts + 1);
        inject_mouse_rel(0, 0);
    }
}

unsafe fn restore(hwnd: HWND) {
    let count = SetWindowLongW(hwnd, HIDE_COUNT, 0);
    if count > 0 {
        KillTimer(hwnd, WATCH_POINTER);
        if GetCapture() == hwnd {
            ReleaseCapture();
        }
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
            let target = (wp as i32, lp as i32);
            if SetCursorPos(target.0, target.1) == 0 || get_cursor_pos() != target {
                SetCursorPos(target.0, target.1);
            }
            let ok = get_cursor_pos() == target;
            restore(hwnd);
            sync_capture_flag(false);
            return ok as LRESULT;
        }
        SET_HIDDEN if wp == 0 => {
            restore(hwnd);
            if server { sync_capture_flag(false); }
            return 1;
        }
        SET_HIDDEN | HIDE_AFTER_MOVE => {
            if server { sync_capture_flag(true); }
            let pos = get_cursor_pos();
            let exit = if msg == HIDE_AFTER_MOVE { (wp as i32, lp as i32) } else { pos };
            SetWindowLongW(hwnd, EXIT_X, exit.0);
            SetWindowLongW(hwnd, EXIT_Y, exit.1);
            SetWindowLongW(hwnd, REFRESHES, 0);
            if !hidden {
                let mut count = 1;
                while ShowCursor(0) >= 0 && count < 10 {
                    count += 1;
                }
                SetWindowLongW(hwnd, HIDE_COUNT, count);
                if SetTimer(hwnd, WATCH_POINTER, 16, None) == 0 {
                    restore(hwnd);
                    if server { sync_capture_flag(false); }
                    return 0;
                }
            }
            if !cover(hwnd, pos) {
                restore(hwnd);
                if server { sync_capture_flag(false); }
                return 0;
            }
            return 1;
        }
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_NCHITTEST if hidden => return HTCLIENT as LRESULT,
        WM_SETCURSOR | WM_MOUSEMOVE if hidden => {
            SetCursor(blank_cursor());
            return (msg == WM_SETCURSOR) as LRESULT;
        }
        WM_TIMER | CHECK_HIDDEN if hidden && (msg == CHECK_HIDDEN || wp == WATCH_POINTER) => {
            // SendInput can be submitted before Windows applies the final move.
            // Follow that one pixel, but give a local client mouse control at once.
            let pos = get_cursor_pos();
            let mut rect: RECT = std::mem::zeroed();
            let moved = GetWindowRect(hwnd, &mut rect) == 0 || pos != (rect.left, rect.top);
            if moved && !server && pos != (GetWindowLongW(hwnd, EXIT_X), GetWindowLongW(hwnd, EXIT_Y)) {
                restore(hwnd);
                return 0;
            }
            // A taskbar or another topmost window can reclaim the cursor without
            // moving it. Check the actual cursor and hit target, even at rest.
            if moved || WindowFromPoint(POINT { x: pos.0, y: pos.1 }) != hwnd {
                if !cover(hwnd, pos) {
                    // Keep the timer armed and retry on the next tick.
                    return 1;
                }
            } else if !pointer_hidden() {
                SetCursor(blank_cursor());
                refresh_hit_test(hwnd);
            } else {
                if GetWindowLongW(hwnd, REFRESHES) != 0 {
                    SetWindowLongW(hwnd, REFRESHES, 0);
                }
                return 2;
            }
            return 1;
        }
        WM_DISPLAYCHANGE if hidden => {
            if server { cover(hwnd, get_cursor_pos()); } else { restore(hwnd); }
        }
        WM_DESTROY => restore(hwnd),
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win_input::{ensure_dpi_aware, set_cursor_pos, start_hooks, HookHandle, InjectAction, InputInjector};
    use std::sync::mpsc;

    fn wait_for(check: impl Fn() -> bool) {
        let start = Instant::now();
        while !check() {
            assert!(start.elapsed() < Duration::from_secs(2), "cursor at {:?}, hidden={}", get_cursor_pos(), hidden());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn hidden() -> bool {
        unsafe {
            let mut info: CURSORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<CURSORINFO>() as u32;
            assert_ne!(GetCursorInfo(&mut info), 0);
            assert!(!blank_cursor().is_null());
            info.flags & CURSOR_SHOWING == 0 || info.hCursor == blank_cursor()
        }
    }

    fn assert_hidden_at(hooks: &HookHandle, (x, y): (i32, i32)) {
        let covered = || unsafe { WindowFromPoint(POINT { x, y }) as isize == hooks.cursor_window };
        let deadline = Instant::now() + Duration::from_secs(2);
        while get_cursor_pos() != (x, y) || !covered() || !hidden() {
            if Instant::now() >= deadline {
                unsafe { describe_cursor(hooks.cursor_window as HWND); }
                panic!("expected pointer hidden at ({x}, {y})");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut visible_samples = Vec::new();
        for sample in 1..=15 {
            std::thread::sleep(Duration::from_millis(10));
            assert_eq!(get_cursor_pos(), (x, y));
            if !hidden() {
                unsafe {
                    let mut info: CURSORINFO = std::mem::zeroed();
                    info.cbSize = std::mem::size_of::<CURSORINFO>() as u32;
                    GetCursorInfo(&mut info);
                    visible_samples.push((sample, info.hCursor as usize, covered()));
                }
            }
        }
        assert!(visible_samples.is_empty(), "visible cursor left at ({x}, {y}), samples={visible_samples:?}, blank={}, arrow={}, count={}, server={}",
            unsafe { blank_cursor() as usize }, unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) as usize },
            unsafe { GetWindowLongW(hooks.cursor_window as HWND, HIDE_COUNT) },
            unsafe { GetWindowLongW(hooks.cursor_window as HWND, SERVER) });
    }

    #[test]
    #[ignore = "moves the pointer on an isolated Windows desktop"]
    fn windows_cursor_round_trips() {
        assert_eq!(std::env::var("RUNNER_ENVIRONMENT").as_deref(), Ok("github-hosted"));
        ensure_dpi_aware();
        let original = get_cursor_pos();
        let b = virtual_screen_bounds();
        let edge = |i| {
            let x = b.width / 3 + i;
            let y = b.height / 3 + i;
            let (px, py) = match i % 4 {
                0 => (0, y),
                1 => (b.width - 1, y),
                2 => (x, 0),
                _ => (x, b.height - 1),
            };
            let norm = |p, size| {
                if p == 0 { 0.0 } else if p == size - 1 { 1.0 } else { (p as f32 + 0.5) / size as f32 }
            };
            ((b.x + px, b.y + py), (norm(px, b.width), norm(py, b.height)))
        };
        let (tx, rx) = mpsc::channel();
        let mut client = start_hooks(HookMode::ClientPassive, tx.clone());
        let (mut input, _) = InputInjector::new();
        for i in 0..12 {
            eprintln!("Testing client cursor at edge {i}");
            let (entry, (norm_x, norm_y)) = edge(i);
            input.send(InjectAction::MouseAbs { norm_x, norm_y });
            input.flush();
            assert!(client.set_cursor_hidden(false));
            wait_for(|| get_cursor_pos() == entry && !hidden());

            let (exit, (norm_x, norm_y)) = edge(i + 4);
            let last = Some((norm_x, norm_y));
            // Exercise both normal submission and an intentionally late final move.
            if i >= 8 {
                assert!(client.hide_client_cursor(last));
                assert_hidden_at(&client, entry);
            }
            input.send(InjectAction::MouseAbs { norm_x, norm_y });
            input.send(InjectAction::ReleaseAllKeys);
            input.flush();
            if i < 8 {
                assert!(client.hide_client_cursor(last));
            }
            assert_hidden_at(&client, exit);
            if i == 0 {
                // Simulate loss of the hit target while the pointer is stationary.
                unsafe { ShowWindow(client.cursor_window as HWND, SW_HIDE); }
                assert_hidden_at(&client, exit);
            }
        }
        // A local mouse movement must dismiss the client hider on its own.
        set_cursor_pos(100, 150);
        wait_for(|| !hidden() && unsafe { IsWindowVisible(client.cursor_window as HWND) == 0 });
        assert_eq!(get_cursor_pos(), (100, 150));
        assert!(client.hide_client_cursor(None));
        assert_hidden_at(&client, (100, 150));
        // A second leave may race the timer that dismisses the previous hider.
        set_cursor_pos(101, 150);
        assert!(client.hide_client_cursor(None));
        assert_hidden_at(&client, (101, 150));
        client.stop();
        wait_for(|| !hidden());

        let server = start_hooks(HookMode::Server, tx);
        for i in 0..12 {
            eprintln!("Testing server cursor at edge {i}");
            let (exit, _) = edge(i);
            set_cursor_pos(exit.0, exit.1);
            assert!(server.set_capturing(true));
            assert_eq!(get_cursor_pos(), exit);
            assert_hidden_at(&server, exit);
            let back = (
                exit.0.clamp(b.x + 4, b.x + b.width - 5),
                exit.1.clamp(b.y + 4, b.y + b.height - 5),
            );
            assert!(server.return_at(back.0, back.1));
            wait_for(|| get_cursor_pos() == back && !hidden());
        }
        assert!(server.set_capturing(true));
        wait_for(hidden);
        drop(server);
        wait_for(|| !hidden());
        set_cursor_pos(original.0, original.1);
        for event in rx.try_iter() {
            assert!(!matches!(event, crate::win_input::RawInputEvent::MouseDelta { .. }),
                "A cursor warp produced remote motion: {event:?}");
        }
    }
}
