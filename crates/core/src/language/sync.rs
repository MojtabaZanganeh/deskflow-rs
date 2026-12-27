//! Both ends use the same state machine. A hotkey is a reason to sample sooner,
//! not a prediction of what the local Windows language switcher will do.
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use deskflow_rs_protocol::{AppConfig, AppRole, LanguageSyncMode, Message};

use super::{next_language_id, platform, Sample};
use crate::events::{EngineSnapshot, LogLevel};

const IDLE: Duration = Duration::from_millis(70);
const FAST: Duration = Duration::from_millis(15);
const VERIFY: Duration = Duration::from_millis(120);
const MAX_APPLY: Duration = Duration::from_millis(1600);

pub(crate) fn sends(mode: LanguageSyncMode, role: AppRole) -> bool {
    matches!(
        (mode, role),
        (LanguageSyncMode::Bidirectional, _)
            | (LanguageSyncMode::ServerToClient, AppRole::Server)
            | (LanguageSyncMode::ClientToServer, AppRole::Client)
    )
}

// Sequence numbers are scoped to a TCP connection. Zero denotes an unsequenced
// legacy message and never moves the watermark backwards.
pub(crate) fn accept_sequence(last: &mut u64, seq: u64) -> bool {
    if seq == 0 {
        return true;
    }
    if seq <= *last {
        return false;
    }
    *last = seq;
    true
}

#[derive(Debug)]
struct Pending {
    lang: u16,
    hint: u64,
    source: String,
    local: bool,
    expires: Instant,
    retry: Instant,
    attempts: u8,
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Wait,
    Apply { target: u64, pulse: bool },
    Observed,
    Completed { source: String, lang: u16, local: bool, ok: bool },
}

#[derive(Debug)]
pub struct LanguageGuard {
    known: u64,
    candidate: Option<u64>,
    last_published: Option<u64>,
    next_seq: u64,
    pending: Option<Pending>,
    announce: bool,
    mode_from_server: bool,
    chord_until: Instant,
    next_poll: Instant,
    reading: Option<Receiver<Sample>>,
    desktop: String,
}

impl LanguageGuard {
    pub fn new(initial_lang: u16) -> Self {
        Self::new_with_hkl(initial_lang as u64)
    }

    pub fn new_with_hkl(initial_hkl: u64) -> Self {
        let now = Instant::now();
        Self {
            known: initial_hkl,
            candidate: None,
            last_published: None,
            next_seq: 1,
            pending: None,
            announce: false,
            mode_from_server: false,
            chord_until: now,
            next_poll: now,
            reading: None,
            desktop: String::new(),
        }
    }

    pub(crate) fn active_lang(&self) -> u16 {
        if self.pending.is_some() || self.candidate.is_some() || self.chord_until > Instant::now() {
            return 0;
        }
        self.known as u16
    }

    // Invalidate any sample taken before a new command, reconnect or hotkey.
    fn refresh(&mut self) {
        self.candidate = None;
        self.reading = None;
        self.next_poll = Instant::now();
    }

    // Client option updates carry the locally saved direction, which can differ
    // from the direction negotiated for this connection.
    pub(crate) fn set_mode_from_settings(&mut self, config: &mut AppConfig, mode: LanguageSyncMode) -> bool {
        !self.mode_from_server && self.change_mode(config, mode)
    }

    pub(crate) fn set_mode_from_server(&mut self, config: &mut AppConfig, mode: LanguageSyncMode) -> bool {
        let first = !self.mode_from_server;
        self.mode_from_server = true;
        let changed = self.change_mode(config, mode);
        // A fresh session needs a client snapshot even when reconnecting to the
        // same mode. Subsequent frames can just be input sharing toggles.
        if first && !changed && mode == LanguageSyncMode::ClientToServer {
            self.announce();
        }
        changed
    }

    fn change_mode(&mut self, config: &mut AppConfig, mode: LanguageSyncMode) -> bool {
        if config.language_sync_mode == mode {
            return false;
        }
        config.language_sync_mode = mode;
        self.reconfigure(match config.role {
            AppRole::Server => sends(mode, AppRole::Server),
            AppRole::Client => mode == LanguageSyncMode::ClientToServer,
        });
        true
    }

