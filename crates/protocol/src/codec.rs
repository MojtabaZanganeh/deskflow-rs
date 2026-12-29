use std::io::{self, Read, Write};

use thiserror::Error;

use crate::messages::{ClipboardFormat, Message, MouseBtn, PROTOCOL_MAGIC};

/// Maximum permitted frame payload length (32 MiB) for LAN clipboard images and media chunks.
pub const MAX_FRAME_LEN: usize = 32 * 1024 * 1024;

// Message type tags for length-prefixed framing: [u32 BE len][u8 tag][payload...]
const TAG_HELLO: u8 = 1;
const TAG_HELLO_ACK: u8 = 2;
const TAG_KEEP_ALIVE: u8 = 3;
const TAG_KEEP_ALIVE_ACK: u8 = 4;
const TAG_SCREEN_ENTER: u8 = 5;
const TAG_SCREEN_LEAVE: u8 = 6;
const TAG_MOUSE_MOVE_REL: u8 = 7;
const TAG_MOUSE_MOVE_ABS: u8 = 8;
const TAG_MOUSE_BUTTON: u8 = 9;
const TAG_MOUSE_WHEEL: u8 = 10;
const TAG_KEY_EVENT: u8 = 11;
const TAG_RELEASE_ALL_KEYS: u8 = 12;
const TAG_LANGUAGE_SYNC: u8 = 13;
const TAG_FORCE_CYCLE_LANG: u8 = 14;
const TAG_INSTALLED_LANGS: u8 = 15;
const TAG_CLIPBOARD_TEXT: u8 = 16;
const TAG_ERROR: u8 = 17;
const TAG_SET_SYNC_MODE: u8 = 18;
const TAG_CLIPBOARD_IMAGE: u8 = 19;
const TAG_CLIPBOARD_FILE_BEGIN: u8 = 20;
const TAG_CLIPBOARD_FILE_CHUNK: u8 = 21;
const TAG_CLIPBOARD_FILE_END: u8 = 22;
const TAG_CLIPBOARD_BUNDLE: u8 = 23;
const TAG_CLIPBOARD_FRAGMENT: u8 = 24;
const TAG_CLIPBOARD_FRAGMENT_ACK: u8 = 25;
/// Bound one clipboard write so interactive packets can pass between fragments.
pub const CLIPBOARD_FRAGMENT_BYTES: usize = 16 * 1024;

#[derive(Debug, Error)]
pub enum CodecError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("invalid frame length: {0}")]
    FrameTooLarge(usize),
    #[error("invalid magic header")]
    InvalidMagic,
    #[error("unknown message tag: {0}")]
    UnknownTag(u8),
    #[error("malformed payload for tag {0}")]
    MalformedPayload(u8),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Writes the 4-byte protocol magic header onto a new stream.
pub fn write_magic<W: Write>(writer: &mut W) -> Result<(), CodecError> {
    writer.write_all(PROTOCOL_MAGIC)?;
    writer.flush()?;
    Ok(())
}

/// Reads and validates the 4-byte protocol magic header from a new stream.
pub fn read_magic<R: Read>(reader: &mut R) -> Result<(), CodecError> {
    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic)?;
    if &magic != PROTOCOL_MAGIC {
        return Err(CodecError::InvalidMagic);
    }
    Ok(())
}

/// Encodes and writes a single framed `Message`.
pub fn write_message<W: Write>(writer: &mut W, msg: &Message) -> Result<(), CodecError> {
    writer.write_all(&encode_message(msg)?)?;
    writer.flush()?;
    Ok(())
}

