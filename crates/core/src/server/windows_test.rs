//! Exercise the installed Windows hook and production TCP server together.
use super::*;
use crate::win_input::{ensure_dpi_aware, get_cursor_pos, pointer_hidden_for_test, set_cursor_pos};
use crate::EngineHandle;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT,
};

const SERVER: &str = "SERVER";
const CLIENT: &str = "CLIENT";

struct RestorePointer((i32, i32));
impl Drop for RestorePointer {
    fn drop(&mut self) {
        set_cursor_pos(self.0.0, self.0.1);
    }
}

fn wait_for(engine: &EngineHandle, check: impl Fn(&EngineSnapshot) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(4);
    while !check(&engine.snapshot()) {
        assert!(Instant::now() < deadline, "cursor {:?}, hidden={}, state {:?}",
            get_cursor_pos(), pointer_hidden_for_test(), engine.snapshot());
        thread::sleep(Duration::from_millis(8));
    }
}

fn motion(dx: i32, dy: i32) {
    // An external source, e.g. Windows touchpad software. Only RS's own
    // SendInput events should be excluded by the server hook.
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT {
            dx, dy, mouseData: 0, dwFlags: MOUSEEVENTF_MOVE, time: 0, dwExtraInfo: 0,
        }},
    };
    assert_eq!(unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) }, 1);
}

fn next(stream: &mut TcpStream, engine: &EngineHandle) -> Message {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        assert!(Instant::now() < deadline, "no input frame, {:?}", engine.snapshot());
        match read_message(stream).unwrap_or_else(|e| panic!("{e:?}, cursor {:?}, {:?}",
            get_cursor_pos(), engine.snapshot())) {
            Message::KeepAlive { ts_ms } => write_message(stream, &Message::KeepAliveAck { ts_ms }).unwrap(),
            Message::LanguageSync { .. } => (),
            msg => return msg,
        }
    }
}

fn peer(engine: &EngineHandle, port: u16) -> TcpStream {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    prepare_handshake(&stream).unwrap();
    write_magic(&mut stream).unwrap();
    write_message(&mut stream, &Message::Hello {
        version: PROTOCOL_VERSION, clipboard_bundle: true, clipboard_chunks: false, name: CLIENT.into(), width: 1440, height: 900,
        installed_langs: vec![], active_lang: 0,
    }).unwrap();
    read_magic(&mut stream).unwrap();
    assert!(matches!(next(&mut stream, engine), Message::HelloAck { accepted: true, .. }));
    assert!(matches!(next(&mut stream, engine), Message::SetLanguageSyncMode { language_only: false, .. }));
    wait_for(engine, |s| s.peers.len() == 1 && s.active_screen == SERVER);
    stream
}

#[test]
#[ignore = "moves the pointer on an isolated Windows desktop"]
fn windows_server_handoff_and_reconnect() {
    assert_eq!(std::env::var("RUNNER_ENVIRONMENT").as_deref(), Ok("github-hosted"));
    ensure_dpi_aware();
    let _restore = RestorePointer(get_cursor_pos());
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let b = virtual_screen_bounds();
    let y = b.y + b.height / 3;
    let edge = b.x + b.width - 1;
    let mut engine = EngineHandle::new();
    engine.start(AppConfig {
        role: AppRole::Server, bind_addr: "127.0.0.1".into(), port,
        screen_name: SERVER.into(), layout: ScreenLayout::default_pair(SERVER, "client"),
        clipboard_sync: false, language_only: false, client_mouse_speed: 1.0,
        edge_deadzone_px: 4, ..AppConfig::default()
    });
    wait_for(&engine, |s| s.run_state == RunState::Listening);
    let mut stream = peer(&engine, port);
    for cycle in 0..10 {
        eprintln!("Testing server round trip {cycle}");
        set_cursor_pos(edge - 3, y);
        motion(16, 0);
        let enter = next(&mut stream, &engine);
        let Message::ScreenEnter { norm_x, norm_y, .. } = enter else { panic!("unexpected {enter:?}") };
        assert_eq!(norm_x, 0.0);
        assert!((norm_y - 1.0 / 3.0).abs() < 0.01);
        wait_for(&engine, |s| s.active_screen == CLIENT && pointer_hidden_for_test());
        let anchor = get_cursor_pos();
        assert_eq!(anchor, (edge, y));
        motion(8, 0);
        let moved = next(&mut stream, &engine);
        assert!(matches!(moved, Message::MouseMoveAbs { norm_x, .. } if norm_x > 0.0), "{moved:?}");
        assert_eq!(get_cursor_pos(), anchor);
        match cycle {
            2 => engine.send_command(EngineCommand::SetLanguageOnly(true)),
            3 => engine.send_command(EngineCommand::TogglePause),
            4 => engine.send_command(EngineCommand::ReturnToServer),
            5 => {
                drop(stream);
                wait_for(&engine, |s| {
                    s.peers.is_empty() && s.active_screen == SERVER
                        && !pointer_hidden_for_test() && get_cursor_pos().0 == edge - 4
                });
                stream = peer(&engine, port);
                continue;
            }
            6 => {
                stream = peer(&engine, port);
                wait_for(&engine, |s| {
                    s.active_screen == SERVER && !pointer_hidden_for_test() && get_cursor_pos().0 == edge - 4
                });
                continue;
            }
            _ => {
                motion(-64, 0);
                assert!(matches!(next(&mut stream, &engine), Message::MouseMoveAbs { norm_x: 0.0, .. }));
            }
        }
        assert_eq!(next(&mut stream, &engine), Message::ReleaseAllKeys);
        assert_eq!(next(&mut stream, &engine), Message::ScreenLeave);
        wait_for(&engine, |s| {
            let x = get_cursor_pos().0;
            let returned = if (2..=4).contains(&cycle) { x == edge - 4 } else { x <= edge - 4 };
            s.active_screen == SERVER && !pointer_hidden_for_test() && returned
        });
        if cycle == 2 {
            assert!(matches!(next(&mut stream, &engine), Message::SetLanguageSyncMode { language_only: true, .. }));
            set_cursor_pos(edge - 3, y);
            motion(16, 0);
            wait_for(&engine, |_| get_cursor_pos().0 == edge);
            thread::sleep(Duration::from_millis(60));
            assert_eq!(engine.snapshot().active_screen, SERVER);
            let mut layout = ScreenLayout::default_pair(SERVER, CLIENT);
            layout.nodes.truncate(1);
            engine.send_command(EngineCommand::UpdateLayout(layout));
            engine.send_command(EngineCommand::SetLanguageOnly(false));
            assert!(matches!(next(&mut stream, &engine), Message::SetLanguageSyncMode { language_only: false, .. }));
        } else if cycle == 3 {
            engine.send_command(EngineCommand::TogglePause);
            wait_for(&engine, |s| !s.is_paused);
        }
    }
    engine.stop();
}
