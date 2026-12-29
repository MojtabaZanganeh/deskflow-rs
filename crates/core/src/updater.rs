use std::path::PathBuf;

use serde::Deserialize;

/// Metadata for an available GitHub release.
#[derive(Debug, Clone)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub version: String,
    pub html_url: String,
    pub notes: String,
    pub asset_name: String,
    pub download_url: String,
    pub is_installer: bool,
}

#[derive(Debug, Clone)]
pub enum UpdateCheckOutcome {
    UpToDate { current: String, latest: String },
    UpdateAvailable(ReleaseInfo),
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

/// Parses a semver-like tag (e.g., `"v0.2.1"` or `"0.2.0"`) into `(major, minor, patch)`.
pub fn parse_version(v: &str) -> (u32, u32, u32) {
    let trimmed = v.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split('-').next().unwrap_or(trimmed);
    let mut parts = core.split('.').map(|s| s.parse::<u32>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

/// Returns `true` if `latest` is strictly newer than `current`.
pub fn is_newer_version(latest: &str, current: &str) -> bool {
    parse_version(latest) > parse_version(current)
}

/// Queries the latest GitHub release for `repo` (format: `"owner/name"`).
/// Uses Windows's built-in PowerShell TLS stack so no OpenSSL/reqwest crate is needed.
pub fn check_latest_release(repo: &str, current_version: &str) -> Result<UpdateCheckOutcome, String> {
    let repo_clean = repo.trim().trim_matches('/');
    if repo_clean.is_empty() || !repo_clean.contains('/') {
        return Err("Invalid GitHub repository setting (expected owner/repo).".to_string());
    }

    let url = format!("https://api.github.com/repos/{}/releases/latest", repo_clean);
    let json = fetch_text_powershell(&url)?;
    release_outcome(&json, current_version)
}

fn release_outcome(json: &str, current_version: &str) -> Result<UpdateCheckOutcome, String> {
    let release: GhRelease = serde_json::from_str(&json)
        .map_err(|e| format!("Failed to parse GitHub release JSON: {}", e))?;

    let latest_ver = release.tag_name.trim().trim_start_matches(['v', 'V']).to_string();
    if !is_newer_version(&release.tag_name, current_version) {
        return Ok(UpdateCheckOutcome::UpToDate {
            current: current_version.to_string(),
            latest: latest_ver,
        });
    }

    // Prefer the Inno Setup installer asset; fall back to standalone exe.
    let chosen = release
        .assets
        .iter()
        .find(|a| a.name.to_lowercase().ends_with(".exe") && a.name.to_lowercase().contains("setup"))
        .map(|a| (a, true))
        .or_else(|| {
            release
                .assets
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case("deskflow-rs.exe"))
                .map(|a| (a, false))
        })
        .ok_or_else(|| {
            format!(
                "Release {} does not contain a Windows installer or executable.",
                release.tag_name
            )
        })?;

    Ok(UpdateCheckOutcome::UpdateAvailable(ReleaseInfo {
        tag_name: release.tag_name,
        version: latest_ver,
        html_url: release.html_url,
        notes: release.body.lines().take(6).collect::<Vec<_>>().join("\n"),
        asset_name: chosen.0.name.clone(),
        download_url: chosen.0.browser_download_url.clone(),
        is_installer: chosen.1,
    }))
}

/// Downloads the release asset into `%TEMP%\DeskflowRS-Update` and launches it.
///
/// For the Inno Setup installer, launches with `/VERYSILENT /CLOSEAPPLICATIONS /RESTARTAPPLICATIONS`
/// so the running app closes cleanly, updates in place, and relaunches automatically.
pub fn download_and_launch_update(info: &ReleaseInfo) -> Result<PathBuf, String> {
    let dest_dir = std::env::temp_dir().join("DeskflowRS-Update");
    std::fs::create_dir_all(&dest_dir)
        .map_err(|e| format!("Failed to create temp update folder: {}", e))?;
    let dest_path = dest_dir.join(&info.asset_name);

    download_file_powershell(&info.download_url, &dest_path)?;

    if !dest_path.exists() {
        return Err("Downloaded update file is missing.".to_string());
    }

    #[cfg(windows)]
    {
        use std::process::Command;
        if info.is_installer {
            let log_arg = format!("/LOG={}", dest_dir.join("install.log").display());
            Command::new(&dest_path)
                .args([
                    "/VERYSILENT",
                    "/SUPPRESSMSGBOXES",
                    "/NORESTART",
                    "/CLOSEAPPLICATIONS",
                    "/FORCECLOSEAPPLICATIONS",
                    &log_arg,
                ])
                .spawn()
                .map_err(|e| format!("Failed to launch installer: {}", e))?;
        } else {
            // Standalone fallback: open folder/run downloaded exe via cmd after short delay
            let current = std::env::current_exe()
                .map_err(|e| format!("Failed to get current executable path: {}", e))?;
            let script = format!(
                "timeout /t 2 /nobreak >nul & copy /y \"{}\" \"{}\" >nul & start \"\" \"{}\" --minimized",
                dest_path.display(),
                current.display(),
                current.display()
            );
            Command::new("cmd.exe")
                .args(["/C", &script])
                .spawn()
                .map_err(|e| format!("Failed to launch self-replacement script: {}", e))?;
        }
    }

    Ok(dest_path)
}

#[cfg(windows)]
fn fetch_text_powershell(url: &str) -> Result<String, String> {
    let ps = format!(
        "[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; \
         $h = @{{ 'User-Agent' = 'DeskflowRS-Updater' }}; \
         if ($env:DESKFLOW_RS_GITHUB_TOKEN) {{ $h['Authorization'] = 'Bearer ' + $env:DESKFLOW_RS_GITHUB_TOKEN }}; \
         (Invoke-RestMethod -Uri '{}' -Headers $h -UseBasicParsing) | ConvertTo-Json -Depth 6",
        url.replace('\'', "''")
    );

    run_updater_powershell(&ps)
}

#[cfg(windows)]
fn run_updater_powershell(script: &str) -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x08000000;
    // Windows PowerShell 5.1 otherwise writes redirected stdout in the OEM
    // code page. Persian is replaced with literal '?' before Rust receives it.
    let script = format!(
        "$ErrorActionPreference = 'Stop'; \
         [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false); \
         $OutputEncoding = [Console]::OutputEncoding; {}",
        script
    );
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Failed to run PowerShell updater: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "Could not reach GitHub Releases API.".to_string()
        } else {
            format!("Update check failed: {}", stderr)
        });
    }

    decode_release_response(&output.stdout)
}

