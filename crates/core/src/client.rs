use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use deskflow_rs_protocol::codec::{read_magic, write_magic};
use deskflow_rs_protocol::{
    read_message, write_message, AppConfig, AppRole, LanguageSyncMode, Message, PROTOCOL_VERSION,
};

use crate::clipboard;
use crate::transport::{connect, prepare_handshake, PeerWriter, PEER_TIMEOUT};
use crate::events::{EngineCommand, EngineSnapshot, LogLevel, PeerInfo, RunState};
use crate::language::{
    accept_sequence, get_active_hkl, get_active_lang_id, get_installed_languages,
    layout_short_code, sends, AltShiftTracker, LanguageGuard,
};
use crate::win_input::{
    input_desktop_name, start_hooks,
    virtual_screen_bounds, HookHandle, HookMode, InjectAction, InputInjector, RawInputEvent,
};

#[cfg(all(windows, test))]
mod windows_test;

pub fn run_client(
    mut config: AppConfig,
    state: Arc<Mutex<EngineSnapshot>>,
    stop_flag: Arc<AtomicBool>,
    cmd_rx: Receiver<EngineCommand>,
) {
    let mut attempt = 0u32;

    while !stop_flag.load(Ordering::SeqCst) {
        let target = format!("{}:{}", config.server_addr.trim(), config.port);
        {
            let mut s = state.lock().unwrap();
            s.run_state = if attempt == 0 {
                RunState::Connecting
            } else {
                RunState::Reconnecting
            };
            s.push_log(LogLevel::Info, format!("Connecting to server {}...", target));
        }

        let stream = match connect(&target, stop_flag.as_ref()) {
            Ok(st) => st,
            Err(err) => {
                attempt += 1;
                if let Ok(mut s) = state.lock() {
                    s.push_log(
                        LogLevel::Warn,
                        format!("Connection to {} failed: {}", target, err),
                    );
                }
                if !config.auto_reconnect {
                    if let Ok(mut s) = state.lock() {
                        s.run_state = RunState::Error;
                        s.error_message = Some(format!("Failed to connect to {}: {}", target, err));
                    }
                    break;
                }
                sleep_interruptible(config.reconnect_interval_ms, &stop_flag);
                continue;
            }
        };

        attempt = 0;
        // Each new connection starts on the current desktop with a fresh
        // event queue. Chords from a disconnected session cannot replay.
        let (raw_tx, raw_rx) = mpsc::channel::<RawInputEvent>();
        let mut hooks = start_hooks(HookMode::ClientPassive, raw_tx.clone());
        let _ = run_client_session(
            stream,
            &target,
            &mut config,
            &state,
            &stop_flag,
            &cmd_rx,
            &raw_rx,
            &raw_tx,
            &mut hooks,
        );

        hooks.stop();
        if let Ok(mut s) = state.lock() {
            s.peers.clear();
            s.active_screen = config.screen_name.clone();
            if !stop_flag.load(Ordering::SeqCst) && config.auto_reconnect {
                s.run_state = RunState::Reconnecting;
                s.push_log(
                    LogLevel::Warn,
                    "Connection to server lost — reconnecting...",
                );
            }
        }

        if stop_flag.load(Ordering::SeqCst) || !config.auto_reconnect {
            break;
        }
        attempt = 1;
        // Fast first reconnect so Client pops right back online after a Server Restart
        sleep_interruptible(config.reconnect_interval_ms.min(500), &stop_flag);
    }
    if let Ok(mut s) = state.lock() {
        s.run_state = RunState::Stopped;
        s.push_log(LogLevel::Info, "Client stopped.");
    }
}

