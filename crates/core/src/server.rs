use std::collections::HashMap;
use std::io;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use deskflow_rs_protocol::codec::{read_magic, write_magic};
use deskflow_rs_protocol::{
    read_message, write_message, AppConfig, Edge, LanguageSyncMode, Message, ScreenLayout,
    PROTOCOL_VERSION,
};

use crate::clipboard;
use crate::events::{EngineCommand, EngineSnapshot, LogLevel, PeerInfo, RunState};
use crate::language::{
    self, apply_language_hkl, apply_language_id, get_active_hkl, get_active_lang_id,
    get_installed_languages, layout_short_code, next_language_id, next_variant_hkl, LanguageGuard,
};
use crate::win_input::{
    held_shift_keys, input_desktop_name, start_hooks,
    virtual_screen_bounds, HookMode, InjectAction, InputInjector, RawInputEvent,
    ScreenBounds,
};

struct ConnectedClient {
    name: String,
    addr: String,
    width: i32,
    height: i32,
    active_lang: u16,
    installed_langs: Vec<u16>,
    rtt_ms: Option<u64>,
    writer: Arc<Mutex<TcpStream>>,
}

impl ConnectedClient {
    fn send(&self, msg: &Message) -> bool {
        if let Ok(mut w) = self.writer.lock() {
            write_message(&mut *w, msg).is_ok()
        } else {
            false
        }
    }

    fn shutdown(&self) {
        if let Ok(w) = self.writer.lock() {
            let _ = w.shutdown(Shutdown::Both);
        }
    }
}

fn refresh_server_bounds(
    bounds: &mut ScreenBounds,
    current: ScreenBounds,
    layout: &mut ScreenLayout,
    server_name: &str,
) -> bool {
    if *bounds == current {
        return false;
    }
    *bounds = current;
    layout.ensure_server(server_name, current.width, current.height);
    true
}

mod pointer;
use pointer::{edges_at, RemotePointer};

enum ClientEvent {
    Connected {
        id: u64,
        name: String,
        addr: String,
        width: i32,
        height: i32,
        installed_langs: Vec<u16>,
        active_lang: u16,
        writer: Arc<Mutex<TcpStream>>,
    },
    Message {
        id: u64,
        msg: Message,
    },
    Disconnected {
        id: u64,
    },
}

