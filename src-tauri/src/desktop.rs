use std::ffi::{c_char, CString};
use std::sync::OnceLock;
use tauri::{AppHandle, Manager};

static HANDLE: OnceLock<AppHandle> = OnceLock::new();

extern "C" {
    fn au_install(action: extern "C" fn(i32));
    fn au_activate_pid(pid: i32);
    fn au_update(payload: *const c_char);
    fn au_login_item(mode: i32) -> i32;
    fn au_notification(body: *const c_char) -> i32;
}

pub fn activate_pid(pid: u32) {
    if let Ok(p) = i32::try_from(pid) {
        unsafe { au_activate_pid(p) };
    }
}

pub fn install(app: &AppHandle) {
    if HANDLE.set(app.clone()).is_ok() {
        // Tauri setup runs on the AppKit main thread.
        unsafe { au_install(menu_action) };
    }
}

pub fn show_main(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

extern "C" fn menu_action(tag: i32) {
    let Some(app) = HANDLE.get() else { return };
    let action = match tag {
        0 => "open",
        1 => "history",
        2 => "settings",
        3 => "refresh",
        4 => return app.exit(0),
        5 => "wake",
        6 => "history-day",
        7 => "history-month",
        10 => "provider:codex",
        11 => "provider:antigravity",
        12 => "provider:claude",
        13 => "provider:deepseek",
        14 => "provider:gemini",
        15 => "provider:opencode",
        16 => "provider:cursor",
        17 => "provider:qwen",
        18 => "provider:kimi",
        19 => "provider:trae",
        20 => "provider:aider",
        _ => return,
    };
    if tag < 3 || tag >= 6 {
        show_main(app);
    }
    if let Some(window) = app.get_webview_window("main") {
        // Only fixed action names cross into the single running webview.
        let _ = window.eval(format!(
            "window.dispatchEvent(new CustomEvent('agent-menu', {{detail:'{action}'}}))"
        ));
    }
}

#[tauri::command]
pub fn update_menu(app: AppHandle, payload: String) -> Result<(), String> {
    let json = CString::new(payload).map_err(|e| e.to_string())?;
    app.run_on_main_thread(move || unsafe { au_update(json.as_ptr()) })
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn dock_visibility(app: AppHandle, visible: bool) -> Result<(), String> {
    app.set_dock_visibility(visible).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn login_item(enabled: Option<bool>) -> Result<i32, String> {
    let status = tauri::async_runtime::spawn_blocking(move || unsafe {
        au_login_item(enabled.map(i32::from).unwrap_or(-1))
    })
    .await
    .map_err(|err| err.to_string())?;
    match status {
        -1 => Err("登录时启动需要 macOS 13 或更高版本".into()),
        -2 | 3 => Err("请从「应用程序」中打开正式版，再检查系统设置中的登录项".into()),
        _ => Ok(status),
    }
}

#[tauri::command]
pub async fn desktop_notification(body: Option<String>) -> Result<(), String> {
    // Permission and delivery callbacks must never block AppKit's main queue.
    let status = tauri::async_runtime::spawn_blocking(move || {
        let data = CString::new(body.unwrap_or_default()).map_err(|err| err.to_string())?;
        Ok::<_, String>(unsafe { au_notification(data.as_ptr()) })
    })
    .await
    .map_err(|err| err.to_string())??;
    match status {
        1 => Ok(()),
        0 => Err("请在「系统设置 → 通知 → Agent Use」中允许通知".into()),
        _ => Err("无法发送通知，请从已安装的 Agent Use 打开并检查通知权限".into()),
    }
}
