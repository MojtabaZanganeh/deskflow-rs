//! Clipboard rendering, hashing, disk work and socket encoding never run on the input loop.
//! Excel can take seconds to render delayed clipboard formats on Windows.
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use deskflow_rs_protocol::{Message, MAX_FRAME_LEN, read_message};
use crate::events::{EngineSnapshot, LogLevel};
use crate::transport::PeerWriter;
use super::{ClipboardContent, FileReceiver};

#[derive(Clone)]
pub(crate) struct Peer {
    pub id: u64,
    pub writer: Arc<PeerWriter>,
    pub bundle: bool,
}

struct Settings { enabled: bool, peers: Vec<Peer>, session: Arc<()>, baseline: u32 }
struct Received { origin: u64, msg: Message, session: Weak<()>, cost: usize }
const QUEUE_BYTES: usize = 2 * (MAX_FRAME_LEN + 4);

pub(crate) struct ClipboardSync {
    settings: Arc<Mutex<Settings>>,
    stop: Arc<AtomicBool>,
    tx: mpsc::Sender<Received>,
    queued: Arc<AtomicUsize>,
}

impl ClipboardSync {
    pub fn new(enabled: bool, state: Arc<Mutex<EngineSnapshot>>) -> Self {
        Self::with_backend(enabled, state, super::read_content, super::write_formats)
    }

    fn with_backend(
        enabled: bool, state: Arc<Mutex<EngineSnapshot>>,
        read: fn() -> Option<ClipboardContent>, write: fn(&[deskflow_rs_protocol::ClipboardFormat]) -> bool,
    ) -> Self {
        let initial_seq = super::sequence_number();
        let settings = Arc::new(Mutex::new(Settings { enabled, peers: Vec::new(), session: Arc::new(()), baseline: initial_seq }));
        let stop = Arc::new(AtomicBool::new(false));
        let queued = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel::<Received>();
        let worker_settings = Arc::clone(&settings);
        let worker_stop = Arc::clone(&stop);
        let worker_queued = Arc::clone(&queued);
        thread::Builder::new().name("deskflow-rs-clipboard".into()).spawn(move || {
            let mut worker = Worker { state, last_seq: initial_seq, last_hash: 0, seq: 1,
                assemblies: HashMap::new(), files: HashMap::new(), transfer: Arc::new(()), read, write };
            let mut last_poll = Instant::now();
            let mut prior_session = Weak::new();
            while !worker_stop.load(Ordering::SeqCst) {
                let first = rx.recv_timeout(Duration::from_millis(300)).ok();
                if worker_stop.load(Ordering::SeqCst) { break; }
                let (enabled, peers, session, baseline) = {
                    let s = worker_settings.lock().unwrap();
                    (s.enabled, s.peers.clone(), Arc::downgrade(&s.session), s.baseline)
                };
                if !prior_session.ptr_eq(&session) {
                    worker.last_seq = baseline;
                    worker.last_hash = 0;
                    worker.assemblies.clear();
                    worker.files.clear();
                    worker.transfer = Arc::new(());
                    prior_session = session.clone();
                }
                worker.assemblies.retain(|id, _| peers.iter().any(|p| p.id == *id));
                worker.files.retain(|id, _| peers.iter().any(|p| p.id == *id));
                if let Some(first) = first {
                    for item in std::iter::once(first).chain(rx.try_iter()).take(64) {
                        worker_queued.fetch_sub(item.cost, Ordering::Relaxed);
                        if enabled && item.session.upgrade().is_some()
                            && peers.iter().any(|p| p.id == item.origin) {
                            worker.receive(item.origin, item.msg, &peers, &session);
                        }
                    }
                }
                if enabled && !peers.is_empty() && last_poll.elapsed() >= Duration::from_millis(300) {
                    last_poll = Instant::now();
                    worker.poll(&peers, &session);
                }
            }
        }).expect("clipboard worker could not start");
        Self { settings, stop, tx, queued }
    }

    pub fn set_peers(&self, peers: Vec<Peer>) { self.settings.lock().unwrap().peers = peers; }

    pub fn set_enabled(&self, enabled: bool) {
        let mut s = self.settings.lock().unwrap();
        if s.enabled != enabled {
            s.enabled = enabled;
            s.baseline = super::sequence_number();
            s.session = Arc::new(());
        }
    }

    /// The caller only transfers ownership. No clipboard calls, large copies or hashing here.
    pub fn receive(&self, origin: u64, msg: Message) {
        let session = {
            let s = self.settings.lock().unwrap();
            if !s.enabled { return; }
            Arc::downgrade(&s.session)
        };
        let cost = message_cost(&msg);
        let previous = self.queued.fetch_add(cost, Ordering::Relaxed);
        if previous.saturating_add(cost) > QUEUE_BYTES {
            self.queued.fetch_sub(cost, Ordering::Relaxed);
            // Revoke every pending fragment so a later End cannot publish an incomplete copy.
            self.settings.lock().unwrap().session = Arc::new(());
            return;
        }
        if self.tx.send(Received { origin, msg, session, cost }).is_err() {
            self.queued.fetch_sub(cost, Ordering::Relaxed);
        }
    }
}

