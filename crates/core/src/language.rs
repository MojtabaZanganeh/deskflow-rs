mod sync;

#[cfg(all(test, windows))]
mod windows_test;

pub use sync::LanguageGuard;
pub(crate) use sync::{accept_sequence, sends};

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

/// Kind of clean keyboard layout chord detected by `AltShiftTracker`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutChord {
    /// `Alt + Shift`: switches between installed languages (e.g., EN <-> FA).
    AltShift,
    /// `Ctrl + Shift`: switches between layout variants inside the same language (e.g., FA <-> FAS).
    CtrlShift,
}

/// Tracks `Alt + Shift` AND `Ctrl + Shift` chord presses in a low-level keyboard hook.
///
/// Works reliably for:
/// - Left/Right Alt + Left/Right Shift in either press order (switches language)
/// - Left/Right Ctrl + Left/Right Shift in either press order (switches layout variant)
/// - Cancels if any non-modifier key (e.g. Tab, Esc, C, V, T) or Win key is pressed
/// - Fires once when the chord finishes releasing (matching native Windows behavior)
#[derive(Debug, Default)]
pub struct AltShiftTracker {
    alt_down: bool,
    ctrl_down: bool,
    shift_down: bool,
    armed_chord: Option<LayoutChord>,
    chord_polluted: bool,
}