    fn reconfigure(&mut self, announce: bool) {
        self.pending = None;
        self.last_published = None;
        self.announce = announce;
        self.chord_until = Instant::now();
        self.refresh();
    }

    pub(crate) fn announce(&mut self) {
        self.announce = true;
        self.refresh();
    }

    pub(crate) fn chord(&mut self) {
        // Physical input takes precedence over a still-unconfirmed request.
        self.pending = None;
        self.chord_until = Instant::now() + Duration::from_millis(600);
        self.refresh();
    }

    pub(crate) fn request(&mut self, lang: u16, hint: u64, source: String, local: bool) {
        if lang == 0 {
            return;
        }
        self.refresh();
        let now = Instant::now();
        self.chord_until = now;
        self.pending = Some(Pending {
            lang,
            hint,
            source,
            local,
            expires: now + MAX_APPLY,
            retry: now,
            attempts: 0,
        });
    }

    pub(crate) fn cycle(&mut self, state: &Mutex<EngineSnapshot>, source: String, local: bool) {
        let current = self.pending.as_ref().map_or(self.known as u16, |p| p.lang);
        let next = state.lock().ok().and_then(|s| next_language_id(&s.local_languages, current));
        if let Some(next) = next {
            self.request(next, 0, source, local);
        }
    }

    pub(crate) fn from_server(&mut self, lang: u16, hint: u64, source: String, own: &str) {
        // A delayed acknowledgement must never undo the user's next shortcut.
        // If a different server update crossed ours, its pending write needs
        // to be superseded by the server's final ordered acknowledgement.
        if source == own && self.last_published.is_some()
            && (self.last_published != Some(hint)
                || self.chord_until > Instant::now()
                || self.candidate.is_some()
                || self.pending.as_ref().is_some_and(|p| p.local)
                || (self.pending.is_none() && self.known == hint))
        {
            return;
        }
        self.request(lang, hint, source, false);
    }

    pub(crate) fn enter(&mut self, lang: u16, server: &str) {
        // ScreenEnter only carries LANGID. Never replace a full HKL request with
        // its lossy 16-bit equivalent, or undo an in-flight local chord.
        if self.pending.is_none() && self.chord_until <= Instant::now()
            && self.candidate.is_none() && lang != 0 && lang != self.known as u16
        {
            self.request(lang, 0, server.into(), false);
        }
    }

    pub(crate) fn packet(&mut self, lang_id: u16, hkl: u64, source: String) -> Message {
        // A broadcast (including a client relay) already supplies the joining
        // peer's snapshot. A delayed server fallback must not undo that layout.
        self.announce = false;
        let seq = self.next_seq;
        self.next_seq += 1;
        Message::LanguageSync { lang_id, hkl, seq, source }
    }

    fn observe(&mut self, now: Instant, sample: &Sample, watch_os: bool, fallback: bool) -> Action {
        let active = sample.active;
        if active == 0 {
            self.candidate = None;
            return Action::Wait;
        }
        if !self.desktop.is_empty() && self.desktop != sample.desktop {
            // After an input desktop switch a previously issued request must be
            // checked again against the new foreground application.
            self.candidate = None;
            if let Some(p) = &mut self.pending {
                p.retry = now;
                p.expires = now + MAX_APPLY;
                p.attempts = 0;
            }
        }
        self.desktop.clone_from(&sample.desktop);
        if let Some(p) = &mut self.pending {
            let ok = sample.target == Some(active);
            if ok || now >= p.expires || (p.attempts >= 4 && now >= p.retry) {
                // Commit only what we read back. Intermediate HKLs, e.g. the result
                // of a fallback chord, must never be published as local changes.
                self.known = active;
                let p = self.pending.take().unwrap();
                return Action::Completed { source: p.source, lang: p.lang, local: p.local, ok };
            }
            if now >= p.retry {
                if let Some(target) = sample.target {
                    // At most one relative switch. Finish with an absolute retry
                    // in case the pulse selected an intermediate layout.
                    let pulse = fallback && p.attempts == 2;
                    p.attempts += 1;
                    p.retry = now + VERIFY;
                    return Action::Apply { target, pulse };
                }
            }
            return Action::Wait;
        }
        let changed = self.known != active;
        let chord = now < self.chord_until;
        if self.announce && (!chord || changed) {
            self.announce = false;
        } else if !changed {
            self.candidate = None;
            return Action::Wait;
        } else if !chord && !watch_os {
            self.known = active;
            self.candidate = None;
            return Action::Wait;
        } else if !chord && self.candidate != Some(active) {
            // Ignore transient layouts while focus moves between windows.
            self.candidate = Some(active);
            return Action::Wait;
        }
        self.known = active;
        self.candidate = None;
        self.chord_until = now;
        Action::Observed
    }

