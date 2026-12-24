use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use deskflow_rs_protocol::Message;

/// Maximum uncompressed `CF_DIB` image size accepted (28 MiB, covers 4K screenshots comfortably).
pub const MAX_IMAGE_BYTES: usize = 28 * 1024 * 1024;
/// Maximum single file size streamed from `CF_HDROP` (150 MiB).
pub const MAX_SINGLE_FILE_BYTES: u64 = 150 * 1024 * 1024;
/// Maximum total batch size streamed from `CF_HDROP` (200 MiB).
pub const MAX_TOTAL_FILES_BYTES: u64 = 200 * 1024 * 1024;
/// Chunk size used when streaming video/image files across LAN so mouse input stays smooth.
pub const FILE_CHUNK_SIZE: usize = 256 * 1024;

/// Content read from the active Windows clipboard.
#[derive(Debug, Clone)]
pub enum ClipboardContent {
    Text(String),
    ImageDib(Vec<u8>),
    Files(Vec<PathBuf>),
}

/// Fast 64-bit FNV-1a hash used to prevent echoing received clipboard content back to its sender.
pub fn content_hash(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Computes a stable hash for a list of clipboard file paths (name + size + mtime).
pub fn files_hash(paths: &[PathBuf]) -> u64 {
    let mut buf = Vec::new();
    for p in paths {
        if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
            buf.extend_from_slice(name.as_bytes());
        }
        buf.push(b'|');
        if let Ok(meta) = fs::metadata(p) {
            buf.extend_from_slice(&meta.len().to_be_bytes());
            if let Ok(mod_t) = meta.modified() {
                if let Ok(dur) = mod_t.duration_since(std::time::UNIX_EPOCH) {
                    buf.extend_from_slice(&dur.as_secs().to_be_bytes());
                }
            }
        }
        buf.push(b';');
    }
    content_hash(&buf)
}

/// Sanitizes an incoming filename so a peer can never write outside the clipboard temp directory.
pub fn sanitize_file_name(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file.bin");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control()
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "file.bin".to_string()
    } else {
        trimmed.to_string()
    }
}

fn temp_clip_root() -> PathBuf {
    std::env::temp_dir().join("DeskflowRS_Clipboard")
}

/// Keeps at most the 3 newest received clipboard temp directories to avoid unbounded disk growth.
fn prune_old_temp_dirs(keep_id: u64) {
    let root = temp_clip_root();
    let Ok(rd) = fs::read_dir(&root) else {
        return;
    };
    let mut dirs: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        if p.file_name().and_then(|n| n.to_str()) == Some(&keep_id.to_string()) {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        dirs.push((mtime, p));
    }
    dirs.sort_by_key(|(t, _)| *t);
    while dirs.len() > 2 {
        let (_, old) = dirs.remove(0);
        let _ = fs::remove_dir_all(old);
    }
}

/// Streams local files (`CF_HDROP`) in 256 KB chunks on a background thread so mouse/keyboard
/// frames remain silky-smooth even when copying large video files.
pub fn stream_files_async<F>(paths: Vec<PathBuf>, transfer_id: u64, send_fn: F)
where
    F: Fn(&Message) -> bool + Send + 'static,
{
    thread::Builder::new()
        .name("deskflow-rs-clip-tx".to_string())
        .spawn(move || {
            let mut valid: Vec<(String, PathBuf, u64)> = Vec::new();
            let mut total: u64 = 0;
            for path in paths {
                if !path.is_file() {
                    continue;
                }
                let Ok(meta) = fs::metadata(&path) else {
                    continue;
                };
                let size = meta.len();
                if size == 0 || size > MAX_SINGLE_FILE_BYTES {
                    continue;
                }
                if total.saturating_add(size) > MAX_TOTAL_FILES_BYTES {
                    break;
                }
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(sanitize_file_name)
                    .unwrap_or_else(|| "file.bin".to_string());
                total += size;
                valid.push((name, path, size));
            }
            if valid.is_empty() {
                return;
            }
            let file_count = valid.len() as u32;
            for (idx, (name, path, size)) in valid.into_iter().enumerate() {
                let file_index = idx as u32;
                if !send_fn(&Message::ClipboardFileBegin {
                    transfer_id,
                    file_index,
                    file_count,
                    name,
                    total_size: size,
                }) {
                    return;
                }
                let Ok(mut f) = File::open(&path) else {
                    return;
                };
                let mut buf = vec![0u8; FILE_CHUNK_SIZE];
                loop {
                    match f.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if !send_fn(&Message::ClipboardFileChunk {
                                transfer_id,
                                file_index,
                                data: buf[..n].to_vec(),
                            }) {
                                return;
                            }
                            // Tiny yield lets mouse/keyboard packets interleave seamlessly
                            thread::sleep(Duration::from_millis(1));
                        }
                        Err(_) => return,
                    }
                }
            }
            let _ = send_fn(&Message::ClipboardFileEnd {
                transfer_id,
                file_count,
            });
        })
        .ok();
}

