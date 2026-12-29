//! Uses only the disposable Actions desktop, never the user's clipboard.
use super::*;
use crate::{EngineHandle, RunState};
use crate::transport::prepare_handshake;
use deskflow_rs_protocol::{AppConfig, AppRole, LanguageSyncMode, PROTOCOL_VERSION, read_message, write_message};
use deskflow_rs_protocol::codec::{read_magic, write_magic};
use std::net::{TcpListener, TcpStream};
use std::time::Instant;

fn fixture() -> Vec<ClipboardFormat> {
    let mut formats = text_formats("نام\tعدد\r\nآزمایش\t۱۲۳\r\n");
    // Valid 1x1, 32-bit uncompressed bitmap.
    let mut dib = vec![0u8;44];
    dib[0..4].copy_from_slice(&40u32.to_le_bytes());
    dib[4..8].copy_from_slice(&1i32.to_le_bytes());
    dib[8..12].copy_from_slice(&1i32.to_le_bytes());
    dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    dib[14..16].copy_from_slice(&32u16.to_le_bytes());
    dib[20..24].copy_from_slice(&4u32.to_le_bytes());
    dib[40..44].copy_from_slice(&[0,128,255,255]);
    formats.extend(image_formats(&dib));
    let fragment = "<table><tr><td>آزمایش</td><td>۱۲۳</td></tr></table>";
    let prefix = "<html><body><!--StartFragment-->";
    let suffix = "<!--EndFragment--></body></html>";
    let header = |a,b,c,d| format!("Version:0.9\r\nStartHTML:{a:010}\r\nEndHTML:{b:010}\r\nStartFragment:{c:010}\r\nEndFragment:{d:010}\r\n");
    let start = header(0,0,0,0).len();
    let content = format!("{}{}{}{}\0",header(start,start+prefix.len()+fragment.len()+suffix.len(),start+prefix.len(),start+prefix.len()+fragment.len()),prefix,fragment,suffix);
    formats.push(ClipboardFormat { name: "HTML Format".into(), data: content.into_bytes() });
    formats
}

fn wait(mut ready: impl FnMut()->bool) {
    let end = Instant::now()+Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now()<end,"clipboard or connection did not settle");
        thread::sleep(Duration::from_millis(20));
    }
}

fn clipboard_is(expected: &[ClipboardFormat]) -> bool {
    match read_content() {
        Some(ClipboardContent::Formats(actual)) => formats_hash(&actual)==formats_hash(expected),
        _ => false,
    }
}

fn next_clipboard(stream: &mut TcpStream) -> Message {
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        assert!(Instant::now() < deadline, "clipboard frame missing while peer sends other messages");
        match read_message(stream).unwrap() {
            msg @ (Message::ClipboardBundle{..}|Message::ClipboardText{..}) => return msg,
            Message::KeepAlive {ts_ms} => write_message(stream,&Message::KeepAliveAck{ts_ms}).unwrap(),
            _=>(),
        }
    }
}

