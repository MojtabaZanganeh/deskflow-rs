use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use deskflow_rs_protocol::{ClipboardFormat, Message};
pub(crate) mod sync;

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
    Formats(Vec<ClipboardFormat>),
    Files(Vec<PathBuf>),
}

// Registered format IDs vary between PCs. Transfer their stable names and only
// self-contained memory formats, never OLE objects or process-local handles.
// Rich formats precede text and images so Excel can select editable cell data.
pub(crate) const FORMAT_NAMES: &[&str] = &[
    "Biff12", "Biff8", "Biff5", "XML Spreadsheet", "HTML Format",
    "Rich Text Format", "Csv", "CF_UNICODETEXT", "CF_DIB",
];
pub(crate) const MAX_FORMATS_BYTES: usize = 30 * 1024 * 1024;

pub fn text_formats(text: &str) -> Vec<ClipboardFormat> {
    vec![ClipboardFormat {
        name: "CF_UNICODETEXT".into(),
        data: text.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect(),
    }]
}

pub fn image_formats(dib: &[u8]) -> Vec<ClipboardFormat> {
    vec![ClipboardFormat { name: "CF_DIB".into(), data: dib.to_vec() }]
}

fn unicode_text(data: &[u8]) -> Option<String> {
    if data.len() < 2 || data.len() % 2 != 0 { return None; }
    let words: Vec<_> = data.chunks_exact(2).map(|p| u16::from_le_bytes([p[0],p[1]])).collect();
    let end = words.iter().position(|&c| c == 0)?;
    String::from_utf16(&words[..end]).ok()
}

pub(crate) fn valid_formats(formats: &[ClipboardFormat]) -> bool {
    if formats.is_empty() || formats.len() > FORMAT_NAMES.len() { return false; }
    let mut total = 0usize;
    for (i, f) in formats.iter().enumerate() {
        if !FORMAT_NAMES.contains(&f.name.as_str()) || f.data.is_empty()
            || f.data.len() > MAX_IMAGE_BYTES
            || formats[..i].iter().any(|other| other.name == f.name)
        { return false; }
        if f.name == "CF_UNICODETEXT" && unicode_text(&f.data).is_none() { return false; }
        total = total.saturating_add(f.data.len());
        if total > MAX_FORMATS_BYTES { return false; }
    }
    true
}