impl AltShiftTracker {
    pub const fn new() -> Self {
        Self {
            alt_down: false,
            ctrl_down: false,
            shift_down: false,
            armed_chord: None,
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

    /// Returns `Some(LayoutChord)` exactly once when a clean `Alt+Shift` or `Ctrl+Shift`
    /// chord finishes releasing.
    pub fn on_key_chord(&mut self, vk: u16, pressed: bool) -> Option<LayoutChord> {
        let is_alt = matches!(vk, Self::VK_MENU | Self::VK_LMENU | Self::VK_RMENU);
        let is_ctrl = matches!(vk, Self::VK_CONTROL | Self::VK_LCONTROL | Self::VK_RCONTROL);
        let is_shift = matches!(vk, Self::VK_SHIFT | Self::VK_LSHIFT | Self::VK_RSHIFT);
        let is_win = matches!(vk, Self::VK_LWIN | Self::VK_RWIN);

        if is_alt {
            self.alt_down = pressed;
            if pressed {
                if self.ctrl_down {
                    self.chord_polluted = true;
                    self.armed_chord = None;
                } else if self.shift_down && !self.chord_polluted {
                    self.armed_chord = Some(LayoutChord::AltShift);
                }
            } else {
                return self.finish_if_ready();
            }
            return None;
        }

        if is_ctrl {
            self.ctrl_down = pressed;
            if pressed {
                if self.alt_down {
                    self.chord_polluted = true;
                    self.armed_chord = None;
                } else if self.shift_down && !self.chord_polluted {
                    self.armed_chord = Some(LayoutChord::CtrlShift);
                }
            } else {
                return self.finish_if_ready();
            }
            return None;
        }

        if is_shift {
            self.shift_down = pressed;
            if pressed {
                if self.alt_down && !self.ctrl_down && !self.chord_polluted {
                    self.armed_chord = Some(LayoutChord::AltShift);
                } else if self.ctrl_down && !self.alt_down && !self.chord_polluted {
                    self.armed_chord = Some(LayoutChord::CtrlShift);
                } else if self.alt_down && self.ctrl_down {
                    self.chord_polluted = true;
                    self.armed_chord = None;
                }
            } else {
                return self.finish_if_ready();
            }
            return None;
        }

        if pressed && (self.alt_down || self.ctrl_down || self.shift_down || is_win) {
            self.chord_polluted = true;
            self.armed_chord = None;
        }

        if !self.alt_down && !self.ctrl_down && !self.shift_down {
            self.chord_polluted = false;
        }

        None
    }

    /// Convenience helper returning `true` for either `Alt+Shift` or `Ctrl+Shift`.
    pub fn on_key(&mut self, vk: u16, pressed: bool) -> bool {
        self.on_key_chord(vk, pressed).is_some()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn finish_if_ready(&mut self) -> Option<LayoutChord> {
        let fire = if !self.chord_polluted {
            self.armed_chord
        } else {
            None
        };
        if !self.alt_down && !self.ctrl_down && !self.shift_down {
            self.armed_chord = None;
            self.chord_polluted = false;
        } else if fire.is_some() {
            // Fire on the first released key of the chord and disarm immediately
            self.armed_chord = None;
            self.chord_polluted = true;
        }
        fire
    }
}

#[derive(Debug)]
struct Sample {
    active: u64,
    target: Option<u64>,
    desktop: String,
}

// HKLs are process-sized handles. Match their Windows layout bits even when a
// 32-bit peer zero-extends a dynamic HKL and a 64-bit peer sign-extends it.
fn resolve_layout(installed: &[LanguageInfo], active: u64, lang: u16, hint: u64) -> Option<u64> {
    if lang == 0 {
        return None;
    }
    if hint == 0 && active as u16 == lang {
        return Some(active);
    }
    let variant = |hkl: u64| (hkl >> 16) as u16 != hkl as u16;
    installed.iter()
        .filter(|l| l.lang_id & 0x03ff == lang & 0x03ff)
        .min_by_key(|l| {
            // Dynamic high words can differ across PCs. Prefer the same kind of
            // variant deterministically, never cycle relative to the current HKL.
            let rank = if hint != 0 && l.hkl as u32 == hint as u32 && l.lang_id == lang {
                0
            } else if l.lang_id == lang && hint != 0 && variant(l.hkl) == variant(hint) {
                1
            } else if l.lang_id == lang {
                2
            } else if l.hkl == active {
                3
            } else {
                4
            };
            (rank, l.hkl as u32)
        })
        .map(|l| l.hkl)
}

/// Computes the next primary language ID in the installed layout list after `current`.
/// Skips duplicate variants of the SAME language (e.g. FA/FAS) so `Alt+Shift` switches languages cleanly.
pub fn next_language_id(installed: &[LanguageInfo], current: u16) -> Option<u16> {
    if installed.is_empty() {
        return None;
    }
    let mut distinct: Vec<u16> = Vec::new();
    for l in installed {
        if !distinct
            .iter()
            .any(|&id| (id & 0x03FF) == (l.lang_id & 0x03FF))
        {
            distinct.push(l.lang_id);
        }
    }
    if distinct.len() <= 1 {
        return distinct.first().copied();
    }
    let idx = distinct
        .iter()
        .position(|&id| id == current)
        .or_else(|| {
            distinct
                .iter()
                .position(|&id| (id & 0x03FF) == (current & 0x03FF))
        })
        .unwrap_or(0);
    Some(distinct[(idx + 1) % distinct.len()])
}

/// Computes the next keyboard layout variant (`HKL`) within the SAME primary language
/// (e.g., `FA` <-> `FAS`) for `Ctrl + Shift` switching. Returns `None` if only 1 variant exists.
pub fn next_variant_hkl(installed: &[LanguageInfo], current_hkl: u64) -> Option<u64> {
    let cur_primary = (current_hkl & 0x03FF) as u16;
    let variants: Vec<u64> = installed
        .iter()
        .filter(|l| (l.lang_id & 0x03FF) == cur_primary)
        .map(|l| l.hkl)
        .collect();
    if variants.len() <= 1 {
        return None;
    }
    let idx = variants
        .iter()
        .position(|&h| h == current_hkl)
        .unwrap_or(0);
    Some(variants[(idx + 1) % variants.len()])
}

#[cfg(windows)]
mod platform {
    use std::ptr;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::Mutex;
    use std::thread;
    use std::time::Duration;

    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, GetKeyboardLayout, GetKeyboardLayoutList, SendInput, HKL, INPUT, INPUT_0,
        INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_LMENU, VK_LSHIFT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetDesktopWindow, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
        PostMessageW, GUITHREADINFO, WM_INPUTLANGCHANGEREQUEST,
    };

    use super::{resolve_layout, Sample};
    use crate::events::LanguageInfo;
    use crate::win_input::{
        attach_current_thread_keep_handle, close_desktop_handle, input_desktop_name,
    };

    enum LangReq {
        Observe(Option<(u16, u64)>, Sender<Sample>),
        Installed(Sender<Vec<LanguageInfo>>),
        Apply { observed: u64, target: u64, pulse: bool },
    }

    struct LangWorker {
        tx: Sender<LangReq>,
        desktop: String,
    }

    static LANG_WORKER: Mutex<Option<LangWorker>> = Mutex::new(None);

    // A service thread can outlive the desktop it was started on. Never query its own
    // layout, and never cache a failed attachment. Closing the sender retires the worker.
    fn run_worker(rx: Receiver<LangReq>, desktop: String) {
        let (handle, attach) = attach_current_thread_keep_handle();
        if attach.attached && attach.desktop_name == desktop {
            for req in rx {
                if input_desktop_name() != desktop {
                    break;
                }
                match req {
                    LangReq::Observe(requested, reply) => {
                        let active = get_active_hkl_raw();
                        let target = requested.and_then(|(lang, hint)| {
                            resolve_layout(&get_installed_languages_raw(), active, lang, hint)
                        });
                        let _ = reply.send(Sample { active, target, desktop: desktop.clone() });
                    }
                    LangReq::Installed(reply) => {
                        let _ = reply.send(get_installed_languages_raw());
                    }
                    LangReq::Apply { observed, target, pulse } => {
                        request_layout_raw(observed, target, pulse);
                    }
                }
            }
        }
        close_desktop_handle(handle);
    }

    fn dispatch(req: LangReq, expected_desktop: Option<&str>) -> bool {
        let desktop = input_desktop_name();
        if desktop.is_empty() || expected_desktop.is_some_and(|d| d != desktop) {
            return false;
        }
        let Ok(mut worker) = LANG_WORKER.lock() else { return false };
        if worker.as_ref().is_none_or(|w| w.desktop != desktop) {
            let (tx, rx) = mpsc::channel();
            let name = desktop.clone();
            if thread::Builder::new()
                .name("deskflow-rs-lang".to_string())
                .spawn(move || run_worker(rx, name))
                .is_err()
            {
                return false;
            }
            *worker = Some(LangWorker { tx, desktop });
        }
        if worker.as_ref().is_some_and(|w| w.tx.send(req).is_ok()) {
            true
        } else {
            *worker = None;
            false
        }
    }

    pub(super) fn sample(requested: Option<(u16, u64)>) -> Option<Receiver<Sample>> {
        let (tx, rx) = mpsc::channel();
        dispatch(LangReq::Observe(requested, tx), None).then_some(rx)
    }

    pub(super) fn request_layout(sample: &Sample, target: u64, pulse: bool) {
        dispatch(
            LangReq::Apply { observed: sample.active, target, pulse },
            Some(&sample.desktop),
        );
    }

    fn get_installed_languages_raw() -> Vec<LanguageInfo> {
        unsafe {
            let count = GetKeyboardLayoutList(0, ptr::null_mut());
            if count <= 0 {
                return Vec::new();
            }
            let mut hkls: Vec<HKL> = vec![ptr::null_mut(); count as usize];
            let actual = GetKeyboardLayoutList(count, hkls.as_mut_ptr());
            if actual <= 0 {
                return Vec::new();
            }
            hkls.truncate(actual as usize);

            let mut out = Vec::with_capacity(hkls.len());
            for hkl in hkls {
                let raw = hkl as usize as u64;
                let mut info = LanguageInfo::from_hkl(raw);
                // Keep ALL distinct HKLs (e.g. FA AND FAS both share lang_id 0x0429!)
                if !out.iter().any(|x: &LanguageInfo| x.hkl == info.hkl) {
                    if info.lang_id == 0x0429 && ((raw >> 16) & 0xFFFF) != 0x0429 {
                        info.short_code = "FAS".to_string();
                        info.display_name = "Persian (Standard)".to_string();
                    }
                    out.push(info);
                }
            }
            out
        }
    }

    // Like Deskflow's pollActiveGroup, use the foreground thread, with the desktop
    // thread as a fallback. A zero thread id would read this worker's own layout.
    fn get_active_hkl_raw() -> u64 {
        unsafe {
            let fg = GetForegroundWindow();
            // Focus is temporarily absent during app and desktop transitions.
            if fg.is_null() {
                return 0;
            }
            let tid = GetWindowThreadProcessId(fg, ptr::null_mut());
            if tid != 0 {
                let hkl = GetKeyboardLayout(tid);
                if !hkl.is_null() {
                    return hkl as usize as u64;
                }
            }
            let tid = GetWindowThreadProcessId(GetDesktopWindow(), ptr::null_mut());
            if tid == 0 { 0 } else { GetKeyboardLayout(tid) as usize as u64 }
        }
    }

    pub fn get_installed_languages() -> Vec<LanguageInfo> {
        let (tx, rx) = mpsc::channel();
        if !dispatch(LangReq::Installed(tx), None) {
            return Vec::new();
        }
        rx.recv_timeout(Duration::from_millis(200)).unwrap_or_default()
    }

    pub fn get_active_hkl() -> u64 {
        sample(None)
            .and_then(|rx| rx.recv_timeout(Duration::from_millis(200)).ok())
            .map_or(0, |s| s.active)
    }

    pub fn get_active_lang_id() -> u16 {
        get_active_hkl() as u16
    }

    // This synchronous entry point is only for callers outside the input loops.
    pub fn apply_language_hkl(lang_id: u16, hint: u64, fallback_pulse: bool) -> bool {
        for attempt in 0..=3 {
            let Some(layout) = sample(Some((lang_id, hint)))
                .and_then(|rx| rx.recv_timeout(Duration::from_millis(200)).ok())
            else { return false };
            let Some(target) = layout.target else { return false };
            if layout.active == target {
                return true;
            }
            if attempt < 3 {
                request_layout(&layout, target, fallback_pulse && attempt == 2);
                thread::sleep(Duration::from_millis(100));
            }
        }
        false
    }

    pub fn apply_language_id(lang_id: u16, fallback_pulse: bool) -> bool {
        apply_language_hkl(lang_id, 0, fallback_pulse)
    }

    fn request_layout_raw(observed: u64, target: u64, pulse: bool) {
        unsafe {
            let fg = GetForegroundWindow();
            if fg.is_null() || observed == 0 || observed == target || get_active_hkl_raw() != observed {
                return;
            }
            if pulse {
                // Never release a modifier the user is holding. A retry will use an
                // absolute WM_INPUTLANGCHANGEREQUEST if the fallback can't run safely.
                if [0x10, 0x11, 0x12, 0x5B, 0x5C].iter().any(|&vk| GetAsyncKeyState(vk) < 0) {
                    return;
                }
                if observed & 0x03ff == target & 0x03ff {
                    send_ctrl_shift_pulse();
                } else {
                    send_alt_shift_pulse();
                }
                return;
            }
            let tid = GetWindowThreadProcessId(fg, ptr::null_mut());
            let mut info: GUITHREADINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
            let focus = if tid != 0 && GetGUIThreadInfo(tid, &mut info) != 0 {
                info.hwndFocus
            } else {
                ptr::null_mut()
            };
            // Post the absolute layout to the same window thread we observe. Activating
            // the worker's own HKL would neither change nor verify the foreground app.
            PostMessageW(fg, WM_INPUTLANGCHANGEREQUEST, 1, target as isize);
            if !focus.is_null() && focus != fg {
                PostMessageW(focus, WM_INPUTLANGCHANGEREQUEST, 1, target as isize);
            }
        }
    }

    /// Sends a synthetic `Left Ctrl + Left Shift` press/release pair via `SendInput`,
    /// restoring physically held `Shift` afterwards so typing a capital letter right after
    /// switching never drops to lowercase.
    pub fn send_ctrl_shift_pulse() {
        let lshift_held = unsafe { (GetAsyncKeyState(0xA0) as u16 & 0x8000) != 0 };
        let rshift_held = unsafe { (GetAsyncKeyState(0xA1) as u16 & 0x8000) != 0 };
        let make_key = |vk: u16, up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: match vk {
                        0xA2 => 0x1D,
                        0xA1 => 0x36,
                        _ => 0x2A,
                    },
                    dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };

        let mut inputs = Vec::with_capacity(6);
        inputs.push(make_key(0xA2, false)); // VK_LCONTROL
        inputs.push(make_key(VK_LSHIFT, false));
        inputs.push(make_key(VK_LSHIFT, true));
        inputs.push(make_key(0xA2, true));
        if lshift_held {
            inputs.push(make_key(0xA0, false));
        }
        if rshift_held {
            inputs.push(make_key(0xA1, false));
        }

        unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
        }
    }

