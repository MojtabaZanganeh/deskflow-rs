use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use deskflow_rs_protocol::MouseBtn;

#[cfg(windows)]
mod cursor;

/// Virtual desktop bounds in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenBounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Default for ScreenBounds {
    fn default() -> Self {
        Self {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        }
    }
}

/// Operating mode for the low-level Windows input hook thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookMode {
    /// Server mode: tracks cursor edges, optionally captures input, and detects Alt+Shift.
    Server,
    /// Client mode: never blocks input; only listens passively for local Alt+Shift chords.
    ClientPassive,
}

/// Raw events emitted from the low-level Windows hooks to the engine loop.
#[derive(Debug, Clone)]
pub enum RawInputEvent {
    // Keep queued local positions distinct from raw deltas across a handoff.
    MousePosition { x: i32, y: i32 },
    MouseDelta {
        dx: i32,
        dy: i32,
    },
    MouseButton {
        button: MouseBtn,
        pressed: bool,
    },
    MouseWheel {
        dx: i32,
        dy: i32,
    },
    Key {
        vk: u16,
        scan: u16,
        extended: bool,
        pressed: bool,
    },
    /// Fired whenever a clean `Alt + Shift` chord finishes releasing locally (language switch).
    AltShiftTriggered,
    /// Fired whenever a clean `Ctrl + Shift` chord finishes releasing locally (variant switch e.g. FA <-> FAS).
    CtrlShiftTriggered,
    /// Fired when `Ctrl + Alt + Esc` is pressed on the server (emergency return).
    EmergencyReturn,
    /// Fired when `Scroll Lock` is pressed on the server (pause/resume sharing).
    TogglePause,
}

/// Handle controlling the background Windows hook thread.
pub struct HookHandle {
    thread_id: u32,
    #[cfg(windows)]
    cursor_window: isize,
    join: Option<thread::JoinHandle<()>>,
    pub capturing: Arc<AtomicBool>,
}

impl HookHandle {
    pub fn set_capturing(&self, active: bool) -> bool {
        // The hook thread changes its capture flag and hider in one operation.
        let ok = self.set_cursor_hidden(active);
        self.capturing.store(active && ok, Ordering::SeqCst);
        if !ok {
            sync_capture_flag(false);
        }
        ok
    }

    pub fn return_at(&self, x: i32, y: i32) -> bool {
        #[cfg(windows)]
        if cursor::return_at(self.cursor_window, x, y) {
            self.capturing.store(false, Ordering::SeqCst);
            return true;
        }
        let _ = (x, y);
        self.set_capturing(false);
        false
    }

    pub fn set_cursor_hidden(&self, hidden: bool) -> bool {
        #[cfg(windows)]
        return cursor::set_hidden(self.cursor_window, hidden);
        #[cfg(not(windows))]
        { let _ = hidden; true }
    }

    pub fn is_capturing(&self) -> bool {
        self.capturing.load(Ordering::SeqCst)
    }

