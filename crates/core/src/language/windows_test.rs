//! Exercise the real foreground HKL worker on an ephemeral Windows runner.
use std::ptr;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use deskflow_rs_protocol::{AppConfig, AppRole, LanguageSyncMode, Message};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    ActivateKeyboardLayout, GetKeyboardLayout, LoadKeyboardLayoutW, UnloadKeyboardLayout, HKL,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::{get_active_hkl, get_installed_languages, LanguageGuard};
use crate::events::EngineSnapshot;

struct TestWindow {
    hwnd: HWND,
    original: HKL,
    added: Option<HKL>,
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        unsafe {
            ActivateKeyboardLayout(self.original, 0);
            if let Some(layout) = self.added {
                UnloadKeyboardLayout(layout);
            }
            DestroyWindow(self.hwnd);
        }
    }
}

fn pump_until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        unsafe {
            let mut msg = std::mem::zeroed();
            while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if ready() {
            return;
        }
        assert!(Instant::now() < deadline, "foreground layout {:#x}, installed {:?}",
            get_active_hkl(), get_installed_languages());
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "temporarily loads a keyboard layout on an isolated Windows desktop"]
fn windows_foreground_english_persian_round_trips() {
    assert_eq!(std::env::var("RUNNER_ENVIRONMENT").as_deref(), Ok("github-hosted"));
    let class: Vec<_> = "EDIT\0".encode_utf16().collect();
    let hwnd = unsafe {
        CreateWindowExW(0, class.as_ptr(), ptr::null(), WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            40, 40, 280, 120, ptr::null_mut(), ptr::null_mut(), GetModuleHandleW(ptr::null()), ptr::null())
    };
    assert!(!hwnd.is_null());
    let mut window = TestWindow { hwnd, original: unsafe { GetKeyboardLayout(0) }, added: None };
    unsafe { SetForegroundWindow(hwnd); }
    pump_until(|| unsafe { GetForegroundWindow() == hwnd });
    let en = get_installed_languages().into_iter().find(|l| l.lang_id == 0x0409).unwrap().hkl;
    let before = get_installed_languages();
    let name: Vec<_> = "00000429\0".encode_utf16().collect();
    let layout = unsafe { LoadKeyboardLayoutW(name.as_ptr(), 0) };
    assert!(!layout.is_null(), "Persian layout unavailable: {}", std::io::Error::last_os_error());
    let fa = layout as usize as u64;
    if !before.iter().any(|l| l.hkl == fa) {
        window.added = Some(layout);
    }
    assert_eq!(fa as u16, 0x0429);
    unsafe { ActivateKeyboardLayout(en as HKL, 0); }
    pump_until(|| get_active_hkl() == en);

    let config = AppConfig {
        role: AppRole::Client,
        language_sync_mode: LanguageSyncMode::Bidirectional,
        sync_os_layout_changes: true,
        fallback_hotkey_pulse: false,
        language_only: true,
        ..AppConfig::default()
    };
    let state = Mutex::new(EngineSnapshot::default());
    let mut guard = LanguageGuard::new_with_hkl(en);
    for (index, target) in [fa, en, fa, en].into_iter().enumerate() {
        guard.from_server(target as u16, target, "server".into(), &config.screen_name);
        pump_until(|| {
            assert!(guard.tick(&config, &state).is_none(), "remote change echoed");
            let s = state.lock().unwrap();
            if s.language_history.len() <= index { return false; }
            assert!(s.language_history.back().unwrap().applied_ok, "{s:?}");
            assert_eq!(unsafe { GetKeyboardLayout(0) } as usize as u64, target);
            true
        });
    }
    // A real local change without an intercepted shortcut must travel back.
    for target in [fa, en] {
        unsafe { ActivateKeyboardLayout(target as HKL, 0); }
        pump_until(|| match guard.tick(&config, &state) {
            Some(Message::LanguageSync { lang_id, hkl, .. }) => {
                assert_eq!((lang_id, hkl), (target as u16, target));
                true
            }
            None => false,
            other => panic!("unexpected packet {other:?}"),
        });
    }
}
