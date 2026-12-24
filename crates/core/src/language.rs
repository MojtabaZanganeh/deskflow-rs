use std::time::{Duration, Instant};

use crate::events::LanguageInfo;

/// Maps a Windows LANGID (low 16 bits of HKL) to a short badge label.
pub fn layout_short_code(lang_id: u16) -> &'static str {
    match lang_id & 0x03FF {
        0x09 => "EN",
        0x29 => "FA",
        0x01 => "AR",
        0x07 => "DE",
        0x0C => "FR",
        0x0A => "ES",
        0x10 => "IT",
        0x19 => "RU",
        0x1F => "TR",
        0x04 => "ZH",
        0x11 => "JA",
        0x12 => "KO",
        0x0D => "HE",
        0x16 => "PT",
        0x13 => "NL",
        0x15 => "PL",
        0x1D => "SV",
        0x22 => "UK",
        0x08 => "EL",
        _ => "??",
    }
}

/// Maps a Windows LANGID to a friendly display name.
pub fn layout_display_name(lang_id: u16) -> &'static str {
    match lang_id {
        0x0409 => "English (US)",
        0x0809 => "English (UK)",
        0x0429 => "Persian (Iran)",
        0x0401 => "Arabic (Saudi Arabia)",
        0x0C01 => "Arabic (Egypt)",
        0x0407 => "German",
        0x040C => "French",
        0x040A => "Spanish",
        0x0410 => "Italian",
        0x0419 => "Russian",
        0x041F => "Turkish",
        0x0804 => "Chinese (Simplified)",
        0x0404 => "Chinese (Traditional)",
        0x0411 => "Japanese",
        0x0412 => "Korean",
        0x040D => "Hebrew",
        0x0416 => "Portuguese (Brazil)",
        0x0413 => "Dutch",
        0x0415 => "Polish",
        0x0422 => "Ukrainian",
        _ => match lang_id & 0x03FF {
            0x09 => "English",
            0x29 => "Persian",
            0x01 => "Arabic",
            0x07 => "German",
            0x0C => "French",
            0x0A => "Spanish",
            0x10 => "Italian",
            0x19 => "Russian",
            0x1F => "Turkish",
            _ => "Unknown Layout",
        },
    }
}

/// Tracks `Alt + Shift` chord presses in a low-level keyboard hook.
///
/// Works reliably for:
/// - Left/Right Alt + Left/Right Shift in either press order
/// - Cancels if any non-modifier key (e.g. Tab, S, F4) is pressed during the chord
/// - Fires once when the chord is released (matching native Windows behavior)
#[derive(Debug, Default)]
pub struct AltShiftTracker {
    alt_down: bool,
    shift_down: bool,
    chord_armed: bool,
    chord_polluted: bool,
}

impl AltShiftTracker {
    pub const fn new() -> Self {
        Self {
            alt_down: false,
            shift_down: false,
            chord_armed: false,
            chord_polluted: false,
        }
    }

    pub const VK_SHIFT: u16 = 0x10;
    pub const VK_CONTROL: u16 = 0x11;
    pub const VK_MENU: u16 = 0x12;
    pub const VK_LSHIFT: u16 = 0xA0;
    pub const VK_RSHIFT: u16 = 0xA1;
    pub const VK_LCONTROL: u16 = 0xA2;
    pub const VK_RCONTROL: u16 = 0xA3;
    pub const VK_LMENU: u16 = 0xA4;
    pub const VK_RMENU: u16 = 0xA5;
    pub const VK_LWIN: u16 = 0x5B;
    pub const VK_RWIN: u16 = 0x5C;

    /// Feeds a raw virtual key event. Returns `true` exactly once when a clean
    /// `Alt + Shift` chord finishes releasing.
    pub fn on_key(&mut self, vk: u16, pressed: bool) -> bool {
        let is_alt = matches!(vk, Self::VK_MENU | Self::VK_LMENU | Self::VK_RMENU);
        let is_shift = matches!(vk, Self::VK_SHIFT | Self::VK_LSHIFT | Self::VK_RSHIFT);
        let is_other_mod = matches!(
            vk,
            Self::VK_CONTROL | Self::VK_LCONTROL | Self::VK_RCONTROL | Self::VK_LWIN | Self::VK_RWIN
        );

        if is_alt {
            self.alt_down = pressed;
            if pressed && self.shift_down && !self.chord_polluted {
                self.chord_armed = true;
            }
            if !pressed {
                return self.finish_if_ready();
            }
            return false;
        }

        if is_shift {
            self.shift_down = pressed;
            if pressed && self.alt_down && !self.chord_polluted {
                self.chord_armed = true;
            }
            if !pressed {
                return self.finish_if_ready();
            }
            return false;
        }

        if pressed && (self.alt_down || self.shift_down || is_other_mod) {
            self.chord_polluted = true;
            self.chord_armed = false;
        }

        if !self.alt_down && !self.shift_down {
            self.chord_polluted = false;
        }

        false
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn finish_if_ready(&mut self) -> bool {
        let fire = self.chord_armed && !self.chord_polluted;
        if !self.alt_down && !self.shift_down {
            self.chord_armed = false;
            self.chord_polluted = false;
        } else if fire {
            // Fire on the first released key of the chord and disarm immediately
            self.chord_armed = false;
            self.chord_polluted = true;
        }
        fire
    }
}

/// Prevents echo/ping-pong loops when applying remote language switches.
#[derive(Debug)]
pub struct LanguageGuard {
    suppress_until: Instant,
    next_seq: u64,
    last_remote_seq: u64,
    pub last_known_lang: u16,
}

impl LanguageGuard {
    pub fn new(initial_lang: u16) -> Self {
        Self {
            suppress_until: Instant::now(),
            next_seq: 1,
            last_remote_seq: 0,
            last_known_lang: initial_lang,
        }
    }

