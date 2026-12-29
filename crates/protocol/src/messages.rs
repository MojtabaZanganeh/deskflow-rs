use serde::{Deserialize, Serialize};

use crate::config::LanguageSyncMode;

/// 4-byte protocol magic identifier sent during handshake.
pub const PROTOCOL_MAGIC: &[u8; 4] = b"DFRS";

/// Wire protocol version (major << 8 | minor).
pub const PROTOCOL_VERSION: u16 = 0x0100;

/// Default TCP port used by Deskflow RS.
pub const DEFAULT_PORT: u16 = 24810;

/// Role announced during handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PeerRole {
    Server,
    Client,
}

/// Mouse button identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum MouseBtn {
    Left = 1,
    Right = 2,
    Middle = 3,
    X1 = 4,
    X2 = 5,
}

impl MouseBtn {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Left),
            2 => Some(Self::Right),
            3 => Some(Self::Middle),
            4 => Some(Self::X1),
            5 => Some(Self::X2),
            _ => None,
        }
    }
}

/// All messages exchanged between Deskflow RS server and clients.
///
/// High-frequency input events (`MouseMoveRel`, `MouseMoveAbs`, `MouseButton`,
/// `MouseWheel`, `KeyEvent`, `KeepAlive`) use compact binary payloads inside
/// `codec.rs`, while low-frequency structured messages use UTF-8 JSON payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardFormat {
    pub name: String,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Message {
    /// Sent by client immediately after connecting.
    Hello {
        version: u16,
        #[serde(default)]
        clipboard_bundle: bool,
        #[serde(default)]
        clipboard_chunks: bool,
        name: String,
        width: i32,
        height: i32,
        installed_langs: Vec<u16>,
        active_lang: u16,
    },

    /// Sent by server in response to `Hello`.
    HelloAck {
        accepted: bool,
        #[serde(default)]
        clipboard_bundle: bool,
        #[serde(default)]
        clipboard_chunks: bool,
        #[serde(default)]
        language_only: bool,
        server_name: String,
        width: i32,
        height: i32,
        installed_langs: Vec<u16>,
        active_lang: u16,
        reason: String,
    },

    /// Periodic ping for latency measurement and liveness detection.
    KeepAlive { ts_ms: u64 },

    /// Response echoing the timestamp from `KeepAlive`.
    KeepAliveAck { ts_ms: u64 },

    /// Server gives focus/control to the client at normalized coordinates (0.0..=1.0).
    ScreenEnter {
        norm_x: f32,
        norm_y: f32,
        active_lang: u16,
    },

    /// Server takes focus/control back from the client.
    ScreenLeave,

    /// Relative mouse delta while controlling a client.
    MouseMoveRel { dx: i32, dy: i32 },

    /// Absolute normalized mouse position (0.0..=1.0).
    MouseMoveAbs { norm_x: f32, norm_y: f32 },

    /// Mouse button press or release.
    MouseButton { button: MouseBtn, pressed: bool },

    /// Mouse scroll wheel delta (standard Windows WHEEL_DELTA units, 120 per notch).
    MouseWheel { dx: i32, dy: i32 },

    /// Keyboard event using Windows virtual key code and hardware scan code.
    KeyEvent {
        vk: u16,
        scan: u16,
        extended: bool,
        pressed: bool,
    },

    /// Instructs peer to release any synthetic keys currently held down.
    ReleaseAllKeys,

    /// Bidirectional keyboard language synchronization message.
    ///
    /// Sent by either Server or Client whenever the active input language changes
    /// (e.g., via `Alt + Shift`, taskbar switcher, or `Win + Space`).
    LanguageSync {
        /// Windows LANGID (low 16 bits of HKL, e.g., 0x0409 = en-US, 0x0429 = fa-IR).
        lang_id: u16,
        /// Full HKL value as u64 (for exact layout matching when identical layouts exist).
        hkl: u64,
        /// Monotonic sequence number used for ordering and echo suppression.
        seq: u64,
        /// Friendly screen name where the switch originated.
        source: String,
    },

    /// Fallback broadcast asking the peer to cycle its language if exact LANGID matching failed.
    ForceCycleLanguage { seq: u64, source: String },

    /// Periodic or on-change report of installed keyboard layouts.
    InstalledLanguages { langs: Vec<u16>, active_lang: u16 },

    /// Plain-text UTF-8 clipboard update.
    ClipboardText { text: String, seq: u64 },

    /// Raw Windows `CF_DIB` bitmap bytes (screenshots, copied browser/app images).
    ClipboardImage { dib: Vec<u8>, seq: u64 },

    /// All supported representations of one clipboard copy, applied together.
    ClipboardBundle { formats: Vec<ClipboardFormat>, seq: u64 },

    /// Fragment of an encoded clipboard snapshot. Input frames can interleave.
    ClipboardFragment { transfer_id: u64, total_size: u32, offset: u32, data: Vec<u8> },

    /// Confirms network receipt, bounding clipboard bytes ahead of input in TCP buffers.
    ClipboardFragmentAck { transfer_id: u64, next_offset: u32 },

    /// Begins streaming a copied file (video, image, etc.) from `CF_HDROP`.
    ClipboardFileBegin {
        transfer_id: u64,
        file_index: u32,
        file_count: u32,
        name: String,
        total_size: u64,
    },

    /// Streams raw bytes for an active clipboard file transfer.
    ClipboardFileChunk {
        transfer_id: u64,
        file_index: u32,
        data: Vec<u8>,
    },

    /// Finalizes a file transfer batch and places received files onto the clipboard as `CF_HDROP`.
    ClipboardFileEnd { transfer_id: u64, file_count: u32 },

    /// Synchronizes the active `LanguageSyncMode` from Server to connected Clients so
    /// changing the direction mode on the Server immediately enforces it on both PCs.
    SetLanguageSyncMode {
        mode: LanguageSyncMode,
        #[serde(default)]
        language_only: bool,
    },

    /// Fatal or informational protocol error sent before disconnecting.
    Error { message: String },
}
