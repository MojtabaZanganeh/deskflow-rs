//! End-to-end client regression. A loopback server drives the normal engine,
//! TCP decoder, injector and passive hook on the isolated Windows runner.
use super::*;
use crate::win_input::{
    ensure_dpi_aware, get_cursor_pos, pointer_hidden_for_test, set_cursor_pos,
};
use crate::EngineHandle;
use std::io::ErrorKind;
use std::net::TcpListener;

const CLIENT: &str = "test-client";
const SERVER: &str = "test-server";

struct RestorePointer((i32, i32));

impl Drop for RestorePointer {
    fn drop(&mut self) {
        let (x, y) = self.0;
        set_cursor_pos(x, y);
    }
}

fn wait_for(engine: &EngineHandle, position: (i32, i32), hidden: bool, screen: &str) {
    let start = Instant::now();
    loop {
        let snapshot = engine.snapshot();
        let observed = (get_cursor_pos(), pointer_hidden_for_test(), snapshot.active_screen.as_str());
        if observed == (position, hidden, screen) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "expected {position:?}, hidden={hidden}, screen={screen}, got {observed:?}, {snapshot:?}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

// The client processes pings on its engine thread in wire order. The ACK
// confirms the preceding commands have been handled, even when ignored.
fn checkpoint(server: &mut TcpStream, ts_ms: u64) {
    write_message(server, &Message::KeepAlive { ts_ms }).unwrap();
    assert_eq!(read_message(server).unwrap(), Message::KeepAliveAck { ts_ms });
}

#[test]
#[ignore = "moves the pointer on an isolated Windows desktop"]
fn windows_client_handoff_and_disconnect() {
    assert_eq!(std::env::var("RUNNER_ENVIRONMENT").as_deref(), Ok("github-hosted"));
    ensure_dpi_aware();
    let _restore = RestorePointer(get_cursor_pos());
    let b = virtual_screen_bounds();
    let start = (b.x + b.width / 3, b.y + b.height / 3);
    set_cursor_pos(start.0, start.1);
    // A hosted desktop may start with no visible pointer. Language-only
    // traffic must preserve its initial state until the first real entry.
    let initial_hidden = pointer_hidden_for_test();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mode = LanguageSyncMode::ServerToClient;
    let mut engine = EngineHandle::new();
    engine.start(AppConfig {
        role: AppRole::Client,
        screen_name: CLIENT.into(),
        server_addr: "127.0.0.1".into(),
        port: listener.local_addr().unwrap().port(),
        auto_reconnect: false,
        clipboard_sync: false,
        language_sync_mode: mode,
        fallback_hotkey_pulse: false,
        ..AppConfig::default()
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut server = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(err) if err.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(err) => panic!("accept failed: {err}, {:?}", engine.snapshot()),
        }
    };
    prepare_handshake(&server).unwrap();
    read_magic(&mut server).unwrap();
    let Message::Hello { name, width, height, active_lang, .. } = read_message(&mut server).unwrap()
    else { panic!("missing client handshake") };
    assert_eq!(name, CLIENT);
    assert_eq!((width, height), (b.width, b.height));
    let lang_id = if active_lang == 0 { 0x0409 } else { active_lang };
    write_magic(&mut server).unwrap();
    write_message(&mut server, &Message::HelloAck {
        accepted: true, clipboard_bundle: true, clipboard_chunks: false,
        language_only: true,
        server_name: SERVER.into(),
        width,
        height,
        installed_langs: vec![lang_id],
        active_lang: 0,
        reason: String::new(),
    }).unwrap();

    let enter = |norm_x, norm_y| Message::ScreenEnter { norm_x, norm_y, active_lang: 0 };
    let move_to = |norm_x, norm_y| Message::MouseMoveAbs { norm_x, norm_y };
    let sharing = |enabled: bool| Message::SetLanguageSyncMode { mode, language_only: !enabled };
    let stray = move_to(0.5, 0.5);
    write_message(&mut server, &enter(0.0, 0.0)).unwrap();
    write_message(&mut server, &stray).unwrap();
    write_message(&mut server, &Message::LanguageSync {
        lang_id, hkl: 0, seq: 1, source: SERVER.into(),
    }).unwrap();
    checkpoint(&mut server, 1);
    wait_for(&engine, start, initial_hidden, SERVER);
    assert_eq!(engine.snapshot().peers[0].active_lang, lang_id);
    write_message(&mut server, &sharing(true)).unwrap();
    write_message(&mut server, &stray).unwrap();
    checkpoint(&mut server, 2);
    wait_for(&engine, start, initial_hidden, SERVER);

    let center = |p: i32, size: i32| (p as f32 + 0.5) / size as f32;
    let y = b.height / 4;
    let entry = enter(0.0, center(y, b.height));
    write_message(&mut server, &entry).unwrap();
    wait_for(&engine, (b.x, b.y + y), false, CLIENT);
    write_message(&mut server, &sharing(false)).unwrap();
    write_message(&mut server, &stray).unwrap();
    checkpoint(&mut server, 3);
    wait_for(&engine, (b.x, b.y + y), false, SERVER);
    write_message(&mut server, &sharing(true)).unwrap();

    let mut exit = start;
    for i in 0..8 {
        let right = i % 2 == 1;
        let x = if right { b.x + b.width - 1 } else { b.x };
        let u = if right { 1.0 } else { 0.0 };
        let v = center(y + i, b.height);
        write_message(&mut server, &enter(u, v)).unwrap();
        wait_for(&engine, (x, b.y + y + i), false, CLIENT);
        write_message(&mut server, &stray).unwrap();
        exit = (x, b.y + y + i + 9);
        write_message(&mut server, &move_to(u, center(y + i + 9, b.height))).unwrap();
        if right {
            // The exit frame can arrive in a separate turn of the client loop.
            wait_for(&engine, exit, false, CLIENT);
        }
        write_message(&mut server, &Message::ReleaseAllKeys).unwrap();
        write_message(&mut server, &Message::ScreenLeave).unwrap();
        write_message(&mut server, &stray).unwrap();
        checkpoint(&mut server, 4 + i as u64);
        wait_for(&engine, exit, true, SERVER);
        thread::sleep(Duration::from_millis(55));
        assert_eq!(get_cursor_pos(), exit);
        assert!(pointer_hidden_for_test());
    }
    drop(server);
    wait_for(&engine, exit, false, CLIENT);
    engine.stop();
    assert!(engine.snapshot().peers.is_empty());
}