fn run_client_session(
    mut stream: TcpStream,
    addr: &str,
    config: &mut AppConfig,
    state: &Arc<Mutex<EngineSnapshot>>,
    stop_flag: &Arc<AtomicBool>,
    cmd_rx: &Receiver<EngineCommand>,
    raw_rx: &Receiver<RawInputEvent>,
    raw_tx: &mpsc::Sender<RawInputEvent>,
    hooks: &mut HookHandle,
) -> bool {
    let bounds = {
        crate::win_input::ensure_dpi_aware();
        virtual_screen_bounds()
    };
    let local_langs: Vec<u16> = get_installed_languages()
        .into_iter()
        .map(|l| l.lang_id)
        .collect();
    let local_active = get_active_lang_id();

    if prepare_handshake(&stream).is_err() || write_magic(&mut stream).is_err() {
        return false;
    }
    if write_message(
        &mut stream,
        &Message::Hello {
            version: PROTOCOL_VERSION,
            name: config.screen_name.clone(),
            width: bounds.width,
            height: bounds.height,
            installed_langs: local_langs,
            active_lang: local_active,
        },
    )
    .is_err()
    {
        return false;
    }

    if read_magic(&mut stream).is_err() {
        return false;
    }

    let ack = match read_message(&mut stream) {
        Ok(m) => m,
        Err(_) => return false,
    };

    let (server_name, srv_w, srv_h, srv_langs, srv_active, language_only) = match ack {
        Message::HelloAck {
            accepted: true,
            language_only,
            server_name,
            width,
            height,
            installed_langs,
            active_lang,
            ..
        } => (server_name, width, height, installed_langs, active_lang, language_only),
        Message::HelloAck { reason, .. } => {
            if let Ok(mut s) = state.lock() {
                s.run_state = RunState::Error;
                s.error_message = Some(format!("Server rejected connection: {}", reason));
                s.push_log(LogLevel::Error, format!("Rejected by server: {}", reason));
            }
            return false;
        }
        _ => return false,
    };

    config.language_only = language_only;
    let writer = match PeerWriter::start(&stream) {
        Ok(w) => w,
        Err(_) => return false,
    };

    let send_msg = |msg: &Message| -> bool {
        let ok = writer.send(msg);
        if ok {
            if let Ok(mut s) = state.lock() {
                s.packets_sent += 1;
            }
        }
        ok
    };

    {
        let mut s = state.lock().unwrap();
        s.run_state = RunState::Connected;
        s.active_screen = server_name.clone();
        s.error_message = None;
        s.peers = vec![PeerInfo {
            name: server_name.clone(),
            addr: addr.to_string(),
            width: srv_w,
            height: srv_h,
            active_lang: srv_active,
            installed_langs: srv_langs,
            rtt_ms: None,
            is_focused: true,
        }];
        s.push_log(
            LogLevel::Success,
            format!(
                "Connected to server '{}' ({}x{}, server lang={})",
                server_name,
                srv_w,
                srv_h,
                layout_short_code(srv_active)
            ),
        );
    }

    let (net_tx, net_rx) = mpsc::sync_channel::<Message>(128);
    let net_alive = Arc::new(AtomicBool::new(true));
    let net_alive_c = Arc::clone(&net_alive);
    let stop_c = Arc::clone(stop_flag);
    let reader_handle = match thread::Builder::new()
        .name("deskflow-rs-client-rx".to_string())
        .spawn(move || {
            while !stop_c.load(Ordering::SeqCst) && net_alive_c.load(Ordering::SeqCst) {
                match read_message(&mut stream) {
                    Ok(msg) => {
                        if net_tx.send(msg).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            net_alive_c.store(false, Ordering::SeqCst);
        }) {
        Ok(handle) => handle,
        Err(_) => return false,
    };

    let mut lang_guard = LanguageGuard::new_with_hkl(get_active_hkl());
    let mut last_language_seq = 0;
    let mut forwarded_chord = AltShiftTracker::default();
    let mut last_clip_poll = Instant::now();
    let mut last_clip_seq = clipboard::sequence_number();
    let mut last_clip_hash: u64 = 0;
    let mut clip_msg_seq: u64 = 1;
    let mut clip_session = Arc::new(());
    let mut clip_file_rx = clipboard::FileReceiver::new();
    let (mut injector, initial_attach) = InputInjector::new();
    // Only record current_desktop if attach truly succeeded; otherwise keep empty so we retry at boot!
    let mut current_desktop = if initial_attach.attached {
        initial_attach.desktop_name.clone()
    } else {
        String::new()
    };
    let mut last_attach_warn_desk = String::new();
    if initial_attach.attached && !config.language_only {
        // Prepare a mouse-less client without moving its local pointer.
        injector.send(InjectAction::EnsureClientCursor);
    }
    if let Ok(mut s) = state.lock() {
        if initial_attach.attached && !initial_attach.desktop_name.is_empty() {
            s.push_log(
                LogLevel::Info,
                format!("Input injector attached to desktop '{}'", initial_attach.desktop_name),
            );
        } else if !initial_attach.attached {
            s.push_log(
                LogLevel::Warn,
                format!(
                    "Input injector could not attach to desktop '{}' (error {}) - will retry",
                    initial_attach.desktop_name, initial_attach.win32_error
                ),
            );
        }
    }
    let mut last_desktop_poll = Instant::now();
    let mut hook_retry = Instant::now();
    let mut is_entered = false;
    // The server may send the final move, release and leave in separate reads.
    let mut last_abs = None;
    let mut pending_recv_count: u64 = 0;
    let mut last_stats_flush = Instant::now();
    let mut first_net_msg: Option<Message> = None;
    let mut last_ping = Instant::now();

    while !stop_flag.load(Ordering::SeqCst) && net_alive.load(Ordering::SeqCst) {
        // 1. Handle GUI commands
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                EngineCommand::Stop => {
                    stop_flag.store(true, Ordering::SeqCst);
                }
                EngineCommand::SetLanguage(lang_id) => {
                    lang_guard.request(lang_id, 0, config.screen_name.clone(), true);
                }
                EngineCommand::CycleLanguage => {
                    lang_guard.cycle(state, config.screen_name.clone(), true);
                }
                EngineCommand::UpdateLanguageConfig {
                    mode,
                    detect_alt_shift_chord,
                    sync_os_layout_changes,
                    sync_server_when_on_client,
                    fallback_hotkey_pulse,
                } => {
                    config.language_sync_mode = mode;
                    config.detect_alt_shift_chord = detect_alt_shift_chord;
                    config.sync_os_layout_changes = sync_os_layout_changes;
                    config.sync_server_when_on_client = sync_server_when_on_client;
                    config.fallback_hotkey_pulse = fallback_hotkey_pulse;
                    lang_guard.reconfigure(mode == LanguageSyncMode::ClientToServer);
                    if let Ok(mut s) = state.lock() {
                        s.push_log(
                            LogLevel::Info,
                            format!("Language sync mode updated -> {}", mode.label()),
                        );
                    }
                }
                _ => {}
            }
        }

        // 2. Handle incoming messages from server (coalesce MouseMoveAbs for silky-smooth cursor)
        let mut pending_abs: Option<(f32, f32)> = None;
        let flush_abs = |pending_abs: &mut Option<(f32, f32)>,
                         injector: &mut InputInjector,
                         hooks: &mut HookHandle,
                         current_desktop: &mut String| {
            if let Some((norm_x, norm_y)) = pending_abs.take() {
                if let Some(res) = injector.send(InjectAction::MouseAbs { norm_x, norm_y }) {
                    if res.attached
                        && !res.desktop_name.is_empty()
                        && res.desktop_name != *current_desktop
                    {
                        *current_desktop = res.desktop_name.clone();
                        hooks.stop();
                        *hooks = start_hooks(HookMode::ClientPassive, raw_tx.clone());

                        if let Ok(mut s) = state.lock() {
                            s.push_log(
                                LogLevel::Info,
                                format!("Switched input desktop -> '{}'", res.desktop_name),
                            );
                        }
                    }
                }
            }
        };

        // Keep the local hotkey and watchdog responsive under continuous network input.
        for msg in first_net_msg.take().into_iter().chain(net_rx.try_iter()).take(64) {
            pending_recv_count += 1;
            match msg {
                Message::KeepAlive { ts_ms } => {
                    last_ping = Instant::now();
                    send_msg(&Message::KeepAliveAck { ts_ms });
                }
                Message::ScreenEnter { .. } if config.language_only => continue,
                Message::MouseMoveAbs { .. } | Message::MouseMoveRel { .. }
                | Message::MouseButton { .. } | Message::MouseWheel { .. }
                | Message::KeyEvent { .. } | Message::ScreenLeave | Message::ReleaseAllKeys
                    if !is_entered || config.language_only => continue,
                Message::ScreenEnter {
                    norm_x,
                    norm_y,
                    active_lang,
                } => {
                    is_entered = true;
                    injector.send(InjectAction::EnsureClientCursor);
                    // Move to the new entry pixel before uncovering the previous exit.
                    last_abs = Some((norm_x, norm_y));
                    pending_abs = last_abs;
                    flush_abs(&mut pending_abs, &mut injector, hooks, &mut current_desktop);
                    injector.flush();
                    hooks.set_cursor_hidden(false);
                    if let Ok(mut s) = state.lock() {
                        s.active_screen = config.screen_name.clone();
                        if let Some(p) = s.peers.first_mut() {
                            p.is_focused = false;
                        }
                    }
                    if sends(config.language_sync_mode, AppRole::Server) {
                        lang_guard.enter(active_lang, &server_name);
                    }
                }
                Message::ScreenLeave => {
                    forwarded_chord.reset();
                    flush_abs(&mut pending_abs, &mut injector, hooks, &mut current_desktop);
                    injector.send(InjectAction::ReleaseAllKeys);
                    is_entered = false;
                    injector.flush();
                    if !hooks.hide_client_cursor(last_abs.take()) {
                        if let Ok(mut s) = state.lock() {
                            s.push_log(LogLevel::Warn, "Could not hide the client cursor at the exit pixel.");
                        }
                    }
                    if let Ok(mut s) = state.lock() {
                        s.active_screen = server_name.clone();
                        if let Some(p) = s.peers.first_mut() {
                            p.is_focused = true;
                        }
                    }
                }
                Message::MouseMoveAbs { norm_x, norm_y } => {
                    last_abs = Some((norm_x, norm_y));
                    pending_abs = last_abs;
                }
                Message::MouseMoveRel { dx, dy } => {
                    last_abs = None;
                    flush_abs(&mut pending_abs, &mut injector, hooks, &mut current_desktop);
                    if let Some(res) = injector.send(InjectAction::MouseRel { dx, dy }) {
                        if res.attached && !res.desktop_name.is_empty() && res.desktop_name != current_desktop {
                            current_desktop = res.desktop_name.clone();
                            hooks.stop();
                            *hooks = start_hooks(HookMode::ClientPassive, raw_tx.clone());
                            if let Ok(mut s) = state.lock() {
                                s.push_log(
                                    LogLevel::Info,
                                    format!("Switched input desktop -> '{}'", res.desktop_name),
                                );
                            }
                        }
                    }
                }
                Message::MouseButton { button, pressed } => {
                    flush_abs(&mut pending_abs, &mut injector, hooks, &mut current_desktop);
                    injector.send(InjectAction::MouseButton { button, pressed });
                }
                Message::MouseWheel { dx, dy } => {
                    flush_abs(&mut pending_abs, &mut injector, hooks, &mut current_desktop);
                    injector.send(InjectAction::MouseWheel { dx, dy });
                }
                Message::KeyEvent {
                    vk,
                    scan,
                    extended,
                    pressed,
                } => {
                    flush_abs(&mut pending_abs, &mut injector, hooks, &mut current_desktop);
                    if forwarded_chord.on_key(vk, pressed) && config.detect_alt_shift_chord
                        && sends(config.language_sync_mode, AppRole::Client)
                    {
                        lang_guard.chord();
                    }
                    if let Some(res) = injector.send(InjectAction::Key {
                        vk,
                        scan,
                        extended,
                        pressed,
                    }) {
                        if res.attached && !res.desktop_name.is_empty() && res.desktop_name != current_desktop {
                            current_desktop = res.desktop_name.clone();
                            hooks.stop();
                            *hooks = start_hooks(HookMode::ClientPassive, raw_tx.clone());
                            if let Ok(mut s) = state.lock() {
                                s.push_log(
                                    LogLevel::Info,
                                    format!("Switched input desktop -> '{}'", res.desktop_name),
                                );
                            }
                        }
                    }
                }
                Message::ReleaseAllKeys => {
                    forwarded_chord.reset();
                    flush_abs(&mut pending_abs, &mut injector, hooks, &mut current_desktop);
                    injector.send(InjectAction::ReleaseAllKeys);
                }
                Message::LanguageSync { lang_id, hkl, seq, source } => {
                    if sends(config.language_sync_mode, AppRole::Server)
                        && lang_id != 0 && accept_sequence(&mut last_language_seq, seq)
                    {
                        if let Ok(mut s) = state.lock() {
                            if let Some(peer) = s.peers.first_mut() {
                                peer.active_lang = lang_id;
                            }
                        }
                        lang_guard.from_server(lang_id, hkl, source, &config.screen_name);
                    }
                }
                Message::ForceCycleLanguage { seq, source } => {
                    if sends(config.language_sync_mode, AppRole::Server)
                        && accept_sequence(&mut last_language_seq, seq)
                    {
                        lang_guard.cycle(state, source, false);
                    }
                }
                Message::SetLanguageSyncMode { mode, language_only } => {
                    if config.language_only != language_only {
                        config.language_only = language_only;
                        clip_session = Arc::new(());
                        clip_file_rx = clipboard::FileReceiver::new();
                        last_clip_seq = clipboard::sequence_number();
                        last_clip_hash = 0;
                        if language_only {
                            forwarded_chord.reset();
                            pending_abs = None;
                            last_abs = None;
                            if is_entered {
                                is_entered = false;
                                injector.send(InjectAction::ReleaseAllKeys);
                                injector.flush();
                            }
                            hooks.set_cursor_hidden(false);
                        }
                        if let Ok(mut s) = state.lock() {
                            if language_only {
                                s.active_screen = server_name.clone();
                                if let Some(peer) = s.peers.first_mut() {
                                    peer.is_focused = true;
                                }
                            }
                            s.push_log(LogLevel::Info, if language_only {
                                "Server enabled language sync only."
                            } else {
                                "Server resumed input sharing."
                            });
                        }
                    }
                    if config.language_sync_mode != mode {
                        config.language_sync_mode = mode;
                        lang_guard.reconfigure(false);
                        if let Ok(mut s) = state.lock() {
                            s.push_log(
                                LogLevel::Info,
                                format!("Sync direction mode set by server -> {}", mode.label()),
                            );
                        }
                    }
                    // A reconnect also sends this frame when the mode has not changed.
                    if mode == LanguageSyncMode::ClientToServer {
                        lang_guard.announce();
                    }
                }
                Message::ClipboardText { text, .. } if config.share_clipboard() => {
                    let h = clipboard::content_hash(text.as_bytes());
                    if h != last_clip_hash && clipboard::write_text(&text) {
                        last_clip_hash = h;
                        last_clip_seq = clipboard::sequence_number();
                        if let Ok(mut s) = state.lock() {
                            s.clipboard_syncs += 1;
                        }
                    }
                }
                Message::ClipboardImage { dib, .. } if config.share_clipboard() => {
                    let h = clipboard::content_hash(&dib);
                    if h != last_clip_hash && clipboard::write_image_dib(&dib) {
                        last_clip_hash = h;
                        last_clip_seq = clipboard::sequence_number();
                        let kb = dib.len() / 1024;
                        if let Ok(mut s) = state.lock() {
                            s.clipboard_syncs += 1;
                            s.push_log(
                                LogLevel::Info,
                                format!("Clipboard image synced from server ({} KB)", kb),
                            );
                        }
                    }
                }
                Message::ClipboardFileBegin {
                    transfer_id,
                    file_index,
                    name,
                    ..
                } if config.share_clipboard() => {
                    clip_file_rx.on_begin(transfer_id, file_index, &name);
                }
                Message::ClipboardFileChunk {
                    transfer_id,
                    file_index,
                    data,
                } if config.share_clipboard() => {
                    clip_file_rx.on_chunk(transfer_id, file_index, &data);
                }
                Message::ClipboardFileEnd { transfer_id, .. } if config.share_clipboard() => {
                    if let Some(paths) = clip_file_rx.on_end(transfer_id) {
                        last_clip_hash = clipboard::files_hash(&paths);
                        last_clip_seq = clipboard::sequence_number();
                        if let Ok(mut s) = state.lock() {
                            s.clipboard_syncs += 1;
                            s.push_log(
                                LogLevel::Info,
                                format!(
                                    "Clipboard files synced from server ({} file(s))",
                                    paths.len()
                                ),
                            );
                        }
                    }
                }
                _ => {}
            }
        }

        // Flush latest coalesced mouse position immediately before any polling work
        flush_abs(&mut pending_abs, &mut injector, hooks, &mut current_desktop);

        if pending_recv_count > 0 && last_stats_flush.elapsed() >= Duration::from_millis(50) {
            if let Ok(mut s) = state.lock() {
                s.packets_recv += pending_recv_count;
            }
            pending_recv_count = 0;
            last_stats_flush = Instant::now();
        }

        // Chords accelerate observation. Only a real Windows layout change is sent.
        while let Ok(ev) = raw_rx.try_recv() {
            if config.detect_alt_shift_chord && sends(config.language_sync_mode, AppRole::Client) && matches!(
                ev, RawInputEvent::AltShiftTriggered | RawInputEvent::CtrlShiftTriggered
            ) {
                lang_guard.chord();
            }
        }
        if let Some(msg) = lang_guard.tick(config, state, true) {
            send_msg(&msg);
        }

        // 5. Poll client clipboard changes (text, screenshots/images CF_DIB, and video/files CF_HDROP)
        if config.share_clipboard() && last_clip_poll.elapsed() >= Duration::from_millis(300) {
            last_clip_poll = Instant::now();
            let seq = clipboard::sequence_number();
            if seq != last_clip_seq {
                last_clip_seq = seq;
                if let Some(content) = clipboard::read_content() {
                    match content {
                        clipboard::ClipboardContent::Text(text) => {
                            let h = clipboard::content_hash(text.as_bytes());
                            if !text.is_empty() && h != last_clip_hash {
                                last_clip_hash = h;
                                send_msg(&Message::ClipboardText {
                                    text,
                                    seq: clip_msg_seq,
                                });
                                clip_msg_seq += 1;
                                if let Ok(mut s) = state.lock() {
                                    s.clipboard_syncs += 1;
                                }
                            }
                        }
                        clipboard::ClipboardContent::ImageDib(dib) => {
                            let h = clipboard::content_hash(&dib);
                            if h != last_clip_hash {
                                last_clip_hash = h;
                                let kb = dib.len() / 1024;
                                let msg = Message::ClipboardImage {
                                    dib,
                                    seq: clip_msg_seq,
                                };
                                clip_msg_seq += 1;
                                let w = Arc::clone(&writer);
                                let session = Arc::downgrade(&clip_session);
                                thread::spawn(move || {
                                    w.send_clipboard(&msg, &session);
                                });
                                if let Ok(mut s) = state.lock() {
                                    s.clipboard_syncs += 1;
                                    s.push_log(
                                        LogLevel::Info,
                                        format!("Sent clipboard image ({} KB) to server", kb),
                                    );
                                }
                            }
                        }
                        clipboard::ClipboardContent::Files(paths) => {
                            let h = clipboard::files_hash(&paths);
                            if h != last_clip_hash {
                                last_clip_hash = h;
                                let count = paths.len();
                                let now_ms = std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .map(|d| d.as_millis() as u64)
                                    .unwrap_or(0);
                                let transfer_id = now_ms.wrapping_shl(16) ^ clip_msg_seq;
                                clip_msg_seq += 1;
                                let w = Arc::clone(&writer);
                                let session = Arc::downgrade(&clip_session);
                                clipboard::stream_files_async(paths, transfer_id, move |msg| {
                                    w.send_clipboard(msg, &session)
                                });
                                if let Ok(mut s) = state.lock() {
                                    s.clipboard_syncs += 1;
                                    s.push_log(
                                        LogLevel::Info,
                                        format!(
                                            "Streaming {} clipboard file(s) to server...",
                                            count
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }

        // 6. Seamlessly follow Windows desktop switches (Winlogon pre-login / Lock Screen / UAC <-> Default)
        // Also retry automatically if initial attach at boot failed before Windows finished initializing!
        if last_desktop_poll.elapsed() >= Duration::from_millis(100) {
            last_desktop_poll = Instant::now();
            let active_desk = input_desktop_name();
            let retry_hooks = hooks.needs_restart(&active_desk)
                && hook_retry.elapsed() >= Duration::from_secs(1);
            if !active_desk.is_empty()
                && (active_desk != current_desktop || !injector.last_attach_ok || retry_hooks)
            {
                let res = injector.reattach();
                if res.attached {
                    current_desktop = if res.desktop_name.is_empty() {
                        active_desk.clone()
                    } else {
                        res.desktop_name.clone()
                    };
                    last_attach_warn_desk.clear();
                    hook_retry = Instant::now();
                    hooks.stop();
                    *hooks = start_hooks(HookMode::ClientPassive, raw_tx.clone());
                    // Never reposition the local cursor on login or a desktop switch.
                    if !config.language_only {
                        injector.send(InjectAction::EnsureClientCursor);
                    }
                    if let Ok(mut s) = state.lock() {
                        s.push_log(
                            LogLevel::Info,
                            format!("Switched input desktop -> '{}'", current_desktop),
                        );
                    }
                } else if last_attach_warn_desk != active_desk {
                    last_attach_warn_desk = active_desk.clone();
                    if let Ok(mut s) = state.lock() {
                        s.push_log(
                            LogLevel::Warn,
                            format!(
                                "Failed to attach to desktop '{}' (error {}) - retrying",
                                active_desk, res.win32_error
                            ),
                        );
                    }
                }
            }
        }

        // 7. Keep-alive watchdog: Server pings every 2s, so 7s silence means Server restarted/died
        if last_ping.elapsed() >= PEER_TIMEOUT {
            if let Ok(mut s) = state.lock() {
                s.push_log(
                    LogLevel::Warn,
                    "Server keep-alive timed out — closing stale socket...",
                );
            }
            net_alive.store(false, Ordering::SeqCst);
            break;
        }

        // Event-driven wait: wakes in <0.1ms on any incoming server mouse/key frame (no 15.6ms sleep lag!)
        if let Ok(msg) = net_rx.recv_timeout(Duration::from_millis(4)) {
            first_net_msg = Some(msg);
        }
    }

    if is_entered {
        injector.send(InjectAction::ReleaseAllKeys);
    }
    injector.stop_worker();
    hooks.set_cursor_hidden(false);
    net_alive.store(false, Ordering::SeqCst);
    writer.shutdown();
    drop(net_rx); // also unblock a reader waiting to deliver to a full queue
    let _ = reader_handle.join();
    true
}

fn sleep_interruptible(ms: u64, stop_flag: &Arc<AtomicBool>) {
    let deadline = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < deadline && !stop_flag.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(100));
    }
}