impl Drop for ClipboardSync {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let mut s = self.settings.lock().unwrap();
        s.enabled = false;
        s.session = Arc::new(());
        // Never join a Windows delayed-render call from the engine shutdown path.
    }
}

fn message_cost(msg: &Message) -> usize {
    256 + match msg {
        Message::ClipboardBundle { formats, .. } => formats.iter().map(|f| f.data.len()+f.name.len()).sum(),
        Message::ClipboardImage { dib, .. } => dib.len(),
        Message::ClipboardText { text, .. } => text.len(),
        Message::ClipboardFragment { data, .. } | Message::ClipboardFileChunk { data, .. } => data.len(),
        Message::ClipboardFileBegin { name, .. } => name.len(),
        _ => 0,
    }
}

#[derive(Default)]
pub(super) struct Assembly { current: Option<(u64, u64, usize, Vec<u8>)> }
impl Assembly {
    pub(super) fn push(&mut self, origin: u64, id: u64, total: u32, offset: u32, data: Vec<u8>) -> Option<Message> {
        if total < 5 || total as usize > MAX_FRAME_LEN + 4 || data.is_empty()
            || data.len() > deskflow_rs_protocol::codec::CLIPBOARD_FRAGMENT_BYTES {
            self.current = None; return None;
        }
        if offset == 0 { self.current = Some((origin, id, total as usize, Vec::new())); }
        let (source, active, size, bytes) = self.current.as_mut()?;
        if *source != origin || *active != id { return None; }
        if *size != total as usize || bytes.len() != offset as usize
            || bytes.len().saturating_add(data.len()) > *size {
            self.current = None; return None;
        }
        bytes.extend(data);
        if bytes.len() != *size { return None; }
        let (_, _, _, bytes) = self.current.take()?;
        let mut cursor = Cursor::new(bytes);
        let msg = read_message(&mut cursor).ok()?;
        if cursor.position() != total as u64 { return None; }
        matches!(msg, Message::ClipboardBundle { .. } | Message::ClipboardText { .. }
            | Message::ClipboardImage { .. }).then_some(msg)
    }
}

struct Worker {
    state: Arc<Mutex<EngineSnapshot>>,
    last_seq: u32, last_hash: u64, seq: u64, assemblies: HashMap<u64, Assembly>,
    files: HashMap<u64, FileReceiver>, transfer: Arc<()>,
    read: fn() -> Option<ClipboardContent>,
    write: fn(&[deskflow_rs_protocol::ClipboardFormat]) -> bool,
}

impl Worker {
    fn record(&self, text: String) {
        if let Ok(mut s) = self.state.lock() {
            s.clipboard_syncs += 1;
            s.push_log(LogLevel::Info, text);
        }
    }

    fn send_formats(&mut self, formats: &[deskflow_rs_protocol::ClipboardFormat],
        peers: &[Peer], except: Option<u64>, session: &Weak<()>) -> bool {
        self.seq = self.seq.wrapping_add(1);
        let mut sent = false;
        for peer in peers.iter().filter(|p| Some(p.id) != except) {
            if let Some(msg) = super::formats_message(formats.to_vec(), self.seq, peer.bundle) {
                sent |= peer.writer.send_clipboard(&msg, session);
            }
        }
        sent
    }

    fn receive(&mut self, origin: u64, mut msg: Message, peers: &[Peer], session: &Weak<()>) {
        if let Message::ClipboardFragment { transfer_id, total_size, offset, data } = msg {
            let Some(complete) = self.assemblies.entry(origin).or_default()
                .push(origin, transfer_id, total_size, offset, data) else { return };
            msg = complete;
        }
        let formats = match msg {
            Message::ClipboardText { text, .. } => super::text_formats(&text),
            Message::ClipboardImage { dib, .. } => super::image_formats(&dib),
            Message::ClipboardBundle { formats, .. } => formats,
            _ => {
                let files = self.files.entry(origin).or_default();
                match &msg {
                    Message::ClipboardFileBegin { transfer_id, file_index, name, .. } => files.on_begin(*transfer_id, *file_index, name),
                    Message::ClipboardFileChunk { transfer_id, file_index, data } => files.on_chunk(*transfer_id, *file_index, data),
                    Message::ClipboardFileEnd { transfer_id, .. } => {
                        if let Some(paths) = files.on_end(*transfer_id) {
                            self.last_hash = super::files_hash(&paths);
                            self.last_seq = super::sequence_number();
                            self.record(format!("Clipboard files synced ({} files)", paths.len()));
                        }
                    }
                    _ => return,
                }
                for p in peers.iter().filter(|p| p.id != origin) { p.writer.send_clipboard(&msg, session); }
                return;
            }
        };
        if !super::valid_formats(&formats) || session.upgrade().is_none() { return; }
        let hash = super::formats_hash(&formats);
        if hash != self.last_hash && (self.write)(&formats) {
            self.transfer = Arc::new(());
            self.last_hash = hash;
            self.last_seq = super::sequence_number();
            self.record(format!("Clipboard synced from peer ({} formats)", formats.len()));
            self.send_formats(&formats, peers, Some(origin), session);
        }
    }

