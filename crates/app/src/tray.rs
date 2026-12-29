use std::sync::mpsc::{self, Receiver};

pub const WINDOW_TITLE: &str = "Deskflow RS — Dual-PC Control";

/// Generates a crisp 32×32 RGBA logo icon matching the Deskflow RS sidebar mark.
pub fn build_app_icon_rgba(size: u32) -> Vec<u8> {
    let mut out = vec![0u8; (size * size * 4) as usize];
    let s = size as f32;
    let pad = 1.0;
    let radius = s * 0.24;

    let rounded_sdf = |x: f32, y: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32| -> f32 {
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let hx = (x1 - x0) * 0.5 - r;
        let hy = (y1 - y0) * 0.5 - r;
        let dx = (x - cx).abs() - hx;
        let dy = (y - cy).abs() - hy;
        let ox = dx.max(0.0);
        let oy = dy.max(0.0);
        (ox * ox + oy * oy).sqrt() + dx.max(dy).min(0.0) - r
    };

    let blend = |dst: &mut [u8], r: u8, g: u8, b: u8, a: f32| {
        let a = a.clamp(0.0, 1.0);
        let da = dst[3] as f32 / 255.0;
        let out_a = a + da * (1.0 - a);
        if out_a <= 0.0001 {
            return;
        }
        let blend_c = |sc: u8, dc: u8| -> u8 {
            (((sc as f32 / 255.0) * a + (dc as f32 / 255.0) * da * (1.0 - a)) / out_a * 255.0)
                .clamp(0.0, 255.0) as u8
        };
        dst[0] = blend_c(r, dst[0]);
        dst[1] = blend_c(g, dst[1]);
        dst[2] = blend_c(b, dst[2]);
        dst[3] = (out_a * 255.0).clamp(0.0, 255.0) as u8;
    };

    for py in 0..size {
        for px in 0..size {
            let x = px as f32 + 0.5;
            let y = py as f32 + 0.5;
            let idx = ((py * size + px) * 4) as usize;
            let pixel = &mut out[idx..idx + 4];

            // Outer rounded badge fill (#142036) + cyan border (#38E0F8)
            let d_outer = rounded_sdf(x, y, pad, pad, s - pad, s - pad, radius);
            if d_outer < 0.8 {
                let cov = (0.5 - d_outer).clamp(0.0, 1.0);
                blend(pixel, 18, 28, 48, cov);
                let border_w = (s * 0.075).max(1.5);
                if d_outer > -border_w {
                    let inner_cov = (d_outer + border_w + 0.5).clamp(0.0, 1.0);
                    blend(pixel, 56, 224, 248, cov * inner_cov);
                }
            }

            // Left/upper monitor rectangle (Violet #A78BFA)
            let d_left = rounded_sdf(
                x,
                y,
                s * 0.18,
                s * 0.24,
                s * 0.54,
                s * 0.56,
                s * 0.06,
            );
            if d_left < 0.7 {
                blend(pixel, 167, 139, 250, (0.5 - d_left).clamp(0.0, 1.0));
            }

            // Right/lower monitor rectangle (Cyan #38E0F8)
            let d_right = rounded_sdf(
                x,
                y,
                s * 0.46,
                s * 0.44,
                s * 0.82,
                s * 0.76,
                s * 0.06,
            );
            if d_right < 0.7 {
                blend(pixel, 56, 224, 248, (0.5 - d_right).clamp(0.0, 1.0));
            }

            // Center crisp white dot
            let dx = x - s * 0.5;
            let dy = y - s * 0.5;
            let d_dot = (dx * dx + dy * dy).sqrt() - s * 0.105;
            if d_dot < 0.7 {
                blend(pixel, 255, 255, 255, (0.5 - d_dot).clamp(0.0, 1.0));
            }
        }
    }

    out
}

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
    pub fn disconnected() -> Self {
        Self {
            rx: mpsc::channel().1,
            #[cfg(windows)]
            thread_id: 0,
        }
    }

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
        platform::request_show_main_window();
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
    use std::cell::RefCell;
    use std::mem;
    use std::ptr;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc::Sender;
    use std::sync::Mutex;
    use std::thread;

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, FindWindowW, GetCursorPos,
        GetMessageW, PostMessageW, PostQuitMessage, PostThreadMessageW, RegisterClassW,
        RegisterWindowMessageW, SetForegroundWindow, ShowWindow, TrackPopupMenu, TranslateMessage,
        HICON, ICONINFO, MF_SEPARATOR, MF_STRING, MSG, SW_RESTORE, SW_SHOW, TPM_NONOTIFY,
        TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL,
        WM_QUIT, WM_RBUTTONUP, WM_USER, WNDCLASSW,
    };

    use super::{build_app_icon_rgba, TrayEvent, WINDOW_TITLE};

    const WM_TRAY_ICON: u32 = WM_USER + 101;
    const WM_SHOW_MAIN_WINDOW: u32 = WM_USER + 102;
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
    static WM_TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

    thread_local! {
        static TRAY_NID: RefCell<Option<NOTIFYICONDATAW>> = const { RefCell::new(None) };
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe fn create_brand_hicon() -> HICON {
        let size: u32 = 32;
        let rgba = build_app_icon_rgba(size);
        let mut bgra = vec![0u8; rgba.len()];
        for (src, dst) in rgba.chunks_exact(4).zip(bgra.chunks_exact_mut(4)) {
            let a = src[3] as u32;
            // Windows 32bpp icon bitmaps use premultiplied BGRA
            dst[0] = ((src[2] as u32 * a + 127) / 255) as u8; // B
            dst[1] = ((src[1] as u32 * a + 127) / 255) as u8; // G
            dst[2] = ((src[0] as u32 * a + 127) / 255) as u8; // R
            dst[3] = src[3]; // A
        }

        let mask_bytes = vec![0u8; ((size * size) / 8) as usize];
        let hbm_color = CreateBitmap(
            size as i32,
            size as i32,
            1,
            32,
            bgra.as_ptr() as *const _,
        );
        let hbm_mask = CreateBitmap(
            size as i32,
            size as i32,
            1,
            1,
            mask_bytes.as_ptr() as *const _,
        );

        let info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let hicon = CreateIconIndirect(&info);

        if !hbm_mask.is_null() {
            DeleteObject(hbm_mask as _);
        }
        if !hbm_color.is_null() {
            DeleteObject(hbm_color as _);
        }
        hicon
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

    pub fn request_show_main_window() {
        let class = to_wide("DeskflowRSTrayWindowClass");
        unsafe {
            let hwnd = FindWindowW(class.as_ptr(), ptr::null());
            if !hwnd.is_null() {
                PostMessageW(hwnd, WM_SHOW_MAIN_WINDOW, 0, 0);
            } else {
                show_main_window();
            }
        }
    }

    pub fn spawn_tray_thread(tx: Sender<TrayEvent>, egui_ctx: egui::Context) -> u32 {
        let (tid_tx, tid_rx) = std::sync::mpsc::channel::<u32>();

        thread::Builder::new()
            .name("deskflow-rs-tray".to_string())
            .spawn(move || unsafe {
                let tid = GetCurrentThreadId();
                let _ = tid_tx.send(tid);

                let tb_msg_name = to_wide("TaskbarCreated");
                WM_TASKBAR_CREATED.store(RegisterWindowMessageW(tb_msg_name.as_ptr()), Ordering::SeqCst);

                let hinstance = GetModuleHandleW(ptr::null());
                let class_name = to_wide("DeskflowRSTrayWindowClass");
                // Prefer the embedded multi-size Windows icon resource (compiled in via build.rs);
                // fall back to procedural rendering if missing.
                let loaded_icon = windows_sys::Win32::UI::WindowsAndMessaging::LoadImageW(
                    hinstance,
                    1 as *const u16,
                    windows_sys::Win32::UI::WindowsAndMessaging::IMAGE_ICON,
                    0,
                    0,
                    windows_sys::Win32::UI::WindowsAndMessaging::LR_DEFAULTSIZE,
                ) as HICON;
                let hicon = if !loaded_icon.is_null() {
                    loaded_icon
                } else {
                    create_brand_hicon()
                };

                let wc = WNDCLASSW {
                    style: 0,
                    lpfnWndProc: Some(tray_wnd_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hinstance,
                    hIcon: hicon,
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
                    if !hicon.is_null() {
                        DestroyIcon(hicon);
                    }
                    return;
                }

                let mut nid: NOTIFYICONDATAW = mem::zeroed();
                nid.cbSize = mem::size_of::<NOTIFYICONDATAW>() as u32;
                nid.hWnd = hwnd;
                nid.uID = TRAY_UID;
                nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
                nid.uCallbackMessage = WM_TRAY_ICON;
                nid.hIcon = hicon;

                let tip = to_wide("Deskflow RS");
                let copy_len = tip.len().min(nid.szTip.len());
                nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);

                if let Ok(mut g) = TRAY_CTX.lock() {
                    *g = Some(TrayContext { tx, egui_ctx });
                }

                TRAY_NID.with(|cell| {
                    *cell.borrow_mut() = Some(nid);
                });

                Shell_NotifyIconW(NIM_ADD, &nid);

                let mut msg: MSG = mem::zeroed();
                while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                Shell_NotifyIconW(NIM_DELETE, &nid);
                TRAY_NID.with(|cell| {
                    *cell.borrow_mut() = None;
                });
                DestroyWindow(hwnd);
                if !hicon.is_null() {
                    DestroyIcon(hicon);
                }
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
        let taskbar_created = WM_TASKBAR_CREATED.load(Ordering::SeqCst);
        if msg == WM_SHOW_MAIN_WINDOW {
            show_main_window();
            emit(TrayEvent::Show);
            return 0;
        }
        if taskbar_created != 0 && msg == taskbar_created {
            TRAY_NID.with(|cell| {
                if let Some(nid) = cell.borrow().as_ref() {
                    Shell_NotifyIconW(NIM_ADD, nid);
                }
            });
            return 0;
        }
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
        let lbl_lang = to_wide("Switch Language");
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
                // Remove tray icon immediately and guarantee clean exit even when the main
                // window is hidden in the tray (where winit/eframe may pause update() ticks).
                TRAY_NID.with(|cell| {
                    if let Some(nid) = cell.borrow().as_ref() {
                        Shell_NotifyIconW(NIM_DELETE, nid);
                    }
                });
                emit(TrayEvent::Quit);
                std::thread::spawn(|| {
                    std::thread::sleep(std::time::Duration::from_millis(220));
                    std::process::exit(0);
                });
            }
            _ => {}
        }
    }
}
