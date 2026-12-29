//! Per-peer transport. Only the reader and writer workers block on network I/O.
//! The engine can return control locally and close a failed link even when a
//! clipboard transfer is stuck in a socket write.
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Weak};
use std::thread;
use std::time::Duration;

use deskflow_rs_protocol::{codec::{encode_message, CLIPBOARD_FRAGMENT_BYTES}, Message, MAX_FRAME_LEN};

pub(crate) const HEARTBEAT: Duration = Duration::from_secs(2);
pub(crate) const PEER_TIMEOUT: Duration = Duration::from_secs(7);
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PENDING: usize = 512;
const QUEUE_BYTES: usize = 2 * (MAX_FRAME_LEN + 4);

pub(crate) fn connect(target: &str, stop: &AtomicBool) -> io::Result<TcpStream> {
    // A hostname can resolve to an unusable IPv6 address before the working IPv4 one.
    let mut error = io::Error::new(io::ErrorKind::AddrNotAvailable, "No server address");
    for addr in target.to_socket_addrs()? {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        match TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
            Ok(stream) => return Ok(stream),
            Err(err) => error = err,
        }
    }
    Err(error)
}

pub(crate) fn prepare_handshake(stream: &TcpStream) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    stream.set_read_timeout(Some(IO_TIMEOUT))
}

struct Frame {
    bytes: Vec<u8>,
    // Only background clipboard producers wait for completion, one frame at a
    // time. A revoked session cannot send queued data after sharing is disabled.
    clipboard: Option<(Weak<()>, mpsc::Sender<()>)>,
}

struct Connection {
    socket: TcpStream,
    closed: AtomicBool,
    pending_bytes: AtomicUsize,
}

impl Connection {
    fn close(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            let _ = self.socket.shutdown(Shutdown::Both);
        }
    }

    fn write_loop(&self, frames: mpsc::Receiver<Frame>) {
        let mut stream = &self.socket;
        for frame in frames {
            self.pending_bytes.fetch_sub(frame.bytes.len(), Ordering::Relaxed);
            if self.closed.load(Ordering::SeqCst) {
                break;
            }
            if let Some((session, _)) = &frame.clipboard {
                if session.upgrade().is_none() {
                    continue;
                }
            }
            if stream.write_all(&frame.bytes).is_err() {
                // The peer may have received just a prefix. Never append another frame.
                break;
            }
            if let Some((_, done)) = frame.clipboard {
                let _ = done.send(());
            }
        }
        self.close();
    }
}

pub(crate) struct PeerWriter {
    link: Arc<Connection>,
    tx: SyncSender<Frame>,
    clipboard_chunks: AtomicBool,
}

/// Retry idle socket reads inside Read so read_exact retains partial frames.
/// A bounded wait also observes local stop when Windows leaves a cloned recv pending.
pub(crate) struct PeerReader {
    socket: TcpStream,
    link: Arc<Connection>,
    stop: Arc<AtomicBool>,
}

impl Read for PeerReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() { return Ok(0); }
        loop {
            if self.stop.load(Ordering::SeqCst) || self.link.closed.load(Ordering::SeqCst) {
                return Err(io::Error::new(io::ErrorKind::ConnectionAborted, "Session closed"));
            }
            match self.socket.read(buf) {
                Err(err) if matches!(err.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => continue,
                result => return result,
            }
        }
    }
}

impl PeerWriter {
    pub(crate) fn start(stream: &TcpStream) -> io::Result<Arc<Self>> {
        // Dedicated readers keep partial frames in read_exact until completion.
        // The engine's heartbeat watchdog calls shutdown to interrupt a stalled read.
        stream.set_read_timeout(None)?;
        let link = Arc::new(Connection {
            socket: stream.try_clone()?,
            closed: AtomicBool::new(false),
            pending_bytes: AtomicUsize::new(0),
        });
        let (tx, rx) = mpsc::sync_channel(MAX_PENDING);
        let worker = Arc::clone(&link);
        thread::Builder::new()
            .name("deskflow-rs-peer-tx".into())
            .spawn(move || worker.write_loop(rx))?;
        Ok(Arc::new(Self { link, tx, clipboard_chunks: AtomicBool::new(false) }))
    }

    pub(crate) fn shutdown(&self) {
        self.link.close();
    }

