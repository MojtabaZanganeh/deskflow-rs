use std::sync::mpsc::{self, Receiver};

pub const WINDOW_TITLE: &str = "Deskflow RS — Dual-PC Control & Bidirectional Language Sync";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    Show,
    ToggleEngine,
    CycleLanguage,
    Quit,
}

pub struct TrayHandle {
    pub rx: Receiver<TrayEvent>,
    #[cfg(windows)]
    thread_id: u32,
}

impl TrayHandle {
    pub fn spawn(ctx: egui::Context) -> Self {
        let (tx, rx) = mpsc::channel();
        #[cfg(windows)]
        let thread_id = platform::spawn_tray_thread(tx, ctx);
        #[cfg(not(windows))]
        let _ = (tx, ctx);
        Self {
            rx,
            #[cfg(windows)]
            thread_id,
        }
    }

    pub fn bring_main_window_to_front() {
        #[cfg(windows)]
        platform::show_main_window();
    }
}

impl Drop for TrayHandle {
    fn drop(&mut self) {
        #[cfg(windows)]
        platform::stop_tray_thread(self.thread_id);
    }
}

#[cfg(windows)]
mod platform {
    use std::mem;
    use std::ptr;
    use std::sync::mpsc::Sender;
    use std::sync::Mutex;
    use std::thread;

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
        DispatchMessageW, FindWindowW, GetCursorPos, GetMessageW, LoadIconW, PostMessageW,
        PostQuitMessage, PostThreadMessageW, RegisterClassW, SetForegroundWindow, ShowWindow,
        TrackPopupMenu, TranslateMessage, IDI_APPLICATION, MF_SEPARATOR, MF_STRING, MSG,
        SW_RESTORE, SW_SHOW, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_DESTROY,
        WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_QUIT, WM_RBUTTONUP, WM_USER, WNDCLASSW,
    };

    use super::{TrayEvent, WINDOW_TITLE};

    const WM_TRAY_ICON: u32 = WM_USER + 101;
    const TRAY_UID: u32 = 1;

    const CMD_SHOW: usize = 1001;
    const CMD_TOGGLE: usize = 1002;
    const CMD_LANG: usize = 1003;
    const CMD_QUIT: usize = 1004;

    struct TrayContext {
        tx: Sender<TrayEvent>,
        egui_ctx: egui::Context,
    }

    static TRAY_CTX: Mutex<Option<TrayContext>> = Mutex::new(None);

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn emit(ev: TrayEvent) {
        if let Ok(guard) = TRAY_CTX.lock() {
            if let Some(ctx) = guard.as_ref() {
                let _ = ctx.tx.send(ev);
                ctx.egui_ctx.request_repaint();
            }
        }
    }

    pub fn show_main_window() {
        let title = to_wide(WINDOW_TITLE);
        unsafe {
            let hwnd = FindWindowW(ptr::null(), title.as_ptr());
            if !hwnd.is_null() {
                ShowWindow(hwnd, SW_SHOW);
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
            }
        }
    }

    pub fn spawn_tray_thread(tx: Sender<TrayEvent>, egui_ctx: egui::Context) -> u32 {
        if let Ok(mut g) = TRAY_CTX.lock() {
            *g = Some(TrayContext { tx, egui_ctx });
        }

        let (tid_tx, tid_rx) = std::sync::mpsc::channel::<u32>();

        thread::Builder::new()
            .name("deskflow-rs-tray".to_string())
            .spawn(move || unsafe {
                let tid = GetCurrentThreadId();
                let _ = tid_tx.send(tid);

                let hinstance = GetModuleHandleW(ptr::null());
                let class_name = to_wide("DeskflowRSTrayWindowClass");

                let wc = WNDCLASSW {
                    style: 0,
                    lpfnWndProc: Some(tray_wnd_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hinstance,
                    hIcon: LoadIconW(ptr::null_mut(), IDI_APPLICATION),
                    hCursor: ptr::null_mut(),
                    hbrBackground: ptr::null_mut(),
                    lpszMenuName: ptr::null(),
                    lpszClassName: class_name.as_ptr(),
                };
                RegisterClassW(&wc);

                let hwnd = CreateWindowExW(
                    0,
                    class_name.as_ptr(),
                    class_name.as_ptr(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    hinstance,
                    ptr::null(),
                );
                if hwnd.is_null() {
                    return;
                }

                let mut nid: NOTIFYICONDATAW = mem::zeroed();
                nid.cbSize = mem::size_of::<NOTIFYICONDATAW>() as u32;
                nid.hWnd = hwnd;
                nid.uID = TRAY_UID;
                nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
                nid.uCallbackMessage = WM_TRAY_ICON;
                nid.hIcon = LoadIconW(ptr::null_mut(), IDI_APPLICATION);

                let tip = to_wide("Deskflow RS — Active (Alt+Shift Sync)");
                let copy_len = tip.len().min(nid.szTip.len());
                nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);

                Shell_NotifyIconW(NIM_ADD, &nid);

                let mut msg: MSG = mem::zeroed();
                while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                Shell_NotifyIconW(NIM_DELETE, &nid);
                DestroyWindow(hwnd);
                if let Ok(mut g) = TRAY_CTX.lock() {
                    *g = None;
                }
            })
            .expect("failed to spawn tray thread");

        tid_rx.recv().unwrap_or(0)
    }

    pub fn stop_tray_thread(thread_id: u32) {
        if thread_id != 0 {
            unsafe {
                PostThreadMessageW(thread_id, WM_QUIT, 0, 0);
            }
        }
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_TRAY_ICON {
            let mouse_event = (lparam & 0xFFFF) as u32;
            match mouse_event {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                    show_main_window();
                    emit(TrayEvent::Show);
                }
                WM_RBUTTONUP => {
                    show_context_menu(hwnd);
                }
                _ => {}
            }
            return 0;
        }
        if msg == WM_DESTROY {
            PostQuitMessage(0);
            return 0;
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    unsafe fn show_context_menu(hwnd: HWND) {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }

        let lbl_show = to_wide("Show Deskflow RS");
        let lbl_toggle = to_wide("Start / Stop Sharing");
        let lbl_lang = to_wide("Switch Language (Alt+Shift)");
        let lbl_quit = to_wide("Exit Deskflow RS");

        AppendMenuW(menu, MF_STRING, CMD_SHOW, lbl_show.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
        AppendMenuW(menu, MF_STRING, CMD_TOGGLE, lbl_toggle.as_ptr());
        AppendMenuW(menu, MF_STRING, CMD_LANG, lbl_lang.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
        AppendMenuW(menu, MF_STRING, CMD_QUIT, lbl_quit.as_ptr());

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            hwnd,
            ptr::null(),
        ) as usize;
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);

        match cmd {
            CMD_SHOW => {
                show_main_window();
                emit(TrayEvent::Show);
            }
            CMD_TOGGLE => emit(TrayEvent::ToggleEngine),
            CMD_LANG => emit(TrayEvent::CycleLanguage),
            CMD_QUIT => {
                emit(TrayEvent::Quit);
            }
            _ => {}
        }
    }
}
