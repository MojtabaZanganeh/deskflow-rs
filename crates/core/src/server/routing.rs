//! Own the routing decision and Windows capture together. The engine invokes
//! these transitions serially, including when a peer is replaced or disappears.
use super::*;

pub(super) struct InputRouter {
    pub(super) active: Option<ActiveRemote>,
    pub(super) returning: bool,
    hooks: HookHandle,
    injector: InputInjector,
    tx: mpsc::Sender<RawInputEvent>,
    last_start: Instant,
}

impl InputRouter {
    pub(super) fn new(tx: mpsc::Sender<RawInputEvent>) -> Self {
        Self {
            active: None,
            returning: false,
            hooks: start_hooks(HookMode::Server, tx.clone()),
            injector: InputInjector::new().0,
            tx,
            last_start: Instant::now(),
        }
    }

    pub(super) fn refresh_desktop(&mut self, state: &Arc<Mutex<EngineSnapshot>>) -> bool {
        let desktop = input_desktop_name();
        if !self.hooks.needs_restart(&desktop)
            || (!self.hooks.ready() && self.last_start.elapsed() < Duration::from_secs(1))
        {
            return true;
        }
        let previously_ready = self.hooks.ready();
        self.hooks.stop();
        self.hooks = start_hooks(HookMode::Server, self.tx.clone());
        self.last_start = Instant::now();
        self.injector.reattach();
        if self.hooks.ready() {
            log(state, LogLevel::Info, format!("Input hooks attached to '{desktop}'."));
        } else if previously_ready {
            log(state, LogLevel::Warn, "Input hooks unavailable. Retrying automatically.");
        }
        self.active.is_none() || self.hooks.set_capturing(true)
    }

    pub(super) fn enter(
        &mut self, remote: ActiveRemote, clients: &HashMap<u64, ConnectedClient>,
        active_lang: u16, state: &Arc<Mutex<EngineSnapshot>>, bounds: ScreenBounds, inset: i32,
    ) -> bool {
        let Some(client) = clients.get(&remote.client_id) else { return false };
        if self.returning || self.active.is_some() || !self.hooks.set_capturing(true) {
            return false;
        }
        let (norm_x, norm_y) = remote.pointer.coords();
        if !client.send(&Message::ScreenEnter { norm_x, norm_y, active_lang }) {
            self.restore(remote.pointer.forced_return(bounds, inset));
            return false;
        }
        self.injector.send(InjectAction::ReleaseServerStuckMods);
        let (left, right) = held_shift_keys();
        for (held, vk, scan) in [(left, 0xA0, 0x2A), (right, 0xA1, 0x36)] {
            if held {
                client.send(&Message::KeyEvent { vk, scan, extended: false, pressed: true });
            }
        }
        set_active_screen(state, &client.name, clients, Some(remote.client_id));
        self.active = Some(remote);
        true
    }

    fn restore(&mut self, (x, y): (i32, i32)) {
        if !self.hooks.return_at(x, y) {
            self.injector.send(InjectAction::SetCursorPos { x, y });
            self.injector.flush();
        }
        self.injector.send(InjectAction::ReleaseServerStuckMods);
        // Drain old edge samples through a queue marker, never a time-based lockout.
        self.returning = self.tx.send(RawInputEvent::LocalReturnComplete).is_ok();
    }

    pub(super) fn leave(
        &mut self, at: Option<(i32, i32)>, bounds: ScreenBounds, config: &AppConfig,
        clients: &HashMap<u64, ConnectedClient>, state: &Arc<Mutex<EngineSnapshot>>,
    ) {
        let Some(mut remote) = self.active.take() else { return };
        let back = at.unwrap_or_else(|| remote.pointer.forced_return(bounds, config.edge_deadzone_px));
        if let Some(client) = clients.get(&remote.client_id) {
            if let Some((norm_x, norm_y)) = remote.pointer.take_move() {
                client.send(&Message::MouseMoveAbs { norm_x, norm_y });
            }
            client.send(&Message::ReleaseAllKeys);
            client.send(&Message::ScreenLeave);
        }
        self.restore(back);
        set_active_screen(state, &config.screen_name, clients, None);
        log(state, LogLevel::Info, format!("Left client '{}' -> server at {back:?}.", remote.client_name));
    }
}
