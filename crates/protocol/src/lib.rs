pub mod codec;
pub mod config;
pub mod messages;
pub mod topology;

pub use codec::{read_message, write_message, CodecError, MAX_FRAME_LEN};
pub use config::{AppConfig, AppRole, LanguageSyncMode};
pub use messages::{ClipboardFormat, Message, MouseBtn, PROTOCOL_MAGIC, PROTOCOL_VERSION};
pub use topology::{Edge, ScreenLayout, ScreenNode};