/// Build an entire wire frame before queuing it for a connection's writer.
/// The queue can then budget the actual encoded length, including JSON escapes.
pub fn encode_message(msg: &Message) -> Result<Vec<u8>, CodecError> {
    let mut buf = Vec::with_capacity(64);
    buf.extend_from_slice(&[0u8; 4]); // placeholder for length

    match msg {
        Message::KeepAlive { ts_ms } => {
            buf.push(TAG_KEEP_ALIVE);
            buf.extend_from_slice(&ts_ms.to_be_bytes());
        }
        Message::KeepAliveAck { ts_ms } => {
            buf.push(TAG_KEEP_ALIVE_ACK);
            buf.extend_from_slice(&ts_ms.to_be_bytes());
        }
        Message::ScreenEnter {
            norm_x,
            norm_y,
            active_lang,
        } => {
            buf.push(TAG_SCREEN_ENTER);
            buf.extend_from_slice(&norm_x.to_be_bytes());
            buf.extend_from_slice(&norm_y.to_be_bytes());
            buf.extend_from_slice(&active_lang.to_be_bytes());
        }
        Message::ScreenLeave => {
            buf.push(TAG_SCREEN_LEAVE);
        }
        Message::MouseMoveRel { dx, dy } => {
            buf.push(TAG_MOUSE_MOVE_REL);
            buf.extend_from_slice(&dx.to_be_bytes());
            buf.extend_from_slice(&dy.to_be_bytes());
        }
        Message::MouseMoveAbs { norm_x, norm_y } => {
            buf.push(TAG_MOUSE_MOVE_ABS);
            buf.extend_from_slice(&norm_x.to_be_bytes());
            buf.extend_from_slice(&norm_y.to_be_bytes());
        }
        Message::MouseButton { button, pressed } => {
            buf.push(TAG_MOUSE_BUTTON);
            buf.push(*button as u8);
            buf.push(u8::from(*pressed));
        }
        Message::MouseWheel { dx, dy } => {
            buf.push(TAG_MOUSE_WHEEL);
            buf.extend_from_slice(&dx.to_be_bytes());
            buf.extend_from_slice(&dy.to_be_bytes());
        }
        Message::KeyEvent {
            vk,
            scan,
            extended,
            pressed,
        } => {
            buf.push(TAG_KEY_EVENT);
            buf.extend_from_slice(&vk.to_be_bytes());
            buf.extend_from_slice(&scan.to_be_bytes());
            let flags = (u8::from(*extended) << 1) | u8::from(*pressed);
            buf.push(flags);
        }
        Message::ReleaseAllKeys => {
            buf.push(TAG_RELEASE_ALL_KEYS);
        }
        Message::Hello { .. } => {
            buf.push(TAG_HELLO);
            serde_json::to_writer(&mut buf, msg)?;
        }
        Message::HelloAck { .. } => {
            buf.push(TAG_HELLO_ACK);
            serde_json::to_writer(&mut buf, msg)?;
        }
        Message::LanguageSync { .. } => {
            buf.push(TAG_LANGUAGE_SYNC);
            serde_json::to_writer(&mut buf, msg)?;
        }
        Message::ForceCycleLanguage { .. } => {
            buf.push(TAG_FORCE_CYCLE_LANG);
            serde_json::to_writer(&mut buf, msg)?;
        }
        Message::InstalledLanguages { .. } => {
            buf.push(TAG_INSTALLED_LANGS);
            serde_json::to_writer(&mut buf, msg)?;
        }
        Message::ClipboardText { .. } => {
            buf.push(TAG_CLIPBOARD_TEXT);
            serde_json::to_writer(&mut buf, msg)?;
        }
        Message::ClipboardImage { dib, seq } => {
            buf.reserve(9 + dib.len());
            buf.push(TAG_CLIPBOARD_IMAGE);
            buf.extend_from_slice(&seq.to_be_bytes());
            buf.extend_from_slice(dib);
        }
        Message::ClipboardBundle { formats, seq } => {
            if formats.is_empty() || formats.len() > 32 {
                return Err(CodecError::MalformedPayload(TAG_CLIPBOARD_BUNDLE));
            }
            let mut total = 11usize;
            for format in formats {
                if format.name.is_empty() || format.name.len() > 128 || format.data.is_empty() {
                    return Err(CodecError::MalformedPayload(TAG_CLIPBOARD_BUNDLE));
                }
                total = total.saturating_add(6).saturating_add(format.name.len()).saturating_add(format.data.len());
                if total > MAX_FRAME_LEN { return Err(CodecError::FrameTooLarge(total)); }
            }
            buf.push(TAG_CLIPBOARD_BUNDLE);
            buf.extend_from_slice(&seq.to_be_bytes());
            buf.extend_from_slice(&(formats.len() as u16).to_be_bytes());
            for format in formats {
                buf.extend_from_slice(&(format.name.len() as u16).to_be_bytes());
                buf.extend_from_slice(&(format.data.len() as u32).to_be_bytes());
                buf.extend_from_slice(format.name.as_bytes());
                buf.extend_from_slice(&format.data);
            }
        }
        Message::ClipboardFragmentAck { transfer_id, next_offset } => {
            buf.push(TAG_CLIPBOARD_FRAGMENT_ACK);
            buf.extend_from_slice(&transfer_id.to_be_bytes());
            buf.extend_from_slice(&next_offset.to_be_bytes());
        }
        Message::ClipboardFragment { transfer_id, total_size, offset, data } => {
            if !valid_fragment(*total_size, *offset, data.len()) {
                return Err(CodecError::MalformedPayload(TAG_CLIPBOARD_FRAGMENT));
            }
            buf.push(TAG_CLIPBOARD_FRAGMENT);
            buf.extend_from_slice(&transfer_id.to_be_bytes());
            buf.extend_from_slice(&total_size.to_be_bytes());
            buf.extend_from_slice(&offset.to_be_bytes());
            buf.extend_from_slice(data);
        }
        Message::ClipboardFileBegin { .. } => {
            buf.push(TAG_CLIPBOARD_FILE_BEGIN);
            serde_json::to_writer(&mut buf, msg)?;
        }
        Message::ClipboardFileChunk {
            transfer_id,
            file_index,
            data,
        } => {
            buf.reserve(13 + data.len());
            buf.push(TAG_CLIPBOARD_FILE_CHUNK);
            buf.extend_from_slice(&transfer_id.to_be_bytes());
            buf.extend_from_slice(&file_index.to_be_bytes());
            buf.extend_from_slice(data);
        }
        Message::ClipboardFileEnd {
            transfer_id,
            file_count,
        } => {
            buf.push(TAG_CLIPBOARD_FILE_END);
            buf.extend_from_slice(&transfer_id.to_be_bytes());
            buf.extend_from_slice(&file_count.to_be_bytes());
        }
        Message::SetLanguageSyncMode { .. } => {
            buf.push(TAG_SET_SYNC_MODE);
            serde_json::to_writer(&mut buf, msg)?;
        }
        Message::Error { .. } => {
            buf.push(TAG_ERROR);
            serde_json::to_writer(&mut buf, msg)?;
        }
    }

    let body_len = buf.len() - 4;
    if body_len > MAX_FRAME_LEN {
        return Err(CodecError::FrameTooLarge(body_len));
    }
    buf[0..4].copy_from_slice(&(body_len as u32).to_be_bytes());
    Ok(buf)
}