#[cfg(any(windows, test))]
fn decode_release_response(bytes: &[u8]) -> Result<String, String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|e| format!("GitHub release response is not valid UTF-8: {}", e))?
        .trim_start_matches('\u{feff}')
        .trim()
        .to_string();
    if text.is_empty() {
        return Err("Empty response from GitHub Releases API.".to_string());
    }
    Ok(text)
}

#[cfg(windows)]
fn download_file_powershell(url: &str, dest: &std::path::Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let dest_str = dest.to_string_lossy().replace('\'', "''");
    let url_str = url.replace('\'', "''");
    let ps = format!(
        "[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; \
         $h = @{{ 'User-Agent' = 'DeskflowRS-Updater' }}; \
         if ($env:DESKFLOW_RS_GITHUB_TOKEN) {{ $h['Authorization'] = 'Bearer ' + $env:DESKFLOW_RS_GITHUB_TOKEN }}; \
         Invoke-WebRequest -Uri '{}' -Headers $h -OutFile '{}' -UseBasicParsing",
        url_str, dest_str
    );

    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &ps])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Failed to run PowerShell downloader: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "Failed to download update file.".to_string()
        } else {
            format!("Download failed: {}", stderr)
        });
    }
    Ok(())
}

#[cfg(not(windows))]
fn fetch_text_powershell(_url: &str) -> Result<String, String> {
    Err("Auto-update is only supported on Windows.".to_string())
}

#[cfg(not(windows))]
fn download_file_powershell(_url: &str, _dest: &std::path::Path) -> Result<(), String> {
    Err("Auto-update is only supported on Windows.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_tags() {
        assert!(is_newer_version("v0.2.0", "0.1.9"));
        assert!(is_newer_version("v1.0.0", "v0.9.9"));
        assert!(!is_newer_version("v0.2.0", "0.2.0"));
        assert!(!is_newer_version("v0.1.5", "0.2.0"));
        assert_eq!(parse_version("v1.2.3-beta"), (1, 2, 3));
    }

    const PERSIAN_NOTES: &str = "## رفع مکث موس هنگام کپی از Excel\n\n- متن فارسی، نیم‌فاصله و نسخهٔ ۰٫۳٫۲۹ سالم هستند.\n- English / فارسی / café / 🖱";

    fn release_json(notes: &str) -> String {
        serde_json::json!({
            "tag_name": "v0.3.29",
            "html_url": "https://github.com/example/app/releases/tag/v0.3.29",
            "body": notes,
            "assets": [{
                "name": "DeskflowRS-Setup-x64.exe",
                "browser_download_url": "https://example.com/DeskflowRS-Setup-x64.exe"
            }]
        }).to_string()
    }

    fn assert_persian_release(json: &str) {
        let UpdateCheckOutcome::UpdateAvailable(info) = release_outcome(json, "0.3.28").unwrap() else {
            panic!("expected an available release");
        };
        assert_eq!(info.notes, PERSIAN_NOTES);
        assert!(info.is_installer);
        assert!(!info.notes.contains('?'));
        assert!(!info.notes.contains('\u{fffd}'));
    }

    #[test]
    fn preserves_persian_release_notes() {
        let json = release_json(PERSIAN_NOTES);
        assert_persian_release(&decode_release_response(json.as_bytes()).unwrap());
        assert_persian_release(&decode_release_response(format!("\u{feff}{}\r\n", json).as_bytes()).unwrap());
    }

    #[test]
    fn rejects_invalid_release_encoding() {
        assert!(decode_release_response(b"\xff").unwrap_err().contains("UTF-8"));
        assert!(decode_release_response(b" \r\n").is_err());
    }

    #[cfg(windows)]
    #[test]
    fn powershell_preserves_persian_release_notes() {
        // Exercise the same hidden Windows PowerShell process and stdout path
        // used in production, without network access or an interactive desktop.
        let json = release_json(PERSIAN_NOTES).replace('\'', "''");
        let script = format!("'{}' | ConvertFrom-Json | ConvertTo-Json -Depth 6", json);
        assert_persian_release(&run_updater_powershell(&script).unwrap());
        assert!(run_updater_powershell("throw 'updater regression fixture'").is_err());
    }
}