    pub fn stop(&mut self) {
        if self.join.is_none() {
            return;
        }
        stop_hook_thread(self.thread_id);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for HookHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Actions executed on the clean desktop-attached `InputInjector` worker thread.
#[derive(Debug, Clone, Copy)]
pub enum InjectAction {
    MouseAbs {
        norm_x: f32,
        norm_y: f32,
    },
    MouseRel {
        dx: i32,
        dy: i32,
    },
    MouseButton {
        button: MouseBtn,
        pressed: bool,
    },
    MouseWheel {
        dx: i32,
        dy: i32,
    },
    Key {
        vk: u16,
        scan: u16,
        extended: bool,
        pressed: bool,
    },
    ReleaseAllKeys,
    ReleaseServerStuckMods,
    SetCursorPos {
        x: i32,
        y: i32,
    },
    RestoreCursorCenter,
    EnsureClientCursor,
}

enum InjectorMessage {
    Action(InjectAction),
    Flush(Sender<()>),
}

/// Result returned whenever `InputInjector` spawns a thread to attach to the active input desktop.
#[derive(Debug, Clone)]
pub struct DesktopAttachResult {
    pub desktop_name: String,
    pub attached: bool,
    pub win32_error: u32,
}

/// Dedicated clean worker thread that performs all `SendInput` / `SetCursorPos` calls on the
/// currently active Windows input desktop (`Default` or UAC/Lock Screen `Winlogon`).
///
/// Running injection on a dedicated thread that has NO windows, NO hooks, and NO clipboard/IME
/// calls guarantees `SetThreadDesktop(OpenInputDesktop(...))` succeeds reliably when Windows
/// switches to the UAC Secure Desktop (just like original Deskflow's `MSWindowsDesks`).
pub struct InputInjector {
    tx: Option<Sender<InjectorMessage>>,
    join: Option<thread::JoinHandle<()>>,
    send_failed: Arc<AtomicBool>,
    failed_action: Arc<Mutex<Option<InjectAction>>>,
    last_reattach: Instant,
    pub current_desktop: String,
    pub last_attach_ok: bool,
}

impl InputInjector {
    pub fn new() -> (Self, DesktopAttachResult) {
        let send_failed = Arc::new(AtomicBool::new(false));
        let failed_action = Arc::new(Mutex::new(None));
        let (tx, join, res) = Self::spawn_worker(
            Arc::clone(&send_failed),
            Arc::clone(&failed_action),
        );
        let me = Self {
            tx: Some(tx),
            join: Some(join),
            send_failed,
            failed_action,
            last_reattach: Instant::now(),
            current_desktop: res.desktop_name.clone(),
            last_attach_ok: res.attached,
        };
        (me, res)
    }

    fn spawn_worker(
        send_failed: Arc<AtomicBool>,
        failed_action: Arc<Mutex<Option<InjectAction>>>,
    ) -> (Sender<InjectorMessage>, thread::JoinHandle<()>, DesktopAttachResult) {
        let (tx, rx) = mpsc::channel::<InjectorMessage>();
        let (ready_tx, ready_rx) = mpsc::channel::<DesktopAttachResult>();

        let join = thread::Builder::new()
            .name("deskflow-rs-injector".to_string())
            .spawn(move || {
                // Attach to the active input desktop FIRST before any other Win32 call!
                // Hold the HDESK open until this thread exits so the desktop stays valid.
                let (hdesk, attach) = platform::attach_current_thread_keep_handle();
                let _ = ready_tx.send(attach);

                while let Ok(message) = rx.recv() {
                    let action = match message {
                        InjectorMessage::Action(action) => action,
                        InjectorMessage::Flush(done) => {
                            let _ = done.send(());
                            continue;
                        }
                    };
                    if !platform::exec_inject_action(action) {
                        if let Ok(mut slot) = failed_action.lock() {
                            *slot = Some(action);
                        }
                        send_failed.store(true, Ordering::SeqCst);
                    }
                }

                platform::close_desktop_handle(hdesk);
            })
            .expect("failed to spawn input injector thread");

        let res = ready_rx.recv().unwrap_or(DesktopAttachResult {
            desktop_name: String::new(),
            attached: false,
            win32_error: 0,
        });
        (tx, join, res)
    }

    /// Stops the old worker thread and spawns a fresh clean thread attached to the current
    /// active input desktop (`Default` or `Winlogon`).
    pub fn reattach(&mut self) -> DesktopAttachResult {
        self.stop_worker();
        self.send_failed.store(false, Ordering::SeqCst);
        self.last_reattach = Instant::now();
        let (tx, join, res) = Self::spawn_worker(
            Arc::clone(&self.send_failed),
            Arc::clone(&self.failed_action),
        );
        self.tx = Some(tx);
        self.join = Some(join);
        self.last_attach_ok = res.attached;
        if res.attached && !res.desktop_name.is_empty() {
            self.current_desktop = res.desktop_name.clone();
        }
        res
    }

    /// Dispatches an input action. If a previous `SendInput` returned `0` (e.g., UAC opened
    /// between desktop polls), immediately reattaches to the new desktop and replays once.
    pub fn send(&mut self, action: InjectAction) -> Option<DesktopAttachResult> {
        let mut reattach_res = None;
        if self.send_failed.swap(false, Ordering::SeqCst)
            && self.last_reattach.elapsed() >= Duration::from_millis(120)
        {
            let prev_desk = self.current_desktop.clone();
            let retry_action = self.failed_action.lock().ok().and_then(|mut s| s.take());
            let res = self.reattach();
            if res.attached && !res.desktop_name.is_empty() && res.desktop_name != prev_desk {
                if let (Some(prev), Some(tx)) = (retry_action, &self.tx) {
                    let _ = tx.send(InjectorMessage::Action(prev));
                }
            }
            reattach_res = Some(res);
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send(InjectorMessage::Action(action));
        }
        reattach_res
    }

    /// Finish queued moves and button releases before parking the local cursor.
    pub fn flush(&self) {
        if let Some(tx) = &self.tx {
            let (done, wait) = mpsc::channel();
            if tx.send(InjectorMessage::Flush(done)).is_ok() {
                let _ = wait.recv_timeout(Duration::from_millis(250));
            }
        }
    }

    pub fn stop_worker(&mut self) {
        self.tx.take();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for InputInjector {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

#[cfg(windows)]
mod platform {
    use std::ptr;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::mpsc::Sender;
    use std::sync::{Arc, Mutex};
    use std::thread;

    use deskflow_rs_protocol::MouseBtn;
    use windows_sys::Win32::Foundation::{GetLastError, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::StationsAndDesktops::{
        CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, SetThreadDesktop,
        DF_ALLOWOTHERACCOUNTHOOK, UOI_NAME,
    };
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::{
        GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE,
        RAWINPUTHEADER, RIDEV_INPUTSINK, RID_INPUT, RIM_TYPEMOUSE,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
        KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
        MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
        MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
        MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, VK_CONTROL, VK_ESCAPE,
        VK_LCONTROL, VK_LMENU, VK_MENU, VK_RCONTROL, VK_RMENU, VK_SCROLL,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
        GetCursorPos, GetMessageW, GetSystemMetrics, PostThreadMessageW, RegisterClassW,
        SetCursorPos, SetProcessDPIAware, SetWindowsHookExW, SystemParametersInfoW,
        TranslateMessage, UnhookWindowsHookEx, HHOOK, HWND_MESSAGE, KBDLLHOOKSTRUCT,
        LLKHF_EXTENDED, LLKHF_INJECTED, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, SM_CXSCREEN,
        SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        WH_KEYBOARD_LL, WH_MOUSE_LL, WM_INPUT, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP,
        WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT,
        WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
        WNDCLASSW, XBUTTON1, XBUTTON2,
    };

    use super::{DesktopAttachResult, HookHandle, HookMode, InjectAction, RawInputEvent, ScreenBounds};
    use crate::language::AltShiftTracker;

    struct HookGlobals {
        tx: Option<Sender<RawInputEvent>>,
        mode: HookMode,
        tracker: AltShiftTracker,
        ctrl_down: bool,
        alt_down: bool,
        pressed_keys: Vec<(u16, u16, bool)>,
        pressed_buttons: Vec<MouseBtn>,
    }

    static HOOK_STATE: Mutex<HookGlobals> = Mutex::new(HookGlobals {
        tx: None,
        mode: HookMode::Server,
        tracker: AltShiftTracker::new(),
        ctrl_down: false,
        alt_down: false,
        pressed_keys: Vec::new(),
        pressed_buttons: Vec::new(),
    });

    static CAPTURING: AtomicBool = AtomicBool::new(false);
    static SHIFT_L_DOWN: AtomicBool = AtomicBool::new(false);
    static SHIFT_R_DOWN: AtomicBool = AtomicBool::new(false);
    static CTRL_DOWN: AtomicBool = AtomicBool::new(false);
    static ALT_DOWN: AtomicBool = AtomicBool::new(false);
    static HOOK_ACTIVE_COUNT: AtomicU32 = AtomicU32::new(0);
    static LAST_RAW_WHEEL_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    /// Unique tag written into `dwExtraInfo` on our own `SendInput` events so low-level hooks
    /// ignore our own synthetic input while STILL capturing Windows Precision TouchPad gestures
    /// (two-finger scroll, pinch-to-zoom, tap-to-click) that Windows marks with `LLMHF_INJECTED`!
    const DESKFLOW_EXTRA_INFO: usize = 0x4446_5253;

    fn mono_ms() -> u64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    /// Returns `(left_shift_held, right_shift_held)` as observed by the low-level keyboard hook.
    pub fn held_shift_keys() -> (bool, bool) {
        (
            SHIFT_L_DOWN.load(Ordering::SeqCst),
            SHIFT_R_DOWN.load(Ordering::SeqCst),
        )
    }

    /// Sends synthetic `KEYUP` events for Ctrl/Alt on the local Server OS if Windows or the hook
    /// believes they may still be latched down (prevents stuck Ctrl-zooming on scroll).
    pub fn release_server_stuck_mods() {
        let ctrl_was_down = CTRL_DOWN.swap(false, Ordering::SeqCst);
        let alt_was_down = ALT_DOWN.swap(false, Ordering::SeqCst);
        let mut inputs: Vec<INPUT> = Vec::with_capacity(4);
        let push_up = |list: &mut Vec<INPUT>, vk: u16, scan: u16, ext: bool| {
            let mut flags = KEYEVENTF_KEYUP;
            if ext {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            list.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: scan,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        };
        if ctrl_was_down {
            push_up(&mut inputs, 0xA2, 0x1D, false); // VK_LCONTROL
            push_up(&mut inputs, 0xA3, 0x1D, true);  // VK_RCONTROL
        }
        if alt_was_down {
            push_up(&mut inputs, 0xA4, 0x38, false); // VK_LMENU
            push_up(&mut inputs, 0xA5, 0x38, true);  // VK_RMENU
        }
        if !inputs.is_empty() {
            unsafe {
                SendInput(
                    inputs.len() as u32,
                    inputs.as_ptr(),
                    std::mem::size_of::<INPUT>() as i32,
                );
            }
        }
    }

    /// Enables physical-pixel DPI awareness so `GetSystemMetrics`, `GetCursorPos`,
    /// `SetCursorPos`, and `WH_MOUSE_LL` (`MSLLHOOKSTRUCT.pt`) all share exact physical coordinates
    /// even when Windows display scaling is set to 125% / 150% / 175%.
    pub fn ensure_dpi_aware() {
        unsafe {
            SetProcessDPIAware();
        }
    }

    pub fn primary_screen_bounds() -> ScreenBounds {
        unsafe {
            let w = GetSystemMetrics(SM_CXSCREEN).max(640);
            let h = GetSystemMetrics(SM_CYSCREEN).max(480);
            ScreenBounds {
                x: 0,
                y: 0,
                width: w,
                height: h,
            }
        }
    }

    pub fn virtual_screen_bounds() -> ScreenBounds {
        unsafe {
            let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let w = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(640);
            let h = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(480);
            ScreenBounds {
                x,
                y,
                width: w,
                height: h,
            }
        }
    }

    pub fn get_cursor_pos() -> (i32, i32) {
        let mut pt = POINT { x: 0, y: 0 };
        unsafe {
            GetCursorPos(&mut pt);
        }
        (pt.x, pt.y)
    }

    pub fn set_cursor_pos(x: i32, y: i32) {
        unsafe {
            SetCursorPos(x, y);
        }
    }

    /// Returns the name of the currently active input desktop (e.g., `"Default"` or `"Winlogon"`).
    pub fn input_desktop_name() -> String {
        const DESKTOP_READOBJECTS: u32 = 0x0001;
        unsafe {
            let hdesk = OpenInputDesktop(DF_ALLOWOTHERACCOUNTHOOK, 0, DESKTOP_READOBJECTS);
            if hdesk.is_null() {
                return String::new();
            }
            let mut buf = [0u16; 128];
            let mut needed = 0u32;
            let ok = GetUserObjectInformationW(
                hdesk as _,
                UOI_NAME,
                buf.as_mut_ptr() as _,
                (buf.len() * std::mem::size_of::<u16>()) as u32,
                &mut needed,
            );
            CloseDesktop(hdesk);
            if ok == 0 {
                return String::new();
            }
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            String::from_utf16_lossy(&buf[..len])
        }
    }

    /// Opens the currently active input desktop using Deskflow's proven permission flags
    /// (with fallbacks for varying Windows security descriptors).
    fn open_input_desktop_handle() -> isize {
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const DESKTOP_READOBJECTS: u32 = 0x0001;
        const DESKTOP_CREATEWINDOW: u32 = 0x0002;
        const DESKTOP_HOOKCONTROL: u32 = 0x0008;
        const DESKTOP_WRITEOBJECTS: u32 = 0x0080;
        const DESKTOP_ALL_ACCESS: u32 = 0x01FF;

        unsafe {
            let primary_access = DESKTOP_CREATEWINDOW
                | DESKTOP_HOOKCONTROL
                | DESKTOP_READOBJECTS
                | DESKTOP_WRITEOBJECTS
                | GENERIC_WRITE;
            let mut hdesk = OpenInputDesktop(DF_ALLOWOTHERACCOUNTHOOK, 1, primary_access);
            if hdesk.is_null() {
                hdesk = OpenInputDesktop(0, 0, DESKTOP_ALL_ACCESS);
            }
            if hdesk.is_null() {
                hdesk = OpenInputDesktop(
                    0,
                    0,
                    DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS | DESKTOP_HOOKCONTROL,
                );
            }
            hdesk as isize
        }
    }

    fn query_desktop_handle_name(hdesk: isize) -> String {
        if hdesk == 0 {
            return String::new();
        }
        unsafe {
            let mut buf = [0u16; 128];
            let mut needed = 0u32;
            let ok = GetUserObjectInformationW(
                hdesk as _,
                UOI_NAME,
                buf.as_mut_ptr() as _,
                (buf.len() * std::mem::size_of::<u16>()) as u32,
                &mut needed,
            );
            if ok == 0 {
                return String::new();
            }
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            String::from_utf16_lossy(&buf[..len])
        }
    }

    /// Attaches the calling clean thread to the active input desktop and returns the open
    /// desktop handle so the caller keeps it alive for the thread's lifetime.
    pub fn attach_current_thread_keep_handle() -> (isize, DesktopAttachResult) {
        let hdesk = open_input_desktop_handle();
        if hdesk == 0 {
            let err = unsafe { GetLastError() };
            return (
                0,
                DesktopAttachResult {
                    desktop_name: input_desktop_name(),
                    attached: false,
                    win32_error: err,
                },
            );
        }
        let desktop_name = query_desktop_handle_name(hdesk);
        let ok = unsafe { SetThreadDesktop(hdesk as _) != 0 };
        if ok {
            (
                hdesk,
                DesktopAttachResult {
                    desktop_name,
                    attached: true,
                    win32_error: 0,
                },
            )
        } else {
            let err = unsafe { GetLastError() };
            unsafe {
                CloseDesktop(hdesk as _);
            }
            (
                0,
                DesktopAttachResult {
                    desktop_name,
                    attached: false,
                    win32_error: err,
                },
            )
        }
    }

    pub fn close_desktop_handle(handle: isize) {
        if handle != 0 {
            unsafe {
                CloseDesktop(handle as _);
            }
        }
    }

    /// Attaches the calling thread to the currently active input desktop (`Default` or `Winlogon`).
    /// Must be called on a thread that does not yet own any windows or hooks.
    pub fn attach_input_desktop() -> bool {
        let (hdesk, res) = attach_current_thread_keep_handle();
        // CloseDesktop does not detach the thread; Windows keeps the desktop ref while active
        close_desktop_handle(hdesk);
        res.attached
    }

    /// Executes a single input action on the current thread and returns `true` on success.
    pub fn exec_inject_action(action: InjectAction) -> bool {
        match action {
            InjectAction::MouseAbs { norm_x, norm_y } => inject_mouse_abs_checked(norm_x, norm_y),
            InjectAction::MouseRel { dx, dy } => inject_mouse_rel_checked(dx, dy),
            InjectAction::MouseButton { button, pressed } => {
                inject_mouse_button_checked(button, pressed)
            }
            InjectAction::MouseWheel { dx, dy } => inject_mouse_wheel_checked(dx, dy),
            InjectAction::Key {
                vk,
                scan,
                extended,
                pressed,
            } => inject_key_checked(vk, scan, extended, pressed),
            InjectAction::ReleaseAllKeys => {
                release_all_keys();
                true
            }
            InjectAction::ReleaseServerStuckMods => {
                release_server_stuck_mods();
                true
            }
            InjectAction::SetCursorPos { x, y } => {
                set_cursor_pos(x, y);
                true
            }
            InjectAction::RestoreCursorCenter => {
                restore_cursor_to_center();
                true
            }
            InjectAction::EnsureClientCursor => {
                ensure_client_cursor_visible();
                true
            }
        }
    }

    /// Ensures Windows renders the mouse cursor on a Client PC even when no physical mouse
    /// is plugged in (`SM_MOUSEPRESENT == 0`) or freshly booted before local mouse input.
    /// Matches official Deskflow's `MSWindowsComputer::setupMouseKeys()` fix verbatim!
    pub fn ensure_client_cursor_visible() {
        const SM_MOUSEPRESENT: i32 = 19;
        const SPI_GETMOUSEKEYS: u32 = 0x0036;
        const SPI_SETMOUSEKEYS: u32 = 0x0037;
        const SPIF_SENDCHANGE: u32 = 0x0002;
        const MKF_MOUSEKEYSON: u32 = 0x0000_0001;
        const MKF_AVAILABLE: u32 = 0x0000_0002;
        const MKF_REPLACENUMBERS: u32 = 0x0000_0080;

        #[repr(C)]
        struct MouseKeys {
            cb_size: u32,
            dw_flags: u32,
            i_max_speed: u32,
            i_time_to_max_speed: u32,
            i_ctrl_speed: u32,
            dw_reserved1: u32,
            dw_reserved2: u32,
        }

        unsafe {
            // Only needed when Windows reports no physical mouse present!
            if GetSystemMetrics(SM_MOUSEPRESENT) != 0 {
                return;
            }
            let mut mk = MouseKeys {
                cb_size: std::mem::size_of::<MouseKeys>() as u32,
                dw_flags: 0,
                i_max_speed: 0,
                i_time_to_max_speed: 0,
                i_ctrl_speed: 0,
                dw_reserved1: 0,
                dw_reserved2: 0,
            };
            if SystemParametersInfoW(
                SPI_GETMOUSEKEYS,
                mk.cb_size,
                &mut mk as *mut MouseKeys as *mut _,
                0,
            ) != 0
            {
                let desired = MKF_AVAILABLE | MKF_MOUSEKEYSON | MKF_REPLACENUMBERS;
                if mk.dw_flags != desired {
                    mk.dw_flags = desired;
                    SystemParametersInfoW(
                        SPI_SETMOUSEKEYS,
                        mk.cb_size,
                        &mut mk as *mut MouseKeys as *mut _,
                        SPIF_SENDCHANGE,
                    );
                }
            }
        }
    }

    /// Moves the cursor back to the visible center of the virtual desktop AND emits a real
    /// `SendInput` mouse move so Windows 10/11 renders the cursor immediately after boot/login.
    pub fn restore_cursor_to_center() {
        let b = virtual_screen_bounds();
        let cx = b.x + b.width / 2;
        let cy = b.y + b.height / 2;
        set_cursor_pos(cx, cy);
        let _ = inject_mouse_abs_checked(0.5, 0.5);
        let _ = inject_mouse_rel_checked(1, 0);
    }

    unsafe extern "system" fn raw_input_wnd_proc(
        hwnd: windows_sys::Win32::Foundation::HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_INPUT && CAPTURING.load(Ordering::SeqCst) {
            let mut size: u32 = std::mem::size_of::<RAWINPUT>() as u32;
            let mut raw: RAWINPUT = std::mem::zeroed();
            let copied = GetRawInputData(
                lparam as HRAWINPUT,
                RID_INPUT,
                &mut raw as *mut RAWINPUT as *mut _,
                &mut size,
                std::mem::size_of::<RAWINPUTHEADER>() as u32,
            );
            if copied != u32::MAX && raw.header.dwType == RIM_TYPEMOUSE {
                let mouse = raw.data.mouse;
                // 1. Hardware relative mouse & TouchPad pointer deltas (bit 0 == 0 => MOUSE_MOVE_RELATIVE)
                if (mouse.usFlags & 1) == 0 && (mouse.lLastX != 0 || mouse.lLastY != 0) {
                    if let Ok(g) = HOOK_STATE.lock() {
                        if let Some(tx) = &g.tx {
                            let _ = tx.send(RawInputEvent::MouseDelta {
                                dx: mouse.lLastX,
                                dy: mouse.lLastY,
                            });
                        }
                    }
                }
                // 2. Precision TouchPad two-finger vertical/horizontal scroll & mouse wheel deltas
                //    (ignore synthetic SendInput events where hDevice is null).
                if !raw.header.hDevice.is_null() {
                    const RI_MOUSE_WHEEL: u16 = 0x0400;
                    const RI_MOUSE_HWHEEL: u16 = 0x0800;
                    let btn_flags = mouse.Anonymous.Anonymous.usButtonFlags;
                    let btn_data = mouse.Anonymous.Anonymous.usButtonData;
                    let delta = (btn_data as i16) as i32;
                    if delta != 0 && (btn_flags & (RI_MOUSE_WHEEL | RI_MOUSE_HWHEEL)) != 0 {
                        LAST_RAW_WHEEL_MS.store(mono_ms(), Ordering::SeqCst);
                        let (dx, dy) = if (btn_flags & RI_MOUSE_WHEEL) != 0 {
                            (0, delta)
                        } else {
                            (delta, 0)
                        };
                        if let Ok(g) = HOOK_STATE.lock() {
                            if let Some(tx) = &g.tx {
                                let _ = tx.send(RawInputEvent::MouseWheel { dx, dy });
                            }
                        }
                    }
                }
            }
            return 0;
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    pub fn start_hooks(
        mode: HookMode,
        tx: Sender<RawInputEvent>,
        capturing: Arc<AtomicBool>,
    ) -> HookHandle {
        {
            let mut g = HOOK_STATE.lock().unwrap();
            g.tx = Some(tx);
            g.mode = mode;
            g.tracker.reset();
            g.ctrl_down = false;
            g.alt_down = false;
        }
        CAPTURING.store(false, Ordering::SeqCst);
        HOOK_ACTIVE_COUNT.fetch_add(1, Ordering::SeqCst);

        let (tid_tx, tid_rx) = std::sync::mpsc::channel::<(u32, isize)>();

        let join = thread::Builder::new()
            .name("deskflow-rs-winhook".to_string())
            .spawn(move || unsafe {
                // Attach to the active input desktop (Winlogon pre-login / Lock Screen / UAC / Default)
                // BEFORE creating hooks or message windows so SetThreadDesktop succeeds.
                attach_input_desktop();

                let tid = GetCurrentThreadId();
                let cursor_window = super::cursor::create(mode);

                let hmod = GetModuleHandleW(ptr::null());
                let kb_hook: HHOOK = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), hmod, 0);
                let ms_hook: HHOOK = if mode == HookMode::Server {
                    SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), hmod, 0)
                } else {
                    ptr::null_mut()
                };

                // Hidden message-only window receiving unclamped Raw Input mouse deltas
                // while the pointer is hidden on the primary monitor.
                let raw_hwnd = if mode == HookMode::Server {
                    let cls: Vec<u16> = "DeskflowRSRawInputClass"
                        .encode_utf16()
                        .chain(std::iter::once(0))
                        .collect();
                    let wc = WNDCLASSW {
                        style: 0,
                        lpfnWndProc: Some(raw_input_wnd_proc),
                        cbClsExtra: 0,
                        cbWndExtra: 0,
                        hInstance: hmod,
                        hIcon: ptr::null_mut(),
                        hCursor: ptr::null_mut(),
                        hbrBackground: ptr::null_mut(),
                        lpszMenuName: ptr::null(),
                        lpszClassName: cls.as_ptr(),
                    };
                    RegisterClassW(&wc);
                    let hwnd = CreateWindowExW(
                        0,
                        cls.as_ptr(),
                        cls.as_ptr(),
                        0,
                        0,
                        0,
                        0,
                        0,
                        HWND_MESSAGE,
                        ptr::null_mut(),
                        hmod,
                        ptr::null(),
                    );
                    if !hwnd.is_null() {
                        let rid = RAWINPUTDEVICE {
                            usUsagePage: 0x01, // Generic Desktop Controls
                            usUsage: 0x02,     // Mouse
                            dwFlags: RIDEV_INPUTSINK,
                            hwndTarget: hwnd,
                        };
                        RegisterRawInputDevices(
                            &rid,
                            1,
                            std::mem::size_of::<RAWINPUTDEVICE>() as u32,
                        );
                    }
                    hwnd
                } else {
                    ptr::null_mut()
                };

                let mut msg = MSG {
                    hwnd: ptr::null_mut(),
                    message: 0,
                    wParam: 0,
                    lParam: 0,
                    time: 0,
                    pt: POINT { x: 0, y: 0 },
                };

                let _ = tid_tx.send((tid, cursor_window as isize));
                while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                if !cursor_window.is_null() {
                    DestroyWindow(cursor_window);
                }
                if !raw_hwnd.is_null() {
                    DestroyWindow(raw_hwnd);
                }
                if !kb_hook.is_null() {
                    UnhookWindowsHookEx(kb_hook);
                }
                if !ms_hook.is_null() {
                    UnhookWindowsHookEx(ms_hook);
                }
                CAPTURING.store(false, Ordering::SeqCst);
                if let Ok(mut g) = HOOK_STATE.lock() {
                    g.tx = None;
                }
                HOOK_ACTIVE_COUNT.fetch_sub(1, Ordering::SeqCst);
            })
            .expect("failed to spawn Windows hook thread");

        let (thread_id, cursor_window) = tid_rx.recv().unwrap_or_default();
        HookHandle {
            thread_id,
            cursor_window,
            join: Some(join),
            capturing,
        }
    }

    pub fn sync_capture_flag(active: bool) {
        CAPTURING.store(active, Ordering::SeqCst);
    }

    pub fn stop_hook_thread(thread_id: u32) {
        if thread_id != 0 {
            unsafe {
                PostThreadMessageW(thread_id, WM_QUIT, 0, 0);
            }
        }
    }

    unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code >= 0 && lparam != 0 {
            let info = &*(lparam as *const KBDLLHOOKSTRUCT);
            // Never re-capture synthetic events generated by SendInput
            if (info.flags & LLKHF_INJECTED) != 0 {
                return CallNextHookEx(ptr::null_mut(), code, wparam, lparam);
            }

            let msg = wparam as u32;
            let pressed = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
            let released = matches!(msg, WM_KEYUP | WM_SYSKEYUP);
            if !pressed && !released {
                return CallNextHookEx(ptr::null_mut(), code, wparam, lparam);
            }

            let vk = info.vkCode as u16;
            let scan = info.scanCode as u16;
            let extended = (info.flags & LLKHF_EXTENDED) != 0;

            let mut suppress = false;

            if let Ok(mut g) = HOOK_STATE.lock() {
                if matches!(vk, VK_CONTROL | VK_LCONTROL | VK_RCONTROL) {
                    g.ctrl_down = pressed;
                    CTRL_DOWN.store(pressed, Ordering::SeqCst);
                }
                if matches!(vk, VK_MENU | VK_LMENU | VK_RMENU) {
                    g.alt_down = pressed;
                    ALT_DOWN.store(pressed, Ordering::SeqCst);
                }
                if vk == 0xA0 {
                    SHIFT_L_DOWN.store(pressed, Ordering::SeqCst);
                } else if vk == 0xA1 {
                    SHIFT_R_DOWN.store(pressed, Ordering::SeqCst);
                } else if vk == 0x10 && !pressed {
                    SHIFT_L_DOWN.store(false, Ordering::SeqCst);
                    SHIFT_R_DOWN.store(false, Ordering::SeqCst);
                }

                // Emergency return hotkey: Ctrl + Alt + Esc
                if g.mode == HookMode::Server && pressed && vk == VK_ESCAPE && g.ctrl_down && g.alt_down
                {
                    if let Some(tx) = &g.tx {
                        let _ = tx.send(RawInputEvent::EmergencyReturn);
                    }
                    CAPTURING.store(false, Ordering::SeqCst);
                    return 1;
                }

                // Pause/resume hotkey: Scroll Lock
                if g.mode == HookMode::Server && pressed && vk == VK_SCROLL {
                    if let Some(tx) = &g.tx {
                        let _ = tx.send(RawInputEvent::TogglePause);
                    }
                }

                // Track Alt + Shift (language) and Ctrl + Shift (variant e.g. FA <-> FAS) on BOTH PCs!
                match g.tracker.on_key_chord(vk, pressed) {
                    Some(crate::language::LayoutChord::AltShift) => {
                        if let Some(tx) = &g.tx {
                            let _ = tx.send(RawInputEvent::AltShiftTriggered);
                        }
                    }
                    Some(crate::language::LayoutChord::CtrlShift) => {
                        if let Some(tx) = &g.tx {
                            let _ = tx.send(RawInputEvent::CtrlShiftTriggered);
                        }
                    }
                    None => {}
                }

                let is_mod_vk = matches!(
                    vk,
                    0x10 | 0xA0 | 0xA1 | 0x11 | 0xA2 | 0xA3 | 0x12 | 0xA4 | 0xA5 | 0x5B | 0x5C
                );
                if g.mode == HookMode::Server && CAPTURING.load(Ordering::SeqCst) {
                    if let Some(tx) = &g.tx {
                        let _ = tx.send(RawInputEvent::Key {
                            vk,
                            scan,
                            extended,
                            pressed,
                        });
                    }
                    // NEVER swallow modifier KEYUP events on the Server OS so Ctrl/Alt/Shift/Win
                    // can never get stuck down (e.g. Ctrl-zooming on scroll).
                    suppress = !(is_mod_vk && released);
                }
            }

            if suppress {
                return 1;
            }
        }
        CallNextHookEx(ptr::null_mut(), code, wparam, lparam)
    }

    unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code >= 0 && lparam != 0 {
            let info = &*(lparam as *const MSLLHOOKSTRUCT);
            // Ignore our OWN SendInput events (tagged with DESKFLOW_EXTRA_INFO).
            // Allow Windows Precision TouchPad synthesized events (2-finger scroll, tap, pinch-zoom)
            // even when Windows sets LLMHF_INJECTED!
            if info.dwExtraInfo == DESKFLOW_EXTRA_INFO {
                return CallNextHookEx(ptr::null_mut(), code, wparam, lparam);
            }
            if (info.flags & LLMHF_INJECTED) != 0 {
                let msg = wparam as u32;
                let is_touchpad_gesture_msg = matches!(
                    msg,
                    WM_MOUSEWHEEL
                        | WM_MOUSEHWHEEL
                        | WM_LBUTTONDOWN
                        | WM_LBUTTONUP
                        | WM_RBUTTONDOWN
                        | WM_RBUTTONUP
                        | WM_MBUTTONDOWN
                        | WM_MBUTTONUP
                        | WM_XBUTTONDOWN
                        | WM_XBUTTONUP
                );
                if !is_touchpad_gesture_msg {
                    return CallNextHookEx(ptr::null_mut(), code, wparam, lparam);
                }
            }

            let msg = wparam as u32;
            let capturing = CAPTURING.load(Ordering::SeqCst);

            let event = match msg {
                WM_MOUSEMOVE if !capturing => Some(RawInputEvent::MousePosition {
                    x: info.pt.x,
                    y: info.pt.y,
                }),
                WM_MOUSEMOVE => None,
                WM_LBUTTONDOWN if capturing => Some(RawInputEvent::MouseButton {
                    button: MouseBtn::Left,
                    pressed: true,
                }),
                WM_LBUTTONUP if capturing => Some(RawInputEvent::MouseButton {
                    button: MouseBtn::Left,
                    pressed: false,
                }),
                WM_RBUTTONDOWN if capturing => Some(RawInputEvent::MouseButton {
                    button: MouseBtn::Right,
                    pressed: true,
                }),
                WM_RBUTTONUP if capturing => Some(RawInputEvent::MouseButton {
                    button: MouseBtn::Right,
                    pressed: false,
                }),
                WM_MBUTTONDOWN if capturing => Some(RawInputEvent::MouseButton {
                    button: MouseBtn::Middle,
                    pressed: true,
                }),
                WM_MBUTTONUP if capturing => Some(RawInputEvent::MouseButton {
                    button: MouseBtn::Middle,
                    pressed: false,
                }),
                WM_XBUTTONDOWN | WM_XBUTTONUP if capturing => {
                    let xbtn = ((info.mouseData >> 16) & 0xFFFF) as u32;
                    let button = if xbtn == (XBUTTON1 as u32) {
                        MouseBtn::X1
                    } else if xbtn == (XBUTTON2 as u32) {
                        MouseBtn::X2
                    } else {
                        MouseBtn::X1
                    };
                    Some(RawInputEvent::MouseButton {
                        button,
                        pressed: msg == WM_XBUTTONDOWN,
                    })
                }
                WM_MOUSEWHEEL if capturing => {
                    // Skip duplicate if WM_INPUT already emitted this wheel event within 25ms
                    let last = LAST_RAW_WHEEL_MS.load(Ordering::SeqCst);
                    if mono_ms().saturating_sub(last) > 25 {
                        let delta = ((info.mouseData >> 16) as i16) as i32;
                        Some(RawInputEvent::MouseWheel { dx: 0, dy: delta })
                    } else {
                        None
                    }
                }
                WM_MOUSEHWHEEL if capturing => {
                    let last = LAST_RAW_WHEEL_MS.load(Ordering::SeqCst);
                    if mono_ms().saturating_sub(last) > 25 {
                        let delta = ((info.mouseData >> 16) as i16) as i32;
                        Some(RawInputEvent::MouseWheel { dx: delta, dy: 0 })
                    } else {
                        None
                    }
                }
                _ => None,
            };

            if let Some(ev) = event {
                if let Ok(g) = HOOK_STATE.lock() {
                    if let Some(tx) = &g.tx {
                        let _ = tx.send(ev);
                    }
                }
            }

            if capturing {
                return 1;
            }
        }
        CallNextHookEx(ptr::null_mut(), code, wparam, lparam)
    }

    /// Injects an absolute mouse move using normalized `(0.0..=1.0)` coordinates.
    pub fn inject_mouse_abs_checked(norm_x: f32, norm_y: f32) -> bool {
        let nx = (norm_x.clamp(0.0, 1.0) * 65535.0).round() as i32;
        let ny = (norm_y.clamp(0.0, 1.0) * 65535.0).round() as i32;
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: nx,
                    dy: ny,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dwExtraInfo: DESKFLOW_EXTRA_INFO,
                },
            },
        };
        unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) > 0 }
    }

    pub fn inject_mouse_abs(norm_x: f32, norm_y: f32) {
        let _ = inject_mouse_abs_checked(norm_x, norm_y);
    }

    /// Injects a relative mouse delta in pixels.
    pub fn inject_mouse_rel_checked(dx: i32, dy: i32) -> bool {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE,
                    time: 0,
                    dwExtraInfo: DESKFLOW_EXTRA_INFO,
                },
            },
        };
        unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) > 0 }
    }

    pub fn inject_mouse_rel(dx: i32, dy: i32) {
        let _ = inject_mouse_rel_checked(dx, dy);
    }

    /// Injects a mouse button press or release.
    pub fn inject_mouse_button_checked(button: MouseBtn, pressed: bool) -> bool {
        let (flags, data) = match (button, pressed) {
            (MouseBtn::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (MouseBtn::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
            (MouseBtn::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (MouseBtn::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (MouseBtn::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (MouseBtn::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (MouseBtn::X1, true) => (MOUSEEVENTF_XDOWN, XBUTTON1 as u32),
            (MouseBtn::X1, false) => (MOUSEEVENTF_XUP, XBUTTON1 as u32),
            (MouseBtn::X2, true) => (MOUSEEVENTF_XDOWN, XBUTTON2 as u32),
            (MouseBtn::X2, false) => (MOUSEEVENTF_XUP, XBUTTON2 as u32),
        };
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: DESKFLOW_EXTRA_INFO,
                },
            },
        };
        let ok = unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) > 0 };
        if ok {
            if let Ok(mut state) = HOOK_STATE.lock() {
                state.pressed_buttons.retain(|&b| b != button);
                if pressed {
                    state.pressed_buttons.push(button);
                }
            }
        }
        ok
    }

    pub fn inject_mouse_button(button: MouseBtn, pressed: bool) {
        let _ = inject_mouse_button_checked(button, pressed);
    }

    /// Injects vertical or horizontal scroll wheel deltas.
    pub fn inject_mouse_wheel_checked(dx: i32, dy: i32) -> bool {
        let mut inputs = Vec::with_capacity(2);
        if dy != 0 {
            inputs.push(INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: dy as u32,
                        dwFlags: MOUSEEVENTF_WHEEL,
                        time: 0,
                        dwExtraInfo: DESKFLOW_EXTRA_INFO,
                    },
                },
            });
        }
        if dx != 0 {
            inputs.push(INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: dx as u32,
                        dwFlags: MOUSEEVENTF_HWHEEL,
                        time: 0,
                        dwExtraInfo: DESKFLOW_EXTRA_INFO,
                    },
                },
            });
        }
        if inputs.is_empty() {
            return true;
        }
        unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            ) > 0
        }
    }

    pub fn inject_mouse_wheel(dx: i32, dy: i32) {
        let _ = inject_mouse_wheel_checked(dx, dy);
    }

    /// Injects a keyboard event and tracks held keys so they can be released safely.
    /// Explicitly normalizes modifier scan codes & extended flags (fixes RSHIFT/LSHIFT drops).
    pub fn inject_key_checked(vk: u16, scan: u16, extended: bool, pressed: bool) -> bool {
        let (actual_scan, actual_ext) = match vk {
            0xA0 => (if scan != 0 { scan } else { 0x2A }, false), // VK_LSHIFT
            0xA1 => (if scan != 0 { scan } else { 0x36 }, false), // VK_RSHIFT
            0xA2 => (if scan != 0 { scan } else { 0x1D }, false), // VK_LCONTROL
            0xA3 => (if scan != 0 { scan } else { 0x1D }, true),  // VK_RCONTROL
            0xA4 => (if scan != 0 { scan } else { 0x38 }, false), // VK_LMENU
            0xA5 => (if scan != 0 { scan } else { 0x38 }, true),  // VK_RMENU
            _ => {
                let s = if scan != 0 {
                    scan
                } else {
                    unsafe { MapVirtualKeyW(vk as u32, 0) as u16 }
                };
                (s, extended)
            }
        };

        let mut flags = 0u32;
        if actual_ext {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !pressed {
            flags |= KEYEVENTF_KEYUP;
        }

        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: actual_scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: DESKFLOW_EXTRA_INFO,
                },
            },
        };

        let ok = unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) > 0 };

        if let Ok(mut g) = HOOK_STATE.lock() {
            if pressed {
                if !g.pressed_keys.contains(&(vk, actual_scan, actual_ext)) {
                    g.pressed_keys.push((vk, actual_scan, actual_ext));
                }
            } else {
                g.pressed_keys.retain(|&(v, _, _)| v != vk);
            }
        }
        ok
    }

    pub fn inject_key(vk: u16, scan: u16, extended: bool, pressed: bool) {
        let _ = inject_key_checked(vk, scan, extended, pressed);
    }

    /// Releases every synthetic key currently believed to be held down.
    pub fn release_all_keys() {
        let (keys, buttons) = if let Ok(mut g) = HOOK_STATE.lock() {
            (std::mem::take(&mut g.pressed_keys), std::mem::take(&mut g.pressed_buttons))
        } else {
            return;
        };
        for button in buttons {
            inject_mouse_button(button, false);
        }

        for (vk, scan, extended) in keys {
            let mut flags = KEYEVENTF_KEYUP;
            if extended {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            let input = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: scan,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            unsafe {
                SendInput(1, &input, std::mem::size_of::<INPUT>() as i32);
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::Sender;
    use std::sync::Arc;

    use deskflow_rs_protocol::MouseBtn;

    use super::{DesktopAttachResult, HookHandle, HookMode, InjectAction, RawInputEvent, ScreenBounds};

    pub fn ensure_dpi_aware() {}
    pub fn primary_screen_bounds() -> ScreenBounds {
        ScreenBounds::default()
    }
    pub fn virtual_screen_bounds() -> ScreenBounds {
        ScreenBounds::default()
    }
    pub fn get_cursor_pos() -> (i32, i32) {
        (0, 0)
    }
    pub fn set_cursor_pos(_x: i32, _y: i32) {}
    pub fn input_desktop_name() -> String {
        String::new()
    }
    pub fn attach_current_thread_keep_handle() -> (isize, DesktopAttachResult) {
        (
            0,
            DesktopAttachResult {
                desktop_name: String::new(),
                attached: false,
                win32_error: 0,
            },
        )
    }
    pub fn close_desktop_handle(_handle: isize) {}
    pub fn exec_inject_action(_action: InjectAction) -> bool {
        true
    }
    pub fn attach_input_desktop() -> bool {
        false
    }
    pub fn held_shift_keys() -> (bool, bool) {
        (false, false)
    }
    pub fn release_server_stuck_mods() {}
    pub fn ensure_client_cursor_visible() {}
    pub fn restore_cursor_to_center() {}
    pub fn start_hooks(
        _mode: HookMode,
        _tx: Sender<RawInputEvent>,
        capturing: Arc<AtomicBool>,
    ) -> HookHandle {
        HookHandle {
            thread_id: 0,
            join: None,
            capturing,
        }
    }
    pub fn sync_capture_flag(_active: bool) {}
    pub fn stop_hook_thread(_thread_id: u32) {}
    pub fn inject_mouse_abs(_norm_x: f32, _norm_y: f32) {}
    pub fn inject_mouse_rel(_dx: i32, _dy: i32) {}
    pub fn inject_mouse_button(_button: MouseBtn, _pressed: bool) {}
    pub fn inject_mouse_wheel(_dx: i32, _dy: i32) {}
    pub fn inject_key(_vk: u16, _scan: u16, _extended: bool, _pressed: bool) {}
    pub fn release_all_keys() {}
}

pub use platform::{
    attach_current_thread_keep_handle, attach_input_desktop, close_desktop_handle,
    ensure_client_cursor_visible, ensure_dpi_aware, get_cursor_pos, held_shift_keys,
    inject_key, inject_mouse_abs, inject_mouse_button, inject_mouse_rel,
    inject_mouse_wheel, input_desktop_name, primary_screen_bounds, release_all_keys,
    release_server_stuck_mods, restore_cursor_to_center, set_cursor_pos,
    start_hooks, stop_hook_thread, sync_capture_flag, virtual_screen_bounds,
};
