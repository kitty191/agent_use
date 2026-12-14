#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#[cfg(target_os = "macos")]
mod desktop;
#[cfg(not(target_os = "macos"))]
#[path = "desktop_cross.rs"]
mod desktop;

use agent_core::{
    analytics, data_mgmt, deepseek, discovery, dsh, economics, history, instance, quota,
    store::{Settings, Store},
    usage,
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, RwLock,
    },
};
use tauri::{Manager, State};

struct App {
    db: Arc<Store>,
    home: PathBuf,
    data_dir: PathBuf,
    explicit_statusline_path: Option<PathBuf>,
    deepseek_key_store: Arc<dyn deepseek::DeepSeekKeyStore>,
    dsh_monitor: Arc<Mutex<dsh::DshMonitor>>,
    dsh_progress: Arc<Mutex<dsh::ScanProgress>>,
    dsh_paused: Arc<AtomicBool>,
    dsh_dirty: Arc<AtomicBool>,
    db_swap_lock: Arc<RwLock<()>>,
    restore_in_progress: Arc<AtomicBool>,
    _instance_lock: Option<instance::InstanceLock>,
    querying: Arc<Mutex<HashSet<String>>>,
    monitors: Arc<Mutex<HashMap<String, Arc<Mutex<usage::MultiMonitor>>>>>,
    expanded_size: Mutex<(f64, f64)>,
}

fn validate_delete_command_token(expected_preview_token: Option<&str>) -> Result<&str, String> {
    expected_preview_token
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "缺少删除预览凭据，请先执行「预览影响」后再确认删除".to_string())
}

fn validate_restore_command_fingerprint(expected_fingerprint: Option<&str>) -> Result<&str, String> {
    expected_fingerprint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "缺少备份预览校验指纹，请先点击「校验并预览」后再执行恢复".to_string())
}

struct AtomicFlagReset<'a>(&'a AtomicBool);
impl Drop for AtomicFlagReset<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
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
            self.deepseek_configured() || discovery::is_deepseek_desktop_installed(&self.home)
                || dsh::roots(&self.home).iter().any(|r| r.is_dir());
        self.db
            .sync_provider_availability("deepseek", available)
            .map_err(|e| e.to_string())
    }
}

#[tauri::command]
fn load_settings(app: State<App>, rescan: bool) -> Result<Settings, String> {
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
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
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
    app.deepseek_status_snapshot()
}

#[tauri::command]
fn set_deepseek_api_key(
    app: State<App>,
    api_key: String,
) -> Result<deepseek::DeepSeekMutationResponse, String> {
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
    deepseek::set_api_key_with_store(&app.db, app.deepseek_key_store.as_ref(), &api_key)
        .map_err(|e| deepseek::sanitize_secret(&e.to_string(), &api_key))?;
    let settings = app.sync_deepseek_availability()?;
    let status = app.deepseek_status_snapshot()?;
    Ok(deepseek::DeepSeekMutationResponse { status, settings })
}

#[tauri::command]
fn remove_deepseek_api_key(app: State<App>) -> Result<deepseek::DeepSeekMutationResponse, String> {
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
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
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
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
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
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
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
    app.db.cached_quota().map_err(|e| e.to_string())
}

