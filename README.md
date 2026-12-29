# Deskflow RS

> **Deskflow RS** is a modern **Rust rewrite** of the original **[Deskflow](https://github.com/deskflow/deskflow)** project (GPL-2.0-only), built specifically for Windows-to-Windows mouse/keyboard sharing with a sleek dark UI, Windows installer, auto-updater, System Tray, and **bidirectional `Alt + Shift` keyboard language synchronization**.
>
> **Deskflow RS** بازنویسی مدرن برنامه اصلی **[Deskflow](https://github.com/deskflow/deskflow)** به زبان **Rust** مخصوص ویندوز است که با رابط کاربری جدید، نصب‌کننده ویندوز، آپدیت خودکار، System Tray و **هم‌زبان‌سازی دوطرفه `Alt + Shift`** توسعه داده شده است.
>
> - Original upstream project: https://github.com/deskflow/deskflow
> - Upstream fork: https://github.com/MojtabaZanganeh/deskflow

---

## ✨ Features / ویژگی‌ها

- **Bidirectional `Alt + Shift` Language Sync:** Press `Alt + Shift` on either **Server** or **Client** to switch **both** Windows PCs to the exact same language without ping-pong loops or double-toggles.
- **Native Windows input** uses `WH_MOUSE_LL` for both edge detection and remote motion, `WH_KEYBOARD_LL` for keystrokes and `SendInput` on the client. The inactive pointer stays hidden at the exit pixel.
- **Screen edges** — The pointer enters at the first pixel of the adjoining screen. Both PCs hide the pointer where it leaves the screen without moving it to the center. Moving the client's own mouse reveals it again.
- **Language only:** On the server, turn off **Share mouse & keyboard** to stop sharing the mouse, keyboard and clipboard while keeping the configured language sync. Turn it back on to resume. Update both PCs for the full behavior.
- **Client Mouse Speed Slider:** Live sensitivity slider (`0.25x` – `3.00x`) in **Settings**.
- **Startup & System Tray:** Optional launch at Windows login (`HKCU\...\Run` with `--minimized`), auto-start Server/Client on launch, close-to-tray, single-instance guard, and custom brand icon.
- **Windows Installer (`DeskflowRS-Setup-x64.exe`):** Installs both `deskflow-rs.exe` and `deskflow-rs-service.exe` to `Program Files\DeskflowRS`, registers the **Pre-Login Windows Service (`DeskflowRSService`)** so input sharing and `Alt+Shift` language sync work **before login, on the Lock Screen (`Win+L`), across UAC prompts, and inside elevated Admin windows**, and opens TCP port `24810` in Windows Firewall automatically.
- **Automatic Updates:** Built-in GitHub Releases checker & silent installer updater in **Settings → Software Updates**.
- **UTF-8 Clipboard Sync:** Bidirectional text sync (Persian, English, full Unicode).
- **Excel and formatted clipboard:** Transfers Unicode text, HTML, RTF, Excel BIFF/XML, and bitmap representations together. Excel can paste editable cells while other apps can use text or an image. Update both PCs for multiple-format transfer. Older peers receive plain text when available.
- **Background CPU usage:** The Windows UI sleeps while hidden or minimized and keeps tray restore responsive. Automated Windows checks measure hidden/minimized CPU time and verify restoring the window.
- **Start in tray** keeps the native window hidden through its first rendered frame. Repeated Windows login launches preserve the existing window's visibility.

---

## 📥 Installation / نصب

Download from the **[Releases](https://github.com/MojtabaZanganeh/deskflow-rs/releases/latest)** page:
- **Installer (recommended):** `DeskflowRS-Setup-x64.exe`
- **Portable:** `deskflow-rs.exe` (or `deskflow-rs-windows-x64.zip`)

Run Deskflow RS on **both** Windows PCs:
1. On your primary PC (with mouse & keyboard): select **Server** and click **Start Server** (allow TCP port `24810` in Windows Firewall).
2. On your secondary PC: select **Client**, enter the Server PC's LAN IP, and click **Connect**.
3. Open **Screens** to arrange monitor positions via drag-and-drop.

---

## 🛠️ Build from Source / بیلد از سورس

### Option 1 — GitHub Actions (Recommended, no local toolchain needed)
Push to `main` or push a version tag (`git tag v0.2.0 && git push origin v0.2.0`). The workflow in `.github/workflows/build-windows.yml` runs tests, compiles `deskflow-rs.exe`, builds `DeskflowRS-Setup-x64.exe` via Inno Setup 6, and publishes the GitHub Release automatically.

### Option 2 — Local Windows Build
Prerequisites:
- **Rust (`rustup`)** — `stable-x86_64-pc-windows-msvc`
- **Visual Studio 2022 C++ Build Tools** (Desktop development with C++)
- *(Optional)* **Inno Setup 6** to build `installer/deskflow-rs.iss`

```powershell
cargo test --workspace
cargo build --release --bin deskflow-rs
```

---

## License
Licensed under **GPL-2.0-only**, honoring the license of the original [Deskflow](https://github.com/deskflow/deskflow) project.
