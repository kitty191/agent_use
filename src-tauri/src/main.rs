#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#[cfg(target_os = "macos")]
mod desktop;

use agent_core::{
    deepseek, discovery, history, quota,
    store::{Settings, Store},
    usage,
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tauri::{Manager, State};

struct App {
    db: Arc<Store>,
    home: PathBuf,
    data_dir: PathBuf,
    explicit_statusline_path: Option<PathBuf>,
    deepseek_key_store: Arc<dyn deepseek::DeepSeekKeyStore>,
    querying: Mutex<HashSet<String>>,
    monitors: Mutex<HashMap<String, Arc<Mutex<usage::MultiMonitor>>>>,
    expanded_size: Mutex<(f64, f64)>,
}

impl App {
    fn deepseek_configured(&self) -> bool {
        let env_key = deepseek::env_api_key();
        deepseek::resolve_api_key(self.deepseek_key_store.as_ref(), env_key.as_deref())
            .ok()
            .flatten()
            .is_some()
    }

    fn deepseek_status_snapshot(&self) -> Result<deepseek::DeepSeekStatus, String> {
        let env_key = deepseek::env_api_key();
        let desktop_installed = discovery::is_deepseek_desktop_installed(&self.home);
        deepseek::status_with_store(
            &self.db,
            self.deepseek_key_store.as_ref(),
            env_key.as_deref(),
            desktop_installed,
        )
        .map_err(|e| e.to_string())
    }

    fn sync_deepseek_availability(&self) -> Result<Option<Settings>, String> {
        let available =
            self.deepseek_configured() || discovery::is_deepseek_desktop_installed(&self.home);
        self.db
            .sync_provider_availability("deepseek", available)
            .map_err(|e| e.to_string())
    }
}

#[tauri::command]
fn load_settings(app: State<App>, rescan: bool) -> Result<Settings, String> {
    let configured = app.deepseek_configured();
    let mut state = app
        .db
        .settings(rescan, || discovery::scan_with_options(&app.home, configured))
        .map_err(|e| e.to_string())?;
    if let Some(updated) = app.sync_deepseek_availability()? {
        state = updated;
    }
    Ok(state)
}

#[tauri::command]
fn deepseek_status(app: State<App>) -> Result<deepseek::DeepSeekStatus, String> {
    app.deepseek_status_snapshot()
}

#[tauri::command]
fn set_deepseek_api_key(
    app: State<App>,
    api_key: String,
) -> Result<deepseek::DeepSeekMutationResponse, String> {
    deepseek::set_api_key_with_store(&app.db, app.deepseek_key_store.as_ref(), &api_key)
        .map_err(|e| deepseek::sanitize_secret(&e.to_string(), &api_key))?;
    let settings = app.sync_deepseek_availability()?;
    let status = app.deepseek_status_snapshot()?;
    Ok(deepseek::DeepSeekMutationResponse { status, settings })
}

#[tauri::command]
fn remove_deepseek_api_key(app: State<App>) -> Result<deepseek::DeepSeekMutationResponse, String> {
    deepseek::remove_api_key_with_store(&app.db, app.deepseek_key_store.as_ref())
        .map_err(|e| e.to_string())?;
    let settings = app.sync_deepseek_availability()?;
    let status = app.deepseek_status_snapshot()?;
    Ok(deepseek::DeepSeekMutationResponse { status, settings })
}

#[tauri::command]
fn import_deepseek_usage(
    app: State<App>,
    content: String,
    default_source: Option<String>,
) -> Result<deepseek::DeepSeekImportResponse, String> {
    let source = default_source
        .as_deref()
        .unwrap_or(deepseek::SOURCE_OPEN_PLATFORM_API);
    let result =
        deepseek::import_usage_records(&app.db, &content, source).map_err(|e| e.to_string())?;
    let settings = app.sync_deepseek_availability()?;
    let status = app.deepseek_status_snapshot()?;
    Ok(deepseek::DeepSeekImportResponse {
        result,
        status,
        settings,
    })
}
#[tauri::command]
fn save_selection(app: State<App>, ids: Vec<String>) -> Result<Settings, String> {
    let mut monitors = app.monitors.lock().map_err(|e| e.to_string())?;
    let state = app.db.select(ids).map_err(|e| e.to_string())?;
    monitors.retain(|id, _| state.enabled.contains(id));
    Ok(state)
}
#[tauri::command]
fn antigravity_bridge_info(
    handle: tauri::AppHandle,
    app: State<App>,
) -> Result<quota::BridgeInfo, String> {
    let bundled = handle
        .path()
        .resource_dir()
        .ok()
        .map(|d| d.join("antigravity-statusline-bridge.sh"))
        .filter(|p| p.is_file());
    let script_path = bundled
        .or_else(|| {
            let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../scripts/antigravity-statusline-bridge.sh");
            dev.canonicalize().ok().filter(|p| p.is_file())
        })
        .unwrap_or_else(|| {
            PathBuf::from(
                "/Applications/Agent Use.app/Contents/Resources/antigravity-statusline-bridge.sh",
            )
        });
    let snapshot_path = app
        .explicit_statusline_path
        .clone()
        .unwrap_or_else(|| app.data_dir.join("antigravity_statusline.json"));
    quota::build_antigravity_bridge_info(&script_path, &snapshot_path).map_err(|e| e.to_string())
}

#[tauri::command]
fn last_quota(app: State<App>) -> Result<Option<quota::Quota>, String> {
    app.db.cached_quota().map_err(|e| e.to_string())
}

#[tauri::command]
fn last_provider_quota(app: State<App>, id: String) -> Result<Option<quota::Quota>, String> {
    if id == "deepseek" {
        let env_key = deepseek::env_api_key();
        return deepseek::cached_balance_for_current_key(
            &app.db,
            app.deepseek_key_store.as_ref(),
            env_key.as_deref(),
        )
        .map_err(|e| e.to_string());
    }
    app.db.cached_quota_for(&id, None).map_err(|e| e.to_string())
}

#[tauri::command]
fn saved_usage(app: State<App>, id: String) -> Result<usage::Usage, String> {
    usage::saved_totals(&app.db, &id).map_err(|e| e.to_string())
}

struct ProviderQueryGuard<'a>(&'a Mutex<HashSet<String>>, String);
impl Drop for ProviderQueryGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut set) = self.0.lock() {
            set.remove(&self.1);
        }
    }
}