    /// Sends a synthetic `Left Alt + Left Shift` press/release pair via `SendInput`,
    /// restoring physically held `Shift` afterwards so capital letters right after switching
    /// to English never drop to lowercase.
    pub fn send_alt_shift_pulse() {
        let lshift_held = unsafe { (GetAsyncKeyState(0xA0) as u16 & 0x8000) != 0 };
        let rshift_held = unsafe { (GetAsyncKeyState(0xA1) as u16 & 0x8000) != 0 };
        let make_key = |vk: u16, up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: match vk {
                        0xA4 => 0x38,
                        0xA1 => 0x36,
                        _ => 0x2A,
                    },
                    dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };

        let mut inputs = Vec::with_capacity(6);
        inputs.push(make_key(VK_LMENU, false));
        inputs.push(make_key(VK_LSHIFT, false));
        inputs.push(make_key(VK_LSHIFT, true));
        inputs.push(make_key(VK_LMENU, true));
        if lshift_held {
            inputs.push(make_key(0xA0, false));
        }
        if rshift_held {
            inputs.push(make_key(0xA1, false));
        }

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
    use super::Sample;
    use crate::events::LanguageInfo;
    use std::sync::mpsc::{self, Receiver};

    pub(super) fn sample(requested: Option<(u16, u64)>) -> Option<Receiver<Sample>> {
        let (tx, rx) = mpsc::channel();
        let active = get_active_hkl();
        let target = requested.and_then(|(lang, hint)| {
            super::resolve_layout(&get_installed_languages(), active, lang, hint)
        });
        tx.send(Sample { active, target, desktop: String::new() }).ok()?;
        Some(rx)
    }

