use std::collections::HashMap;
use std::io;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use deskflow_rs_protocol::codec::{read_magic, write_magic};
use deskflow_rs_protocol::{
    read_message, write_message, AppConfig, AppRole, LanguageSyncMode, Message, ScreenLayout,
    PROTOCOL_VERSION,
};

use crate::clipboard;
use crate::transport::{prepare_handshake, PeerWriter, HEARTBEAT, PEER_TIMEOUT};
use crate::events::{EngineCommand, EngineSnapshot, LogLevel, PeerInfo, RunState};
use crate::language::{self, accept_sequence, get_active_hkl, layout_short_code, sends, LanguageGuard};
use crate::win_input::{
    held_shift_keys, input_desktop_name, start_hooks,
    virtual_screen_bounds, HookHandle, HookMode, InjectAction, InputInjector, RawInputEvent,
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
    last_ack: Instant,
    last_language_seq: u64,
    writer: Arc<PeerWriter>,
}

impl ConnectedClient {
    fn send(&self, msg: &Message) -> bool {
        self.writer.send(msg)
    }

    fn shutdown(&self) {
        self.writer.shutdown();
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
mod routing;
#[cfg(all(windows, test))]
mod windows_test;
use pointer::{edges_at, hook_pixel, RemotePointer};

enum ClientEvent {
    Connected {
        id: u64,
        name: String,
        addr: String,
        width: i32,
        height: i32,
        installed_langs: Vec<u16>,
        active_lang: u16,
        writer: Arc<PeerWriter>,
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
    let mut router = routing::InputRouter::new(raw_tx);

    let (client_tx, client_rx) = mpsc::sync_channel::<ClientEvent>(128);
    let mut next_client_id: u64 = 1;
    let mut clients: HashMap<u64, ConnectedClient> = HashMap::new();
    let mut paused = false;
    let mut mouse_speed = config.client_mouse_speed.clamp(0.25, 3.0);

    let mut lang_guard = LanguageGuard::new_with_hkl(get_active_hkl());
    let mut last_keepalive = Instant::now();
    let mut last_clip_poll = Instant::now();
    let mut last_clip_seq = clipboard::sequence_number();
    let mut last_clip_hash: u64 = 0;
    let mut clip_msg_seq: u64 = 1;
    let mut clip_file_rx = clipboard::FileReceiver::new();
    let mut clip_session = Arc::new(());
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
                    for client in clients.values() {
                        layout.ensure_client(&client.name, client.width, client.height);
                    }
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
                        router.leave(None, bounds, &config, &clients, &state);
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
                    router.leave(None, bounds, &config, &clients, &state);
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
                    lang_guard.reconfigure(sends(mode, AppRole::Server));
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
                    if paused {
                        router.leave(None, bounds, &config, &clients, &state);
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
                    lang_guard.request(lang_id, 0, config.screen_name.clone(), true);
                }
                EngineCommand::CycleLanguage => {
                    lang_guard.cycle(&state, config.screen_name.clone(), true);
                }
            }
        }

        // 3. Process client network events
        // Always give the input queue and timers a turn during a file transfer.
        for ev in client_rx.try_iter().take(64) {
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
                    // Handshakes run concurrently. An older one may finish after a reconnect.
                    let stale_ids: Vec<u64> = clients
                        .iter()
                        .filter(|(_, c)| c.name.eq_ignore_ascii_case(&name))
                        .map(|(&cid, _)| cid)
                        .collect();
                    if stale_ids.iter().any(|&old_id| old_id > id) {
                        writer.shutdown();
                        continue;
                    }
                    layout.ensure_client(&name, width, height);
                    for old_id in stale_ids {
                        if let Some(old) = clients.remove(&old_id) {
                            old.shutdown();
                        }
                        if router.active.as_ref().is_some_and(|r| r.client_id == old_id) {
                            router.leave(None, bounds, &config, &clients, &state);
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
                            last_ack: Instant::now(),
                            last_language_seq: 0,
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
                    if sends(config.language_sync_mode, AppRole::Server) {
                        lang_guard.announce();
                    }
                    sync_peers_snapshot(&state, &clients, router.active.as_ref().map(|r| r.client_id));
                }
                ClientEvent::Message { id, msg } => {
                    // A new connection for this screen can supersede a still-draining reader.
                    if !clients.contains_key(&id) {
                        continue;
                    }
                    if let Ok(mut s) = state.lock() {
                        s.packets_recv += 1;
                    }
                    match msg {
                        Message::KeepAliveAck { ts_ms } => {
                            let rtt = now_ms().saturating_sub(ts_ms);
                            if let Some(c) = clients.get_mut(&id) {
                                c.rtt_ms = Some(rtt);
                                c.last_ack = Instant::now();
                            }
                            sync_peers_snapshot(
                                &state,
                                &clients,
                                router.active.as_ref().map(|r| r.client_id),
                            );
                        }
                        Message::LanguageSync { lang_id, hkl, seq, .. } => {
                            let Some(client) = clients.get_mut(&id) else { continue };
                            if !sends(config.language_sync_mode, AppRole::Client)
                                || lang_id == 0
                                || !accept_sequence(&mut client.last_language_seq, seq)
                            {
                                continue;
                            }
                            client.active_lang = lang_id;
                            let source = client.name.clone();
                            let from_active = router.active.as_ref().is_some_and(|r| r.client_id == id);
                            if config.language_sync_mode != LanguageSyncMode::Bidirectional
                                || config.sync_server_when_on_client || !from_active
                            {
                                lang_guard.request(lang_id, hkl, source.clone(), false);
                            }
                            if config.language_sync_mode == LanguageSyncMode::Bidirectional {
                                // The server serializes all origins on one outbound sequence. Echo
                                // the exact layout to the sender too, to order simultaneous edits.
                                let relay = lang_guard.packet(lang_id, hkl, source);
                                let sent = clients.values().filter(|c| c.send(&relay)).count();
                                if let Ok(mut s) = state.lock() {
                                    s.packets_sent += sent as u64;
                                }
                            }
                            sync_peers_snapshot(&state, &clients, router.active.as_ref().map(|r| r.client_id));
                        }
                        Message::ForceCycleLanguage { seq, .. } => {
                            if let Some(client) = clients.get_mut(&id) {
                                if sends(config.language_sync_mode, AppRole::Client)
                                    && accept_sequence(&mut client.last_language_seq, seq)
                                {
                                    lang_guard.cycle(&state, client.name.clone(), false);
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
                                router.active.as_ref().map(|r| r.client_id),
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
                                let writers: Vec<Arc<PeerWriter>> = clients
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
                                            w.send_clipboard(&relay, &session);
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
                        removed.shutdown();
                        log(
                            &state,
                            LogLevel::Warn,
                            format!("Client '{}' disconnected.", removed.name),
                        );
                    }
                    if router.active.as_ref().is_some_and(|r| r.client_id == id) {
                        router.leave(None, bounds, &config, &clients, &state);
                    }
                    sync_peers_snapshot(
                        &state,
                        &clients,
                        router.active.as_ref().map(|r| r.client_id),
                    );
                }
            }
        }

        // Test every delta in order. Only coalesce the outgoing absolute moves:
        // averaging a crossing and a reversal would lose the screen transition.
        let flush_move = |active: &mut Option<ActiveRemote>, sent: &mut u64| {
            if let Some(remote) = active {
                if let Some((norm_x, norm_y)) = remote.pointer.take_move() {
                    if let Some(c) = clients.get(&remote.client_id) {
                        if c.send(&Message::MouseMoveAbs { norm_x, norm_y }) {
                            *sent += 1;
                        }
                    }
                }
            }
        };


        // Bound a batch so sustained high-rate input cannot starve the watchdog,
        // desktop changes or language observations.
        for _ in 0..256 {
            let Some(ev) = first_raw.take().or_else(|| raw_rx.try_recv().ok()) else { break };
            match ev {
                RawInputEvent::EmergencyReturn => {
                    router.leave(None, bounds, &config, &clients, &state);
                }
                RawInputEvent::TogglePause => {
                    paused = !paused;
                    if paused {
                        router.leave(None, bounds, &config, &clients, &state);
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
                RawInputEvent::AltShiftTriggered | RawInputEvent::CtrlShiftTriggered => {
                    // While captured, the original keys already go to the client. Only that
                    // machine knows which layout Windows actually selected after the chord.
                    if router.active.is_none() && config.detect_alt_shift_chord
                        && sends(config.language_sync_mode, AppRole::Server)
                    {
                        lang_guard.chord();
                    }
                }
                RawInputEvent::MouseDelta { dx, dy } => {
                    let back = router.active.as_mut().and_then(|remote| {
                        remote.pointer.advance(dx, dy, mouse_speed, bounds, config.edge_deadzone_px)
                    });
                    if back.is_some() {
                        router.leave(back, bounds, &config, &clients, &state);
                    }
                }
                RawInputEvent::LocalReturnComplete => router.returning = false,
                RawInputEvent::MousePosition { x, y } => {
                    if paused || config.language_only || router.returning || router.active.is_some() || clients.is_empty() {
                        continue;
                    }
                    let (x, y) = hook_pixel(bounds, x, y);
                    for edge in edges_at(bounds, x, y) {
                        let Some(node) = layout.neighbor_matching(&config.screen_name, edge, |n| {
                            clients.values().any(|c| c.name.eq_ignore_ascii_case(&n.name))
                        }) else { continue };
                        let Some((&client_id, client)) = clients.iter()
                            .find(|(_, c)| c.name.eq_ignore_ascii_case(&node.name)) else { continue };
                        let remote = ActiveRemote {
                            client_id,
                            client_name: client.name.clone(),
                            pointer: RemotePointer::enter(edge, bounds, x, y, client.width, client.height),
                        };
                        let lang = if sends(config.language_sync_mode, AppRole::Server) {
                            lang_guard.active_lang()
                        } else { 0 };
                        if router.enter(remote, &clients, lang, &state, bounds, config.edge_deadzone_px) {
                            log(&state, LogLevel::Info, format!(
                                "Entered client '{}' via {} edge at ({x}, {y}).", client.name, edge.label()
                            ));
                        } else {
                            log(&state, LogLevel::Warn, "Could not capture server pointer. Keeping control local.");
                        }
                        break;
                    }
                }
                RawInputEvent::MouseButton { button, pressed } => {
                    flush_move(&mut router.active, &mut pending_sent_count);
                    if let Some(remote) = &router.active {
                        if let Some(c) = clients.get(&remote.client_id) {
                            if c.send(&Message::MouseButton { button, pressed }) {
                                pending_sent_count += 1;
                            }
                        }
                    }
                }
                RawInputEvent::MouseWheel { dx, dy } => {
                    flush_move(&mut router.active, &mut pending_sent_count);
                    if let Some(remote) = &router.active {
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
                    flush_move(&mut router.active, &mut pending_sent_count);
                    if let Some(remote) = &router.active {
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
        flush_move(&mut router.active, &mut pending_sent_count);

        if pending_sent_count > 0 && last_stats_flush.elapsed() >= Duration::from_millis(50) {
            if let Ok(mut s) = state.lock() {
                s.packets_sent += pending_sent_count;
            }
            pending_sent_count = 0;
            last_stats_flush = Instant::now();
        }

        // Poll and verify language changes without blocking pointer delivery.
        let watch_os = router.active.is_none()
            || config.language_sync_mode != LanguageSyncMode::Bidirectional;
        if let Some(msg) = lang_guard.tick(&config, &state, watch_os) {
            let sent = clients.values().filter(|c| c.send(&msg)).count();
            if let Ok(mut s) = state.lock() {
                s.packets_sent += sent as u64;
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
                                    let writers: Vec<Arc<PeerWriter>> =
                                        clients.values().map(|c| Arc::clone(&c.writer)).collect();
                                    let session = Arc::downgrade(&clip_session);
                                    thread::spawn(move || {
                                        for w in writers {
                                            w.send_clipboard(&msg, &session);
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
                                    let writers: Vec<Arc<PeerWriter>> =
                                        clients.values().map(|c| Arc::clone(&c.writer)).collect();
                                    let session = Arc::downgrade(&clip_session);
                                    clipboard::stream_files_async(paths, transfer_id, move |msg| {
                                        let mut any_ok = false;
                                        for w in &writers {
                                            any_ok |= w.send_clipboard(msg, &session);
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

        // A successful local TCP write does not mean the client is still processing input.
        if last_keepalive.elapsed() >= HEARTBEAT {
            last_keepalive = Instant::now();
            let ping = Message::KeepAlive { ts_ms: now_ms() };
            let mut dead_ids: Vec<u64> = Vec::new();
            for (&cid, client) in &clients {
                if client.last_ack.elapsed() >= PEER_TIMEOUT || !client.send(&ping) {
                    dead_ids.push(cid);
                }
            }
            if !dead_ids.is_empty() {
                for dead_id in dead_ids {
                    if let Some(removed) = clients.remove(&dead_id) {
                        removed.shutdown();
                        log(
                            &state,
                            LogLevel::Warn,
                            format!("Client '{}' dropped (keep-alive expired or send failed).", removed.name),
                        );
                    }
                    if router.active.as_ref().is_some_and(|r| r.client_id == dead_id) {
                        router.leave(None, bounds, &config, &clients, &state);
                    }
                }
                sync_peers_snapshot(
                    &state,
                    &clients,
                    router.active.as_ref().map(|r| r.client_id),
                );
            }
        }

        if last_desktop_poll.elapsed() >= Duration::from_millis(100) {
            last_desktop_poll = Instant::now();
            if !router.refresh_desktop(&state) {
                router.leave(None, bounds, &config, &clients, &state);
            }
        }

        if let Ok(ev) = raw_rx.recv_timeout(Duration::from_millis(4)) {
            first_raw = Some(ev);
        }
    }

    router.leave(None, bounds, &config, &clients, &state);
    for client in clients.values() {
        client.shutdown();
    }
    drop(router);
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
    tx: mpsc::SyncSender<ClientEvent>,
    stop_flag: Arc<AtomicBool>,
) {
    if prepare_handshake(&stream).is_err() || read_magic(&mut stream).is_err() {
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
                if write_magic(&mut stream).is_err() {
                    return;
                }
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

    let writer = match PeerWriter::start(&stream) {
        Ok(w) => w,
        Err(_) => return,
    };

    if tx.send(ClientEvent::Connected {
        id,
        name: client_name,
        addr,
        width,
        height,
        installed_langs,
        active_lang,
        writer,
    }).is_err() {
        return;
    }

    while !stop_flag.load(Ordering::SeqCst) {
        match read_message(&mut stream) {
            Ok(msg) => {
                if tx.send(ClientEvent::Message { id, msg }).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }

    let _ = tx.send(ClientEvent::Disconnected { id });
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
    use deskflow_rs_protocol::Edge;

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
