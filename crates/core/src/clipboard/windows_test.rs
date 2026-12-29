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
            write_message(&mut peer,&Message::Hello{version:PROTOCOL_VERSION,clipboard_bundle:true,name:"PEER".into(),
                width:1280,height:720,installed_langs:vec![],active_lang:0}).unwrap();
            read_magic(&mut peer).unwrap();
            assert!(matches!(read_message(&mut peer).unwrap(),Message::HelloAck{clipboard_bundle:true,..}));
            peer
        } else {
            engine.start(config);
            let (mut peer,_)=listener.accept().unwrap();
            prepare_handshake(&peer).unwrap();
            read_magic(&mut peer).unwrap();
            assert!(matches!(read_message(&mut peer).unwrap(),Message::Hello{clipboard_bundle:true,..}));
            write_magic(&mut peer).unwrap();
            write_message(&mut peer,&Message::HelloAck{accepted:true,clipboard_bundle:true,language_only:false,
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
