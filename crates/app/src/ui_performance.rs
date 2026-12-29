//! Run only on an isolated Windows Actions runner, without user config or engines.
use std::sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, IsIconic, IsWindowVisible};

const PROBE_TITLE: &str = "Deskflow RS UI performance check";

fn window_state() -> Option<(bool, bool)> {
    let title: Vec<_> = PROBE_TITLE.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let window = FindWindowW(std::ptr::null(), title.as_ptr());
        (!window.is_null()).then(|| (IsWindowVisible(window) != 0, IsIconic(window) != 0))
    }
}

fn observe_hidden(duration: Duration) -> usize {
    let end = Instant::now() + duration;
    let mut visible_samples = 0;
    while Instant::now() < end {
        if matches!(window_state(), Some((true, _))) { visible_samples += 1; }
        std::thread::sleep(Duration::from_millis(10));
    }
    visible_samples
}

struct Probe {
    app: crate::ui::DeskflowApp,
    visible: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    frames: Arc<AtomicUsize>,
}

impl eframe::App for Probe {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.frames.fetch_add(1, Ordering::SeqCst);
        if self.done.load(Ordering::SeqCst) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        self.app.set_initial_hidden(!self.visible.load(Ordering::SeqCst));
        self.app.update(ctx, frame);
    }
}

fn cpu_ms() -> f64 {
    unsafe {
        let (mut created, mut exited, mut kernel, mut user): (FILETIME, FILETIME, FILETIME, FILETIME) = std::mem::zeroed();
        assert_ne!(GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user), 0);
        let value = |v: FILETIME| ((v.dwHighDateTime as u64) << 32) | v.dwLowDateTime as u64;
        (value(kernel) + value(user)) as f64 / 10_000.0
    }
}

pub fn run() -> eframe::Result<()> {
    assert_eq!(std::env::var("RUNNER_ENVIRONMENT").as_deref(), Ok("github-hosted"));
    let visible = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let frames = Arc::new(AtomicUsize::new(0));
    let report = Arc::new(std::sync::Mutex::new(None));
    let output = Arc::clone(&report);
    eframe::run_native(PROBE_TITLE, eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_visible(false).with_inner_size([460.0,594.0]),
        ..Default::default()
    }, Box::new(move |cc| {
        crate::theme::apply_theme(&cc.egui_ctx);
        let config = deskflow_rs_protocol::AppConfig {
            auto_start_engine: false, auto_check_updates: false,
            ..Default::default()
        };
        let mut app = crate::ui::DeskflowApp::new(config, crate::tray::TrayHandle::disconnected());
        app.set_initial_hidden(true);
        let probe = Probe { app, visible: visible.clone(), done: done.clone(), frames: frames.clone() };
        let ctx = cc.egui_ctx.clone();
        std::thread::spawn(move || {
            let mut startup_visible_samples = observe_hidden(Duration::from_secs(1));
            let start_cpu = cpu_ms();
            let start_frames = frames.load(Ordering::SeqCst);
            startup_visible_samples += observe_hidden(Duration::from_secs(2));
            let hidden_cpu_ms = cpu_ms() - start_cpu;
            let hidden_frames = frames.load(Ordering::SeqCst) - start_frames;
            let startup_hidden = startup_visible_samples == 0 && window_state() == Some((false, false));
            let prior = frames.load(Ordering::SeqCst);
            visible.store(true, Ordering::SeqCst);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            std::thread::sleep(Duration::from_secs(1));
            let restored = frames.load(Ordering::SeqCst) > prior && window_state() == Some((true, false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            std::thread::sleep(Duration::from_millis(500));
            let minimized = matches!(window_state(), Some((_, true)));
            let start_cpu = cpu_ms();
            std::thread::sleep(Duration::from_secs(2));
            let minimized_cpu_ms = cpu_ms() - start_cpu;
            let prior = frames.load(Ordering::SeqCst);
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            std::thread::sleep(Duration::from_secs(1));
            let restored_again = frames.load(Ordering::SeqCst) > prior && window_state() == Some((true, false));
            let passed = hidden_cpu_ms < 400.0 && minimized_cpu_ms < 400.0
                && hidden_frames > 0 && hidden_frames <= 16 && startup_hidden && minimized && restored && restored_again;
            let result = serde_json::json!({ "passed": passed, "hidden_cpu_ms_per_2s": hidden_cpu_ms,
                "minimized_cpu_ms_per_2s": minimized_cpu_ms, "hidden_frames_per_2s": hidden_frames,
                "startup_hidden": startup_hidden, "startup_visible_samples": startup_visible_samples,
                "minimized": minimized, "restored": restored, "restored_again": restored_again });
            let _ = std::fs::create_dir_all("dist");
            std::fs::write("dist/ui-performance.json", result.to_string()).unwrap();
            *output.lock().unwrap() = Some(passed);
            done.store(true, Ordering::SeqCst);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        });
        Ok(Box::new(probe))
    }))?;
    assert_eq!(*report.lock().unwrap(), Some(true), "UI CPU or visibility regression; see dist/ui-performance.json");
    Ok(())
}