#[test]
#[ignore = "writes only the isolated GitHub runner clipboard"]
fn windows_clipboard_bundle_round_trips() {
    assert_eq!(std::env::var("RUNNER_ENVIRONMENT").as_deref(),Ok("github-hosted"));
    let formats = fixture();
    eprintln!("clipboard fixture write");
    assert!(write_formats(&formats));
    eprintln!("clipboard fixture read");
    assert!(clipboard_is(&formats));
    assert_eq!(read_text().unwrap(),"نام\tعدد\r\nآزمایش\t۱۲۳\r\n");
    // Invalid packets must leave the existing clipboard untouched.
    assert!(!write_formats(&[ClipboardFormat{name:"Ole Private Data".into(),data:vec![1]}]));
    assert!(clipboard_is(&formats));

    // Exercise both production engines against the same external TCP peer.
    for role in [AppRole::Server,AppRole::Client] {
        eprintln!("clipboard engine {role:?} setup");
        assert!(write_text("before session"));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut engine = EngineHandle::new();
        let config = AppConfig { role, port, bind_addr:"127.0.0.1".into(),server_addr:"127.0.0.1".into(),
            clipboard_sync:true,language_only:false,language_sync_mode:LanguageSyncMode::ServerToClient,
            auto_reconnect:false,..Default::default() };
        let mut peer = if role==AppRole::Server {
            drop(listener);
            engine.start(config);
            wait(||engine.snapshot().run_state==RunState::Listening);
            let mut peer=TcpStream::connect(("127.0.0.1",port)).unwrap();
            prepare_handshake(&peer).unwrap();
            write_magic(&mut peer).unwrap();
            write_message(&mut peer,&Message::Hello{version:PROTOCOL_VERSION,clipboard_bundle:true,clipboard_chunks:false,name:"PEER".into(),
                width:1280,height:720,installed_langs:vec![],active_lang:0}).unwrap();
            read_magic(&mut peer).unwrap();
            assert!(matches!(read_message(&mut peer).unwrap(),Message::HelloAck{clipboard_bundle:true,clipboard_chunks:true,..}));
            peer
        } else {
            engine.start(config);
            let (mut peer,_)=listener.accept().unwrap();
            prepare_handshake(&peer).unwrap();
            read_magic(&mut peer).unwrap();
            assert!(matches!(read_message(&mut peer).unwrap(),Message::Hello{clipboard_bundle:true,clipboard_chunks:true,..}));
            write_magic(&mut peer).unwrap();
            write_message(&mut peer,&Message::HelloAck{accepted:true,clipboard_bundle:true,clipboard_chunks:false,language_only:false,
                server_name:"PEER".into(),width:1280,height:720,installed_langs:vec![],active_lang:0,reason:String::new()}).unwrap();
            peer
        };
        wait(||engine.snapshot().peers.len()==1);
        eprintln!("clipboard engine {role:?} connected");
        // The client publishes Connected before initializing its polling state.
        if role == AppRole::Client {
            write_message(&mut peer, &Message::KeepAlive { ts_ms: 42 }).unwrap();
            assert!(matches!(read_message(&mut peer).unwrap(), Message::KeepAliveAck { ts_ms: 42 }));
        }
        // Reading all local formats must result in one network frame.
        assert!(write_formats(&formats));
        let Message::ClipboardBundle{formats:sent,..}=next_clipboard(&mut peer) else {panic!("bundle not negotiated")};
        assert_eq!(formats_hash(&sent),formats_hash(&formats));
        eprintln!("clipboard engine {role:?} sent bundle");
        assert!(write_text("replace before receiving"));
        let _=next_clipboard(&mut peer);
        let count=engine.snapshot().clipboard_syncs;
        write_message(&mut peer,&Message::ClipboardBundle{formats:formats.clone(),seq:100}).unwrap();
        wait(||engine.snapshot().clipboard_syncs>count&&clipboard_is(&formats));
        eprintln!("clipboard engine {role:?} received bundle");
        let count=engine.snapshot().clipboard_syncs;
        thread::sleep(Duration::from_millis(700));
        assert_eq!(engine.snapshot().clipboard_syncs,count,"received bundle echoed back");
        eprintln!("clipboard engine {role:?} reading text");
        assert_eq!(read_text().unwrap(),"نام\tعدد\r\nآزمایش\t۱۲۳\r\n");
        eprintln!("clipboard engine {role:?} stopping");
        engine.stop();
        eprintln!("clipboard engine {role:?} stopped");
    }
    assert!(write_text("clipboard test complete"));
}

// A real delayed-render owner exercises GetClipboardData waiting for another
// application's WM_RENDERFORMAT, the path used by copied Excel rows.
mod delayed_owner {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::DataExchange::{OpenClipboard, EmptyClipboard, CloseClipboard, SetClipboardData};
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    pub static RENDERING: AtomicBool = AtomicBool::new(false);

    unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if message == WM_RENDERFORMAT && wp == 13 {
            RENDERING.store(true, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(1800));
            let bytes = super::text_formats("delayed Excel row\t۱۲۳\r\n").remove(0).data;
            let block = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            assert!(!block.is_null());
            let ptr = GlobalLock(block) as *mut u8;
            assert!(!ptr.is_null());
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            GlobalUnlock(block);
            SetClipboardData(13, block);
            return 0;
        }
        if message == WM_DESTROY { PostQuitMessage(0); return 0; }
        DefWindowProcW(hwnd, message, wp, lp)
    }

    pub fn start() -> (usize, std::thread::JoinHandle<()>) {
        RENDERING.store(false, Ordering::SeqCst);
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || unsafe {
            crate::win_input::attach_input_desktop();
            let class: Vec<u16> = "DeskflowRSDelayedClipboardTest\0".encode_utf16().collect();
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.lpfnWndProc = Some(procedure);
            wc.lpszClassName = class.as_ptr();
            assert_ne!(RegisterClassW(&wc), 0);
            let hwnd = CreateWindowExW(0, class.as_ptr(), std::ptr::null(), 0, 0,0,0,0,
                HWND_MESSAGE, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null());
            assert!(!hwnd.is_null());
            assert_ne!(OpenClipboard(hwnd), 0);
            assert_ne!(EmptyClipboard(), 0);
            SetClipboardData(13, std::ptr::null_mut());
            CloseClipboard();
            tx.send(hwnd as usize).unwrap();
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg); DispatchMessageW(&msg);
            }
            UnregisterClassW(class.as_ptr(), std::ptr::null_mut());
        });
        (rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap(), handle)
    }
}

