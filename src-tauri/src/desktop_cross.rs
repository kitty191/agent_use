//! Non-macOS desktop adapter (Windows & Linux) for Item 49.
//! Provides cross-platform compilation, XDG / Windows Registry login-item support,
//! and best-effort desktop notifications without macOS AppKit / ObjC dependencies.

use tauri::AppHandle;

pub fn activate_pid(_pid: u32) {}

#[tauri::command]
pub fn update_menu(_app: AppHandle, _payload: String) -> Result<(), String> {
    // Non-macOS tray updates are no-ops until system tray popover is initialized.
    Ok(())
}

#[tauri::command]
pub fn dock_visibility(_app: AppHandle, _visible: bool) -> Result<(), String> {
    Ok(())
}

#[tauri::command]
pub async fn login_item(enabled: Option<bool>) -> Result<i32, String> {
    #[cfg(target_os = "linux")]
    {
        let home = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .ok_or_else(|| "无法确定用户主目录".to_string())?;
        let autostart = home.join(".config/autostart/agent-use.desktop");
        if let Some(enable) = enabled {
            if enable {
                let exe = std::env::current_exe().map_err(|e| e.to_string())?;
                if let Some(parent) = autostart.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                let desktop = format!(
                    "[Desktop Entry]\nType=Application\nName=Agent Use\nExec=\"{}\"\nX-GNOME-Autostart-enabled=true\n",
                    exe.display()
                );
                std::fs::write(&autostart, desktop).map_err(|e| e.to_string())?;
            } else if autostart.exists() {
                std::fs::remove_file(&autostart).map_err(|e| e.to_string())?;
            }
        }
        return Ok(if autostart.exists() { 1 } else { 0 });
    }
    #[cfg(target_os = "windows")]
    {
        use std::process::Command;
        let run_key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
        if let Some(enable) = enabled {
            if enable {
                let exe = std::env::current_exe().map_err(|e| e.to_string())?;
                let val = format!("\"{}\"", exe.display());
                let out = Command::new("reg")
                    .args(["add", run_key, "/v", "AgentUse", "/t", "REG_SZ", "/d", &val, "/f"])
                    .output()
                    .map_err(|e| e.to_string())?;
                if !out.status.success() {
                    return Err("写入 Windows 启动项失败".into());
                }
            } else {
                let _ = Command::new("reg")
                    .args(["delete", run_key, "/v", "AgentUse", "/f"])
                    .output();
            }
        }
        let check = Command::new("reg")
            .args(["query", run_key, "/v", "AgentUse"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        return Ok(if check { 1 } else { 0 });
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = enabled;
        Ok(0)
    }
}

#[tauri::command]
pub async fn desktop_notification(body: Option<String>) -> Result<(), String> {
    let text = body.unwrap_or_default();
    if text.trim().is_empty() {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("notify-send")
            .args(["Agent Use", &text])
            .status();
        return Ok(());
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(())
    }
}