/// The hash includes every representation and does not depend on enumeration order.
pub fn formats_hash(formats: &[ClipboardFormat]) -> u64 {
    let mut ordered: Vec<_> = formats.iter().collect();
    ordered.sort_by(|a,b| a.name.cmp(&b.name));
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for f in ordered {
        for byte in (f.name.len() as u64).to_be_bytes().iter().chain(f.name.as_bytes())
            .chain((f.data.len() as u64).to_be_bytes().iter()).chain(&f.data)
        {
            hash = (hash ^ *byte as u64).wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
}

pub fn formats_message(formats: Vec<ClipboardFormat>, seq: u64, bundle: bool) -> Option<Message> {
    if !valid_formats(&formats) { return None; }
    if bundle { return Some(Message::ClipboardBundle { formats, seq }); }
    // Old peers cannot apply several formats atomically. Keep cells editable
    // with Unicode text when available, and still support image-only copies.
    if let Some(text) = formats.iter().find(|f| f.name == "CF_UNICODETEXT")
        .and_then(|f| unicode_text(&f.data))
    { return Some(Message::ClipboardText { text, seq }); }
    formats.into_iter().find(|f| f.name == "CF_DIB")
        .map(|f| Message::ClipboardImage { dib: f.data, seq })
}

pub fn read_text() -> Option<String> {
    match read_content()? {
        ClipboardContent::Formats(formats) => formats.iter().find(|f| f.name == "CF_UNICODETEXT")
            .and_then(|f| unicode_text(&f.data)),
        _ => None,
    }
}

pub fn write_text(text: &str) -> bool { write_formats(&text_formats(text)) }
pub fn write_image_dib(dib: &[u8]) -> bool { write_formats(&image_formats(dib)) }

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

    use windows_sys::Win32::Foundation::{GlobalFree, HWND};
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
        OpenClipboard, SetClipboardData, RegisterClipboardFormatW, IsClipboardFormatAvailable,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
    };

    use super::{ClipboardContent, ClipboardFormat, FORMAT_NAMES, MAX_IMAGE_BYTES, MAX_FORMATS_BYTES, valid_formats};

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

    fn format_id(name: &str) -> u32 {
        match name {
            "CF_UNICODETEXT" => CF_UNICODETEXT,
            "CF_DIB" => CF_DIB,
            _ => {
                let wide: Vec<_> = name.encode_utf16().chain(Some(0)).collect();
                unsafe { RegisterClipboardFormatW(wide.as_ptr()) }
            }
        }
    }

    unsafe fn read_bytes(handle: *mut core::ffi::c_void, max: usize) -> Option<Vec<u8>> {
        if handle.is_null() { return None; }
        let size = GlobalSize(handle);
        if size == 0 || size > max { return None; }
        let data = GlobalLock(handle) as *const u8;
        if data.is_null() { return None; }
        let bytes = std::slice::from_raw_parts(data, size).to_vec();
        GlobalUnlock(handle);
        Some(bytes)
    }

    /// One read contains all supported representations of the same clipboard copy.
    pub fn read_content() -> Option<ClipboardContent> {
        thread::spawn(|| {
            crate::win_input::attach_input_desktop();
            unsafe {
                if !open_clipboard_retry() { return None; }
                let result = (|| {
                    let hdrop = if IsClipboardFormatAvailable(CF_HDROP) != 0 {
                        GetClipboardData(CF_HDROP)
                    } else { ptr::null_mut() };
                    if !hdrop.is_null() {
                        if let Some(paths) = read_hdrop_paths(hdrop) {
                            return Some(ClipboardContent::Files(paths));
                        }
                    }
                    let mut formats = Vec::new();
                    let mut total = 0usize;
                    // Always reserve text before the larger native/bitmap formats.
                    let names = std::iter::once("CF_UNICODETEXT")
                        .chain(FORMAT_NAMES.iter().copied().filter(|&n| n != "CF_UNICODETEXT"));
                    for name in names {
                        let id = format_id(name);
                        if id == 0 || IsClipboardFormatAvailable(id) == 0 { continue; }
                        let Some(mut data) = read_bytes(GetClipboardData(id), MAX_IMAGE_BYTES.min(MAX_FORMATS_BYTES - total)) else { continue };
                        if name == "CF_UNICODETEXT" {
                            let Some(end) = data.chunks_exact(2).position(|p| p == [0,0]) else { continue };
                            data.truncate((end+1)*2);
                        }
                        total += data.len();
                        formats.push(ClipboardFormat { name: name.into(), data });
                    }
                    valid_formats(&formats).then_some(ClipboardContent::Formats(formats))
                })();
                CloseClipboard();
                result
            }
        }).join().ok().flatten()
    }

    // EmptyClipboard/SetClipboardData require a real clipboard owner.
    struct ClipboardWindow(HWND);
    impl ClipboardWindow {
        unsafe fn new() -> Option<Self> {
            let class: Vec<_> = "STATIC\0".encode_utf16().collect();
            let hwnd = CreateWindowExW(0, class.as_ptr(), ptr::null(), 0, 0,0,0,0,
                HWND_MESSAGE, ptr::null_mut(), ptr::null_mut(), ptr::null());
            (!hwnd.is_null()).then_some(Self(hwnd))
        }
        unsafe fn open(&self) -> bool {
            for _ in 0..8 {
                if OpenClipboard(self.0) != 0 { return true; }
                thread::sleep(Duration::from_millis(15));
            }
            false
        }
    }
    impl Drop for ClipboardWindow {
        fn drop(&mut self) { unsafe { DestroyWindow(self.0); } }
    }

    struct PreparedFormat(u32, *mut core::ffi::c_void);
    impl PreparedFormat {
        unsafe fn new(id: u32, bytes: &[u8]) -> Option<Self> {
            let handle = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len());
            if handle.is_null() { return None; }
            let data = GlobalLock(handle) as *mut u8;
            if data.is_null() { GlobalFree(handle); return None; }
            ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
            GlobalUnlock(handle);
            Some(Self(id,handle))
        }
    }
    impl Drop for PreparedFormat {
        fn drop(&mut self) { unsafe {
            if !self.1.is_null() { GlobalFree(self.1); }
        } }
    }

    /// Clear once and publish every format before releasing the clipboard lock.
    pub fn write_formats(formats: &[ClipboardFormat]) -> bool {
        if !valid_formats(formats) { return false; }
        let formats = formats.to_vec();
        thread::spawn(move || {
            crate::win_input::attach_input_desktop();
            unsafe {
                let Some(window) = ClipboardWindow::new() else { return false };
                let mut prepared = Vec::new();
                for name in FORMAT_NAMES {
                    if let Some(f) = formats.iter().find(|f| f.name == *name) {
                        let id = format_id(name);
                        if id == 0 { return false; }
                        let Some(block) = PreparedFormat::new(id,&f.data) else { return false };
                        prepared.push(block);
                    }
                }
                if !window.open() { return false; }
                if EmptyClipboard() == 0 { CloseClipboard(); return false; }
                let mut ok = true;
                for block in &mut prepared {
                    if SetClipboardData(block.0,block.1).is_null() { ok = false; }
                    else { block.1 = ptr::null_mut(); }
                }
                CloseClipboard();
                ok
            }
        }).join().unwrap_or(false)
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
                let Some(window) = ClipboardWindow::new() else { return false };
                if !window.open() {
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
    pub fn write_formats(_formats: &[super::ClipboardFormat]) -> bool { false }
    pub fn write_files(_paths: &[PathBuf]) -> bool {
        false
    }
}

pub use platform::{
    active_sequence_number, read_content, sequence_number, write_files, write_formats,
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

    #[test]
    fn excel_formats_preserve_text_and_use_text_for_older_peers() {
        let text = "نام\tعدد\r\nآزمایش\t۱۲۳\r\n";
        let mut formats = text_formats(text);
        formats.extend(image_formats(&[0,1,2,3]));
        formats.push(ClipboardFormat { name: "HTML Format".into(), data: b"<table></table>\0".to_vec() });
        assert!(valid_formats(&formats));
        assert_eq!(formats_message(formats.clone(),4,false), Some(Message::ClipboardText { text: text.into(), seq: 4 }));
        assert_eq!(formats_message(formats.clone(),4,true), Some(Message::ClipboardBundle { formats: formats.clone(), seq: 4 }));
        let h = formats_hash(&formats);
        formats.reverse();
        assert_eq!(formats_hash(&formats),h);
        formats[0].data.push(1);
        assert_ne!(formats_hash(&formats),h);
        let mut duplicate = text_formats(text);
        duplicate.extend(text_formats(text));
        assert!(!valid_formats(&duplicate));
        assert!(!valid_formats(&[ClipboardFormat { name: "CF_UNICODETEXT".into(), data: vec![1,2,3] }]));
        assert!(!valid_formats(&[ClipboardFormat { name: "Ole Private Data".into(), data: vec![1] }]));
    }
}

#[cfg(all(test, windows))]
mod windows_test;
