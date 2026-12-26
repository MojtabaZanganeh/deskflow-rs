use std::io;
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use deskflow_rs_protocol::codec::{read_magic, write_magic};
use deskflow_rs_protocol::{
    read_message, write_message, AppConfig, LanguageSyncMode, Message, PROTOCOL_VERSION,
};

use crate::clipboard;
use crate::events::{EngineCommand, EngineSnapshot, LogLevel, PeerInfo, RunState};
use crate::language::{
    apply_language_hkl, apply_language_id, get_active_hkl, get_active_lang_id,
    get_installed_languages, layout_short_code, next_language_id, LanguageGuard,
};
use crate::win_input::{
    input_desktop_name, start_hooks,
    virtual_screen_bounds, HookHandle, HookMode, InjectAction, InputInjector, RawInputEvent,
};

pub fn run_client(
    mut config: AppConfig,
    state: Arc<Mutex<EngineSnapshot>>,
    stop_flag: Arc<AtomicBool>,
    cmd_rx: Receiver<EngineCommand>,
) {
    let (raw_tx, raw_rx) = mpsc::channel::<RawInputEvent>();
    let capturing = Arc::new(AtomicBool::new(false));
    // Passive hook on client NEVER blocks local keys — it watches Alt+Shift chords
    // so pressing Alt+Shift physically on the client updates the server too!
    let mut hooks = start_hooks(HookMode::ClientPassive, raw_tx.clone(), capturing);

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

        let connect_res = match target.to_socket_addrs().ok().and_then(|mut it| it.next()) {
            Some(addr) => TcpStream::connect_timeout(&addr, Duration::from_secs(3)),
            None => TcpStream::connect(&target),
        };
        let stream = match connect_res {
            Ok(st) => {
                let _ = st.set_nodelay(true);
                let _ = st.set_read_timeout(Some(Duration::from_secs(5)));
                st
            }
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

        hooks.set_cursor_hidden(false);
        if let Ok(mut s) = state.lock() {
            s.peers.clear();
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

    hooks.stop();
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

    if write_magic(&mut stream).is_err() {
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
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let writer = match stream.try_clone() {
        Ok(w) => Arc::new(Mutex::new(w)),
        Err(_) => return false,
    };

    let send_msg = |msg: &Message| -> bool {
        let ok = if let Ok(mut w) = writer.lock() {
            write_message(&mut *w, msg).is_ok()
        } else {
            false
        };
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

    // Keep a handle to force-shutdown the socket on keep-alive timeout so reader_handle exits immediately
    let shutdown_sock = stream.try_clone().ok();
    // Separate reader thread so sending Alt+Shift from client is instant (sub-ms)
    let (net_tx, net_rx) = mpsc::channel::<Message>();
    let net_alive = Arc::new(AtomicBool::new(true));
    let net_alive_c = Arc::clone(&net_alive);
    let stop_c = Arc::clone(stop_flag);
    let reader_handle = thread::Builder::new()
        .name("deskflow-rs-client-rx".to_string())
        .spawn(move || {
            while !stop_c.load(Ordering::SeqCst) && net_alive_c.load(Ordering::SeqCst) {
                match read_message(&mut stream) {
                    Ok(msg) => {
                        if net_tx.send(msg).is_err() {
                            break;
                        }
                    }
                    Err(deskflow_rs_protocol::CodecError::Io(ref e))
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        continue;
                    }
                    Err(_) => break,
                }
            }
            net_alive_c.store(false, Ordering::SeqCst);
        })
        .ok();

    let mut lang_guard = LanguageGuard::new_with_hkl(get_active_hkl());
    let mut pending_alt_shift_at: Option<Instant> = None;
    let mut last_lang_poll = Instant::now();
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
        // Ensure cursor is visible on the REAL active input desktop as soon as the session starts
        injector.send(InjectAction::EnsureClientCursor);
        injector.send(InjectAction::RestoreCursorCenter);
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
    let mut is_entered = false;
    let mut pending_recv_count: u64 = 0;
    let mut last_stats_flush = Instant::now();
    let mut first_net_msg: Option<Message> = None;
    let mut last_server_msg = Instant::now();

    while !stop_flag.load(Ordering::SeqCst) && net_alive.load(Ordering::SeqCst) {
        // 1. Handle GUI commands
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                EngineCommand::Stop => {
                    stop_flag.store(true, Ordering::SeqCst);
                }
                EngineCommand::SetLanguage(lang_id) => {
                    let ok = apply_language_id(lang_id, config.fallback_hotkey_pulse);
                    let hkl = get_active_hkl();
                    let seq = lang_guard.next_local_seq_hkl(hkl);
                    if matches!(
                        config.language_sync_mode,
                        LanguageSyncMode::Bidirectional | LanguageSyncMode::ClientToServer
                    ) {
                        send_msg(&Message::LanguageSync {
                            lang_id,
                            hkl,
                            seq,
                            source: config.screen_name.clone(),
                        });
                    }
                    if let Ok(mut s) = state.lock() {
                        s.local_active_lang = (hkl & 0xFFFF) as u16;
                        s.record_language_event(config.screen_name.clone(), lang_id, ok);
                    }
                }
                EngineCommand::CycleLanguage => {
                    let installed = get_installed_languages();
                    if let Some(next_lang) = next_language_id(&installed, get_active_lang_id()) {
                        let ok = apply_language_id(next_lang, config.fallback_hotkey_pulse);
                        let hkl = get_active_hkl();
                        let seq = lang_guard.next_local_seq(next_lang);
                        send_msg(&Message::LanguageSync {
                            lang_id: next_lang,
                            hkl,
                            seq,
                            source: config.screen_name.clone(),
                        });
                        if let Ok(mut s) = state.lock() {
                            s.local_active_lang = get_active_lang_id();
                            s.record_language_event(config.screen_name.clone(), next_lang, ok);
                        }
                    }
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
                    pending_alt_shift_at = None;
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
                         current_desktop: &mut String,
                         is_entered: bool| {
            if let Some((norm_x, norm_y)) = pending_abs.take() {
                if let Some(res) = injector.send(InjectAction::MouseAbs { norm_x, norm_y }) {
                    if res.attached
                        && !res.desktop_name.is_empty()
                        && res.desktop_name != *current_desktop
                    {
                        *current_desktop = res.desktop_name.clone();
                        hooks.stop();
                        let cap_dummy = Arc::new(AtomicBool::new(false));
                        *hooks = start_hooks(HookMode::ClientPassive, raw_tx.clone(), cap_dummy);
                        if res.desktop_name.eq_ignore_ascii_case("Winlogon") && is_entered {
                            injector.send(InjectAction::RestoreCursorCenter);
                        }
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

        while let Some(msg) = first_net_msg.take().or_else(|| net_rx.try_recv().ok()) {
            last_server_msg = Instant::now();
            pending_recv_count += 1;
            match msg {
                Message::KeepAlive { ts_ms } => {
                    send_msg(&Message::KeepAliveAck { ts_ms });
                }
                Message::ScreenEnter { .. } if config.language_only => continue,
                Message::MouseMoveAbs { .. } | Message::MouseMoveRel { .. }
                | Message::MouseButton { .. } | Message::MouseWheel { .. }
                | Message::KeyEvent { .. } if !is_entered || config.language_only => continue,
                Message::ScreenEnter {
                    norm_x,
                    norm_y,
                    active_lang,
                } => {
                    pending_abs = None;
                    is_entered = true;
                    hooks.set_cursor_hidden(false);
                    injector.send(InjectAction::EnsureClientCursor);
                    if let Some(res) = injector.send(InjectAction::MouseAbs { norm_x, norm_y }) {
                        if res.attached && !res.desktop_name.is_empty() {
                            current_desktop = res.desktop_name;
                        }
                    }
                    if let Ok(mut s) = state.lock() {
                        s.active_screen = config.screen_name.clone();
                        if let Some(p) = s.peers.first_mut() {
                            p.is_focused = false;
                        }
                    }
                    if matches!(
                        config.language_sync_mode,
                        LanguageSyncMode::Bidirectional | LanguageSyncMode::ServerToClient
                    ) && active_lang != 0
                        && (get_active_lang_id() & 0x03FF) != (active_lang & 0x03FF)
                    {
                        lang_guard.mark_remote_applied(0, active_lang);
                        let _ = apply_language_id(active_lang, config.fallback_hotkey_pulse);
                        lang_guard.mark_remote_applied(0, get_active_lang_id());
                    }
                }
                Message::ScreenLeave => {
                    flush_abs(
                        &mut pending_abs,
                        &mut injector,
                        hooks,
                        &mut current_desktop,
                        is_entered,
                    );
                    injector.send(InjectAction::ReleaseAllKeys);
                    // Only hide the client cursor when returning control after a real ScreenEnter
                    if is_entered {
                        is_entered = false;
                        injector.flush();
                        hooks.set_cursor_hidden(true);
                    }
                    if let Ok(mut s) = state.lock() {
                        s.active_screen = server_name.clone();
                        if let Some(p) = s.peers.first_mut() {
                            p.is_focused = true;
                        }
                    }
                }
                Message::MouseMoveAbs { norm_x, norm_y } => {
                    pending_abs = Some((norm_x, norm_y));
                }
                Message::MouseMoveRel { dx, dy } => {
                    flush_abs(
                        &mut pending_abs,
                        &mut injector,
                        hooks,
                        &mut current_desktop,
                        is_entered,
                    );
                    if let Some(res) = injector.send(InjectAction::MouseRel { dx, dy }) {
                        if res.attached && !res.desktop_name.is_empty() && res.desktop_name != current_desktop {
                            current_desktop = res.desktop_name.clone();
                            hooks.stop();
                            let cap_dummy = Arc::new(AtomicBool::new(false));
                            *hooks = start_hooks(HookMode::ClientPassive, raw_tx.clone(), cap_dummy);
                            if res.desktop_name.eq_ignore_ascii_case("Winlogon") && is_entered {
                                injector.send(InjectAction::RestoreCursorCenter);
                            }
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
                    flush_abs(
                        &mut pending_abs,
                        &mut injector,
                        hooks,
                        &mut current_desktop,
                        is_entered,
                    );
                    injector.send(InjectAction::MouseButton { button, pressed });
                }
                Message::MouseWheel { dx, dy } => {
                    flush_abs(
                        &mut pending_abs,
                        &mut injector,
                        hooks,
                        &mut current_desktop,
                        is_entered,
                    );
                    injector.send(InjectAction::MouseWheel { dx, dy });
                }
                Message::KeyEvent {
                    vk,
                    scan,
                    extended,
                    pressed,
                } => {
                    flush_abs(
                        &mut pending_abs,
                        &mut injector,
                        hooks,
                        &mut current_desktop,
                        is_entered,
                    );
                    if let Some(res) = injector.send(InjectAction::Key {
                        vk,
                        scan,
                        extended,
                        pressed,
                    }) {
                        if res.attached && !res.desktop_name.is_empty() && res.desktop_name != current_desktop {
                            current_desktop = res.desktop_name.clone();
                            hooks.stop();
                            let cap_dummy = Arc::new(AtomicBool::new(false));
                            *hooks = start_hooks(HookMode::ClientPassive, raw_tx.clone(), cap_dummy);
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
                    flush_abs(
                        &mut pending_abs,
                        &mut injector,
                        hooks,
                        &mut current_desktop,
                        is_entered,
                    );
                    injector.send(InjectAction::ReleaseAllKeys);
                }
                Message::LanguageSync {
                    lang_id,
                    hkl,
                    seq,
                    source,
                } => {
                    let allow = matches!(
                        config.language_sync_mode,
                        LanguageSyncMode::Bidirectional | LanguageSyncMode::ServerToClient
                    );
                    if allow && !lang_guard.is_stale_remote(seq) {
                        lang_guard.mark_remote_applied_hkl(seq, hkl);
                        let ok =
                            apply_language_hkl(lang_id, hkl, config.fallback_hotkey_pulse);
                        let actual_hkl = get_active_hkl();
                        let actual_lang = (actual_hkl & 0xFFFF) as u16;
                        // Always record the actual resulting HKL so polling never bounces the old layout back to revert Server!
                        lang_guard.mark_remote_applied_hkl(seq, actual_hkl);
                        if let Ok(mut s) = state.lock() {
                            s.local_active_lang = actual_lang;
                            if let Some(p) = s.peers.first_mut() {
                                p.active_lang = lang_id;
                            }
                            s.record_language_event(source.clone(), lang_id, ok);
                            s.push_log(
                                if ok { LogLevel::Info } else { LogLevel::Warn },
                                format!(
                                    "Language synced from '{}' -> {}",
                                    source,
                                    layout_short_code(lang_id),
                                ),
                            );
                        }
                    }
                }
                Message::ForceCycleLanguage { seq, source } => {
                    if matches!(
                        config.language_sync_mode,
                        LanguageSyncMode::Bidirectional | LanguageSyncMode::ServerToClient
                    ) && !lang_guard.is_stale_remote(seq)
                    {
                        let installed = get_installed_languages();
                        if let Some(next_lang) =
                            next_language_id(&installed, get_active_lang_id())
                        {
                            lang_guard.mark_remote_applied(seq, next_lang);
                            let ok = apply_language_id(next_lang, config.fallback_hotkey_pulse);
                            if let Ok(mut s) = state.lock() {
                                s.local_active_lang = get_active_lang_id();
                                s.record_language_event(source, next_lang, ok);
                            }
                        }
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
                            pending_abs = None;
                            if is_entered {
                                is_entered = false;
                                injector.send(InjectAction::ReleaseAllKeys);
                                injector.flush();
                            }
                            hooks.set_cursor_hidden(false);
                        }
                        if let Ok(mut s) = state.lock() {
                            s.push_log(LogLevel::Info, if language_only {
                                "Server enabled language sync only."
                            } else {
                                "Server resumed input sharing."
                            });
                        }
                    }
                    if config.language_sync_mode != mode {
                        config.language_sync_mode = mode;
                        pending_alt_shift_at = None;
                        if let Ok(mut s) = state.lock() {
                            s.push_log(
                                LogLevel::Info,
                                format!("Sync direction mode set by server -> {}", mode.label()),
                            );
                        }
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
        flush_abs(
            &mut pending_abs,
            &mut injector,
            hooks,
            &mut current_desktop,
            is_entered,
        );

        if pending_recv_count > 0 && last_stats_flush.elapsed() >= Duration::from_millis(50) {
            if let Ok(mut s) = state.lock() {
                s.packets_recv += pending_recv_count;
            }
            pending_recv_count = 0;
            last_stats_flush = Instant::now();
        }

        // 3. Detect local physical Alt+Shift (language) and Ctrl+Shift (variant e.g. FA <-> FAS) on CLIENT!
        while let Ok(ev) = raw_rx.try_recv() {
            if matches!(
                ev,
                RawInputEvent::AltShiftTriggered | RawInputEvent::CtrlShiftTriggered
            ) && config.detect_alt_shift_chord
                && matches!(
                    config.language_sync_mode,
                    LanguageSyncMode::Bidirectional | LanguageSyncMode::ClientToServer
                )
            {
                pending_alt_shift_at = Some(Instant::now() + Duration::from_millis(65));
            }
        }

        if let Some(due) = pending_alt_shift_at {
            if Instant::now() >= due {
                pending_alt_shift_at = None;
                let new_hkl = get_active_hkl();
                let new_lang = (new_hkl & 0xFFFF) as u16;
                let seq = lang_guard.next_local_seq_hkl(new_hkl);
                send_msg(&Message::LanguageSync {
                    lang_id: new_lang,
                    hkl: new_hkl,
                    seq,
                    source: config.screen_name.clone(),
                });
                if let Ok(mut s) = state.lock() {
                    s.local_active_lang = new_lang;
                    s.record_language_event(config.screen_name.clone(), new_lang, true);
                    s.push_log(
                        LogLevel::Info,
                        format!(
                            "Client Alt+Shift detected -> synced {} (0x{:04X}) to server",
                            layout_short_code(new_lang),
                            new_lang
                        ),
                    );
                }
            }
        }

        // 4. Poll foreground layout (handles Win+Space / taskbar / Ctrl+Shift switches on client)
        if config.sync_os_layout_changes && last_lang_poll.elapsed() >= Duration::from_millis(120) {
            last_lang_poll = Instant::now();
            let current_hkl = get_active_hkl();
            let current = (current_hkl & 0xFFFF) as u16;
            if let Ok(mut s) = state.lock() {
                s.local_active_lang = current;
            }
            if matches!(
                config.language_sync_mode,
                LanguageSyncMode::Bidirectional | LanguageSyncMode::ClientToServer
            ) && !lang_guard.is_suppressed()
                && current_hkl != lang_guard.last_known_hkl
                && pending_alt_shift_at.is_none()
            {
                let seq = lang_guard.next_local_seq_hkl(current_hkl);
                send_msg(&Message::LanguageSync {
                    lang_id: current,
                    hkl: current_hkl,
                    seq,
                    source: config.screen_name.clone(),
                });
                if let Ok(mut s) = state.lock() {
                    s.record_language_event(config.screen_name.clone(), current, true);
                }
            }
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
                                    if let Ok(mut guard) = w.lock() {
                                        if session.upgrade().is_some() {
                                            let _ = write_message(&mut *guard, &msg);
                                        }
                                    }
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
                                    if let Ok(mut guard) = w.lock() {
                                        session.upgrade().is_some() && write_message(&mut *guard, msg).is_ok()
                                    } else {
                                        false
                                    }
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
            if !active_desk.is_empty()
                && (active_desk != current_desktop || !injector.last_attach_ok)
            {
                let res = injector.reattach();
                if res.attached {
                    let prev_desk = std::mem::take(&mut current_desktop);
                    current_desktop = if res.desktop_name.is_empty() {
                        active_desk.clone()
                    } else {
                        res.desktop_name.clone()
                    };
                    last_attach_warn_desk.clear();
                    hooks.stop();
                    let cap_dummy = Arc::new(AtomicBool::new(false));
                    *hooks = start_hooks(HookMode::ClientPassive, raw_tx.clone(), cap_dummy);
                    // Make the pointer immediately visible on boot attach, after login (Winlogon -> Default),
                    // or when UAC Secure Desktop appears while controlling the client.
                    if !config.language_only {
                        injector.send(InjectAction::EnsureClientCursor);
                    }
                    let became_visible_after_boot = prev_desk.is_empty();
                    let logged_in_to_default = prev_desk.eq_ignore_ascii_case("Winlogon")
                        && current_desktop.eq_ignore_ascii_case("Default");
                    let entered_uac =
                        current_desktop.eq_ignore_ascii_case("Winlogon") && is_entered;
                    if !config.language_only && (became_visible_after_boot || logged_in_to_default || entered_uac) {
                        injector.send(InjectAction::RestoreCursorCenter);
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
        if last_server_msg.elapsed() >= Duration::from_secs(7) {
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
    if let Some(s) = shutdown_sock {
        let _ = s.shutdown(Shutdown::Both);
    }
    if let Some(h) = reader_handle {
        let _ = h.join();
    }
    true
}

fn sleep_interruptible(ms: u64, stop_flag: &Arc<AtomicBool>) {
    let deadline = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < deadline && !stop_flag.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(100));
    }
}