    // Queries and writes run on a clean, input-desktop-bound thread. The mouse
    // and network loops only enqueue work or collect an already available reply.
    pub(crate) fn tick(
        &mut self,
        config: &AppConfig,
        state: &Mutex<EngineSnapshot>,
    ) -> Option<Message> {
        let now = Instant::now();
        let Some(rx) = &self.reading else {
            if now >= self.next_poll {
                self.next_poll = now + IDLE;
                self.reading = platform::sample(self.pending.as_ref().map(|p| (p.lang, p.hint)));
            }
            return None;
        };
        let sample = match rx.try_recv() {
            Ok(sample) => sample,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                self.reading = None;
                return None;
            }
        };
        self.reading = None;
        let action = self.observe(
            now,
            &sample,
            config.sync_os_layout_changes,
            config.fallback_hotkey_pulse,
        );
        let fast = self.chord_until > now || self.pending.is_some() || self.candidate.is_some();
        self.next_poll = now + if fast { FAST } else { IDLE };
        let can_send = sends(config.language_sync_mode, config.role);
        let event = match action {
            Action::Apply { target, pulse } => {
                platform::request_layout(&sample, target, pulse);
                None
            }
            Action::Observed if can_send => Some((config.screen_name.clone(), self.known as u16, true, true)),
            Action::Completed { source, lang, local, ok } => Some((source, lang, local, ok)),
            _ => None,
        };
        if let Ok(mut s) = state.lock() {
            if self.known != 0 {
                s.local_active_lang = self.known as u16;
            }
            if let Some((source, lang, _, ok)) = &event {
                s.record_language_event(source.clone(), *lang, *ok);
                if !*ok {
                    s.push_log(LogLevel::Warn, format!(
                        "Could not verify language {lang:#06x} from {source}. Foreground HKL {:#010x}",
                        self.known as u32
                    ));
                }
            }
        }
        let (source, _, local, ok) = event?;
        if local && ok && can_send {
            self.last_published = Some(self.known);
            Some(self.packet(self.known as u16, self.known, source))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::language::{resolve_layout, LanguageInfo};
    use std::sync::mpsc;

    const EN: u64 = 67_699_721;
    const FA: u64 = 69_796_905;
    const FAS: u64 = 18_446_744_073_444_918_313;

    fn sample(active: u64, target: Option<u64>) -> Sample {
        Sample { active, target, desktop: "Default".into() }
    }

    // Feed deterministic worker replies to the actual tick path. No OS calls, real
    // key presses, live desktops or sleeps are needed to exercise either role.
    fn deliver(guard: &mut LanguageGuard, config: &AppConfig, active: u64, target: Option<u64>) -> Option<Message> {
        let (tx, rx) = mpsc::channel();
        tx.send(sample(active, target)).unwrap();
        guard.reading = Some(rx);
        guard.tick(config, &Mutex::new(EngineSnapshot::default()))
    }

    #[test]
    fn exact_persian_variants_survive_sign_extension_and_peer_remapping() {
        let layouts = [FA, FAS, EN].map(LanguageInfo::from_hkl);
        for active in [EN, FA, FAS] {
            assert_eq!(resolve_layout(&layouts, active, 0x0429, FA), Some(FA));
            assert_eq!(resolve_layout(&layouts, active, 0x0429, FAS), Some(FAS));
            assert_eq!(resolve_layout(&layouts, active, 0x0429, FAS as u32 as u64), Some(FAS));
            assert_eq!(resolve_layout(&layouts, active, 0x0429, 0xf123_0429), Some(FAS));
            assert_eq!(resolve_layout(&layouts, active, 0x0407, 0), None);
        }
        assert_eq!(resolve_layout(&layouts, FAS, 0x0429, 0), Some(FAS));
        assert_eq!(resolve_layout(&layouts[..1], FA, 0x0429, FAS), Some(FA));
    }

    #[test]
    fn delayed_windows_chord_is_observed_once_without_predicting_a_toggle() {
        let mut guard = LanguageGuard::new_with_hkl(EN);
        guard.chord();
        let now = Instant::now();
        for delay in [0, 60, 130] {
            let time = now + Duration::from_millis(delay);
            assert_eq!(guard.observe(time, &sample(EN, None), false, false), Action::Wait);
        }
        let time = now + Duration::from_millis(175);
        assert_eq!(guard.observe(time, &sample(FAS, None), false, false), Action::Observed);
        assert_eq!(guard.observe(time + IDLE, &sample(FAS, None), true, false), Action::Wait);
    }

    #[test]
    fn polling_reaches_synthetic_shortcuts_and_ignores_transient_focus_changes() {
        let mut guard = LanguageGuard::new_with_hkl(FA);
        let now = Instant::now();
        for active in [0, EN, FA, FAS, 0, FAS] {
            assert_eq!(guard.observe(now, &sample(active, None), true, false), Action::Wait);
        }
        assert_eq!(guard.observe(now + FAST, &sample(FAS, None), true, false), Action::Observed);
        assert_eq!(guard.known, FAS);
        assert_eq!(guard.observe(now + IDLE, &sample(FAS, None), true, false), Action::Wait);
    }

    #[test]
    fn verification_stops_echo_but_allows_an_immediate_reversal() {
        let config = AppConfig { role: AppRole::Client, language_only: true, ..AppConfig::default() };
        let mut guard = LanguageGuard::new_with_hkl(EN);
        guard.request(0x0429, FA, "server".into(), false);
        assert!(deliver(&mut guard, &config, FA, Some(FA)).is_none());
        assert!(deliver(&mut guard, &config, FA, None).is_none());
        guard.chord();
        assert!(matches!(deliver(&mut guard, &config, EN, None), Some(Message::LanguageSync {
            lang_id: 0x0409, hkl: EN, seq: 1, ..
        })));
    }

    #[test]
    fn retries_are_bounded_and_an_intermediate_layout_is_never_rebroadcast() {
        let mut guard = LanguageGuard::new_with_hkl(EN);
        guard.request(0x0429, FAS, "client".into(), false);
        let mut now = Instant::now();
        for (active, pulse) in [(EN, false), (EN, false), (EN, true), (FA, false)] {
            let observed = sample(active, Some(FAS));
            assert_eq!(guard.observe(now, &observed, true, true), Action::Apply { target: FAS, pulse });
            assert_eq!(guard.observe(now + FAST, &observed, true, true), Action::Wait);
            now += VERIFY;
        }
        assert_eq!(guard.observe(now, &sample(FA, Some(FAS)), true, true), Action::Completed {
            source: "client".into(), lang: 0x0429, local: false, ok: false,
        });
        assert_eq!(guard.observe(now + FAST, &sample(FA, None), true, true), Action::Wait);
        assert_eq!(guard.known, FA);
    }

    #[test]
    fn newer_commands_and_shortcuts_supersede_old_work() {
        let mut guard = LanguageGuard::new_with_hkl(EN);
        guard.request(0x0429, FA, "client".into(), false);
        let (tx, rx) = mpsc::channel();
        guard.reading = Some(rx);
        guard.request(0x0429, FAS, "client".into(), false);
        assert!(tx.send(sample(FA, Some(FA))).is_err());
        guard.enter(0x0429, "server");
        assert_eq!(guard.pending.as_ref().unwrap().hint, FAS);
        guard.chord();
        assert!(guard.pending.is_none());
        assert_eq!(guard.active_lang(), 0);
    }

    #[test]
    fn previous_desktop_does_not_consume_retries_on_the_new_desktop() {
        let mut guard = LanguageGuard::new_with_hkl(EN);
        guard.request(0x0429, FA, "client".into(), false);
        let now = Instant::now();
        let mut locked = sample(EN, Some(FA));
        locked.desktop = "Winlogon".into();
        let apply = Action::Apply { target: FA, pulse: false };
        assert_eq!(guard.observe(now, &locked, true, false), apply);
        let unlocked = now + Duration::from_secs(10);
        assert_eq!(guard.observe(unlocked, &sample(EN, Some(FA)), true, false), apply);
        assert!(matches!(guard.observe(unlocked + FAST, &sample(FA, Some(FA)), true, false),
            Action::Completed { ok: true, .. }));
    }

    #[test]
    fn unavailable_layout_times_out_without_fabricating_english_or_pulsing() {
        let mut guard = LanguageGuard::new_with_hkl(FAS);
        guard.request(0x0407, 0, "server".into(), false);
        let now = Instant::now();
        assert_eq!(guard.observe(now, &sample(0, None), true, true), Action::Wait);
        assert_eq!(guard.observe(now, &sample(FAS, None), true, true), Action::Wait);
        assert!(matches!(guard.observe(now + MAX_APPLY, &sample(FAS, None), true, true),
            Action::Completed { ok: false, .. }));
        assert_eq!(guard.known, FAS);
    }

    #[test]
    fn direction_and_language_only_apply_to_both_commands_and_reconnects() {
        use LanguageSyncMode::*;
        for (mode, server, client) in [
            (Disabled, false, false), (ServerToClient, true, false),
            (ClientToServer, false, true), (Bidirectional, true, true),
        ] {
            for (role, allowed) in [(AppRole::Server, server), (AppRole::Client, client)] {
                for language_only in [true, false] {
                    let config = AppConfig {
                        role, language_only, language_sync_mode: mode, ..AppConfig::default()
                    };
                    let mut guard = LanguageGuard::new_with_hkl(FA);
                    guard.announce();
                    assert!(deliver(&mut guard, &config, 0, None).is_none());
                    assert_eq!(deliver(&mut guard, &config, FA, None).is_some(), allowed);
                    guard.request(0x0409, EN, "local".into(), true);
                    assert_eq!(deliver(&mut guard, &config, EN, Some(EN)).is_some(), allowed);
                    guard.reconfigure(false);
                    assert!(deliver(&mut guard, &config, EN, None).is_none());
                }
            }
        }
    }

    #[test]
    fn saved_client_options_cannot_override_the_negotiated_direction() {
        use LanguageSyncMode::*;
        let mut config = AppConfig {
            role: AppRole::Client, language_sync_mode: Disabled, ..AppConfig::default()
        };
        let mut guard = LanguageGuard::new_with_hkl(EN);
        assert!(guard.set_mode_from_server(&mut config, Bidirectional));
        guard.from_server(0x0429, FAS, "server".into(), "client");
        config.fallback_hotkey_pulse = false;
        assert!(!guard.set_mode_from_settings(&mut config, Disabled));
        assert_eq!(config.language_sync_mode, Bidirectional);
        assert_eq!(guard.pending.as_ref().unwrap().hint, FAS);
        assert!(deliver(&mut guard, &config, FAS, Some(FAS)).is_none());
        guard.chord();
        assert!(matches!(deliver(&mut guard, &config, EN, None),
            Some(Message::LanguageSync { hkl: EN, seq: 1, .. })));
        assert!(guard.set_mode_from_server(&mut config, Disabled));
        assert_eq!(config.language_sync_mode, Disabled);
    }

    #[test]
    fn client_announces_once_per_connection_or_change_to_client_to_server() {
        use LanguageSyncMode::*;
        let mut config = AppConfig {
            role: AppRole::Client, language_sync_mode: ClientToServer, ..AppConfig::default()
        };
        for active in [FA, FAS] {
            let mut guard = LanguageGuard::new_with_hkl(active);
            assert!(!guard.set_mode_from_server(&mut config, ClientToServer));
            assert!(matches!(deliver(&mut guard, &config, active, None),
                Some(Message::LanguageSync { seq: 1, hkl, .. }) if hkl == active));
            for sharing_only in [true, false] {
                config.language_only = sharing_only;
                assert!(!guard.set_mode_from_server(&mut config, ClientToServer));
                assert!(deliver(&mut guard, &config, active, None).is_none());
            }
            assert!(guard.set_mode_from_server(&mut config, Bidirectional));
            assert!(deliver(&mut guard, &config, active, None).is_none());
            assert!(guard.set_mode_from_server(&mut config, ClientToServer));
            assert!(matches!(deliver(&mut guard, &config, active, None),
                Some(Message::LanguageSync { seq: 2, .. })));
        }
    }

    #[test]
    fn server_option_changes_preserve_verification_and_do_not_rebroadcast() {
        use LanguageSyncMode::*;
        let mut config = AppConfig { role: AppRole::Server, ..AppConfig::default() };
        let mut guard = LanguageGuard::new_with_hkl(EN);
        guard.request(0x0429, FA, "client".into(), false);
        config.detect_alt_shift_chord = false;
        assert!(!guard.set_mode_from_settings(&mut config, Bidirectional));
        assert_eq!(guard.pending.as_ref().unwrap().hint, FA);
        assert!(deliver(&mut guard, &config, FA, Some(FA)).is_none());
        assert!(deliver(&mut guard, &config, FA, None).is_none());
        assert!(guard.set_mode_from_settings(&mut config, ServerToClient));
        assert!(matches!(deliver(&mut guard, &config, FA, None),
            Some(Message::LanguageSync { seq: 1, hkl: FA, .. })));
    }

    #[test]
    fn server_layout_change_can_settle_after_screen_entry() {
        let mut config = AppConfig { role: AppRole::Server, ..AppConfig::default() };
        let mut guard = LanguageGuard::new_with_hkl(EN);
        assert!(deliver(&mut guard, &config, FA, None).is_none());
        assert_eq!(guard.active_lang(), 0); // ScreenEnter must omit the stale EN.
        assert!(matches!(deliver(&mut guard, &config, FA, None),
            Some(Message::LanguageSync { seq: 1, hkl: FA, .. })));
        assert!(deliver(&mut guard, &config, FA, None).is_none());

        config.sync_os_layout_changes = false;
        assert!(deliver(&mut guard, &config, EN, None).is_none());
        assert!(deliver(&mut guard, &config, EN, None).is_none());
        guard.chord();
        assert!(matches!(deliver(&mut guard, &config, FA, None),
            Some(Message::LanguageSync { seq: 2, hkl: FA, .. })));
    }

    #[test]
    fn client_relay_supersedes_a_queued_reconnect_announcement() {
        let config = AppConfig { role: AppRole::Server, ..AppConfig::default() };
        for apply in [true, false] {
            let mut guard = LanguageGuard::new_with_hkl(EN);
            guard.announce();
            if apply {
                guard.request(0x0429, FAS, "client".into(), false);
            }
            assert!(matches!(guard.packet(0x0429, FAS, "client".into()),
                Message::LanguageSync { seq: 1, hkl: FAS, .. }));
            if apply {
                // The server only has FA. Clients that support FAS must keep it.
                assert!(deliver(&mut guard, &config, FA, Some(FA)).is_none());
            }
            let local = if apply { FA } else { EN };
            assert!(deliver(&mut guard, &config, local, None).is_none());
            assert_eq!(guard.next_seq, 2);
        }
    }

    #[test]
    fn stale_and_duplicate_sequences_are_rejected_per_live_connection() {
        let mut first = 0;
        let mut second = 0;
        assert!(accept_sequence(&mut first, 5));
        assert!(accept_sequence(&mut second, 5));
        assert!(!accept_sequence(&mut first, 5));
        assert!(!accept_sequence(&mut first, 4));
        assert!(accept_sequence(&mut first, 0));
        assert_eq!(first, 5);
        let mut reconnected = 0;
        assert!(accept_sequence(&mut reconnected, 1));
    }

    #[test]
    fn crossed_updates_converge_and_stale_ack_cannot_undo_a_second_chord() {
        let mut guard = LanguageGuard::new_with_hkl(FA);
        guard.last_published = Some(FA);
        guard.from_server(0x0409, EN, "server".into(), "client");
        guard.from_server(0x0429, FA, "client".into(), "client");
        assert_eq!(guard.pending.as_ref().unwrap().hint, FA);
        guard.chord();
        guard.from_server(0x0429, FA, "client".into(), "client");
        assert!(guard.pending.is_none());
        guard.last_published = Some(FAS);
        guard.from_server(0x0429, FA, "client".into(), "client");
        assert!(guard.pending.is_none());
    }
}