#[tauri::command]
async fn refresh_quota(app: State<'_, App>) -> Result<quota::Quota, String> {
    let res = refresh_provider_quota_inner(&app, "codex").await?;
    res.quota.ok_or_else(|| "暂无已确认的 Codex 额度数据".into())
}

#[tauri::command]
async fn refresh_provider_quota(
    app: State<'_, App>,
    id: String,
) -> Result<quota::QuotaRefreshResult, String> {
    refresh_provider_quota_inner(&app, &id).await
}

async fn refresh_provider_quota_inner(
    app: &App,
    id: &str,
) -> Result<quota::QuotaRefreshResult, String> {
    // Key DeepSeek in-flight deduplication by credential generation so switching to Account B
    // while Account A's HTTP call is still pending refreshes B immediately without blocking.
    let lock_key = if id == "deepseek" {
        let gen = app
            .db
            .quota_generation("deepseek")
            .map_err(|e| e.to_string())?;
        format!("deepseek:gen:{gen}")
    } else {
        id.to_string()
    };
    {
        let mut active = app.querying.lock().map_err(|e| e.to_string())?;
        if !active.insert(lock_key.clone()) {
            return Err("正在查询该平台额度".into());
        }
    }
    let _guard = ProviderQueryGuard(&app.querying, lock_key);

    if id == "codex" {
        let codex = app.db.enabled_agent("codex").map_err(|e| e.to_string())?;
        let binary = codex
            .binary
            .ok_or("未找到 Codex CLI，安装后请点击「重新扫描」")?;
        if !binary.is_file() {
            return Err("已记录的 Codex CLI 路径不可用，请点击「重新扫描」重新定位".into());
        }
        let snapshot = quota::query(&binary).await.map_err(|e| e.to_string())?;
        let (effective, updated, note) = app
            .db
            .merge_quota_for("codex", &snapshot)
            .map_err(|e| e.to_string())?;
        return Ok(quota::QuotaRefreshResult {
            quota: effective,
            fresh: updated,
            message: note,
            error: None,
            retry_after_secs: None,
            stale: false,
        });
    }

    if id == "antigravity" {
        let agent = app
            .db
            .enabled_agent("antigravity")
            .map_err(|e| e.to_string())?;
        return quota::refresh_antigravity_quota(
            &app.db,
            agent.binary.as_deref(),
            app.explicit_statusline_path.as_deref(),
            &app.data_dir,
            &app.home,
            std::time::Duration::from_secs(25),
        )
        .await
        .map_err(|e| e.to_string());
    }

    if id == "deepseek" {
        let env_key = deepseek::env_api_key();
        // Production always sends real API keys strictly to official https://api.deepseek.com/user/balance.
        return deepseek::refresh_official_balance_with_store(
            &app.db,
            app.deepseek_key_store.as_ref(),
            env_key.as_deref(),
            std::time::Duration::from_secs(20),
        )
        .await
        .map_err(|e| e.to_string());
    }

    app.db.enabled_agent(id).map_err(|e| e.to_string())?;
    let cached = app
        .db
        .cached_quota_for(id, None)
        .map_err(|e| e.to_string())?;
    Ok(quota::QuotaRefreshResult {
        quota: cached,
        fresh: false,
        message: Some("当前平台暂无可自动读取的在线额度来源".into()),
        error: None,
        retry_after_secs: None,
        stale: false,
    })
}
#[tauri::command]
async fn local_usage(app: State<'_, App>, id: String) -> Result<usage::Usage, String> {
    if id == "deepseek" {
        app.db.enabled_agent("deepseek").map_err(|e| e.to_string())?;
        return usage::saved_totals(&app.db, "deepseek").map_err(|e| e.to_string());
    }
    let monitor = {
        let mut monitors = app.monitors.lock().map_err(|e| e.to_string())?;
        app.db.enabled_agent(&id).map_err(|e| e.to_string())?;
        monitors.entry(id.clone()).or_default().clone()
    };
    let db = Arc::clone(&app.db);
    let roots = discovery::log_roots(&id, &app.home);
    if roots.is_empty() {
        return Err("缺少用量来源".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        monitor
            .lock()
            .map_err(|e| e.to_string())?
            .update(&db, &id, &roots)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn usage_history(
    app: State<App>,
    granularity: String,
    offset: u32,
    provider: Option<String>,
    range_start: Option<String>,
    range_end: Option<String>,
    drill_key: Option<String>,
) -> Result<history::HistoryPage, String> {
    let gran = history::Granularity::parse(&granularity).map_err(|e| e.to_string())?;
    history::query_with_drill(
        &app.db,
        gran,
        offset,
        provider.as_deref(),
        range_start.as_deref(),
        range_end.as_deref(),
        drill_key.as_deref(),
    )
    .map_err(|e| e.to_string())
}

#[tauri::command]
fn dashboard_stats(
    app: State<App>,
    provider: Option<String>,
) -> Result<history::DashboardStats, String> {
    history::dashboard_stats(&app.db, provider.as_deref()).map_err(|e| e.to_string())
}

#[tauri::command]
fn set_always_on_top(window: tauri::Window, pinned: bool) -> Result<(), String> {
    window.set_always_on_top(pinned).map_err(|e| e.to_string())
}

#[tauri::command]
fn set_compact_mode(
    window: tauri::Window,
    app: State<App>,
    compact: bool,
) -> Result<(), String> {
    use tauri::{LogicalSize, Size};
    if compact {
        let mut prev_size = app
            .expanded_size
            .lock()
            .map(|s| *s)
            .unwrap_or((660.0, 800.0));
        if let (Ok(inner), Ok(scale)) = (window.inner_size(), window.scale_factor()) {
            let w = inner.width as f64 / scale;
            let h = inner.height as f64 / scale;
            if w >= 500.0 && h >= 500.0 {
                prev_size = (w, h);
                if let Ok(mut saved) = app.expanded_size.lock() {
                    *saved = prev_size;
                }
            }
        }
        window
            .set_min_size(Some(Size::Logical(LogicalSize::new(260.0, 56.0))))
            .map_err(|e| e.to_string())?;
        if let Err(err) = window.set_resizable(false) {
            let _ = window.set_min_size(Some(Size::Logical(LogicalSize::new(540.0, 640.0))));
            return Err(err.to_string());
        }
        if let Err(err) = window.set_size(Size::Logical(LogicalSize::new(360.0, 62.0))) {
            let _ = window.set_resizable(true);
            let _ = window.set_min_size(Some(Size::Logical(LogicalSize::new(540.0, 640.0))));
            let _ = window.set_size(Size::Logical(LogicalSize::new(prev_size.0, prev_size.1)));
            return Err(err.to_string());
        }
        Ok(())
    } else {
        let (w, h) = app
            .expanded_size
            .lock()
            .map(|s| *s)
            .unwrap_or((660.0, 800.0));
        window.set_resizable(true).map_err(|e| e.to_string())?;
        if let Err(err) = window.set_min_size(Some(Size::Logical(LogicalSize::new(540.0, 640.0)))) {
            let _ = window.set_resizable(false);
            return Err(err.to_string());
        }
        if let Err(err) = window.set_size(Size::Logical(LogicalSize::new(w, h))) {
            let _ = window.set_min_size(Some(Size::Logical(LogicalSize::new(260.0, 56.0))));
            let _ = window.set_resizable(false);
            let _ = window.set_size(Size::Logical(LogicalSize::new(360.0, 62.0)));
            return Err(err.to_string());
        }
        Ok(())
    }
}

#[tauri::command]
fn start_window_drag(window: tauri::Window) -> Result<(), String> {
    window.start_dragging().map_err(|e| e.to_string())
}

#[tauri::command]
fn close_window(window: tauri::Window) -> Result<(), String> {
    window.close().map_err(|e| e.to_string())
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            #[cfg(target_os = "macos")]
            desktop::install(app.handle());
            let startup_cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
            let path = std::env::var_os("AGENT_USE_DATA_DIR")
                .filter(|v| !v.is_empty())
                .map(|v| quota::resolve_path_from_cwd(Path::new(&v), &startup_cwd))
                .unwrap_or(app.path().app_local_data_dir()?);
            let explicit_statusline_path = std::env::var_os("AGENT_USE_ANTIGRAVITY_STATUSLINE_PATH")
                .filter(|v| !v.is_empty())
                .map(|v| quota::resolve_path_from_cwd(Path::new(&v), &startup_cwd));
            std::fs::create_dir_all(&path)?;
            let db = Store::open(&path.join("monitor.sqlite"))?;
            let home = app.path().home_dir()?;
            if let Some(root) = discovery::log_root("antigravity", &home) {
                if let Err(err) = usage::repair_antigravity_history(&db, &root) {
                    eprintln!("[agent-use] antigravity history repair deferred: {err}");
                }
            }
            app.manage(App {
                db: Arc::new(db),
                home,
                data_dir: path,
                explicit_statusline_path,
                deepseek_key_store: Arc::new(deepseek::MacKeychainStore::new()),
                querying: Mutex::default(),
                monitors: Mutex::default(),
                expanded_size: Mutex::new((660.0, 800.0)),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            #[cfg(target_os = "macos")]
            desktop::update_menu,
            #[cfg(target_os = "macos")]
            desktop::login_item,
            #[cfg(target_os = "macos")]
            desktop::desktop_notification,
            #[cfg(target_os = "macos")]
            desktop::dock_visibility,
            load_settings,
            save_selection,
            deepseek_status,
            set_deepseek_api_key,
            remove_deepseek_api_key,
            import_deepseek_usage,
            antigravity_bridge_info,
            last_quota,
            refresh_quota,
            last_provider_quota,
            refresh_provider_quota,
            saved_usage,
            local_usage,
            usage_history,
            dashboard_stats,
            set_always_on_top,
            set_compact_mode,
            start_window_drag,
            close_window
        ])
        .on_window_event(|window, event| {
            #[cfg(target_os = "macos")]
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" && window.hide().is_ok() {
                    api.prevent_close();
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("启动 Agent Use 失败")
        .run(|app, event| {
            #[cfg(target_os = "macos")]
            if matches!(event, tauri::RunEvent::Reopen { .. }) {
                desktop::show_main(app);
            }
        });
}