struct ActiveRemote {
    client_id: u64,
    client_name: String,
    pointer: RemotePointer,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn run_server(
    mut config: AppConfig,
    state: Arc<Mutex<EngineSnapshot>>,
    stop_flag: Arc<AtomicBool>,
    cmd_rx: Receiver<EngineCommand>,
) {
    let bind_target = format!("{}:{}", config.bind_addr, config.port);
    let listener = match TcpListener::bind(&bind_target) {
        Ok(l) => l,
        Err(err) => {
            let friendly = if err.raw_os_error() == Some(10048) {
                format!(
                    "Port {} is already in use (DeskflowRSService or another instance is already listening).",
                    config.port
                )
            } else {
                format!("Failed to bind {}: {}", bind_target, err)
            };
            if let Ok(mut s) = state.lock() {
                s.run_state = RunState::Error;
                s.error_message = Some(friendly.clone());
                s.push_log(LogLevel::Error, friendly);
            }
            return;
        }
    };
    let _ = listener.set_nonblocking(true);

    crate::win_input::ensure_dpi_aware();
    let mut bounds = virtual_screen_bounds();
    let mut layout: ScreenLayout = config.layout.clone();
    layout.ensure_server(&config.screen_name, bounds.width, bounds.height);

    {
        let mut s = state.lock().unwrap();
        s.run_state = RunState::Listening;
        s.active_screen = config.screen_name.clone();
        s.push_log(
            LogLevel::Success,
            format!(
                "Server '{}' listening on {} ({}x{})",
                config.screen_name, bind_target, bounds.width, bounds.height
            ),
        );
    }

    let (raw_tx, raw_rx) = mpsc::channel::<RawInputEvent>();
    let capturing = Arc::new(AtomicBool::new(false));
    let mut hooks = start_hooks(HookMode::Server, raw_tx.clone(), Arc::clone(&capturing));
    // Dedicated clean worker thread attached to the REAL active input desktop (Default / Winlogon)
    // so hiding/restoring the Server cursor and releasing stuck Ctrl/Alt work in Service Mode!
    let (mut srv_injector, _) = InputInjector::new();

    let (client_tx, client_rx) = mpsc::channel::<ClientEvent>();
    let mut next_client_id: u64 = 1;
    let mut clients: HashMap<u64, ConnectedClient> = HashMap::new();
    let mut active_remote: Option<ActiveRemote> = None;
    let mut paused = false;
    let mut mouse_speed = config.client_mouse_speed.clamp(0.25, 3.0);

    let mut lang_guard = LanguageGuard::new_with_hkl(get_active_hkl());
    let mut pending_alt_shift_at: Option<Instant> = None;
    let mut last_lang_poll = Instant::now();
    let mut last_keepalive = Instant::now();
    let mut last_clip_poll = Instant::now();
    let mut last_clip_seq = clipboard::sequence_number();
    let mut last_clip_hash: u64 = 0;
    let mut clip_msg_seq: u64 = 1;
    let mut clip_file_rx = clipboard::FileReceiver::new();
    let mut clip_session = Arc::new(());
    let mut current_desktop = input_desktop_name();
    let mut last_desktop_poll = Instant::now();
    let mut pending_sent_count: u64 = 0;
    let mut last_stats_flush = Instant::now();
    let mut first_raw: Option<RawInputEvent> = None;

    while !stop_flag.load(Ordering::SeqCst) {
        // Resolution and monitor positions can change without a desktop switch.
        // Use one geometry snapshot for this batch, including entry and return.
        if refresh_server_bounds(
            &mut bounds,
            virtual_screen_bounds(),
            &mut layout,
            &config.screen_name,
        ) {
            log(
                &state,
                LogLevel::Info,
                format!(
                    "Server desktop bounds changed to {}x{} at ({}, {}).",
                    bounds.width, bounds.height, bounds.x, bounds.y
                ),
            );
        }

        // 1. Accept incoming client connections
        loop {
            match listener.accept() {
                Ok((stream, addr)) => {
                    let _ = stream.set_nodelay(true);
                    let _ = stream.set_nonblocking(false);
                    let id = next_client_id;
                    next_client_id += 1;
                    let tx = client_tx.clone();
                    let server_name = config.screen_name.clone();
                    let language_only = config.language_only;
                    let srv_w = bounds.width;
                    let srv_h = bounds.height;
                    let stop_c = Arc::clone(&stop_flag);
                    thread::Builder::new()
                        .name(format!("deskflow-rs-client-{}", id))
                        .spawn(move || {
                            handle_client_connection(
                                id,
                                stream,
                                addr.to_string(),
                                server_name,
                                srv_w,
                                srv_h,
                                language_only,
                                tx,
                                stop_c,
                            );
                        })
                        .ok();
                }
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }

        // 2. Process GUI commands
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                EngineCommand::Stop => {
                    stop_flag.store(true, Ordering::SeqCst);
                }
                EngineCommand::UpdateLayout(new_layout) => {
                    layout = new_layout;
                    layout.ensure_server(&config.screen_name, bounds.width, bounds.height);
                    log(&state, LogLevel::Info, "Screen layout updated.");
                }
                EngineCommand::SetLanguageOnly(enabled) => {
                    if config.language_only == enabled {
                        continue;
                    }
                    config.language_only = enabled;
                    // Cancel pending file/image sends and ignore copies from the disabled period.
                    clip_session = Arc::new(());
                    clip_file_rx = clipboard::FileReceiver::new();
                    last_clip_seq = clipboard::sequence_number();
                    last_clip_hash = 0;
                    if enabled {
                        if let Some(remote) = active_remote.take() {
                            hooks.set_capturing(false);
                            srv_injector.send(InjectAction::ReleaseServerStuckMods);
                            if let Some(c) = clients.get(&remote.client_id) {
                                c.send(&Message::ReleaseAllKeys);
                                c.send(&Message::ScreenLeave);
                            }
                            set_active_screen(&state, &config.screen_name, &clients, None);
                        }
                    }
                    for c in clients.values() {
                        c.send(&Message::SetLanguageSyncMode {
                            mode: config.language_sync_mode,
                            language_only: enabled,
                        });
                    }
                    log(&state, LogLevel::Info, if enabled {
                        "Language only enabled. Input and clipboard sharing stopped."
                    } else {
                        "Language only disabled. Sharing settings restored."
                    });
                }
                EngineCommand::ReturnToServer => {
                    if let Some(remote) = active_remote.take() {
                        if let Some(c) = clients.get(&remote.client_id) {
                            c.send(&Message::ReleaseAllKeys);
                            c.send(&Message::ScreenLeave);
                        }
                        hooks.set_capturing(false);
                        srv_injector.send(InjectAction::ReleaseServerStuckMods);
                        let cx = bounds.x + bounds.width / 2;
                        let cy = bounds.y + bounds.height / 2;
                        srv_injector.send(InjectAction::SetCursorPos { x: cx, y: cy });
                        set_active_screen(&state, &config.screen_name, &clients, None);
                        log(&state, LogLevel::Info, "Returned control to server.");
                    }
                }
                EngineCommand::SetMouseSpeed(speed) => {
                    mouse_speed = speed.clamp(0.25, 3.0);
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
                    // Propagate direction mode to all connected Clients immediately so changing it
                    // on the Server always enforces the exact same mode on both PCs!
                    let mode_msg = Message::SetLanguageSyncMode { mode, language_only: config.language_only };
                    for client in clients.values() {
                        let _ = client.send(&mode_msg);
                    }
                    log(
                        &state,
                        LogLevel::Info,
                        format!("Language sync mode updated -> {}", mode.label()),
                    );
                }
                EngineCommand::TogglePause => {
                    paused = !paused;
                    if paused && active_remote.is_some() {
                        if let Some(remote) = active_remote.take() {
                            if let Some(c) = clients.get(&remote.client_id) {
                                c.send(&Message::ReleaseAllKeys);
                                c.send(&Message::ScreenLeave);
                            }
                        }
                        hooks.set_capturing(false);
                    }
                    if let Ok(mut s) = state.lock() {
                        s.is_paused = paused;
                        s.push_log(
                            LogLevel::Warn,
                            if paused {
                                "Sharing paused."
                            } else {
                                "Sharing resumed."
                            },
                        );
                    }
                }
                EngineCommand::SetLanguage(lang_id) => {
                    let ok = apply_language_id(lang_id, config.fallback_hotkey_pulse);
                    let hkl = get_active_hkl();
                    let seq = lang_guard.next_local_seq(lang_id);
                    let msg = Message::LanguageSync {
                        lang_id,
                        hkl,
                        seq,
                        source: config.screen_name.clone(),
                    };
                    broadcast_lang(&clients, &msg, None, &state, lang_id, &config.screen_name, ok);
                }
                EngineCommand::CycleLanguage => {
                    let installed = get_installed_languages();
                    if let Some(next_lang) = next_language_id(&installed, get_active_lang_id()) {
                        let ok = apply_language_id(next_lang, config.fallback_hotkey_pulse);
                        let hkl = get_active_hkl();
                        let seq = lang_guard.next_local_seq(next_lang);
                        let msg = Message::LanguageSync {
                            lang_id: next_lang,
                            hkl,
                            seq,
                            source: config.screen_name.clone(),
                        };
                        broadcast_lang(
                            &clients,
                            &msg,
                            None,
                            &state,
                            next_lang,
                            &config.screen_name,
                            ok,
                        );
                    }
                }
            }
        }

        // 3. Process client network events
        while let Ok(ev) = client_rx.try_recv() {
            match ev {
                ClientEvent::Connected {
                    id,
                    name,
                    addr,
                    width,
                    height,
                    installed_langs,
                    active_lang,
                    writer,
                } => {
                    layout.ensure_client(&name, width, height);
                    // Evict any stale/half-open prior connection with the same screen name so we
                    // never route ScreenEnter/mouse moves into a dead zombie socket after client reboot!
                    let stale_ids: Vec<u64> = clients
                        .iter()
                        .filter(|(_, c)| c.name.eq_ignore_ascii_case(&name))
                        .map(|(&cid, _)| cid)
                        .collect();
                    for old_id in stale_ids {
                        if let Some(old) = clients.remove(&old_id) {
                            old.shutdown();
                        }
                        if active_remote.as_ref().is_some_and(|r| r.client_id == old_id) {
                            active_remote = None;
                            hooks.set_capturing(false);
                            srv_injector.send(InjectAction::ReleaseServerStuckMods);
                        }
                    }
                    clients.insert(
                        id,
                        ConnectedClient {
                            name: name.clone(),
                            addr: addr.clone(),
                            width,
                            height,
                            active_lang,
                            installed_langs,
                            rtt_ms: None,
                            writer,
                        },
                    );
                    log(
                        &state,
                        LogLevel::Success,
                        format!(
                            "Client '{}' connected from {} ({}x{}, lang={})",
                            name,
                            addr,
                            width,
                            height,
                            layout_short_code(active_lang)
                        ),
                    );
                    // Always push the Server's active Sync Direction Mode so Client stays aligned
                    if let Some(c) = clients.get(&id) {
                        let _ = c.send(&Message::SetLanguageSyncMode {
                            mode: config.language_sync_mode,
                            language_only: config.language_only,
                        });
                    }
                    // Initial language alignment ONLY if Server->Client or Bidirectional
                    if matches!(
                        config.language_sync_mode,
                        LanguageSyncMode::Bidirectional | LanguageSyncMode::ServerToClient
                    ) {
                        let srv_hkl = get_active_hkl();
                        let srv_lang = (srv_hkl & 0xFFFF) as u16;
                        let seq = lang_guard.next_local_seq_hkl(srv_hkl);
                        if let Some(c) = clients.get(&id) {
                            let _ = c.send(&Message::LanguageSync {
                                lang_id: srv_lang,
                                hkl: srv_hkl,
                                seq,
                                source: config.screen_name.clone(),
                            });
                        }
                    }
                    sync_peers_snapshot(&state, &clients, active_remote.as_ref().map(|r| r.client_id));
                }
                ClientEvent::Message { id, msg } => {
                    if let Ok(mut s) = state.lock() {
                        s.packets_recv += 1;
                    }
                    match msg {
                        Message::KeepAliveAck { ts_ms } => {
                            let rtt = now_ms().saturating_sub(ts_ms);
                            if let Some(c) = clients.get_mut(&id) {
                                c.rtt_ms = Some(rtt);
                            }
                            sync_peers_snapshot(
                                &state,
                                &clients,
                                active_remote.as_ref().map(|r| r.client_id),
                            );
                        }
                        Message::LanguageSync {
                            lang_id,
                            hkl,
                            seq,
                            source,
                        } => {
                            if let Some(c) = clients.get_mut(&id) {
                                c.active_lang = lang_id;
                            }
                            let allow_from_client = matches!(
                                config.language_sync_mode,
                                LanguageSyncMode::Bidirectional | LanguageSyncMode::ClientToServer
                            );
                            if allow_from_client && !lang_guard.is_stale_remote(seq) {
                                lang_guard.mark_remote_applied_hkl(seq, hkl);
                                let ok = apply_language_hkl(
                                    lang_id,
                                    hkl,
                                    config.fallback_hotkey_pulse,
                                );
                                let actual_hkl = get_active_hkl();
                                let actual_lang = (actual_hkl & 0xFFFF) as u16;
                                // Always record the actual resulting HKL so polling never bounces an old layout back
                                lang_guard.mark_remote_applied_hkl(seq, actual_hkl);
                                if let Ok(mut s) = state.lock() {
                                    s.local_active_lang = actual_lang;
                                    s.record_language_event(source.clone(), lang_id, ok);
                                    s.push_log(
                                        if ok { LogLevel::Info } else { LogLevel::Warn },
                                        format!(
                                            "Language synced from client '{}' -> {}",
                                            source,
                                            layout_short_code(lang_id),
                                        ),
                                    );
                                }
                                // Relay to any OTHER connected clients only when Server->Client pushing is allowed
                                if matches!(
                                    config.language_sync_mode,
                                    LanguageSyncMode::Bidirectional | LanguageSyncMode::ServerToClient
                                ) {
                                    let relay = Message::LanguageSync {
                                        lang_id,
                                        hkl,
                                        seq,
                                        source,
                                    };
                                    for (&cid, client) in &clients {
                                        if cid != id {
                                            if client.send(&relay) {
                                                if let Ok(mut s) = state.lock() {
                                                    s.packets_sent += 1;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            sync_peers_snapshot(
                                &state,
                                &clients,
                                active_remote.as_ref().map(|r| r.client_id),
                            );
                        }
                        Message::ForceCycleLanguage { seq, source } => {
                            if matches!(
                                config.language_sync_mode,
                                LanguageSyncMode::Bidirectional | LanguageSyncMode::ClientToServer
                            ) && !lang_guard.is_stale_remote(seq)
                            {
                                let installed = get_installed_languages();
                                if let Some(next_lang) =
                                    next_language_id(&installed, get_active_lang_id())
                                {
                                    lang_guard.mark_remote_applied(seq, next_lang);
                                    let ok =
                                        apply_language_id(next_lang, config.fallback_hotkey_pulse);
                                    if let Ok(mut s) = state.lock() {
                                        s.local_active_lang = get_active_lang_id();
                                        s.record_language_event(source, next_lang, ok);
                                    }
                                }
                            }
                        }
                        Message::InstalledLanguages { langs, active_lang } => {
                            if let Some(c) = clients.get_mut(&id) {
                                c.installed_langs = langs;
                                c.active_lang = active_lang;
                            }
                            sync_peers_snapshot(
                                &state,
                                &clients,
                                active_remote.as_ref().map(|r| r.client_id),
                            );
                        }
                        Message::ClipboardText { text, .. } if config.share_clipboard() => {
                            let h = clipboard::content_hash(text.as_bytes());
                            if h != last_clip_hash && clipboard::write_text(&text) {
                                last_clip_hash = h;
                                last_clip_seq = clipboard::sequence_number();
                                if let Ok(mut s) = state.lock() {
                                    s.clipboard_syncs += 1;
                                    s.push_log(
                                        LogLevel::Info,
                                        format!("Clipboard text synced from client ({} chars)", text.chars().count()),
                                    );
                                }
                                let relay = Message::ClipboardText {
                                    text,
                                    seq: clip_msg_seq,
                                };
                                clip_msg_seq += 1;
                                for (&cid, client) in &clients {
                                    if cid != id {
                                        client.send(&relay);
                                    }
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
                                        format!("Clipboard image synced from client ({} KB)", kb),
                                    );
                                }
                                let writers: Vec<Arc<Mutex<TcpStream>>> = clients
                                    .iter()
                                    .filter(|(&cid, _)| cid != id)
                                    .map(|(_, c)| Arc::clone(&c.writer))
                                    .collect();
                                if !writers.is_empty() {
                                    let seq_id = clip_msg_seq;
                                    clip_msg_seq += 1;
                                    let relay = Message::ClipboardImage { dib, seq: seq_id };
                                    let session = Arc::downgrade(&clip_session);
                                    thread::spawn(move || {
                                        for w in writers {
                                            if let Ok(mut guard) = w.lock() {
                                                if session.upgrade().is_some() {
                                                    let _ = write_message(&mut *guard, &relay);
                                                }
                                            }
                                        }
                                    });
                                }
                            }
                        }
                        Message::ClipboardFileBegin {
                            transfer_id,
                            file_index,
                            file_count,
                            name,
                            total_size,
                        } if config.share_clipboard() => {
                            clip_file_rx.on_begin(transfer_id, file_index, &name);
                            let relay = Message::ClipboardFileBegin {
                                transfer_id,
                                file_index,
                                file_count,
                                name,
                                total_size,
                            };
                            for (&cid, client) in &clients {
                                if cid != id {
                                    let _ = client.send(&relay);
                                }
                            }
                        }
                        Message::ClipboardFileChunk {
                            transfer_id,
                            file_index,
                            data,
                        } if config.share_clipboard() => {
                            clip_file_rx.on_chunk(transfer_id, file_index, &data);
                            let relay = Message::ClipboardFileChunk {
                                transfer_id,
                                file_index,
                                data,
                            };
                            for (&cid, client) in &clients {
                                if cid != id {
                                    let _ = client.send(&relay);
                                }
                            }
                        }
                        Message::ClipboardFileEnd {
                            transfer_id,
                            file_count,
                        } if config.share_clipboard() => {
                            if let Some(paths) = clip_file_rx.on_end(transfer_id) {
                                last_clip_hash = clipboard::files_hash(&paths);
                                last_clip_seq = clipboard::sequence_number();
                                if let Ok(mut s) = state.lock() {
                                    s.clipboard_syncs += 1;
                                    s.push_log(
                                        LogLevel::Info,
                                        format!(
                                            "Clipboard files synced from client ({} file(s))",
                                            paths.len()
                                        ),
                                    );
                                }
                            }
                            let relay = Message::ClipboardFileEnd {
                                transfer_id,
                                file_count,
                            };
                            for (&cid, client) in &clients {
                                if cid != id {
                                    let _ = client.send(&relay);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                ClientEvent::Disconnected { id } => {
                    if let Some(removed) = clients.remove(&id) {
                        log(
                            &state,
                            LogLevel::Warn,
                            format!("Client '{}' disconnected.", removed.name),
                        );
                    }
                    if active_remote.as_ref().is_some_and(|r| r.client_id == id) {
                        active_remote = None;
                        hooks.set_capturing(false);
                        set_active_screen(&state, &config.screen_name, &clients, None);
                    }
                    sync_peers_snapshot(
                        &state,
                        &clients,
                        active_remote.as_ref().map(|r| r.client_id),
                    );
                }
            }
        }

        // 4. Process local Windows input hook events with mouse coalescing for silky 1000Hz smoothness
        let mut batched_dx: i32 = 0;
        let mut batched_dy: i32 = 0;
        let flush_move = |active_remote: &mut Option<ActiveRemote>,
                              srv_injector: &mut InputInjector,
                              pending_sent_count: &mut u64,
                              dx: i32,
                              dy: i32| {
            if dx == 0 && dy == 0 {
                return;
            }
            if let Some(remote) = active_remote.as_mut() {
                if let Some((return_x, return_y)) = remote.pointer.advance(
                    dx, dy, mouse_speed, bounds, config.edge_deadzone_px,
                ) {
                    let cid = remote.client_id;
                    let cname = remote.client_name.clone();
                    *active_remote = None;
                    hooks.set_capturing(false);
                    srv_injector.send(InjectAction::ReleaseServerStuckMods);
                    srv_injector.send(InjectAction::SetCursorPos {
                        x: return_x,
                        y: return_y,
                    });
                    if let Some(c) = clients.get(&cid) {
                        c.send(&Message::ReleaseAllKeys);
                        c.send(&Message::ScreenLeave);
                    }
                    set_active_screen(&state, &config.screen_name, &clients, None);
                    log(&state, LogLevel::Info, format!("Left client '{}' -> server.", cname));
                } else {
                    let (norm_x, norm_y) = remote.pointer.coords();
                    if let Some(c) = clients.get(&remote.client_id) {
                        if c.send(&Message::MouseMoveAbs { norm_x, norm_y }) {
                            *pending_sent_count += 1;
                        }
                    }
                }
            }
        };

        while let Some(ev) = first_raw.take().or_else(|| raw_rx.try_recv().ok()) {
            match ev {
                RawInputEvent::EmergencyReturn => {
                    batched_dx = 0;
                    batched_dy = 0;
                    if let Some(remote) = active_remote.take() {
                        if let Some(c) = clients.get(&remote.client_id) {
                            c.send(&Message::ReleaseAllKeys);
                            c.send(&Message::ScreenLeave);
                        }
                        hooks.set_capturing(false);
                        srv_injector.send(InjectAction::ReleaseServerStuckMods);
                        srv_injector.send(InjectAction::SetCursorPos {
                            x: bounds.x + bounds.width / 2,
                            y: bounds.y + bounds.height / 2,
                        });
                        set_active_screen(&state, &config.screen_name, &clients, None);
                        log(
                            &state,
                            LogLevel::Warn,
                            "Emergency return (Ctrl+Alt+Esc): back on server.",
                        );
                    }
                }
                RawInputEvent::TogglePause => {
                    batched_dx = 0;
                    batched_dy = 0;
                    paused = !paused;
                    if paused {
                        if let Some(remote) = active_remote.take() {
                            if let Some(c) = clients.get(&remote.client_id) {
                                c.send(&Message::ReleaseAllKeys);
                                c.send(&Message::ScreenLeave);
                            }
                        }
                        hooks.set_capturing(false);
                    }
                    if let Ok(mut s) = state.lock() {
                        s.is_paused = paused;
                        s.push_log(
                            LogLevel::Warn,
                            if paused {
                                "Sharing paused (Scroll Lock)."
                            } else {
                                "Sharing resumed (Scroll Lock)."
                            },
                        );
                    }
                }
                RawInputEvent::AltShiftTriggered => {
                    if config.detect_alt_shift_chord {
                        if active_remote.is_some() {
                            // While controlling a Client, only mirror the switch onto the Server
                            // when mode is Bidirectional (in Server->Client Only, changing language
                            // on the Client must NOT change the Server!).
                            if config.language_sync_mode == LanguageSyncMode::Bidirectional
                                && config.sync_server_when_on_client
                            {
                                if let Some(remote) = &active_remote {
                                    if let Some(c) = clients.get(&remote.client_id) {
                                        // Only release Alt — NEVER wipe out held Shift (prevents lowercase first char after switching to EN!)
                                        let _ = c.send(&Message::KeyEvent {
                                            vk: 0xA4,
                                            scan: 0x38,
                                            extended: false,
                                            pressed: false,
                                        });
                                        let _ = c.send(&Message::KeyEvent {
                                            vk: 0xA5,
                                            scan: 0x38,
                                            extended: true,
                                            pressed: false,
                                        });
                                    }
                                }
                                let installed = get_installed_languages();
                                if let Some(next_lang) =
                                    next_language_id(&installed, get_active_lang_id())
                                {
                                    let ok =
                                        apply_language_id(next_lang, config.fallback_hotkey_pulse);
                                    let actual_hkl = get_active_hkl();
                                    let actual_lang = (actual_hkl & 0xFFFF) as u16;
                                    let seq = lang_guard.next_local_seq_hkl(actual_hkl);
                                    let msg = Message::LanguageSync {
                                        lang_id: actual_lang,
                                        hkl: actual_hkl,
                                        seq,
                                        source: config.screen_name.clone(),
                                    };
                                    broadcast_lang(
                                        &clients,
                                        &msg,
                                        None,
                                        &state,
                                        actual_lang,
                                        &config.screen_name,
                                        ok,
                                    );
                                    // Re-assert Shift on the active Client if the user is holding it for a capital letter
                                    if let Some(remote) = &active_remote {
                                        if let Some(c) = clients.get(&remote.client_id) {
                                            let (lshift, rshift) = held_shift_keys();
                                            if lshift {
                                                let _ = c.send(&Message::KeyEvent {
                                                    vk: 0xA0,
                                                    scan: 0x2A,
                                                    extended: false,
                                                    pressed: true,
                                                });
                                            }
                                            if rshift {
                                                let _ = c.send(&Message::KeyEvent {
                                                    vk: 0xA1,
                                                    scan: 0x36,
                                                    extended: false,
                                                    pressed: true,
                                                });
                                            }
                                        }
                                    }
                                    sync_peers_snapshot(
                                        &state,
                                        &clients,
                                        active_remote.as_ref().map(|r| r.client_id),
                                    );
                                }
                            }
                        } else if matches!(
                            config.language_sync_mode,
                            LanguageSyncMode::Bidirectional | LanguageSyncMode::ServerToClient
                        ) {
                            pending_alt_shift_at = Some(Instant::now() + Duration::from_millis(65));
                        }
                    }
                }
                RawInputEvent::CtrlShiftTriggered => {
                    if config.detect_alt_shift_chord {
                        if active_remote.is_some() {
                            // While controlling a Client, only mirror Ctrl+Shift variant switches
                            // onto the Server when mode is Bidirectional.
                            if config.language_sync_mode == LanguageSyncMode::Bidirectional
                                && config.sync_server_when_on_client
                            {
                                if let Some(remote) = &active_remote {
                                    if let Some(c) = clients.get(&remote.client_id) {
                                        // Only release Ctrl — NEVER wipe out held Shift!
                                        let _ = c.send(&Message::KeyEvent {
                                            vk: 0xA2,
                                            scan: 0x1D,
                                            extended: false,
                                            pressed: false,
                                        });
                                        let _ = c.send(&Message::KeyEvent {
                                            vk: 0xA3,
                                            scan: 0x1D,
                                            extended: true,
                                            pressed: false,
                                        });
                                    }
                                }
                                let installed = get_installed_languages();
                                let cur_hkl = get_active_hkl();
                                if let Some(next_hkl) = next_variant_hkl(&installed, cur_hkl) {
                                    let lang_id = (next_hkl & 0xFFFF) as u16;
                                    let ok = apply_language_hkl(
                                        lang_id,
                                        next_hkl,
                                        config.fallback_hotkey_pulse,
                                    );
                                    let actual_hkl = get_active_hkl();
                                    let actual_lang = (actual_hkl & 0xFFFF) as u16;
                                    let seq = lang_guard.next_local_seq_hkl(actual_hkl);
                                    let msg = Message::LanguageSync {
                                        lang_id: actual_lang,
                                        hkl: actual_hkl,
                                        seq,
                                        source: config.screen_name.clone(),
                                    };
                                    broadcast_lang(
                                        &clients,
                                        &msg,
                                        None,
                                        &state,
                                        actual_lang,
                                        &config.screen_name,
                                        ok,
                                    );
                                    if let Some(remote) = &active_remote {
                                        if let Some(c) = clients.get(&remote.client_id) {
                                            let (lshift, rshift) = held_shift_keys();
                                            if lshift {
                                                let _ = c.send(&Message::KeyEvent {
                                                    vk: 0xA0,
                                                    scan: 0x2A,
                                                    extended: false,
                                                    pressed: true,
                                                });
                                            }
                                            if rshift {
                                                let _ = c.send(&Message::KeyEvent {
                                                    vk: 0xA1,
                                                    scan: 0x36,
                                                    extended: false,
                                                    pressed: true,
                                                });
                                            }
                                        }
                                    }
                                    sync_peers_snapshot(
                                        &state,
                                        &clients,
                                        active_remote.as_ref().map(|r| r.client_id),
                                    );
                                }
                            }
                        } else if matches!(
                            config.language_sync_mode,
                            LanguageSyncMode::Bidirectional | LanguageSyncMode::ServerToClient
                        ) {
                            // Cursor is on server: let Windows switch FA <-> FAS, then read & broadcast the new HKL.
                            pending_alt_shift_at = Some(Instant::now() + Duration::from_millis(65));
                        }
                    }
                }
                RawInputEvent::MouseDelta { dx, dy } => {
                    if active_remote.is_some() {
                        batched_dx = batched_dx.saturating_add(dx);
                        batched_dy = batched_dy.saturating_add(dy);
                    }
                }
                RawInputEvent::MousePosition { x, y } => {
                    if !paused && !config.language_only && active_remote.is_none() && !clients.is_empty() {
                        for edge in edges_at(bounds, x, y) {
                            let matched_node = layout
                                .neighbor_matching(&config.screen_name, edge, |n| {
                                    clients.values().any(|c| c.name == n.name)
                                })
                                .map(|n| n.name.clone());

                            if let Some(target_name) = matched_node {
                                if let Some((&cid, client)) =
                                    clients.iter().find(|(_, c)| c.name == target_name)
                                {
                                    let pointer = RemotePointer::enter(
                                        edge, bounds, x, y, client.width, client.height,
                                    );
                                    let (entry_x, entry_y) = pointer.coords();
                                    let srv_lang = if matches!(
                                        config.language_sync_mode,
                                        LanguageSyncMode::Bidirectional
                                            | LanguageSyncMode::ServerToClient
                                    ) {
                                        get_active_lang_id()
                                    } else {
                                        0
                                    };
                                    if !client.send(&Message::ScreenEnter {
                                        norm_x: entry_x,
                                        norm_y: entry_y,
                                        active_lang: srv_lang,
                                    }) {
                                        break;
                                    }
                                    srv_injector.send(InjectAction::ReleaseServerStuckMods);
                                    hooks.set_capturing(true);
                                    // Preserve held Shift keys across screen transitions
                                    let (lshift, rshift) = held_shift_keys();
                                    if lshift {
                                        let _ = client.send(&Message::KeyEvent {
                                            vk: 0xA0,
                                            scan: 0x2A,
                                            extended: false,
                                            pressed: true,
                                        });
                                    }
                                    if rshift {
                                        let _ = client.send(&Message::KeyEvent {
                                            vk: 0xA1,
                                            scan: 0x36,
                                            extended: false,
                                            pressed: true,
                                        });
                                    }

                                    active_remote = Some(ActiveRemote {
                                        client_id: cid,
                                        client_name: client.name.clone(),
                                        pointer,
                                    });
                                    batched_dx = 0;
                                    batched_dy = 0;
                                    set_active_screen(&state, &target_name, &clients, Some(cid));
                                    log(
                                        &state,
                                        LogLevel::Info,
                                        format!("Entered client '{}' via {} edge.", target_name, edge.label()),
                                    );
                                    break;
                                }
                            }
                        }
                    }
                }
                RawInputEvent::MouseButton { button, pressed } => {
                    flush_move(
                        &mut active_remote,
                        &mut srv_injector,
                        &mut pending_sent_count,
                        batched_dx,
                        batched_dy,
                    );
                    batched_dx = 0;
                    batched_dy = 0;
                    if let Some(remote) = &active_remote {
                        if let Some(c) = clients.get(&remote.client_id) {
                            if c.send(&Message::MouseButton { button, pressed }) {
                                pending_sent_count += 1;
                            }
                        }
                    }
                }
                RawInputEvent::MouseWheel { dx, dy } => {
                    flush_move(
                        &mut active_remote,
                        &mut srv_injector,
                        &mut pending_sent_count,
                        batched_dx,
                        batched_dy,
                    );
                    batched_dx = 0;
                    batched_dy = 0;
                    if let Some(remote) = &active_remote {
                        if let Some(c) = clients.get(&remote.client_id) {
                            if c.send(&Message::MouseWheel { dx, dy }) {
                                pending_sent_count += 1;
                            }
                        }
                    }
                }
                RawInputEvent::Key {
                    vk,
                    scan,
                    extended,
                    pressed,
                } => {
                    flush_move(
                        &mut active_remote,
                        &mut srv_injector,
                        &mut pending_sent_count,
                        batched_dx,
                        batched_dy,
                    );
                    batched_dx = 0;
                    batched_dy = 0;
                    if let Some(remote) = &active_remote {
                        if let Some(c) = clients.get(&remote.client_id) {
                            if c.send(&Message::KeyEvent {
                                vk,
                                scan,
                                extended,
                                pressed,
                            }) {
                                pending_sent_count += 1;
                            }
                        }
                    }
                }
            }
        }
        flush_move(
            &mut active_remote,
            &mut srv_injector,
            &mut pending_sent_count,
            batched_dx,
            batched_dy,
        );

        if pending_sent_count > 0 && last_stats_flush.elapsed() >= Duration::from_millis(50) {
            if let Ok(mut s) = state.lock() {
                s.packets_sent += pending_sent_count;
            }
            pending_sent_count = 0;
            last_stats_flush = Instant::now();
        }

        // 5. Deferred Alt+Shift read & broadcast (gives Windows ~65ms to finish toggling HKL)
        if let Some(due) = pending_alt_shift_at {
            if Instant::now() >= due {
                pending_alt_shift_at = None;
                let new_hkl = get_active_hkl();
                let new_lang = (new_hkl & 0xFFFF) as u16;
                let seq = lang_guard.next_local_seq_hkl(new_hkl);
                let msg = Message::LanguageSync {
                    lang_id: new_lang,
                    hkl: new_hkl,
                    seq,
                    source: config.screen_name.clone(),
                };
                broadcast_lang(
                    &clients,
                    &msg,
                    None,
                    &state,
                    new_lang,
                    &config.screen_name,
                    true,
                );
                sync_peers_snapshot(
                    &state,
                    &clients,
                    active_remote.as_ref().map(|r| r.client_id),
                );
            }
        }

        // 6. Poll foreground layout changes (handles taskbar / Win+Space / Ctrl+Shift switches too)
        if config.sync_os_layout_changes && last_lang_poll.elapsed() >= Duration::from_millis(120) {
            last_lang_poll = Instant::now();
            let current_hkl = get_active_hkl();
            let current = (current_hkl & 0xFFFF) as u16;
            if let Ok(mut s) = state.lock() {
                s.local_active_lang = current;
            }
            if matches!(
                config.language_sync_mode,
                LanguageSyncMode::Bidirectional | LanguageSyncMode::ServerToClient
            ) && !lang_guard.is_suppressed()
                && current_hkl != lang_guard.last_known_hkl
                && pending_alt_shift_at.is_none()
            {
                let seq = lang_guard.next_local_seq_hkl(current_hkl);
                let msg = Message::LanguageSync {
                    lang_id: current,
                    hkl: current_hkl,
                    seq,
                    source: config.screen_name.clone(),
                };
                broadcast_lang(
                    &clients,
                    &msg,
                    None,
                    &state,
                    current,
                    &config.screen_name,
                    true,
                );
            }
        }

        // 7. Poll server clipboard changes (text, screenshots/images CF_DIB, and video/files CF_HDROP)
        if config.share_clipboard() && last_clip_poll.elapsed() >= Duration::from_millis(300) {
            last_clip_poll = Instant::now();
            let seq = clipboard::sequence_number();
            if seq != last_clip_seq {
                last_clip_seq = seq;
                if !clients.is_empty() {
                    if let Some(content) = clipboard::read_content() {
                        match content {
                            clipboard::ClipboardContent::Text(text) => {
                                let h = clipboard::content_hash(text.as_bytes());
                                if !text.is_empty() && h != last_clip_hash {
                                    last_clip_hash = h;
                                    let msg = Message::ClipboardText {
                                        text,
                                        seq: clip_msg_seq,
                                    };
                                    clip_msg_seq += 1;
                                    for client in clients.values() {
                                        client.send(&msg);
                                    }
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
                                    let writers: Vec<Arc<Mutex<TcpStream>>> =
                                        clients.values().map(|c| Arc::clone(&c.writer)).collect();
                                    let session = Arc::downgrade(&clip_session);
                                    thread::spawn(move || {
                                        for w in writers {
                                            if let Ok(mut guard) = w.lock() {
                                                if session.upgrade().is_some() {
                                                    let _ = write_message(&mut *guard, &msg);
                                                }
                                            }
                                        }
                                    });
                                    if let Ok(mut s) = state.lock() {
                                        s.clipboard_syncs += 1;
                                        s.push_log(
                                            LogLevel::Info,
                                            format!("Sent clipboard image ({} KB) to client(s)", kb),
                                        );
                                    }
                                }
                            }
                            clipboard::ClipboardContent::Files(paths) => {
                                let h = clipboard::files_hash(&paths);
                                if h != last_clip_hash {
                                    last_clip_hash = h;
                                    let count = paths.len();
                                    let transfer_id =
                                        now_ms().wrapping_shl(16) ^ clip_msg_seq;
                                    clip_msg_seq += 1;
                                    let writers: Vec<Arc<Mutex<TcpStream>>> =
                                        clients.values().map(|c| Arc::clone(&c.writer)).collect();
                                    let session = Arc::downgrade(&clip_session);
                                    clipboard::stream_files_async(paths, transfer_id, move |msg| {
                                        let mut any_ok = false;
                                        for w in &writers {
                                            if let Ok(mut guard) = w.lock() {
                                                if session.upgrade().is_some() && write_message(&mut *guard, msg).is_ok() {
                                                    any_ok = true;
                                                }
                                            }
                                        }
                                        any_ok
                                    });
                                    if let Ok(mut s) = state.lock() {
                                        s.clipboard_syncs += 1;
                                        s.push_log(
                                            LogLevel::Info,
                                            format!(
                                                "Streaming {} clipboard file(s) to client(s)...",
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
        }

        // 8. Periodic keep-alive ping (evict dead/half-open client sockets immediately on write error)
        if last_keepalive.elapsed() >= Duration::from_secs(2) {
            last_keepalive = Instant::now();
            let ping = Message::KeepAlive { ts_ms: now_ms() };
            let mut dead_ids: Vec<u64> = Vec::new();
            for (&cid, client) in &clients {
                if !client.send(&ping) {
                    dead_ids.push(cid);
                }
            }
            if !dead_ids.is_empty() {
                for dead_id in dead_ids {
                    if let Some(removed) = clients.remove(&dead_id) {
                        log(
                            &state,
                            LogLevel::Warn,
                            format!("Client '{}' dropped (keep-alive write failed).", removed.name),
                        );
                    }
                    if active_remote.as_ref().is_some_and(|r| r.client_id == dead_id) {
                        active_remote = None;
                        hooks.set_capturing(false);
                        srv_injector.send(InjectAction::ReleaseServerStuckMods);
                        set_active_screen(&state, &config.screen_name, &clients, None);
                    }
                }
                sync_peers_snapshot(
                    &state,
                    &clients,
                    active_remote.as_ref().map(|r| r.client_id),
                );
            }
        }

        // 9. Seamlessly re-attach hooks when Windows switches desktop (Winlogon <-> Default / UAC)
        if last_desktop_poll.elapsed() >= Duration::from_millis(100) {
            last_desktop_poll = Instant::now();
            let active_desk = input_desktop_name();
            if !active_desk.is_empty() && active_desk != current_desktop {
                current_desktop = active_desk.clone();
                let was_capturing = capturing.load(Ordering::SeqCst);
                hooks.stop();
                hooks = start_hooks(HookMode::Server, raw_tx.clone(), Arc::clone(&capturing));
                let _ = srv_injector.reattach();
                if was_capturing {
                    hooks.set_capturing(true);
                }
                log(
                    &state,
                    LogLevel::Info,
                    format!("Switched input desktop -> '{}'", active_desk),
                );
            }
        }

        // Event-driven wait: wakes in <0.1ms on any Raw Input mouse/keyboard event (no 15.6ms sleep lag!)
        if let Ok(ev) = raw_rx.recv_timeout(Duration::from_millis(4)) {
            first_raw = Some(ev);
        }
    }

    // Clean shutdown: release held keys and send immediate TCP FIN so clients reconnect right away!
    for client in clients.values() {
        if active_remote.as_ref().is_some_and(|r| r.client_name == client.name) {
            let _ = client.send(&Message::ReleaseAllKeys);
        }
        client.shutdown();
    }
    clients.clear();
    if active_remote.is_some() {
        srv_injector.send(InjectAction::RestoreCursorCenter);
    }
    hooks.set_capturing(false);
    hooks.stop();
    log(&state, LogLevel::Info, "Server stopped.");
}

fn handle_client_connection(
    id: u64,
    mut stream: TcpStream,
    addr: String,
    server_name: String,
    srv_w: i32,
    srv_h: i32,
    language_only: bool,
    tx: mpsc::Sender<ClientEvent>,
    stop_flag: Arc<AtomicBool>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    if read_magic(&mut stream).is_err() {
        return;
    }

    let hello = match read_message(&mut stream) {
        Ok(m) => m,
        Err(_) => return,
    };

    let (client_name, width, height, installed_langs, active_lang) = match hello {
        Message::Hello {
            version,
            name,
            width,
            height,
            installed_langs,
            active_lang,
        } => {
            if (version >> 8) != (PROTOCOL_VERSION >> 8) {
                let _ = write_message(
                    &mut stream,
                    &Message::HelloAck {
                        accepted: false,
                        language_only,
                        server_name,
                        width: srv_w,
                        height: srv_h,
                        installed_langs: Vec::new(),
                        active_lang: 0,
                        reason: "Protocol version mismatch".to_string(),
                    },
                );
                return;
            }
            (name, width, height, installed_langs, active_lang)
        }
        _ => return,
    };

    let srv_langs: Vec<u16> = language::get_installed_languages()
        .into_iter()
        .map(|l| l.lang_id)
        .collect();
    let srv_active = language::get_active_lang_id();

    if write_magic(&mut stream).is_err() {
        return;
    }
    if write_message(
        &mut stream,
        &Message::HelloAck {
            accepted: true,
            language_only,
            server_name,
            width: srv_w,
            height: srv_h,
            installed_langs: srv_langs,
            active_lang: srv_active,
            reason: String::new(),
        },
    )
    .is_err()
    {
        return;
    }

    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let writer = match stream.try_clone() {
        Ok(w) => Arc::new(Mutex::new(w)),
        Err(_) => return,
    };

    let _ = tx.send(ClientEvent::Connected {
        id,
        name: client_name,
        addr,
        width,
        height,
        installed_langs,
        active_lang,
        writer,
    });

    while !stop_flag.load(Ordering::SeqCst) {
        match read_message(&mut stream) {
            Ok(msg) => {
                if tx.send(ClientEvent::Message { id, msg }).is_err() {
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

    let _ = tx.send(ClientEvent::Disconnected { id });
}

fn broadcast_lang(
    clients: &HashMap<u64, ConnectedClient>,
    msg: &Message,
    exclude_id: Option<u64>,
    state: &Arc<Mutex<EngineSnapshot>>,
    lang_id: u16,
    source: &str,
    applied_ok: bool,
) {
    let mut sent = 0u64;
    for (&cid, client) in clients {
        if exclude_id == Some(cid) {
            continue;
        }
        if client.send(msg) {
            sent += 1;
        }
    }
    if let Ok(mut s) = state.lock() {
        s.local_active_lang = get_active_lang_id();
        s.packets_sent += sent;
        s.record_language_event(source.to_string(), lang_id, applied_ok);
        s.push_log(
            if applied_ok {
                LogLevel::Info
            } else {
                LogLevel::Warn
            },
            format!(
                "Language broadcast [{}] -> {} (0x{:04X}) to {} client(s)",
                source,
                layout_short_code(lang_id),
                lang_id,
                sent
            ),
        );
    }
}

fn sync_peers_snapshot(
    state: &Arc<Mutex<EngineSnapshot>>,
    clients: &HashMap<u64, ConnectedClient>,
    focused_id: Option<u64>,
) {
    if let Ok(mut s) = state.lock() {
        s.peers = clients
            .iter()
            .map(|(&id, c)| PeerInfo {
                name: c.name.clone(),
                addr: c.addr.clone(),
                width: c.width,
                height: c.height,
                active_lang: c.active_lang,
                installed_langs: c.installed_langs.clone(),
                rtt_ms: c.rtt_ms,
                is_focused: focused_id == Some(id),
            })
            .collect();
    }
}

fn set_active_screen(
    state: &Arc<Mutex<EngineSnapshot>>,
    screen_name: &str,
    clients: &HashMap<u64, ConnectedClient>,
    focused_id: Option<u64>,
) {
    if let Ok(mut s) = state.lock() {
        s.active_screen = screen_name.to_string();
        s.peers = clients
            .iter()
            .map(|(&id, c)| PeerInfo {
                name: c.name.clone(),
                addr: c.addr.clone(),
                width: c.width,
                height: c.height,
                active_lang: c.active_lang,
                installed_langs: c.installed_langs.clone(),
                rtt_ms: c.rtt_ms,
                is_focused: focused_id == Some(id),
            })
            .collect();
    }
}

fn log(state: &Arc<Mutex<EngineSnapshot>>, level: LogLevel, msg: impl Into<String>) {
    if let Ok(mut s) = state.lock() {
        s.push_log(level, msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn right_edge_tracks_resolution_changes_without_reconnecting() {
        let mut layout = ScreenLayout::default_pair("SERVER", "CLIENT");
        let hd = ScreenBounds {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let uhd = ScreenBounds {
            width: 3840,
            height: 2160,
            ..hd
        };
        let mut bounds = uhd;
        layout.ensure_server("SERVER", uhd.width, uhd.height);
        assert_eq!(edges_at(bounds, 1919, 540).next(), None);

        assert!(refresh_server_bounds(&mut bounds, hd, &mut layout, "SERVER"));
        let edge = edges_at(bounds, 1919, 540).next().unwrap();
        assert_eq!(edge, Edge::Right);
        assert_eq!(layout.neighbor("SERVER", edge).unwrap().name, "CLIENT");
        assert_eq!(layout.nodes[0].width, 1920);
        assert_eq!(edges_at(bounds, 3839, 540).next(), None);
        assert!(!refresh_server_bounds(&mut bounds, hd, &mut layout, "SERVER"));

        assert!(refresh_server_bounds(&mut bounds, uhd, &mut layout, "SERVER"));
        assert_eq!(edges_at(bounds, 1919, 540).next(), None);
        assert_eq!(edges_at(bounds, 3839, 540).next(), Some(Edge::Right));
        assert_eq!(layout.nodes[0].height, 2160);
        assert_eq!(layout.nodes[1].width, 1920);
    }

    #[test]
    fn moving_the_virtual_origin_updates_all_four_edges() {
        let mut layout = ScreenLayout::default_pair("SERVER", "CLIENT");
        let mut bounds = ScreenBounds {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let moved = ScreenBounds {
            x: -960,
            y: -540,
            ..bounds
        };
        assert!(refresh_server_bounds(
            &mut bounds, moved, &mut layout, "SERVER"
        ));
        assert_eq!(edges_at(bounds, -960, 0).next(), Some(Edge::Left));
        assert_eq!(edges_at(bounds, 959, 0).next(), Some(Edge::Right));
        assert_eq!(edges_at(bounds, 0, -540).next(), Some(Edge::Top));
        assert_eq!(edges_at(bounds, 0, 539).next(), Some(Edge::Bottom));
        assert_eq!(edges_at(bounds, 0, 0).next(), None);
    }
}