    pub(super) fn request_layout(_: &Sample, _: u64, _: bool) {}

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

    pub fn apply_language_hkl(_lang_id: u16, _hkl_hint: u64, _fallback_pulse: bool) -> bool {
        false
    }

    pub fn apply_language_id(_lang_id: u16, _fallback_pulse: bool) -> bool {
        false
    }

    pub fn send_alt_shift_pulse() {}
    pub fn send_ctrl_shift_pulse() {}
}

pub use platform::{
    apply_language_hkl, apply_language_id, get_active_hkl, get_active_lang_id,
    get_installed_languages, send_alt_shift_pulse, send_ctrl_shift_pulse,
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

    #[test]
    fn ctrl_shift_triggers_once_on_clean_release() {
        let mut t = AltShiftTracker::default();
        assert!(!t.on_key(AltShiftTracker::VK_LCONTROL, true));
        assert!(!t.on_key(AltShiftTracker::VK_LSHIFT, true));
        assert!(t.on_key(AltShiftTracker::VK_LSHIFT, false));
        assert!(!t.on_key(AltShiftTracker::VK_LCONTROL, false));
    }

    #[test]
    fn ctrl_shift_esc_does_not_trigger() {
        let mut t = AltShiftTracker::default();
        assert!(!t.on_key(AltShiftTracker::VK_LCONTROL, true));
        assert!(!t.on_key(AltShiftTracker::VK_LSHIFT, true));
        assert!(!t.on_key(0x1B, true)); // Esc
        assert!(!t.on_key(0x1B, false));
        assert!(!t.on_key(AltShiftTracker::VK_LSHIFT, false));
        assert!(!t.on_key(AltShiftTracker::VK_LCONTROL, false));
    }
}