#[tauri::command]
fn last_provider_quota(app: State<App>, id: String) -> Result<Option<quota::Quota>, String> {
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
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
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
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
    if app.restore_in_progress.load(Ordering::SeqCst) {
        return Err("正在恢复数据库，请稍后重试额度查询".into());
    }
    let pre_epoch = app.db.db_instance_epoch().unwrap_or_default();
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
        if app.restore_in_progress.load(Ordering::SeqCst) {
            return Err("正在恢复数据库，请稍后重试额度查询".into());
        }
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
        let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
        if app.db.db_instance_epoch().unwrap_or_default() != pre_epoch {
            return Err("数据库已恢复切换，已放弃写入旧查询结果".into());
        }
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
async fn local_usage(
    app: State<'_, App>,
    id: String,
    force: Option<bool>,
) -> Result<usage::Usage, String> {
    if app.restore_in_progress.load(Ordering::SeqCst) {
        return Err("正在恢复数据库，请稍后重试本地采集".into());
    }
    if id == "deepseek" {
        let swap_lock = Arc::clone(&app.db_swap_lock);
        let mut roots = dsh::roots(&app.home);
        if let Ok(custom) = data_mgmt::list_custom_log_dirs(&app.db, Some("deepseek")) {
            for c in custom.into_iter().filter(|d| d.enabled) {
                let p = PathBuf::from(c.path);
                if !roots.contains(&p) {
                    roots.push(p);
                }
            }
        }
        let db = Arc::clone(&app.db);
        let monitor = Arc::clone(&app.dsh_monitor);
        let force_sync = force.unwrap_or(false);
        return tauri::async_runtime::spawn_blocking(move || {
            let _swap_guard = swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
            let mut guard = monitor
                .lock()
                .map_err(|_| "DSH 同步状态不可用".to_string())?;
            guard.update(&db, &roots, force_sync).map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| e.to_string())?;
    }
    let swap_lock = Arc::clone(&app.db_swap_lock);
    let monitor = {
        let _swap_guard = swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
        let mut monitors = app.monitors.lock().map_err(|e| e.to_string())?;
        app.db.enabled_agent(&id).map_err(|e| e.to_string())?;
        monitors.entry(id.clone()).or_default().clone()
    };
    let db = Arc::clone(&app.db);
    let mut roots = discovery::log_roots(&id, &app.home);
    if let Ok(custom) = data_mgmt::list_custom_log_dirs(&app.db, Some(&id)) {
        for c in custom.into_iter().filter(|d| d.enabled) {
            let p = PathBuf::from(c.path);
            if !roots.contains(&p) {
                roots.push(p);
            }
        }
    }
    if roots.is_empty() {
        return Err("缺少用量来源".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let _swap_guard = swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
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
fn usage_data_version(app: State<App>) -> Result<i64, String> {
    app.db.usage_data_version().map_err(|e| e.to_string())
}

#[tauri::command]
fn scan_progress(app: State<App>) -> Result<dsh::ScanProgress, String> {
    let p = app
        .dsh_progress
        .lock()
        .map_err(|e| e.to_string())?
        .clone();
    Ok(p)
}

#[tauri::command]
fn pause_scan(app: State<App>) -> Result<(), String> {
    app.dsh_paused
        .store(true, std::sync::atomic::Ordering::SeqCst);
    if let Ok(mut p) = app.dsh_progress.lock() {
        p.paused = true;
    }
    Ok(())
}

#[tauri::command]
fn resume_scan(app: State<App>) -> Result<(), String> {
    app.dsh_paused
        .store(false, std::sync::atomic::Ordering::SeqCst);
    app.dsh_dirty
        .store(true, std::sync::atomic::Ordering::SeqCst);
    if let Ok(mut p) = app.dsh_progress.lock() {
        p.paused = false;
    }
    Ok(())
}

#[tauri::command]
async fn usage_history(
    app: State<'_, App>,
    granularity: String,
    offset: u32,
    provider: Option<String>,
    include_disabled: Option<bool>,
    range_start: Option<String>,
    range_end: Option<String>,
    drill_key: Option<String>,
) -> Result<history::HistoryPage, String> {
    let db = Arc::clone(&app.db);
    let swap_lock = Arc::clone(&app.db_swap_lock);
    let gran = history::Granularity::parse(&granularity).map_err(|e| e.to_string())?;
    let inc = include_disabled.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        let _swap_guard = swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
        history::query_with_scope_and_drill(
            &db,
            gran,
            offset,
            provider.as_deref(),
            inc,
            range_start.as_deref(),
            range_end.as_deref(),
            drill_key.as_deref(),
        )
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn reconcile_usage(
    app: State<'_, App>,
    provider: Option<String>,
    include_disabled: Option<bool>,
    range_start: Option<String>,
    range_end: Option<String>,
    limit: Option<u32>,
) -> Result<history::UsageReconciliation, String> {
    let db = Arc::clone(&app.db);
    let swap_lock = Arc::clone(&app.db_swap_lock);
    let inc = include_disabled.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        let _swap_guard = swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
        history::reconcile_usage(
            &db,
            provider.as_deref(),
            inc,
            range_start.as_deref(),
            range_end.as_deref(),
            limit,
        )
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn dashboard_stats(
    app: State<'_, App>,
    provider: Option<String>,
) -> Result<history::DashboardStats, String> {
    let db = Arc::clone(&app.db);
    let swap_lock = Arc::clone(&app.db_swap_lock);
    tauri::async_runtime::spawn_blocking(move || {
        let _swap_guard = swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
        history::dashboard_stats(&db, provider.as_deref()).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn query_analytics(
    app: State<'_, App>,
    provider: Option<String>,
    include_disabled: Option<bool>,
    range_start: Option<String>,
    range_end: Option<String>,
    model: Option<String>,
    project: Option<String>,
    limit: Option<u32>,
) -> Result<analytics::AnalyticsReport, String> {
    let db = app.db.clone();
    let swap_lock = Arc::clone(&app.db_swap_lock);
    tauri::async_runtime::spawn_blocking(move || {
        let _swap_guard = swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
        analytics::query_analytics(
            &db,
            provider.as_deref(),
            include_disabled.unwrap_or(false),
            range_start.as_deref(),
            range_end.as_deref(),
            model.as_deref(),
            project.as_deref(),
            limit,
        )
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("分析查询线程异常: {e}"))?
}

#[tauri::command]
fn set_project_nickname(
    app: State<App>,
    project_key: String,
    nickname: String,
) -> Result<(), String> {
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
    analytics::set_project_nickname(&app.db, &project_key, &nickname).map_err(|e| e.to_string())
}

#[tauri::command]
fn list_project_aliases(app: State<App>) -> Result<std::collections::BTreeMap<String, String>, String> {
    analytics::list_project_aliases(&app.db).map_err(|e| e.to_string())
}

#[tauri::command]
async fn backfill_metadata(app: State<'_, App>) -> Result<analytics::BackfillReport, String> {
    let db = app.db.clone();
    let swap_lock = Arc::clone(&app.db_swap_lock);
    let backup_dir = app.data_dir.join("backups");
    let home = app.home.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _swap_guard = swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
        let mut roots: Vec<(&str, PathBuf)> = Vec::new();
        for id in ["codex", "claude", "antigravity"] {
            for r in discovery::log_roots(id, &home) {
                roots.push((id, r));
            }
        }
        analytics::backfill_metadata_with_backup(&db, &backup_dir, &roots)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("补齐元数据线程异常: {e}"))?
}

#[tauri::command]
async fn query_cost_report(
    app: State<'_, App>,
    provider: Option<String>,
    include_disabled: Option<bool>,
    range_start: Option<String>,
    range_end: Option<String>,
) -> Result<economics::CostReport, String> {
    let db = app.db.clone();
    let swap_lock = Arc::clone(&app.db_swap_lock);
    tauri::async_runtime::spawn_blocking(move || {
        let _swap_guard = swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
        economics::query_cost_report(
            &db,
            provider.as_deref(),
            include_disabled.unwrap_or(false),
            range_start.as_deref(),
            range_end.as_deref(),
        )
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("成本查询线程异常: {e}"))?
}

#[tauri::command]
fn list_pricing_rules(app: State<App>) -> Result<Vec<economics::PricingRule>, String> {
    economics::list_pricing_rules(&app.db).map_err(|e| e.to_string())
}

#[tauri::command]
fn upsert_pricing_rule(app: State<App>, rule: economics::PricingRule) -> Result<(), String> {
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
    economics::upsert_pricing_rule(&app.db, &rule).map_err(|e| e.to_string())
}

#[tauri::command]
fn delete_pricing_rule(app: State<App>, id: String) -> Result<(), String> {
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
    economics::delete_pricing_rule(&app.db, &id).map_err(|e| e.to_string())
}

#[tauri::command]
fn list_budgets(app: State<App>) -> Result<Vec<economics::BudgetRule>, String> {
    economics::list_budgets(&app.db).map_err(|e| e.to_string())
}

#[tauri::command]
fn upsert_budget(app: State<App>, rule: economics::BudgetRule) -> Result<(), String> {
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
    economics::upsert_budget(&app.db, &rule).map_err(|e| e.to_string())
}

#[tauri::command]
fn delete_budget(app: State<App>, id: String) -> Result<(), String> {
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
    economics::delete_budget(&app.db, &id).map_err(|e| e.to_string())
}

#[tauri::command]
async fn evaluate_budgets(app: State<'_, App>) -> Result<Vec<economics::BudgetEvaluation>, String> {
    let db = app.db.clone();
    let swap_lock = Arc::clone(&app.db_swap_lock);
    tauri::async_runtime::spawn_blocking(move || {
        let _swap_guard = swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
        economics::evaluate_budgets(&db).map_err(|e| e.to_string())
    })
        .await
        .map_err(|e| format!("预算评估线程异常: {e}"))?
}

#[tauri::command]
fn query_balance_history(
    app: State<App>,
    account_key: Option<String>,
) -> Result<Vec<economics::BalanceHistorySeries>, String> {
    economics::query_balance_history(&app.db, account_key.as_deref()).map_err(|e| e.to_string())
}

#[tauri::command]
fn query_quota_curves(
    app: State<App>,
    provider: Option<String>,
    account_key: Option<String>,
) -> Result<Vec<economics::QuotaCurveSeries>, String> {
    economics::query_quota_curves(&app.db, provider.as_deref(), account_key.as_deref())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn list_alert_rules(app: State<App>) -> Result<Vec<economics::AlertRuleRecord>, String> {
    economics::list_alert_rules(&app.db).map_err(|e| e.to_string())
}

#[tauri::command]
fn upsert_alert_rule(app: State<App>, rule: economics::AlertRuleRecord) -> Result<(), String> {
    economics::upsert_alert_rule(&app.db, &rule).map_err(|e| e.to_string())
}

#[tauri::command]
fn delete_alert_rule(app: State<App>, id: String) -> Result<(), String> {
    economics::delete_alert_rule(&app.db, &id).map_err(|e| e.to_string())
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
fn record_notification_log(
    app: State<App>,
    dedup_key: String,
    provider: String,
    account_key: String,
    rule_kind: String,
    title: String,
    body: String,
    delivered: bool,
    suppressed_reason: Option<String>,
) -> Result<bool, String> {
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
    economics::record_notification_log(
        &app.db,
        &dedup_key,
        &provider,
        &account_key,
        &rule_kind,
        &title,
        &body,
        delivered,
        suppressed_reason.as_deref(),
    )
    .map_err(|e| e.to_string())
}

#[tauri::command]
fn check_delivered_notifications(
    app: State<App>,
    keys: Vec<(String, String)>,
) -> Result<Vec<(String, String)>, String> {
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
    economics::check_delivered_notifications(&app.db, &keys).map_err(|e| e.to_string())
}

#[tauri::command]
fn list_notification_log(
    app: State<App>,
    limit: Option<u32>,
) -> Result<Vec<economics::NotificationLogEntry>, String> {
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
    economics::list_notification_log(&app.db, limit).map_err(|e| e.to_string())
}

#[tauri::command]
fn query_account_usage(
    app: State<App>,
    provider: Option<String>,
    range_start: Option<String>,
    range_end: Option<String>,
) -> Result<Vec<data_mgmt::AccountUsageBucket>, String> {
    data_mgmt::query_account_usage(
        &app.db,
        provider.as_deref(),
        range_start.as_deref(),
        range_end.as_deref(),
    )
    .map_err(|e| e.to_string())
}

#[tauri::command]
fn list_custom_log_dirs(
    app: State<App>,
    provider: Option<String>,
) -> Result<Vec<data_mgmt::CustomLogDir>, String> {
    data_mgmt::list_custom_log_dirs(&app.db, provider.as_deref()).map_err(|e| e.to_string())
}

#[tauri::command]
fn preview_log_directory(
    app: State<App>,
    provider: String,
    path: String,
) -> Result<data_mgmt::DirPreview, String> {
    let mut existing = discovery::log_roots(&provider, &app.home);
    if provider == "deepseek" {
        existing.extend(dsh::roots(&app.home));
    }
    if let Ok(custom) = data_mgmt::list_custom_log_dirs(&app.db, Some(&provider)) {
        for c in custom {
            existing.push(PathBuf::from(c.path));
        }
    }
    Ok(data_mgmt::preview_log_directory(&provider, &path, &existing))
}

#[tauri::command]
fn add_custom_log_dir(
    app: State<App>,
    provider: String,
    path: String,
) -> Result<data_mgmt::CustomLogDir, String> {
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
    let added =
        data_mgmt::add_custom_log_dir(&app.db, &provider, &path).map_err(|e| e.to_string())?;
    if provider == "deepseek" {
        if let Ok(mut guard) = app.dsh_monitor.try_lock() {
            guard.invalidate_cache();
        } else {
            app.dsh_dirty.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    if let Ok(mut mons) = app.monitors.lock() {
        mons.remove(&provider);
    }
    Ok(added)
}

#[tauri::command]
fn remove_custom_log_dir(app: State<App>, id: i64) -> Result<(), String> {
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
    data_mgmt::remove_custom_log_dir(&app.db, id).map_err(|e| e.to_string())?;
    if let Ok(mut guard) = app.dsh_monitor.try_lock() {
        guard.invalidate_cache();
    } else {
        app.dsh_dirty.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    if let Ok(mut mons) = app.monitors.lock() {
        mons.clear();
    }
    Ok(())
}

#[tauri::command]
fn preview_delete_history(
    app: State<App>,
    provider: String,
    range_start: Option<String>,
    range_end: Option<String>,
    delete_quota_snapshots: bool,
    delete_cursors: bool,
) -> Result<data_mgmt::DeleteImpactPreview, String> {
    data_mgmt::preview_delete_history(
        &app.db,
        &provider,
        range_start.as_deref(),
        range_end.as_deref(),
        delete_quota_snapshots,
        delete_cursors,
    )
    .map_err(|e| e.to_string())
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
fn delete_local_history(
    app: State<App>,
    provider: String,
    range_start: Option<String>,
    range_end: Option<String>,
    delete_quota_snapshots: bool,
    delete_cursors: bool,
    expected_preview_token: Option<String>,
) -> Result<data_mgmt::DeleteResult, String> {
    let token = validate_delete_command_token(expected_preview_token.as_deref())?;
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
    let res = data_mgmt::delete_local_history(
        &app.db,
        &provider,
        range_start.as_deref(),
        range_end.as_deref(),
        delete_quota_snapshots,
        delete_cursors,
        Some(token),
    )
    .map_err(|e| e.to_string())?;
    if provider == "deepseek" {
        if let Ok(mut guard) = app.dsh_monitor.try_lock() {
            guard.invalidate_cache();
        } else {
            app.dsh_dirty.store(true, Ordering::SeqCst);
        }
    }
    if let Ok(mut mons) = app.monitors.lock() {
        mons.remove(&provider);
    }
    Ok(res)
}

#[tauri::command]
async fn preview_reimport_deleted(
    app: State<'_, App>,
    provider: String,
) -> Result<data_mgmt::ReimportPreview, String> {
    let db = Arc::clone(&app.db);
    let lock = Arc::clone(&app.db_swap_lock);
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
        data_mgmt::preview_reimport_deleted(&db, &provider).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("读取排除标记失败: {e}"))?
}

#[tauri::command]
fn allow_reimport_deleted(
    app: State<App>,
    provider: String,
    expected_preview_token: String,
) -> Result<(i64, i64), String> {
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
    let res = data_mgmt::allow_reimport_deleted(&app.db, &provider, &expected_preview_token)
        .map_err(|e| e.to_string())?;
    if provider == "deepseek" {
        if let Ok(mut guard) = app.dsh_monitor.try_lock() {
            guard.invalidate_cache();
        } else {
            app.dsh_dirty.store(true, Ordering::SeqCst);
        }
    }
    if let Ok(mut mons) = app.monitors.lock() {
        mons.remove(&provider);
    }
    Ok(res)
}

#[tauri::command]
fn rescan_platform_only(app: State<App>, provider: String) -> Result<i64, String> {
    let _swap_guard = app.db_swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
    let res = data_mgmt::rescan_platform_only(&app.db, &provider).map_err(|e| e.to_string())?;
    if provider == "deepseek" {
        if let Ok(mut guard) = app.dsh_monitor.try_lock() {
            guard.invalidate_cache();
        } else {
            app.dsh_dirty.store(true, Ordering::SeqCst);
        }
    }
    if let Ok(mut mons) = app.monitors.lock() {
        mons.remove(&provider);
    }
    Ok(res)
}

#[tauri::command]
async fn export_usage_filtered(
    app: State<'_, App>,
    provider: Option<String>,
    include_disabled: Option<bool>,
    range_start: Option<String>,
    range_end: Option<String>,
    format: String,
) -> Result<data_mgmt::ExportResult, String> {
    let db = app.db.clone();
    let swap_lock = Arc::clone(&app.db_swap_lock);
    tauri::async_runtime::spawn_blocking(move || {
        let _swap_guard = swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
        data_mgmt::export_usage_filtered(
            &db,
            provider.as_deref(),
            include_disabled.unwrap_or(false),
            range_start.as_deref(),
            range_end.as_deref(),
            &format,
        )
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("导出线程异常: {e}"))?
}

#[tauri::command]
async fn create_database_backup(app: State<'_, App>) -> Result<data_mgmt::BackupInfo, String> {
    let db = app.db.clone();
    let swap_lock = Arc::clone(&app.db_swap_lock);
    let dir = app.data_dir.join("backups");
    tauri::async_runtime::spawn_blocking(move || {
        let _swap_guard = swap_lock.read().map_err(|_| "数据库切换锁异常".to_string())?;
        data_mgmt::create_database_backup(&db, &dir).map_err(|e| e.to_string())
    })
        .await
        .map_err(|e| format!("备份线程异常: {e}"))?
}

#[tauri::command]
fn inspect_backup_file(path: String) -> Result<data_mgmt::BackupInfo, String> {
    data_mgmt::inspect_backup_file(Path::new(&path)).map_err(|e| e.to_string())
}

#[tauri::command]
async fn restore_database_backup(
    app: State<'_, App>,
    path: String,
    expected_fingerprint: Option<String>,
) -> Result<(data_mgmt::BackupInfo, String), String> {
    let fingerprint = validate_restore_command_fingerprint(expected_fingerprint.as_deref())?.to_string();
    let db = app.db.clone();
    let safety_dir = app.data_dir.join("backups");
    let dsh_mon = Arc::clone(&app.dsh_monitor);
    let monitors = Arc::clone(&app.monitors);
    let swap_lock = Arc::clone(&app.db_swap_lock);
    let restore_flag = Arc::clone(&app.restore_in_progress);
    let querying = Arc::clone(&app.querying);
    if restore_flag
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("已有数据库恢复任务正在执行，请等待完成后再试".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let _reset_flag = AtomicFlagReset(&restore_flag);
        // Wait briefly for any in-flight async quota queries to complete so no old connection can write back.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let busy = querying.lock().map(|s| !s.is_empty()).unwrap_or(false);
            if !busy {
                break;
            }
            if std::time::Instant::now() >= deadline {
                return Err("当前有在线额度查询正在进行，请等待查询结束后再执行恢复".to_string());
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        // Exclusive write lock coordinates ALL collectors, manual imports, settings, deletes, backfills!
        let _swap_write = swap_lock
            .write()
            .map_err(|_| "获取数据库恢复独占锁失败".to_string())?;
        let mut dsh_guard = dsh_mon
            .lock()
            .map_err(|_| "等待 DSH 采集停止失败".to_string())?;
        let mut mons_guard = monitors
            .lock()
            .map_err(|_| "等待本地监控采集停止失败".to_string())?;
        let active_mons: Vec<_> = mons_guard.values().cloned().collect();
        let mut locked_mons = Vec::with_capacity(active_mons.len());
        for m in &active_mons {
            locked_mons.push(m.lock().map_err(|_| "等待平台监控锁失败".to_string())?);
        }
        let result = data_mgmt::restore_database_backup_checked(
            &db,
            Path::new(&path),
            &safety_dir,
            Some(&fingerprint),
        )
        .map(|(info, safety)| (info, safety.to_string_lossy().into_owned()))
        .map_err(|e| e.to_string());
        drop(locked_mons);
        if result.is_ok() {
            mons_guard.clear();
            dsh_guard.invalidate_cache();
        }
        result
    })
    .await
    .map_err(|e| format!("恢复线程异常: {e}"))?
}

#[tauri::command]
async fn diagnose_data_sources(app: State<'_, App>) -> Result<data_mgmt::DiagnosticsReport, String> {
    let db = app.db.clone();
    let home = app.home.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut roots = std::collections::BTreeMap::new();
        for id in ["codex", "antigravity", "claude", "deepseek"] {
            let mut dirs = discovery::log_roots(id, &home);
            if id == "deepseek" {
                dirs.extend(dsh::roots(&home));
            }
            if let Ok(custom) = data_mgmt::list_custom_log_dirs(&db, Some(id)) {
                for c in custom.into_iter().filter(|d| d.enabled) {
                    let p = PathBuf::from(c.path);
                    if !dirs.contains(&p) {
                        dirs.push(p);
                    }
                }
            }
            roots.insert(id.to_string(), dirs);
        }
        data_mgmt::diagnose_data_sources(&db, &roots)
    })
    .await
    .map_err(|e| format!("诊断线程异常: {e}"))?
    .map_err(|e| e.to_string())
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
            let instance_lock = instance::InstanceLock::try_acquire(&path)?;
            if instance_lock.is_none() {
                if let Some(owner_pid) = instance::InstanceLock::read_owner_pid(&path) {
                    desktop::activate_pid(owner_pid);
                }
                eprintln!(
                    "[agent-use] another instance already owns {}, exiting duplicate collector cleanly",
                    path.display()
                );
                app.handle().exit(0);
                return Ok(());
            }
            let db = Store::open(&path.join("monitor.sqlite"))?;
            let home = app.path().home_dir()?;
            if let Some(root) = discovery::log_root("antigravity", &home) {
                if let Err(err) = usage::repair_antigravity_history(&db, &root) {
                    eprintln!("[agent-use] antigravity history repair deferred: {err}");
                }
            }
            let dsh_monitor_inst = dsh::DshMonitor::default();
            let dsh_progress = dsh_monitor_inst.progress_handle();
            let dsh_paused = dsh_monitor_inst.pause_handle();
            let dsh_dirty = dsh_monitor_inst.dirty_handle();
            app.manage(App {
                db: Arc::new(db),
                home,
                data_dir: path.clone(),
                explicit_statusline_path,
                deepseek_key_store: deepseek::default_key_store(&path),
                dsh_monitor: Arc::new(Mutex::new(dsh_monitor_inst)),
                dsh_progress,
                dsh_paused,
                dsh_dirty,
                db_swap_lock: Arc::new(RwLock::new(())),
                restore_in_progress: Arc::new(AtomicBool::new(false)),
                _instance_lock: instance_lock,
                querying: Arc::default(),
                monitors: Arc::default(),
                expanded_size: Mutex::new((660.0, 800.0)),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            desktop::update_menu,
            desktop::login_item,
            desktop::desktop_notification,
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
            usage_data_version,
            scan_progress,
            pause_scan,
            resume_scan,
            usage_history,
            reconcile_usage,
            dashboard_stats,
            query_analytics,
            set_project_nickname,
            list_project_aliases,
            backfill_metadata,
            query_cost_report,
            list_pricing_rules,
            upsert_pricing_rule,
            delete_pricing_rule,
            list_budgets,
            upsert_budget,
            delete_budget,
            evaluate_budgets,
            query_balance_history,
            query_quota_curves,
            list_alert_rules,
            upsert_alert_rule,
            delete_alert_rule,
            record_notification_log,
            check_delivered_notifications,
            list_notification_log,
            query_account_usage,
            list_custom_log_dirs,
            preview_log_directory,
            add_custom_log_dir,
            remove_custom_log_dir,
            preview_delete_history,
            delete_local_history,
            preview_reimport_deleted,
            allow_reimport_deleted,
            rescan_platform_only,
            export_usage_filtered,
            create_database_backup,
            inspect_backup_file,
            restore_database_backup,
            diagnose_data_sources,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_layer_rejects_missing_or_blank_delete_preview_token() {
        assert!(validate_delete_command_token(None).is_err());
        assert!(validate_delete_command_token(Some("")).is_err());
        assert!(validate_delete_command_token(Some("   \t\n  ")).is_err());
        assert_eq!(validate_delete_command_token(Some(" abc123 ")), Ok("abc123"));
    }

    #[test]
    fn command_layer_rejects_missing_or_blank_restore_fingerprint() {
        assert!(validate_restore_command_fingerprint(None).is_err());
        assert!(validate_restore_command_fingerprint(Some("")).is_err());
        assert!(validate_restore_command_fingerprint(Some("   ")).is_err());
        assert_eq!(
            validate_restore_command_fingerprint(Some(" deadbeef ")),
            Ok("deadbeef")
        );
    }
}