    pub(crate) fn reader(&self, socket: TcpStream, stop: Arc<AtomicBool>) -> io::Result<PeerReader> {
        socket.set_read_timeout(Some(Duration::from_millis(200)))?;
        Ok(PeerReader { socket, link: Arc::clone(&self.link), stop })
    }

    pub(crate) fn send(&self, msg: &Message) -> bool {
        self.enqueue(msg, None)
    }

    pub(crate) fn send_clipboard(&self, msg: &Message, session: &Weak<()>) -> bool {
        if self.clipboard_chunks.load(Ordering::Relaxed) && matches!(msg,
            Message::ClipboardBundle { .. } | Message::ClipboardImage { .. } | Message::ClipboardText { .. })
        {
            let Ok(bytes) = encode_message(msg) else { return false };
            if bytes.len() > CLIPBOARD_FRAGMENT_BYTES {
                let transfer_id = match msg {
                    Message::ClipboardBundle { seq, .. } | Message::ClipboardImage { seq, .. }
                        | Message::ClipboardText { seq, .. } => *seq,
                    _ => unreachable!(),
                };
                for (i, data) in bytes.chunks(CLIPBOARD_FRAGMENT_BYTES).enumerate() {
                    let fragment = Message::ClipboardFragment { transfer_id, total_size: bytes.len() as u32,
                        offset: (i * CLIPBOARD_FRAGMENT_BYTES) as u32, data: data.to_vec() };
                    // One outstanding clipboard fragment, allowing control/input between writes.
                    if !self.send_clipboard_frame(&fragment, session) { return false; }
                }
                return true;
            }
        }
        self.send_clipboard_frame(msg, session)
    }

    pub(crate) fn enable_clipboard_chunks(&self, enabled: bool) {
        self.clipboard_chunks.store(enabled, Ordering::Relaxed);
    }

    fn send_clipboard_frame(&self, msg: &Message, session: &Weak<()>) -> bool {
        if session.upgrade().is_none() {
            return false;
        }
        let (done, wait) = mpsc::channel();
        self.enqueue(msg, Some((session.clone(), done))) && wait.recv().is_ok()
    }

    fn enqueue(&self, msg: &Message, clipboard: Option<(Weak<()>, mpsc::Sender<()>)>) -> bool {
        if self.link.closed.load(Ordering::SeqCst) {
            return false;
        }
        let Ok(bytes) = encode_message(msg) else { return false };
        let len = bytes.len();
        let queued = self.link.pending_bytes.fetch_add(len, Ordering::Relaxed);
        if queued + len > QUEUE_BYTES || self.tx.try_send(Frame { bytes, clipboard }).is_err() {
            // Losing an up, leave or mode message would leave the machines in
            // different states. Force a clean reconnect if the peer falls behind.
            self.link.pending_bytes.fetch_sub(len, Ordering::Relaxed);
            self.shutdown();
            return false;
        }
        true
    }
}