#[test]
#[ignore = "delays clipboard rendering and moves the pointer only on the isolated GitHub runner"]
fn windows_delayed_excel_clipboard_keeps_mouse_and_handoff_responsive() {
    use crate::win_input::{get_cursor_pos, pointer_hidden_for_test, set_cursor_pos, virtual_screen_bounds};
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
    assert_eq!(std::env::var("RUNNER_ENVIRONMENT").as_deref(), Ok("github-hosted"));
    let original = get_cursor_pos();
    assert!(write_text("before delayed copy"));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut engine = EngineHandle::new();
    engine.start(AppConfig { role: AppRole::Client, screen_name: "CLIP-CLIENT".into(),
        port: listener.local_addr().unwrap().port(), server_addr: "127.0.0.1".into(),
        auto_reconnect: false, clipboard_sync: true, language_sync_mode: LanguageSyncMode::ServerToClient,
        ..Default::default() });
    let (mut peer, _) = listener.accept().unwrap();
    prepare_handshake(&peer).unwrap();
    read_magic(&mut peer).unwrap();
    assert!(matches!(read_message(&mut peer).unwrap(), Message::Hello { clipboard_chunks: true, .. }));
    write_magic(&mut peer).unwrap();
    write_message(&mut peer, &Message::HelloAck { accepted: true, clipboard_bundle: true, clipboard_chunks: true,
        language_only: false, server_name: "CLIP-SERVER".into(), width: 1280, height: 720,
        installed_langs: vec![], active_lang: 0, reason: String::new() }).unwrap();
    wait(|| engine.snapshot().run_state == RunState::Connected);
    write_message(&mut peer, &Message::KeepAlive { ts_ms: 1 }).unwrap();
    assert_eq!(read_message(&mut peer).unwrap(), Message::KeepAliveAck { ts_ms: 1 });
    let (hwnd, owner) = delayed_owner::start();
    wait(|| delayed_owner::RENDERING.load(std::sync::atomic::Ordering::SeqCst));

    let bounds = virtual_screen_bounds();
    let started = Instant::now();
    for (i, hidden) in [false, true, false].into_iter().enumerate() {
        if hidden {
            write_message(&mut peer, &Message::ScreenLeave).unwrap();
        } else {
            write_message(&mut peer, &Message::ScreenEnter { norm_x: 0.5, norm_y: 0.5, active_lang: 0 }).unwrap();
            write_message(&mut peer, &Message::MouseMoveAbs { norm_x: 0.25, norm_y: 0.75 }).unwrap();
        }
        let stamp = 100 + i as u64;
        write_message(&mut peer, &Message::KeepAlive { ts_ms: stamp }).unwrap();
        assert_eq!(read_message(&mut peer).unwrap(), Message::KeepAliveAck { ts_ms: stamp });
        wait(|| {
            let (x, y) = get_cursor_pos();
            pointer_hidden_for_test() == hidden && (hidden ||
                ((x - (bounds.x + bounds.width / 4)).abs() <= 1 &&
                 (y - (bounds.y + bounds.height * 3 / 4)).abs() <= 1))
        });
        assert!(started.elapsed() < Duration::from_millis(1000), "clipboard rendering froze input for {:?}", started.elapsed());
        if !hidden {
            let (x, y) = get_cursor_pos();
            assert!((x - (bounds.x + bounds.width / 4)).abs() <= 1);
            assert!((y - (bounds.y + bounds.height * 3 / 4)).abs() <= 1);
        }
    }
    eprintln!("Input and handoff stayed responsive during delayed rendering in {:?}", started.elapsed());
    let sent = next_clipboard(&mut peer);
    assert!(matches!(sent, Message::ClipboardBundle { .. }));
    wait(|| engine.snapshot().clipboard_syncs >= 1);
    unsafe { PostMessageW(hwnd as _, WM_CLOSE, 0, 0); }
    owner.join().unwrap();

    // A large atomic bundle arrives in fragments. Mouse/leave/enter frames pass
    // between them and the previous clipboard survives until the final fragment.
    let mut formats = fixture();
    formats.push(ClipboardFormat { name: "Biff8".into(), data: vec![0x42; 2*1024*1024] });
    let wire = deskflow_rs_protocol::codec::encode_message(&Message::ClipboardBundle { seq: 55, formats: formats.clone() }).unwrap();
    let count = engine.snapshot().clipboard_syncs;
    let parts = wire.chunks(deskflow_rs_protocol::codec::CLIPBOARD_FRAGMENT_BYTES);
    let total_parts = parts.len();
    for (i, part) in parts.enumerate() {
        write_message(&mut peer, &Message::ClipboardFragment { transfer_id: 55, total_size: wire.len() as u32,
            offset: (i*deskflow_rs_protocol::codec::CLIPBOARD_FRAGMENT_BYTES) as u32, data: part.to_vec() }).unwrap();
        if i % 32 == 0 && i+1 < total_parts {
            let start = Instant::now();
            write_message(&mut peer, &Message::ScreenLeave).unwrap();
            write_message(&mut peer, &Message::ScreenEnter { norm_x: 0.5, norm_y: 0.5, active_lang: 0 }).unwrap();
            write_message(&mut peer, &Message::MouseMoveAbs { norm_x: 0.25, norm_y: 0.75 }).unwrap();
            write_message(&mut peer, &Message::KeepAlive { ts_ms: 200+i as u64 }).unwrap();
            loop {
                match read_message(&mut peer).unwrap() {
                    Message::ClipboardFragmentAck { .. } => (),
                    msg => { assert_eq!(msg, Message::KeepAliveAck { ts_ms: 200+i as u64 }); break; }
                }
            }
            wait(|| !pointer_hidden_for_test());
            assert!(start.elapsed() < Duration::from_millis(500), "bulk clipboard delayed input");
            assert_eq!(engine.snapshot().clipboard_syncs, count, "partial copy reached Windows clipboard");
            assert!(!pointer_hidden_for_test());
        }
    }
    wait(|| engine.snapshot().clipboard_syncs > count && clipboard_is(&formats));
    engine.stop();

    // The same delayed read must not stall the server's hook routing either.
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    engine.start(AppConfig { role: AppRole::Server, screen_name: "CLIP-SERVER".into(),
        bind_addr: "127.0.0.1".into(), port, clipboard_sync: true, edge_deadzone_px: 4,
        layout: deskflow_rs_protocol::ScreenLayout::default_pair("CLIP-SERVER", "CLIP-CLIENT"),
        ..Default::default() });
    wait(|| engine.snapshot().run_state == RunState::Listening);
    let mut peer = TcpStream::connect(("127.0.0.1", port)).unwrap();
    prepare_handshake(&peer).unwrap();
    write_magic(&mut peer).unwrap();
    write_message(&mut peer, &Message::Hello { version: PROTOCOL_VERSION, clipboard_bundle: true,
        clipboard_chunks: true, name: "CLIP-CLIENT".into(), width: 1280, height: 720,
        installed_langs: vec![], active_lang: 0 }).unwrap();
    read_magic(&mut peer).unwrap();
    assert!(matches!(read_message(&mut peer).unwrap(), Message::HelloAck { accepted: true, .. }));
    assert!(matches!(read_message(&mut peer).unwrap(), Message::SetLanguageSyncMode { .. }));
    wait(|| engine.snapshot().peers.len() == 1);
    let (hwnd, owner) = delayed_owner::start();
    wait(|| delayed_owner::RENDERING.load(std::sync::atomic::Ordering::SeqCst));
    let motion = |dx| {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
        let input = INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT {
            dx, dy: 0, mouseData: 0, dwFlags: MOUSEEVENTF_MOVE, time: 0, dwExtraInfo: 0,
        } } };
        assert_eq!(unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) }, 1);
    };
    let next = |peer: &mut TcpStream| loop {
        match read_message(peer).unwrap() {
            Message::KeepAlive { ts_ms } => write_message(peer, &Message::KeepAliveAck { ts_ms }).unwrap(),
            Message::LanguageSync { .. } => (),
            msg => break msg,
        }
    };
    let edge = bounds.x + bounds.width - 1;
    let y = bounds.y + bounds.height / 3;
    let started = Instant::now();
    set_cursor_pos(edge - 3, y);
    motion(16);
    assert!(matches!(next(&mut peer), Message::ScreenEnter { .. }));
    wait(|| engine.snapshot().active_screen == "CLIP-CLIENT" && pointer_hidden_for_test());
    motion(8);
    assert!(matches!(next(&mut peer), Message::MouseMoveAbs { .. }));
    motion(-64);
    assert!(matches!(next(&mut peer), Message::MouseMoveAbs { norm_x: 0.0, .. }));
    assert_eq!(next(&mut peer), Message::ReleaseAllKeys);
    assert_eq!(next(&mut peer), Message::ScreenLeave);
    wait(|| engine.snapshot().active_screen == "CLIP-SERVER" && !pointer_hidden_for_test());
    assert!(started.elapsed() < Duration::from_millis(1000), "server clipboard rendering froze hook routing");
    eprintln!("Server routing stayed responsive during delayed rendering in {:?}", started.elapsed());
    assert!(matches!(next_clipboard(&mut peer), Message::ClipboardBundle { .. }));
    engine.stop();
    unsafe { PostMessageW(hwnd as _, WM_CLOSE, 0, 0); }
    owner.join().unwrap();
    set_cursor_pos(original.0, original.1);
}