/// Reads and decodes a single framed `Message`.
/// An I/O error, including a timeout, may have consumed a partial frame.
/// End the session on error instead of trying to parse another length prefix.
pub fn read_message<R: Read>(reader: &mut R) -> Result<Message, CodecError> {
    let mut len_bytes = [0u8; 4];
    reader.read_exact(&mut len_bytes)?;
    let frame_len = u32::from_be_bytes(len_bytes) as usize;
    if frame_len == 0 || frame_len > MAX_FRAME_LEN {
        return Err(CodecError::FrameTooLarge(frame_len));
    }

    let mut body = vec![0u8; frame_len];
    reader.read_exact(&mut body)?;

    let tag = body[0];
    let payload = &body[1..];

    match tag {
        TAG_KEEP_ALIVE => {
            let ts_ms = read_u64(payload, 0, tag)?;
            Ok(Message::KeepAlive { ts_ms })
        }
        TAG_KEEP_ALIVE_ACK => {
            let ts_ms = read_u64(payload, 0, tag)?;
            Ok(Message::KeepAliveAck { ts_ms })
        }
        TAG_SCREEN_ENTER => {
            let norm_x = read_f32(payload, 0, tag)?;
            let norm_y = read_f32(payload, 4, tag)?;
            let active_lang = read_u16(payload, 8, tag)?;
            Ok(Message::ScreenEnter {
                norm_x,
                norm_y,
                active_lang,
            })
        }
        TAG_SCREEN_LEAVE => Ok(Message::ScreenLeave),
        TAG_MOUSE_MOVE_REL => {
            let dx = read_i32(payload, 0, tag)?;
            let dy = read_i32(payload, 4, tag)?;
            Ok(Message::MouseMoveRel { dx, dy })
        }
        TAG_MOUSE_MOVE_ABS => {
            let norm_x = read_f32(payload, 0, tag)?;
            let norm_y = read_f32(payload, 4, tag)?;
            Ok(Message::MouseMoveAbs { norm_x, norm_y })
        }
        TAG_MOUSE_BUTTON => {
            if payload.len() < 2 {
                return Err(CodecError::MalformedPayload(tag));
            }
            let button = MouseBtn::from_u8(payload[0]).ok_or(CodecError::MalformedPayload(tag))?;
            let pressed = payload[1] != 0;
            Ok(Message::MouseButton { button, pressed })
        }
        TAG_MOUSE_WHEEL => {
            let dx = read_i32(payload, 0, tag)?;
            let dy = read_i32(payload, 4, tag)?;
            Ok(Message::MouseWheel { dx, dy })
        }
        TAG_KEY_EVENT => {
            if payload.len() < 5 {
                return Err(CodecError::MalformedPayload(tag));
            }
            let vk = read_u16(payload, 0, tag)?;
            let scan = read_u16(payload, 2, tag)?;
            let flags = payload[4];
            Ok(Message::KeyEvent {
                vk,
                scan,
                extended: (flags & 0b10) != 0,
                pressed: (flags & 0b01) != 0,
            })
        }
        TAG_RELEASE_ALL_KEYS => Ok(Message::ReleaseAllKeys),
        TAG_CLIPBOARD_IMAGE => {
            let seq = read_u64(payload, 0, tag)?;
            let dib = payload
                .get(8..)
                .ok_or(CodecError::MalformedPayload(tag))?
                .to_vec();
            Ok(Message::ClipboardImage { dib, seq })
        }
        TAG_CLIPBOARD_BUNDLE => {
            let seq = read_u64(payload, 0, tag)?;
            let count = read_u16(payload, 8, tag)? as usize;
            if count == 0 || count > 32 { return Err(CodecError::MalformedPayload(tag)); }
            let mut offset = 10usize;
            let mut formats = Vec::with_capacity(count);
            for _ in 0..count {
                let name_len = read_u16(payload, offset, tag)? as usize;
                let data_len = read_u32(payload, offset + 2, tag)? as usize;
                offset += 6;
                if name_len == 0 || name_len > 128 || data_len == 0 {
                    return Err(CodecError::MalformedPayload(tag));
                }
                let name_end = offset.checked_add(name_len).ok_or(CodecError::MalformedPayload(tag))?;
                let data_end = name_end.checked_add(data_len).ok_or(CodecError::MalformedPayload(tag))?;
                let name = std::str::from_utf8(payload.get(offset..name_end).ok_or(CodecError::MalformedPayload(tag))?)
                    .map_err(|_| CodecError::MalformedPayload(tag))?.to_owned();
                let data = payload.get(name_end..data_end).ok_or(CodecError::MalformedPayload(tag))?.to_vec();
                if formats.iter().any(|f: &ClipboardFormat| f.name == name) {
                    return Err(CodecError::MalformedPayload(tag));
                }
                formats.push(ClipboardFormat { name, data });
                offset = data_end;
            }
            if offset != payload.len() { return Err(CodecError::MalformedPayload(tag)); }
            Ok(Message::ClipboardBundle { formats, seq })
        }
        TAG_CLIPBOARD_FILE_CHUNK => {
            let transfer_id = read_u64(payload, 0, tag)?;
            let file_index = read_u32(payload, 8, tag)?;
            let data = payload
                .get(12..)
                .ok_or(CodecError::MalformedPayload(tag))?
                .to_vec();
            Ok(Message::ClipboardFileChunk {
                transfer_id,
                file_index,
                data,
            })
        }
        TAG_CLIPBOARD_FILE_END => {
            let transfer_id = read_u64(payload, 0, tag)?;
            let file_count = read_u32(payload, 8, tag)?;
            Ok(Message::ClipboardFileEnd {
                transfer_id,
                file_count,
            })
        }
        TAG_CLIPBOARD_FRAGMENT_ACK => {
            if payload.len() != 12 { return Err(CodecError::MalformedPayload(tag)); }
            Ok(Message::ClipboardFragmentAck { transfer_id: read_u64(payload, 0, tag)?, next_offset: read_u32(payload, 8, tag)? })
        }
        TAG_CLIPBOARD_FRAGMENT => {
            let transfer_id = read_u64(payload, 0, tag)?;
            let total_size = read_u32(payload, 8, tag)?;
            let offset = read_u32(payload, 12, tag)?;
            let data = payload.get(16..).ok_or(CodecError::MalformedPayload(tag))?;
            if !valid_fragment(total_size, offset, data.len()) {
                return Err(CodecError::MalformedPayload(tag));
            }
            Ok(Message::ClipboardFragment { transfer_id, total_size, offset, data: data.to_vec() })
        }
        TAG_HELLO
        | TAG_HELLO_ACK
        | TAG_LANGUAGE_SYNC
        | TAG_FORCE_CYCLE_LANG
        | TAG_INSTALLED_LANGS
        | TAG_CLIPBOARD_TEXT
        | TAG_CLIPBOARD_FILE_BEGIN
        | TAG_SET_SYNC_MODE
        | TAG_ERROR => {
            let msg: Message = serde_json::from_slice(payload)?;
            Ok(msg)
        }
        other => Err(CodecError::UnknownTag(other)),
    }
}