    /// Allocates the next monotonic sequence number for an outgoing local switch.
    pub fn next_local_seq(&mut self, new_lang: u16) -> u64 {
        self.last_known_lang = new_lang;
        let seq = self.next_seq;
        self.next_seq += 1;
        seq
    }

    /// Returns `true` if a watcher/poll change should be suppressed because we
    /// just applied a remote switch.
    pub fn is_suppressed(&self) -> bool {
        Instant::now() < self.suppress_until
    }

    /// Marks that we are applying a remote switch so polling won't bounce it back.
    pub fn mark_remote_applied(&mut self, seq: u64, lang_id: u16) {
        if seq > self.last_remote_seq {
            self.last_remote_seq = seq;
        }
        if seq >= self.next_seq {
            self.next_seq = seq + 1;
        }
        self.last_known_lang = lang_id;
        self.suppress_until = Instant::now() + Duration::from_millis(750);
    }

    /// Returns `true` if `seq` looks like a duplicate/stale remote packet.
    pub fn is_stale_remote(&self, seq: u64) -> bool {
        seq != 0 && seq == self.last_remote_seq && self.is_suppressed()
    }
}

/// Computes the next language ID in the installed layout list after `current`.
pub fn next_language_id(installed: &[LanguageInfo], current: u16) -> Option<u16> {
    if installed.is_empty() {
        return None;
    }
    if installed.len() == 1 {
        return Some(installed[0].lang_id);
    }
    let idx = installed
        .iter()
        .position(|l| l.lang_id == current)
        .or_else(|| {
            installed
                .iter()
                .position(|l| (l.lang_id & 0x03FF) == (current & 0x03FF))
        })
        .unwrap_or(0);
    Some(installed[(idx + 1) % installed.len()].lang_id)
}

#[cfg(windows)]
mod platform {
    use std::ptr;
    use std::sync::mpsc::{self, Sender};
    use std::sync::Mutex;
    use std::thread;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        ActivateKeyboardLayout, GetKeyboardLayout, GetKeyboardLayoutList, SendInput, HKL, INPUT,
        INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_LMENU, VK_LSHIFT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, PostMessageW,
        GUITHREADINFO, WM_INPUTLANGCHANGEREQUEST,
    };

    use crate::events::LanguageInfo;
    use crate::win_input::{
        attach_current_thread_keep_handle, attach_input_desktop, close_desktop_handle,
        input_desktop_name,
    };

    const INPUTLANGCHANGE_SYSCHARSET: usize = 1;

    enum LangReq {
        ActiveHkl(Sender<u64>),
        Installed(Sender<Vec<LanguageInfo>>),
        Stop,
    }

    struct LangWorker {
        tx: Sender<LangReq>,
        desktop: String,
    }

    static LANG_WORKER: Mutex<Option<LangWorker>> = Mutex::new(None);