/// Receives chunked clipboard file transfers and writes them to `%TEMP%\DeskflowRS_Clipboard\<id>\`,
/// then places the completed file list onto the active Windows clipboard as `CF_HDROP`.
#[derive(Default)]
pub struct FileReceiver {
    active_transfer_id: Option<u64>,
    open_files: HashMap<u32, File>,
    completed_paths: Vec<PathBuf>,
}

impl FileReceiver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn on_begin(&mut self, transfer_id: u64, file_index: u32, name: &str) {
        if self.active_transfer_id != Some(transfer_id) {
            self.open_files.clear();
            self.completed_paths.clear();
            self.active_transfer_id = Some(transfer_id);
        }
        let dir = temp_clip_root().join(transfer_id.to_string());
        let _ = fs::create_dir_all(&dir);
        let safe = sanitize_file_name(name);
        let dest = dir.join(safe);
        if let Ok(file) = File::create(&dest) {
            self.open_files.insert(file_index, file);
            self.completed_paths.push(dest);
        }
    }

    pub fn on_chunk(&mut self, transfer_id: u64, file_index: u32, data: &[u8]) {
        if self.active_transfer_id != Some(transfer_id) {
            return;
        }
        if let Some(file) = self.open_files.get_mut(&file_index) {
            let _ = file.write_all(data);
        }
    }

    /// Finalizes the batch, writes `CF_HDROP` to the clipboard, and returns the received paths.
    pub fn on_end(&mut self, transfer_id: u64) -> Option<Vec<PathBuf>> {
        if self.active_transfer_id != Some(transfer_id) {
            return None;
        }
        self.active_transfer_id = None;
        for (_, mut f) in self.open_files.drain() {
            let _ = f.flush();
        }
        let paths = std::mem::take(&mut self.completed_paths);
        if paths.is_empty() {
            return None;
        }
        let ok = write_files(&paths);
        prune_old_temp_dirs(transfer_id);
        if ok {
            Some(paths)
        } else {
            None
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::path::PathBuf;
    use std::ptr;
    use std::thread;
    use std::time::Duration;

    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
        OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
    };

    use super::{ClipboardContent, MAX_IMAGE_BYTES};

    const CF_DIB: u32 = 8;
    const CF_UNICODETEXT: u32 = 13;
    const CF_HDROP: u32 = 15;

    #[repr(C)]
    struct DropFiles {
        p_files: u32,
        pt_x: i32,
        pt_y: i32,
        f_nc: i32,
        f_wide: i32,
    }

    pub fn sequence_number() -> u32 {
        unsafe { GetClipboardSequenceNumber() }
    }

    pub fn active_sequence_number() -> u32 {
        sequence_number()
    }

    unsafe fn open_clipboard_retry() -> bool {
        // Other apps (Chrome, Explorer, Snipping Tool, Telegram) briefly lock the clipboard on Ctrl+C.
        for _ in 0..8 {
            if OpenClipboard(ptr::null_mut()) != 0 {
                return true;
            }
            thread::sleep(Duration::from_millis(15));
        }
        false
    }

    unsafe fn read_hdrop_paths(handle: *mut core::ffi::c_void) -> Option<Vec<PathBuf>> {
        let size = GlobalSize(handle);
        if size < std::mem::size_of::<DropFiles>() {
            return None;
        }
        let base = GlobalLock(handle) as *const u8;
        if base.is_null() {
            return None;
        }
        let result = (|| {
            let hdr = &*(base as *const DropFiles);
            let offset = hdr.p_files as usize;
            if offset >= size {
                return None;
            }
            let remaining = size - offset;
            let mut paths = Vec::new();
            if hdr.f_wide != 0 {
                let u16_count = remaining / 2;
                let data = std::slice::from_raw_parts(base.add(offset) as *const u16, u16_count);
                let mut i = 0usize;
                while i < data.len() {
                    if data[i] == 0 {
                        break;
                    }
                    let start = i;
                    while i < data.len() && data[i] != 0 {
                        i += 1;
                    }
                    let s = String::from_utf16_lossy(&data[start..i]);
                    if !s.is_empty() {
                        paths.push(PathBuf::from(s));
                    }
                    i += 1;
                }
            } else {
                let data = std::slice::from_raw_parts(base.add(offset), remaining);
                let mut i = 0usize;
                while i < data.len() {
                    if data[i] == 0 {
                        break;
                    }
                    let start = i;
                    while i < data.len() && data[i] != 0 {
                        i += 1;
                    }
                    let s = String::from_utf8_lossy(&data[start..i]).into_owned();
                    if !s.is_empty() {
                        paths.push(PathBuf::from(s));
                    }
                    i += 1;
                }
            }
            if paths.is_empty() {
                None
            } else {
                Some(paths)
            }
        })();
        GlobalUnlock(handle);
        result
    }

    unsafe fn read_dib_bytes(handle: *mut core::ffi::c_void) -> Option<Vec<u8>> {
        let size = GlobalSize(handle);
        if size == 0 || size > MAX_IMAGE_BYTES {
            return None;
        }
        let ptr = GlobalLock(handle) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
        GlobalUnlock(handle);
        Some(bytes)
    }

    unsafe fn read_unicode_text(handle: *mut core::ffi::c_void) -> Option<String> {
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
    }

    /// Reads the highest-priority content from the active input desktop's clipboard:
    /// `CF_HDROP` (copied video/image/files) -> `CF_DIB` (screenshots/copied images) -> `CF_UNICODETEXT`.
    pub fn read_content() -> Option<ClipboardContent> {
        thread::spawn(|| {
            crate::win_input::attach_input_desktop();
            unsafe {
                if !open_clipboard_retry() {
                    return None;
                }
                let result = (|| {
                    let hdrop = GetClipboardData(CF_HDROP);
                    if !hdrop.is_null() {
                        if let Some(paths) = read_hdrop_paths(hdrop) {
                            return Some(ClipboardContent::Files(paths));
                        }
                    }
                    let hdib = GetClipboardData(CF_DIB);
                    if !hdib.is_null() {
                        if let Some(dib) = read_dib_bytes(hdib) {
                            return Some(ClipboardContent::ImageDib(dib));
                        }
                    }
                    let htxt = GetClipboardData(CF_UNICODETEXT);
                    if !htxt.is_null() {
                        if let Some(text) = read_unicode_text(htxt) {
                            if !text.is_empty() {
                                return Some(ClipboardContent::Text(text));
                            }
                        }
                    }
                    None
                })();
                CloseClipboard();
                result
            }
        })
        .join()
        .ok()
        .flatten()
    }

    pub fn read_text() -> Option<String> {
        match read_content() {
            Some(ClipboardContent::Text(t)) => Some(t),
            _ => None,
        }
    }

    /// Writes Unicode text to the active input desktop's clipboard.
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

    /// Writes raw `CF_DIB` bitmap bytes to the active input desktop's clipboard.
    pub fn write_image_dib(dib: &[u8]) -> bool {
        if dib.is_empty() || dib.len() > MAX_IMAGE_BYTES {
            return false;
        }
        let owned = dib.to_vec();
        thread::spawn(move || {
            crate::win_input::attach_input_desktop();
            unsafe {
                if !open_clipboard_retry() {
                    return false;
                }
                EmptyClipboard();
                let hmem = GlobalAlloc(GMEM_MOVEABLE, owned.len());
                if hmem.is_null() {
                    CloseClipboard();
                    return false;
                }
                let dest = GlobalLock(hmem) as *mut u8;
                if dest.is_null() {
                    CloseClipboard();
                    return false;
                }
                ptr::copy_nonoverlapping(owned.as_ptr(), dest, owned.len());
                GlobalUnlock(hmem);

                let ok = !SetClipboardData(CF_DIB, hmem).is_null();
                CloseClipboard();
                ok
            }
        })
        .join()
        .unwrap_or(false)
    }

    /// Places a list of local file paths onto the active input desktop's clipboard as `CF_HDROP`.
    pub fn write_files(paths: &[PathBuf]) -> bool {
        if paths.is_empty() {
            return false;
        }
        let mut wide_list: Vec<u16> = Vec::new();
        for p in paths {
            if let Some(s) = p.to_str() {
                wide_list.extend(s.encode_utf16());
                wide_list.push(0);
            }
        }
        if wide_list.is_empty() {
            return false;
        }
        wide_list.push(0); // Double null-terminator required by CF_HDROP

        let header_size = std::mem::size_of::<DropFiles>();
        let payload_bytes = wide_list.len() * std::mem::size_of::<u16>();
        let total_bytes = header_size + payload_bytes;

        thread::spawn(move || {
            crate::win_input::attach_input_desktop();
            unsafe {
                if !open_clipboard_retry() {
                    return false;
                }
                EmptyClipboard();
                let hmem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total_bytes);
                if hmem.is_null() {
                    CloseClipboard();
                    return false;
                }
                let dest = GlobalLock(hmem) as *mut u8;
                if dest.is_null() {
                    CloseClipboard();
                    return false;
                }
                let hdr = DropFiles {
                    p_files: header_size as u32,
                    pt_x: 0,
                    pt_y: 0,
                    f_nc: 0,
                    f_wide: 1,
                };
                ptr::write(dest as *mut DropFiles, hdr);
                ptr::copy_nonoverlapping(
                    wide_list.as_ptr() as *const u8,
                    dest.add(header_size),
                    payload_bytes,
                );
                GlobalUnlock(hmem);

                let ok = !SetClipboardData(CF_HDROP, hmem).is_null();
                CloseClipboard();
                ok
            }
        })
        .join()
        .unwrap_or(false)
    }
}

#[cfg(not(windows))]
mod platform {
    use std::path::PathBuf;

    use super::ClipboardContent;

    pub fn sequence_number() -> u32 {
        0
    }
    pub fn active_sequence_number() -> u32 {
        0
    }
    pub fn read_content() -> Option<ClipboardContent> {
        None
    }
    pub fn read_text() -> Option<String> {
        None
    }
    pub fn write_text(_text: &str) -> bool {
        false
    }
    pub fn write_image_dib(_dib: &[u8]) -> bool {
        false
    }
    pub fn write_files(_paths: &[PathBuf]) -> bool {
        false
    }
}

pub use platform::{
    active_sequence_number, read_content, read_text, sequence_number, write_files, write_image_dib,
    write_text,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_traversal_and_invalid_chars() {
        assert_eq!(sanitize_file_name(r"..\..\evil:clip?.mp4"), "evil_clip_.mp4");
        assert_eq!(sanitize_file_name("vacation video.mp4"), "vacation video.mp4");
        assert_eq!(sanitize_file_name("///"), "file.bin");
    }
}