fn valid_fragment(total: u32, offset: u32, len: usize) -> bool {
    total >= 5 && total as usize <= MAX_FRAME_LEN + 4 && len > 0
        && len <= CLIPBOARD_FRAGMENT_BYTES && (offset as usize).saturating_add(len) <= total as usize
}

fn read_u16(buf: &[u8], offset: usize, tag: u8) -> Result<u16, CodecError> {
    let slice = buf
        .get(offset..offset + 2)
        .ok_or(CodecError::MalformedPayload(tag))?;
    Ok(u16::from_be_bytes([slice[0], slice[1]]))
}

fn read_u32(buf: &[u8], offset: usize, tag: u8) -> Result<u32, CodecError> {
    let slice = buf
        .get(offset..offset + 4)
        .ok_or(CodecError::MalformedPayload(tag))?;
    Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_i32(buf: &[u8], offset: usize, tag: u8) -> Result<i32, CodecError> {
    let slice = buf
        .get(offset..offset + 4)
        .ok_or(CodecError::MalformedPayload(tag))?;
    Ok(i32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64(buf: &[u8], offset: usize, tag: u8) -> Result<u64, CodecError> {
    let slice = buf
        .get(offset..offset + 8)
        .ok_or(CodecError::MalformedPayload(tag))?;
    Ok(u64::from_be_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

fn read_f32(buf: &[u8], offset: usize, tag: u8) -> Result<f32, CodecError> {
    let slice = buf
        .get(offset..offset + 4)
        .ok_or(CodecError::MalformedPayload(tag))?;
    Ok(f32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn older_servers_default_to_normal_sharing() {
        let json = r#"{"SetLanguageSyncMode":{"mode":"Bidirectional"}}"#;
        assert_eq!(serde_json::from_str::<Message>(json).unwrap(), Message::SetLanguageSyncMode {
            mode: crate::LanguageSyncMode::Bidirectional,
            language_only: false,
        });
    }

    #[test]
    fn clipboard_bundles_are_binary_and_atomic() {
        let msg = Message::ClipboardBundle { seq: 42, formats: vec![
            ClipboardFormat { name: "CF_UNICODETEXT".into(), data: vec![0x29,0x06,0,0] },
            ClipboardFormat { name: "Biff8".into(), data: vec![0,255,0,128] },
        ] };
        let wire = encode_message(&msg).unwrap();
        assert_eq!(read_message(&mut Cursor::new(&wire)).unwrap(), msg);
        for len in 0..wire.len() {
            assert!(read_message(&mut Cursor::new(&wire[..len])).is_err());
        }
        let mut trailing = wire.clone();
        trailing.push(0);
        let len = (trailing.len() - 4) as u32;
        trailing[..4].copy_from_slice(&len.to_be_bytes());
        assert!(matches!(read_message(&mut Cursor::new(trailing)), Err(CodecError::MalformedPayload(_))));
        let bad = Message::ClipboardBundle { seq: 1, formats: vec![] };
        assert!(encode_message(&bad).is_err());
    }

    #[test]
    fn legacy_handshakes_do_not_advertise_bundles() {
        let hello = r#"{"Hello":{"version":256,"name":"old","width":1920,"height":1080,"installed_langs":[],"active_lang":1033}}"#;
        assert!(matches!(serde_json::from_str::<Message>(hello).unwrap(), Message::Hello { clipboard_bundle: false, clipboard_chunks: false, .. }));
        let ack = r#"{"HelloAck":{"accepted":true,"server_name":"old","width":1920,"height":1080,"installed_langs":[],"active_lang":1033,"reason":""}}"#;
        assert!(matches!(serde_json::from_str::<Message>(ack).unwrap(), Message::HelloAck { clipboard_bundle: false, clipboard_chunks: false, .. }));
    }

    #[test]
    fn clipboard_fragment_bounds_and_binary_roundtrip() {
        let ack = Message::ClipboardFragmentAck { transfer_id: 42, next_offset: 16384 };
        assert_eq!(read_message(&mut Cursor::new(encode_message(&ack).unwrap())).unwrap(), ack);
        let msg = Message::ClipboardFragment { transfer_id: 42, total_size: 50000, offset: 0, data: vec![255; CLIPBOARD_FRAGMENT_BYTES] };
        let bytes = encode_message(&msg).unwrap();
        assert_eq!(read_message(&mut Cursor::new(bytes.clone())).unwrap(), msg);
        for len in [0, 4, 5, 20, bytes.len()-1] {
            assert!(read_message(&mut Cursor::new(&bytes[..len])).is_err());
        }
        for (total, offset, len) in [(0,0,1), (20,19,2), (50000,0,CLIPBOARD_FRAGMENT_BYTES+1), (5,0,0)] {
            assert!(encode_message(&Message::ClipboardFragment { transfer_id: 1, total_size: total, offset, data: vec![0; len] }).is_err());
        }
    }

    #[test]
    fn roundtrip_binary_and_json_messages() {
        let samples = vec![
            Message::Hello {
                version: 0x0100,
                clipboard_bundle: true, clipboard_chunks: false,
                name: "DESKTOP-MAIN".into(),
                width: 1920,
                height: 1080,
                installed_langs: vec![0x0409, 0x0429],
                active_lang: 0x0409,
            },
            Message::SetLanguageSyncMode {
                mode: crate::LanguageSyncMode::Bidirectional,
                language_only: true,
            },
            Message::HelloAck {
                accepted: true,
                clipboard_bundle: true, clipboard_chunks: false,
                language_only: true,
                server_name: "SERVER".into(),
                width: 1920,
                height: 1080,
                installed_langs: vec![],
                active_lang: 0,
                reason: String::new(),
            },
            Message::ScreenEnter { norm_x: 0.0, norm_y: 1.0, active_lang: 0 },
            Message::MouseMoveRel { dx: -42, dy: 128 },
            Message::MouseButton {
                button: MouseBtn::Left,
                pressed: true,
            },
            Message::KeyEvent {
                vk: 0x41,
                scan: 0x1E,
                extended: false,
                pressed: true,
            },
            Message::LanguageSync {
                lang_id: 0x0429,
                hkl: 0x04290429,
                seq: 7,
                source: "CLIENT-LAPTOP".into(),
            },
            Message::ClipboardText {
                text: "سلام Deskflow RS!".into(),
                seq: 3,
            },
            Message::ReleaseAllKeys,
            Message::ScreenLeave,
        ];

        for msg in samples {
            let mut wire = Vec::new();
            write_message(&mut wire, &msg).expect("write failed");
            let mut cursor = Cursor::new(wire);
            let decoded = read_message(&mut cursor).expect("read failed");
            assert_eq!(msg, decoded);
        }
    }
}