impl Drop for PeerWriter {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deskflow_rs_protocol::read_message;
    use std::net::TcpListener;

    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        prepare_handshake(&server).unwrap();
        prepare_handshake(&client).unwrap();
        (server, client)
    }

    #[test]
    fn partial_header_and_payload_survive_the_old_read_timeout() {
        let (server, mut client) = pair();
        let writer = PeerWriter::start(&server).unwrap();
        let mut server = writer.reader(server, Arc::new(AtomicBool::new(false))).unwrap();
        let reader = thread::spawn(move || [read_message(&mut server), read_message(&mut server)]);
        let lang = Message::LanguageSync {
            lang_id: 0x0429,
            hkl: 0x04290429,
            seq: 1,
            source: "client".into(),
        };
        let bytes = encode_message(&lang).unwrap();
        client.write_all(&bytes[..2]).unwrap();
        thread::sleep(Duration::from_millis(550));
        client.write_all(&bytes[2..8]).unwrap();
        thread::sleep(Duration::from_millis(550));
        client.write_all(&bytes[8..]).unwrap();
        let ack = Message::KeepAliveAck { ts_ms: 123 };
        client.write_all(&encode_message(&ack).unwrap()).unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let [first, second] = reader.join().unwrap();
        assert_eq!(first.unwrap(), lang);
        assert_eq!(second.unwrap(), ack);
    }

    #[test]
    fn input_and_clipboard_share_order_and_cancel_revoked_transfers() {
        let (server, mut client) = pair();
        let writer = PeerWriter::start(&server).unwrap();
        let session = Arc::new(());
        let token = Arc::downgrade(&session);
        let enter = Message::ScreenEnter { norm_x: 0.0, norm_y: 0.5, active_lang: 0x0409 };
        let image = Message::ClipboardImage { dib: vec![1, 2, 3], seq: 1 };
        let motion = Message::MouseMoveAbs { norm_x: 0.25, norm_y: 0.75 };
        assert!(writer.send(&enter));
        assert!(writer.send_clipboard(&image, &token));
        drop(session);
        assert!(!writer.send_clipboard(&image, &token));
        for msg in [&motion, &Message::ReleaseAllKeys, &Message::ScreenLeave] {
            assert!(writer.send(msg));
        }
        for msg in [enter, image, motion, Message::ReleaseAllKeys, Message::ScreenLeave] {
            assert_eq!(read_message(&mut client).unwrap(), msg);
        }
        writer.shutdown();
        assert!(!writer.send(&Message::ScreenLeave));
    }

    #[test]
    fn stalled_peer_cannot_block_control_or_leave_a_half_open_session() {
        let (server, mut client) = pair();
        // A queue without a consumer simulates a writer blocked inside send().
        let (tx, _rx) = mpsc::sync_channel(1);
        let writer = PeerWriter {
            tx,
            clipboard_chunks: AtomicBool::new(false),
            link: Arc::new(Connection {
                socket: server,
                closed: AtomicBool::new(false),
                pending_bytes: AtomicUsize::new(0),
            }),
        };
        assert!(writer.send(&Message::ReleaseAllKeys));
        assert!(!writer.send(&Message::ScreenLeave));
        assert!(writer.link.closed.load(Ordering::SeqCst));
        assert!(read_message(&mut client).is_err());
    }

    #[test]
    fn local_stop_interrupts_an_idle_or_partial_frame_without_peer_close() {
        for partial in [false, true] {
            let (server, mut client) = pair();
            let writer = PeerWriter::start(&server).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let mut reader = writer.reader(server, Arc::clone(&stop)).unwrap();
            if partial { client.write_all(&[0, 0]).unwrap(); }
            let (done, result) = mpsc::channel();
            let worker = thread::spawn(move || { let _ = done.send(read_message(&mut reader).is_err()); });
            thread::sleep(Duration::from_millis(250));
            stop.store(true, Ordering::SeqCst);
            writer.shutdown();
            assert!(result.recv_timeout(Duration::from_secs(2)).expect("local stop left reader blocked"));
            worker.join().unwrap();
            drop(client);
        }
    }

    #[test]
    fn large_clipboard_transfer_yields_to_input_between_fragments() {
        let (server, mut client) = pair();
        let writer = PeerWriter::start(&server).unwrap();
        writer.enable_clipboard_chunks(true);
        let session = Arc::new(());
        let token = Arc::downgrade(&session);
        let w = Arc::clone(&writer);
        let image = Message::ClipboardImage { dib: vec![7; 12*1024*1024], seq: 4 };
        let worker = thread::spawn(move || w.send_clipboard(&image, &token));
        assert!(matches!(read_message(&mut client).unwrap(), Message::ClipboardFragment { offset: 0, .. }));
        let controls = [Message::MouseMoveAbs { norm_x: 0.25, norm_y: 0.75 },
            Message::ReleaseAllKeys, Message::ScreenLeave, Message::KeepAlive { ts_ms: 42 }];
        for msg in &controls { assert!(writer.send(msg)); }
        let mut received = 0;
        let mut fragments = 1;
        while received < controls.len() {
            match read_message(&mut client).unwrap() {
                Message::ClipboardFragment { data, .. } => {
                    assert!(data.len() <= CLIPBOARD_FRAGMENT_BYTES);
                    fragments += 1;
                    assert!(fragments < 128, "input queued behind the entire clipboard");
                }
                msg => { assert_eq!(msg, controls[received]); received += 1; }
            }
        }
        // Revocation stops the remaining bulk transfer without closing input transport.
        drop(session);
        assert!(writer.send(&Message::ScreenLeave));
        loop {
            if read_message(&mut client).unwrap() == Message::ScreenLeave { break; }
        }
        assert!(!worker.join().unwrap());
        writer.shutdown();
    }
}
