#[cfg(windows)]
mod platform {
    use std::ptr;
    use std::thread;
    use std::time::Duration;

    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
        OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE,
    };

    const CF_UNICODETEXT: u32 = 13;

    pub fn sequence_number() -> u32 {
        unsafe { GetClipboardSequenceNumber() }
    }

    unsafe fn open_clipboard_retry() -> bool {
        // Other apps (Chrome, VS Code, Explorer) briefly lock the clipboard on Ctrl+C.
        for _ in 0..8 {
            if OpenClipboard(ptr::null_mut()) != 0 {
                return true;
            }
            thread::sleep(Duration::from_millis(15));
        }
        false
    }

    /// Reads Unicode text from the CURRENT ACTIVE input desktop's clipboard.
    ///
    /// Running inside a short-lived worker thread lets us call `attach_input_desktop()`
    /// cleanly (crucial when running as `DeskflowRSService` started on `Winlogon`!),
    /// so we always read the logged-in user's real clipboard instead of an empty desktop.
    pub fn read_text() -> Option<String> {
        thread::spawn(|| {
            crate::win_input::attach_input_desktop();
            unsafe {
                if !open_clipboard_retry() {
                    return None;
                }
                let result = (|| {
                    let handle = GetClipboardData(CF_UNICODETEXT);
                    if handle.is_null() {
                        return None;
                    }
                    let ptr = GlobalLock(handle) as *const u16;
                    if ptr.is_null() {
                        return None;
                    }
                    let mut len = 0usize;
                    while *ptr.add(len) != 0 {
                        len += 1;
                        if len > 1_000_000 {
                            break;
                        }
                    }
                    let slice = std::slice::from_raw_parts(ptr, len);
                    let text = String::from_utf16_lossy(slice);
                    GlobalUnlock(handle);
                    Some(text)
                })();
                CloseClipboard();
                result
            }
        })
        .join()
        .ok()
        .flatten()
    }

    /// Writes Unicode text to the CURRENT ACTIVE input desktop's clipboard.
    pub fn write_text(text: &str) -> bool {
        let owned = text.to_string();
        thread::spawn(move || {
            crate::win_input::attach_input_desktop();
            let mut wide: Vec<u16> = owned.encode_utf16().collect();
            wide.push(0);
            let byte_len = wide.len() * std::mem::size_of::<u16>();

            unsafe {
                if !open_clipboard_retry() {
                    return false;
                }
                EmptyClipboard();
                let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
                if hmem.is_null() {
                    CloseClipboard();
                    return false;
                }
                let dest = GlobalLock(hmem) as *mut u16;
                if dest.is_null() {
                    CloseClipboard();
                    return false;
                }
                ptr::copy_nonoverlapping(wide.as_ptr(), dest, wide.len());
                GlobalUnlock(hmem);

                let ok = !SetClipboardData(CF_UNICODETEXT, hmem).is_null();
                CloseClipboard();
                ok
            }
        })
        .join()
        .unwrap_or(false)
    }

    /// Returns the clipboard sequence number from the active input desktop.
    pub fn active_sequence_number() -> u32 {
        sequence_number()
    }
}

#[cfg(not(windows))]
mod platform {
    pub fn sequence_number() -> u32 {
        0
    }
    pub fn active_sequence_number() -> u32 {
        0
    }
    pub fn read_text() -> Option<String> {
        None
    }
    pub fn write_text(_text: &str) -> bool {
        false
    }
}

pub use platform::{active_sequence_number, read_text, sequence_number, write_text};