    /// Runs `GetForegroundWindow` / `GetKeyboardLayout` on a persistent clean thread attached to
    /// the REAL active input desktop (`Default` or `Winlogon`) so Service Mode never reads a stale
    /// `0x0409` layout from `winsta0\Winlogon`!
    fn with_lang_worker<T>(make: impl FnOnce(Sender<T>) -> LangReq, fallback: T) -> T {
        let active_desk = input_desktop_name();
        let (tx, rx) = mpsc::channel::<T>();
        let req = make(tx);

        let mut guard = match LANG_WORKER.lock() {
            Ok(g) => g,
            Err(_) => return fallback,
        };

        let need_respawn = match &*guard {
            Some(w) => !active_desk.is_empty() && w.desktop != active_desk,
            None => true,
        };
        if need_respawn {
            if let Some(old) = guard.take() {
                let _ = old.tx.send(LangReq::Stop);
            }
            let (req_tx, req_rx) = mpsc::channel::<LangReq>();
            let (ready_tx, ready_rx) = mpsc::channel::<String>();
            let spawned = thread::Builder::new()
                .name("deskflow-rs-lang".to_string())
                .spawn(move || {
                    let (hdesk, attach) = attach_current_thread_keep_handle();
                    let _ = ready_tx.send(attach.desktop_name);
                    while let Ok(item) = req_rx.recv() {
                        match item {
                            LangReq::ActiveHkl(reply) => {
                                let _ = reply.send(get_active_hkl_raw());
                            }
                            LangReq::Installed(reply) => {
                                let _ = reply.send(get_installed_languages_raw());
                            }
                            LangReq::Stop => break,
                        }
                    }
                    close_desktop_handle(hdesk);
                });
            if spawned.is_ok() {
                let desk = ready_rx.recv_timeout(Duration::from_millis(500)).unwrap_or_default();
                *guard = Some(LangWorker {
                    tx: req_tx,
                    desktop: desk,
                });
            }
        }

        if let Some(w) = &*guard {
            if w.tx.send(req).is_ok() {
                drop(guard);
                return rx.recv_timeout(Duration::from_millis(400)).unwrap_or(fallback);
            } else {
                // Worker exited unexpectedly; clear so next call respawns
                *guard = None;
            }
        }
        fallback
    }

    fn get_installed_languages_raw() -> Vec<LanguageInfo> {
        unsafe {
            let count = GetKeyboardLayoutList(0, ptr::null_mut());
            if count <= 0 {
                return vec![LanguageInfo::from_lang_id(0x0409)];
            }
            let mut hkls: Vec<HKL> = vec![ptr::null_mut(); count as usize];
            let actual = GetKeyboardLayoutList(count, hkls.as_mut_ptr());
            if actual <= 0 {
                return vec![LanguageInfo::from_lang_id(0x0409)];
            }
            hkls.truncate(actual as usize);

            let mut out = Vec::with_capacity(hkls.len());
            for hkl in hkls {
                let raw = hkl as usize as u64;
                let info = LanguageInfo::from_hkl(raw);
                if !out.iter().any(|x: &LanguageInfo| x.lang_id == info.lang_id) {
                    out.push(info);
                }
            }
            if out.is_empty() {
                out.push(LanguageInfo::from_lang_id(0x0409));
            }
            out
        }
    }

    fn get_active_hkl_raw() -> u64 {
        unsafe {
            let fg = GetForegroundWindow();
            let thread_id = if !fg.is_null() {
                GetWindowThreadProcessId(fg, ptr::null_mut())
            } else {
                0
            };
            let hkl = GetKeyboardLayout(thread_id);
            hkl as usize as u64
        }
    }

    /// Returns all keyboard layouts currently loaded in Windows (attached to active desktop).
    pub fn get_installed_languages() -> Vec<LanguageInfo> {
        with_lang_worker(LangReq::Installed, vec![LanguageInfo::from_lang_id(0x0409)])
    }

    /// Returns the active HKL of the foreground window on the active input desktop.
    pub fn get_active_hkl() -> u64 {
        with_lang_worker(LangReq::ActiveHkl, 0x0409_0409)
    }

    /// Returns the active Windows LANGID (low 16 bits of the foreground window's HKL).
    pub fn get_active_lang_id() -> u16 {
        (get_active_hkl() & 0xFFFF) as u16
    }

    /// Applies `lang_id` to the active foreground window on the REAL active input desktop
    /// (runs on a clean worker thread with `attach_input_desktop()` so Service Mode works reliably).
    pub fn apply_language_id(lang_id: u16, fallback_pulse: bool) -> bool {
        let handle = thread::Builder::new()
            .name("deskflow-rs-lang-apply".to_string())
            .spawn(move || {
                attach_input_desktop();
                apply_language_id_raw(lang_id, fallback_pulse)
            });
        match handle {
            Ok(h) => h.join().unwrap_or(false),
            Err(_) => apply_language_id_raw(lang_id, fallback_pulse),
        }
    }