    fn poll(&mut self, peers: &[Peer], session: &Weak<()>) {
        let before = super::sequence_number();
        if before == self.last_seq { return; }
        let Some(content) = (self.read)() else { return };
        if session.upgrade().is_none() { return; }
        // Reading Excel's delayed formats can advance Windows' sequence number.
        self.last_seq = super::sequence_number();
        match content {
            ClipboardContent::Formats(formats) => {
                let hash = super::formats_hash(&formats);
                if hash != self.last_hash {
                    self.transfer = Arc::new(());
                    if self.send_formats(&formats, peers, None, session) {
                        self.last_hash = hash;
                        self.record(format!("Sent clipboard ({} formats)", formats.len()));
                    }
                }
            }
            ClipboardContent::Files(paths) => {
                let hash = super::files_hash(&paths);
                if hash == self.last_hash { return; }
                self.last_hash = hash;
                self.transfer = Arc::new(());
                let transfer = Arc::downgrade(&self.transfer);
                let session = session.clone();
                let peers = peers.to_vec();
                self.seq = self.seq.wrapping_add(1);
                super::stream_files_async(paths, self.seq, move |msg| {
                    if session.upgrade().is_none() { return false; }
                    let mut sent = false;
                    for p in &peers { sent |= p.writer.send_clipboard(msg, &transfer); }
                    sent
                });
                self.record("Streaming clipboard files".into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deskflow_rs_protocol::codec::{encode_message, CLIPBOARD_FRAGMENT_BYTES};

    #[test]
    fn fragments_publish_only_one_complete_valid_clipboard_snapshot() {
        let msg = Message::ClipboardBundle { seq: 8, formats: super::super::text_formats(&"row\tcell\r\n".repeat(20000)) };
        let bytes = encode_message(&msg).unwrap();
        let mut assembly = Assembly::default();
        let total = bytes.len() as u32;
        let count = bytes.chunks(CLIPBOARD_FRAGMENT_BYTES).len();
        for (i, chunk) in bytes.chunks(CLIPBOARD_FRAGMENT_BYTES).enumerate() {
            let decoded = assembly.push(1, 8, total, (i*CLIPBOARD_FRAGMENT_BYTES) as u32, chunk.to_vec());
            if i + 1 == count { assert_eq!(decoded, Some(msg.clone())); }
            else { assert!(decoded.is_none()); }
        }
        let first = bytes[..CLIPBOARD_FRAGMENT_BYTES].to_vec();
        assert!(assembly.push(1, 8, total, 0, first.clone()).is_none());
        // A gap invalidates the copy. Its tail must never replace the clipboard.
        assert!(assembly.push(1, 8, total, (CLIPBOARD_FRAGMENT_BYTES+1) as u32, first.clone()).is_none());
        assert!(assembly.current.is_none());
        assert!(assembly.push(1, 8, u32::MAX, 0, first).is_none());
        let control = encode_message(&Message::ScreenLeave).unwrap();
        assert!(assembly.push(1, 9, control.len() as u32, 0, control).is_none());
    }

    #[test]
    fn a_slow_clipboard_write_does_not_block_submit_settings_or_shutdown() {
        use std::net::{TcpListener, TcpStream};
        static STARTED: AtomicBool = AtomicBool::new(false);
        static FINISHED: AtomicBool = AtomicBool::new(false);
        fn slow_write(_: &[deskflow_rs_protocol::ClipboardFormat]) -> bool {
            STARTED.store(true, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(600));
            FINISHED.store(true, Ordering::SeqCst);
            true
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let _client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        let writer = PeerWriter::start(&server).unwrap();
        let sync = ClipboardSync::with_backend(true, Arc::new(Mutex::new(EngineSnapshot::default())), || None, slow_write);
        sync.set_peers(vec![Peer { id: 1, writer: Arc::clone(&writer), bundle: true }]);
        sync.receive(1, Message::ClipboardText { text: "row".into(), seq: 1 });
        let deadline = Instant::now() + Duration::from_secs(2);
        while !STARTED.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        let start = Instant::now();
        sync.receive(1, Message::ClipboardText { text: "new row".into(), seq: 2 });
        sync.set_enabled(false);
        drop(sync);
        assert!(start.elapsed() < Duration::from_millis(100));
        assert!(!FINISHED.load(Ordering::SeqCst));
        writer.shutdown();
        while !FINISHED.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
    }
}
