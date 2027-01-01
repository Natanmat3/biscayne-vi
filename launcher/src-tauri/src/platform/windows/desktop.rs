use anyhow::{Context, Result};
use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

pub(crate) fn open(target: &OsStr) -> Result<()> {
    let text = target.to_string_lossy();
    let lower = text.trim().to_ascii_lowercase();
    anyhow::ensure!(
        !lower.contains("://")
            && !lower.starts_with("http:")
            && !lower.starts_with("https:")
            && !lower.starts_with("mailto:")
            && !lower.starts_with("ms-"),
        "Opening external URLs is disabled in this offline build."
    );
    let explorer = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .context("The Windows folder could not be located")?
        .join("explorer.exe");
    super::command(explorer)
        .arg(target)
        .spawn()
        .context("Opening the target with Explorer")?;
    Ok(())
}

/// Reveals a local file in Windows Explorer without ever accepting a URI.
pub(crate) fn reveal_file(path: &Path) -> Result<()> {
    let text = path.to_string_lossy();
    anyhow::ensure!(
        path.is_absolute() && path.is_file() && !text.contains("://"),
        "Refusing to reveal non-file or non-local path."
    );
    let explorer = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .context("The Windows folder could not be located")?
        .join("explorer.exe");
    let mut arg = OsString::from("/select,");
    arg.push(path.as_os_str());
    super::command(explorer)
        .arg(arg)
        .spawn()
        .context("Revealing the file with Explorer")?;
    Ok(())
}

fn window_error_message(error: &str, runtime_available: bool) -> String {
    let mut message = format!("Biscayne could not open the launcher window.\n\n{error}");
    if !runtime_available {
        message.push_str(
            "\n\nThe launcher uses Microsoft Edge WebView2 to display its interface. \
             Windows could not detect the runtime. Install or repair the Evergreen WebView2 Runtime, \
             then reopen the launcher.\n\nhttps://developer.microsoft.com/en-us/microsoft-edge/webview2/",
        );
    }
    message
}

fn show_window_error(error: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MessageBoxW};
    use windows::core::{HSTRING, w};

    let message = window_error_message(error, tauri::webview_version().is_ok());
    // The webview failed to open, so there is no parent window or web UI to show this error.
    // Without an owner, the box can open behind other windows and look like a silent exit.
    unsafe {
        let _ = MessageBoxW(
            None,
            &HSTRING::from(message),
            w!("Biscayne Launcher"),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND | MB_TOPMOST,
        );
    }
}

#[test]
fn webview_guidance_only_appears_when_runtime_detection_fails() {
    let missing = window_error_message("window creation failed", false);
    assert!(missing.contains("window creation failed"));
    assert!(missing.contains("Evergreen WebView2 Runtime"));
    let other = window_error_message("access denied", true);
    assert!(other.contains("access denied"));
    assert!(!other.contains("WebView2"));
}

pub(crate) fn startup_error(app: &tauri::AppHandle, message: String) {
    show_window_error(&message);
    app.exit(1);
}
