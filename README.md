# Deskflow RS

A modern **Rust rewrite** of Deskflow focused on **Windows-to-Windows** mouse/keyboard sharing with a sleek obsidian dark UI and **true bidirectional `Alt + Shift` keyboard language synchronization**.

بازنویسی مدرن **Deskflow** به زبان **Rust** مخصوص سیستم‌های **ویندوز** با رابط کاربری گرافیکی جذاب و **هم‌زبان‌سازی دوطرفه با کلیدهای `Alt + Shift`**.

---

## ✨ Key Features / ویژگی‌های کلیدی

- **Bidirectional `Alt + Shift` Language Sync (هم‌زبان‌سازی دوطرفه):**
  - Pressing `Alt + Shift` on **either Server OR Client** switches **BOTH** computers to the exact same language (`LANGID`).
  - Supports Left/Right `Alt` and `Shift` in either press order.
  - Ignores polluted chords like `Alt + Shift + Tab`.
  - Applies `WM_INPUTLANGCHANGEREQUEST` directly to the focused child window via `GetGUIThreadInfo` (works reliably in Chrome, VS Code, Electron, Explorer, Terminal, etc.) with optional synthetic `Alt + Shift` fallback pulse.
  - Prevents ping-pong loops via monotonic sequence numbers + 400 ms echo suppression.
  - Also syncs taskbar / `Win + Space` language switches (configurable).
- **Low-Latency Binary Framing Protocol (`crates/protocol`):**
  - Length-prefixed binary frames over TCP (`TCP_NODELAY`) for mouse moves, buttons, wheel, and keyboard events.
  - JSON framing for handshake, language sync, installed layouts, and UTF-8 clipboard text.
- **Native Windows Hooks & Injection (`crates/core`):**
  - Pure Rust single-binary `WH_KEYBOARD_LL` / `WH_MOUSE_LL` + `SendInput` (no separate hook DLL needed).
  - Virtual cursor edge switching + smooth return to Server.
  - Passive `Alt + Shift` hook on Client so local keyboard presses on the client never get blocked yet still sync language up to the Server.
  - Safety hotkeys: `Ctrl + Alt + Esc` (emergency return to Server & release stuck keys), `Scroll Lock` (pause/resume sharing).
  - Keep-alive ping/pong with live RTT latency in ms.
- **Modern GPU-Accelerated Dark UI (`crates/app` — `eframe` / `egui 0.31`):**
  - **Overview:** Role switcher (Server/Client), live status pill, KPI metric cards, quick language switcher, and mini topology preview.
  - **Screens:** Interactive drag-and-drop monitor arrangement canvas with glowing screen link bridges, live active-cursor border, and per-monitor language badge.
  - **Language Sync:** Visual `Alt + Shift` keycap card, sync direction modes, reliability toggles, installed Windows layouts list, and live sync timeline.
  - **Settings:** Auto-reconnect, clipboard sync, edge deadzone, hotkey cheat sheet, save/reset (`%APPDATA%\DeskflowRS\config.json`).
  - **Live Logs:** Searchable, level-filtered color-coded log feed.

---

## 📁 Workspace Structure

```text
deskflow-rs/
├── Cargo.toml                  # Workspace dependencies & release profile
└── crates/
    ├── protocol/               # Wire protocol, binary/JSON codec, config, topology math
    ├── core/                   # Server/Client engine, Windows hooks, SendInput, clipboard, language sync
    └── app/                    # Modern egui/eframe desktop GUI
```

---

## 🛠️ Build Prerequisites (Windows) / پیش‌نیازهای بیلد روی ویندوز

Because the GUI is pure Rust (`eframe`/`egui`), you do **NOT** need Qt, CMake, Ninja, vcpkg, Node.js, or WebView2! You only need:

1. **Rust Toolchain (`rustup` + stable MSVC target)**
   - Install via [rustup.rs](https://rustup.rs) or `winget install Rustlang.Rustup`
   - Default toolchain on Windows: `stable-x86_64-pc-windows-msvc`
2. **Microsoft Visual Studio C++ Build Tools (MSVC linker + Windows SDK)**
   - Required by Rust on Windows to link native executables and Win32 APIs (`user32`, `gdi32`, `kernel32`).
   - Install via **Visual Studio Build Tools 2022** (free) with the workload:
     - **Desktop development with C++** (MSVC v143 + Windows 10/11 SDK)
   - Or via `winget`:
     ```powershell
     winget install Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
     ```
3. **Optional — Git** (only if you want version control):
   ```powershell
   winget install Git.Git
   ```

> **Disk space:** Roughly **4–6 GB** total (compared to 15–20+ GB for C++/Qt/vcpkg!).

---

## 🚀 Build & Run / نحوه بیلد و اجرا

Open a new PowerShell window inside `deskflow-rs/`:

```powershell
# Run unit tests (protocol codec, topology math, Alt+Shift chord tracker)
cargo test

# Build optimized release binary (~8-12 MB single .exe)
cargo build --release

# Launch the app
.\target\release\deskflow-rs.exe
```

### Quick Setup on Two Windows PCs
1. Run `deskflow-rs.exe` on **both** PCs.
2. On the **primary PC** (the one with the mouse/keyboard): choose **Server**, click **Start Server** (default port `24810` — allow through Windows Firewall when prompted).
3. On the **secondary PC**: choose **Client**, enter the Server PC's LAN IP (e.g. `192.168.1.10`), click **Connect**.
4. Go to **Screens** on the Server to drag the client monitor to the left, right, top, or bottom of your Server monitor.
5. Press **`Alt + Shift`** on **either** PC — both computers switch to the exact same keyboard language immediately!

---

## ⚠️ Note on Wire Compatibility
Deskflow RS uses its own streamlined `DFRS` binary protocol (default port `24810`) designed for bidirectional language sync and ultra-low latency on Windows LANs. Run `deskflow-rs.exe` on both the Server and Client PCs.

The original upstream C++ source archive downloaded for reference is located in `../deskflow-master`.