    fn apply_language_id_raw(lang_id: u16, fallback_pulse: bool) -> bool {
        let active_now = (get_active_hkl_raw() & 0xFFFF) as u16;
        // Fast path: already on the requested language — do NOT double-toggle!
        if (active_now & 0x03FF) == (lang_id & 0x03FF) {
            return true;
        }

        let installed = get_installed_languages_raw();
        let target_hkl_val = installed
            .iter()
            .find(|l| l.lang_id == lang_id)
            .or_else(|| {
                installed
                    .iter()
                    .find(|l| (l.lang_id & 0x03FF) == (lang_id & 0x03FF))
            })
            .map(|l| l.hkl);

        let Some(hkl_val) = target_hkl_val else {
            return false;
        };
        let target_hkl: HKL = hkl_val as usize as HKL;

        unsafe {
            let fg: HWND = GetForegroundWindow();
            let fg_thread = if !fg.is_null() {
                GetWindowThreadProcessId(fg, ptr::null_mut())
            } else {
                0
            };

            let mut focused: HWND = ptr::null_mut();
            let mut gti = GUITHREADINFO {
                cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                flags: 0,
                hwndActive: ptr::null_mut(),
                hwndFocus: ptr::null_mut(),
                hwndCapture: ptr::null_mut(),
                hwndMenuOwner: ptr::null_mut(),
                hwndMoveSize: ptr::null_mut(),
                hwndCaret: ptr::null_mut(),
                rcCaret: windows_sys::Win32::Foundation::RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                },
            };
            if fg_thread != 0 && GetGUIThreadInfo(fg_thread, &mut gti) != 0 {
                focused = gti.hwndFocus;
            }

            if !focused.is_null() {
                PostMessageW(
                    focused,
                    WM_INPUTLANGCHANGEREQUEST,
                    INPUTLANGCHANGE_SYSCHARSET,
                    target_hkl as isize,
                );
            }
            if !fg.is_null() && fg != focused {
                PostMessageW(
                    fg,
                    WM_INPUTLANGCHANGEREQUEST,
                    INPUTLANGCHANGE_SYSCHARSET,
                    target_hkl as isize,
                );
            }

            ActivateKeyboardLayout(target_hkl, 0);
        }

        thread::sleep(Duration::from_millis(95));
        if (((get_active_hkl_raw() & 0xFFFF) as u16) & 0x03FF) == (lang_id & 0x03FF) {
            return true;
        }

        if fallback_pulse {
            for _ in 0..installed.len().min(4) {
                send_alt_shift_pulse();
                thread::sleep(Duration::from_millis(95));
                if (((get_active_hkl_raw() & 0xFFFF) as u16) & 0x03FF) == (lang_id & 0x03FF) {
                    return true;
                }
            }
        }

        false
    }

    /// Sends a synthetic `Left Alt + Left Shift` press/release pair via `SendInput`.
    pub fn send_alt_shift_pulse() {
        let make_key = |vk: u16, up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };

        let inputs = [
            make_key(VK_LMENU, false),
            make_key(VK_LSHIFT, false),
            make_key(VK_LSHIFT, true),
            make_key(VK_LMENU, true),
        ];

        unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use crate::events::LanguageInfo;

    pub fn get_installed_languages() -> Vec<LanguageInfo> {
        vec![
            LanguageInfo::from_lang_id(0x0409),
            LanguageInfo::from_lang_id(0x0429),
        ]
    }

    pub fn get_active_hkl() -> u64 {
        0x04090409
    }

    pub fn get_active_lang_id() -> u16 {
        0x0409
    }

    pub fn apply_language_id(_lang_id: u16, _fallback_pulse: bool) -> bool {
        false
    }

    pub fn send_alt_shift_pulse() {}
}

pub use platform::{
    apply_language_id, get_active_hkl, get_active_lang_id, get_installed_languages,
    send_alt_shift_pulse,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alt_shift_triggers_once_on_clean_release() {
        let mut t = AltShiftTracker::default();
        assert!(!t.on_key(AltShiftTracker::VK_LMENU, true));
        assert!(!t.on_key(AltShiftTracker::VK_LSHIFT, true));
        assert!(t.on_key(AltShiftTracker::VK_LSHIFT, false));
        assert!(!t.on_key(AltShiftTracker::VK_LMENU, false));
    }

    #[test]
    fn shift_then_alt_also_triggers() {
        let mut t = AltShiftTracker::default();
        assert!(!t.on_key(AltShiftTracker::VK_RSHIFT, true));
        assert!(!t.on_key(AltShiftTracker::VK_RMENU, true));
        assert!(t.on_key(AltShiftTracker::VK_RMENU, false));
        assert!(!t.on_key(AltShiftTracker::VK_RSHIFT, false));
    }

    #[test]
    fn alt_shift_tab_does_not_trigger_language_switch() {
        let mut t = AltShiftTracker::default();
        assert!(!t.on_key(AltShiftTracker::VK_LMENU, true));
        assert!(!t.on_key(AltShiftTracker::VK_LSHIFT, true));
        assert!(!t.on_key(0x09, true)); // Tab
        assert!(!t.on_key(0x09, false));
        assert!(!t.on_key(AltShiftTracker::VK_LSHIFT, false));
        assert!(!t.on_key(AltShiftTracker::VK_LMENU, false));
    }
}
