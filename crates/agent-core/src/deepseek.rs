use crate::{
    quota::{stable_account_id, BalanceInfo, Quota, QuotaRefreshResult},
    store::Store,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    io::Write as _,
    path::Path,
    process::{Command as StdCommand, Stdio},
    sync::Mutex,
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command as TokioCommand, time::timeout};

pub const DEFAULT_BALANCE_URL: &str = "https://api.deepseek.com/user/balance";
pub const KEYCHAIN_SERVICE: &str = "dev.agentuse.desktop.deepseek";
pub const KEYCHAIN_ACCOUNT: &str = "api_key";

pub const SOURCE_OPEN_PLATFORM_API: &str = "open_platform_api";
pub const SOURCE_THIRD_PARTY_CLIENT: &str = "third_party_client";
pub const SOURCE_WEB_OR_DESKTOP: &str = "web_or_desktop";

pub fn source_display_name(code: &str) -> &'static str {
    match code {
        crate::dsh::SOURCE => "DSH 本机日志",
        SOURCE_THIRD_PARTY_CLIENT => "第三方客户端",
        SOURCE_WEB_OR_DESKTOP => "网页/桌面聊天",
        _ => "开放平台 API",
    }
}

pub fn normalize_source_code(raw: Option<&str>, default_source: &str) -> &'static str {
    let pick = |s: &str| -> Option<&'static str> {
        let lower = s.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return None;
        }
        if lower.contains("third_party")
            || lower.contains("client")
            || lower.contains("codex")
            || lower.contains("claude")
            || lower.contains("cherry")
            || lower.contains("chatbox")
            || lower.contains("cursor")
            || lower.contains("opencode")
            || lower.contains("第三方")
        {
            return Some(SOURCE_THIRD_PARTY_CLIENT);
        }
        if lower.contains("web")
            || lower.contains("desktop")
            || lower.contains("chat_export")
            || lower.contains("网页")
            || lower.contains("桌面")
        {
            return Some(SOURCE_WEB_OR_DESKTOP);
        }
        if lower.contains("api")
            || lower.contains("open_platform")
            || lower.contains("platform")
            || lower.contains("开放平台")
        {
            return Some(SOURCE_OPEN_PLATFORM_API);
        }
        None
    };
    raw.and_then(pick)
        .or_else(|| pick(default_source))
        .unwrap_or(SOURCE_OPEN_PLATFORM_API)
}

pub trait DeepSeekKeyStore: Send + Sync {
    fn get_stored(&self) -> Result<Option<String>>;
    fn set_stored(&self, key: &str) -> Result<()>;
    fn delete_stored(&self) -> Result<()>;
}

#[derive(Default)]
pub struct MacKeychainStore {
    service: String,
    account: String,
}

impl MacKeychainStore {
    pub fn new() -> Self {
        Self {
            service: KEYCHAIN_SERVICE.to_string(),
            account: KEYCHAIN_ACCOUNT.to_string(),
        }
    }
}

/// Cross-platform fallback credential store for Windows/Linux (owner-only file permission `0600` on Unix).
pub struct LocalPrivateKeyFileStore {
    path: std::path::PathBuf,
}

impl LocalPrivateKeyFileStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(".deepseek_api_key"),
        }
    }
}

impl DeepSeekKeyStore for LocalPrivateKeyFileStore {
    fn get_stored(&self) -> Result<Option<String>> {
        match std::fs::read_to_string(&self.path) {
            Ok(raw) => {
                let s = raw.trim().to_string();
                Ok((!s.is_empty()).then_some(s))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).context("读取本地凭据文件失败"),
        }
    }
    fn set_stored(&self, key: &str) -> Result<()> {
        let clean = validate_api_key(key)?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&self.path, format!("{clean}\n"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }
    fn delete_stored(&self) -> Result<()> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).context("删除本地凭据文件失败"),
        }
    }
}

/// Returns the platform-appropriate DeepSeek credential store (macOS Keychain on macOS,
/// restricted local store on Windows/Linux).
pub fn default_key_store(data_dir: &Path) -> std::sync::Arc<dyn DeepSeekKeyStore> {
    #[cfg(target_os = "macos")]
    {
        let _ = data_dir;
        std::sync::Arc::new(MacKeychainStore::new())
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::sync::Arc::new(LocalPrivateKeyFileStore::new(data_dir))
    }
}

fn validate_api_key(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    ensure!(!trimmed.is_empty(), "DeepSeek API Key 不能为空");
    ensure!(
        !trimmed.chars().any(|c| c.is_control()),
        "DeepSeek API Key 包含无效控制字符"
    );
    Ok(trimmed.to_string())
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn decode_keychain_secret_output(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(hex_body) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")) {
        if hex_body.len() % 2 == 0 && hex_body.bytes().all(|b| b.is_ascii_hexdigit()) {
            let mut bytes = Vec::with_capacity(hex_body.len() / 2);
            let mut ok = true;
            for chunk in hex_body.as_bytes().chunks_exact(2) {
                let Ok(s) = std::str::from_utf8(chunk) else {
                    ok = false;
                    break;
                };
                if let Ok(val) = u8::from_str_radix(s, 16) {
                    bytes.push(val);
                } else {
                    ok = false;
                    break;
                }
            }
            if ok {
                if let Ok(decoded) = String::from_utf8(bytes) {
                    return decoded.trim().to_string();
                }
            }
        }
    }
    trimmed.to_string()
}

pub fn sanitize_secret(message: &str, secret: &str) -> String {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return message.to_string();
    }
    message.replace(trimmed, "[已隐藏]")
}

impl DeepSeekKeyStore for MacKeychainStore {
    fn get_stored(&self) -> Result<Option<String>> {
        let out = StdCommand::new("/usr/bin/security")
            .args([
                "find-generic-password",
                "-s",
                &self.service,
                "-a",
                &self.account,
                "-w",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .context("无法调用 macOS 系统钥匙串读取 DeepSeek API Key")?;

        if out.status.code() == Some(44) {
            return Ok(None);
        }
        if !out.status.success() {
            bail!("无法从 macOS 系统钥匙串读取 DeepSeek API Key，请检查钥匙串访问权限");
        }
        let secret = decode_keychain_secret_output(&String::from_utf8_lossy(&out.stdout));
        if secret.is_empty() {
            Ok(None)
        } else {
            Ok(Some(secret))
        }
    }

    fn set_stored(&self, key: &str) -> Result<()> {
        let clean = validate_api_key(key)?;
        let hex = encode_hex(clean.as_bytes());
        // Pass command via stdin (`security -i`) so the secret NEVER appears in process argv!
        let mut child = StdCommand::new("/usr/bin/security")
            .arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("无法调用 macOS 系统钥匙串保存 DeepSeek API Key")?;
        if let Some(mut stdin) = child.stdin.take() {
            let cmd_line = format!(
                "add-generic-password -U -s {} -a {} -l \"Agent Use DeepSeek API Key\" -X {}\n",
                self.service, self.account, hex
            );
            stdin
                .write_all(cmd_line.as_bytes())
                .context("写入 macOS 系统钥匙串失败")?;
        }
        let out = child
            .wait_with_output()
            .context("等待 macOS 系统钥匙串保存完成失败")?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !out.status.success() || stderr.contains("security:") {
            bail!("保存 DeepSeek API Key 到 macOS 系统钥匙串失败，请确认登录钥匙串已解锁");
        }
        Ok(())
    }

    fn delete_stored(&self) -> Result<()> {
        let out = StdCommand::new("/usr/bin/security")
            .args([
                "delete-generic-password",
                "-s",
                &self.service,
                "-a",
                &self.account,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .context("无法调用 macOS 系统钥匙串移除 DeepSeek API Key")?;
        if out.status.code() == Some(44) || out.status.success() {
            return Ok(());
        }
        bail!("从 macOS 系统钥匙串移除 DeepSeek API Key 失败")
    }
}

/// In-memory credential store for deterministic tests (never touches the user's real macOS Keychain).
#[derive(Default)]
pub struct MemoryKeyStore {
    inner: Mutex<Option<String>>,
}

impl MemoryKeyStore {
    pub fn with_key(key: Option<&str>) -> Self {
        Self {
            inner: Mutex::new(key.map(|s| s.to_string())),
        }
    }
}

impl DeepSeekKeyStore for MemoryKeyStore {
    fn get_stored(&self) -> Result<Option<String>> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| anyhow!("密钥存储锁异常"))?;
        Ok(guard.clone())
    }

    fn set_stored(&self, key: &str) -> Result<()> {
        let clean = validate_api_key(key)?;
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| anyhow!("密钥存储锁异常"))?;
        *guard = Some(clean);
        Ok(())
    }

    fn delete_stored(&self) -> Result<()> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| anyhow!("密钥存储锁异常"))?;
        *guard = None;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeepSeekSourceSummary {
    pub source: String,
    pub label: String,
    pub records: i64,
    pub tokens: i64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct DeepSeekMutationResponse {
    pub status: DeepSeekStatus,
    pub settings: Option<crate::store::Settings>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct DeepSeekImportResponse {
    pub result: DeepSeekImportResult,
    pub status: DeepSeekStatus,
    pub settings: Option<crate::store::Settings>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeepSeekStatus {
    pub configured: bool,
    /// "keychain" | "env" | "none"
    pub source: String,
    pub desktop_installed: bool,
    pub usage_sources: Vec<DeepSeekSourceSummary>,
}

pub fn env_api_key() -> Option<String> {
    std::env::var("DEEPSEEK_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn resolve_api_key(
    key_store: &dyn DeepSeekKeyStore,
    env_override: Option<&str>,
) -> Result<Option<(String, &'static str)>> {
    if let Some(k) = key_store.get_stored()? {
        let trimmed = k.trim();
        if !trimmed.is_empty() {
            return Ok(Some((trimmed.to_string(), "keychain")));
        }
    }
    if let Some(env_k) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(Some((env_k.to_string(), "env")));
    }
    Ok(None)
}

pub fn key_fingerprint(api_key: &str) -> Option<String> {
    stable_account_id("deepseek", api_key)
}

pub fn status_with_store(
    store: &Store,
    key_store: &dyn DeepSeekKeyStore,
    env_override: Option<&str>,
    desktop_installed: bool,
) -> Result<DeepSeekStatus> {
    let resolved = resolve_api_key(key_store, env_override)?;
    let (configured, source) = match resolved {
        Some((_, src)) => (true, src.to_string()),
        None => (false, "none".to_string()),
    };
    let usage_sources = usage_source_summaries(store)?;
    Ok(DeepSeekStatus {
        configured,
        source,
        desktop_installed,
        usage_sources,
    })
}

pub fn set_api_key_with_store(
    store: &Store,
    key_store: &dyn DeepSeekKeyStore,
    api_key: &str,
) -> Result<()> {
    key_store.set_stored(api_key)?;
    // Always wipe previous account's cached balance and bump generation atomically so any
    // in-flight refresh from the previous account is discarded.
    store.clear_quota_and_bump_generation("deepseek")?;
    Ok(())
}

pub fn remove_api_key_with_store(
    store: &Store,
    key_store: &dyn DeepSeekKeyStore,
) -> Result<()> {
    key_store.delete_stored()?;
    // Always wipe previous account's cached balance and bump generation atomically so any
    // in-flight refresh cannot resurrect cleared balance.
    store.clear_quota_and_bump_generation("deepseek")?;
    Ok(())
}

fn parse_amount_string(val: Option<&Value>, field: &str) -> Result<String> {
    let v = val.with_context(|| format!("DeepSeek 余额响应缺少字段 {field}"))?;
    if let Some(raw) = v.as_str() {
        let trimmed = raw.trim();
        let parsed: f64 = trimmed
            .parse()
            .with_context(|| format!("DeepSeek 余额字段 {field} 数值无效"))?;
        ensure!(
            parsed.is_finite() && parsed >= 0.0,
            "DeepSeek 余额字段 {field} 超出有效范围"
        );
        return Ok(trimmed.to_string());
    }
    if let Some(n) = v.as_f64() {
        ensure!(
            n.is_finite() && n >= 0.0,
            "DeepSeek 余额字段 {field} 超出有效范围"
        );
        return Ok(format!("{n:.2}"));
    }
    bail!("DeepSeek 余额字段 {field} 格式无效")
}

/// Parses official `GET https://api.deepseek.com/user/balance` JSON response strictly without
/// inventing percentages, quota windows, or reset countdowns.
pub fn parse_balance_response_value(
    val: &Value,
    account_id: Option<String>,
    checked_at: i64,
) -> Result<Quota> {
    let obj = val
        .as_object()
        .context("DeepSeek 余额接口返回格式无效")?;
    let is_available = obj
        .get("is_available")
        .and_then(|v| v.as_bool())
        .context("DeepSeek 余额响应缺少 is_available")?;
    let infos = obj
        .get("balance_infos")
        .and_then(|v| v.as_array())
        .context("DeepSeek 余额响应缺少 balance_infos")?;

    let mut balances = Vec::with_capacity(infos.len());
    for entry in infos {
        let eobj = entry
            .as_object()
            .context("DeepSeek balance_infos 条目格式无效")?;
        let currency = eobj
            .get("currency")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_uppercase())
            .filter(|s| !s.is_empty())
            .context("DeepSeek balance_infos 条目缺少 currency")?;
        let total_balance = parse_amount_string(eobj.get("total_balance"), "total_balance")?;
        let granted_balance = parse_amount_string(eobj.get("granted_balance"), "granted_balance")?;
        let topped_up_balance =
            parse_amount_string(eobj.get("topped_up_balance"), "topped_up_balance")?;
        balances.push(BalanceInfo {
            currency,
            total_balance,
            granted_balance,
            topped_up_balance,
        });
    }

    Ok(Quota {
        provider: "deepseek".into(),
        account_id,
        account: "DeepSeek API".into(),
        plan: None,
        checked_at,
        source: "DeepSeek API".into(),
        source_kind: "live_query".into(),
        ai_credits: None,
        balance_available: Some(is_available),
        balances,
        windows: Vec::new(),
    })
}

fn classify_balance_http_error(status: u16) -> String {
    match status {
        401 | 403 => "DeepSeek API Key 无效或已失效，请在设置中更换有效密钥".into(),
        402 => "DeepSeek 账户余额不足或计费受限".into(),
        429 => "DeepSeek 余额查询受到限流，请稍后重试".into(),
        500..=599 => "DeepSeek 服务暂时不可用，请稍后重试".into(),
        _ => format!("DeepSeek 余额查询失败（HTTP {status}），请稍后重试"),
    }
}

fn classify_curl_transport_error(exit_code: Option<i32>, stderr: &str) -> String {
    let lower = stderr.to_ascii_lowercase();
    if exit_code == Some(28) || lower.contains("timed out") || lower.contains("timeout") {
        return "DeepSeek 余额查询超时，请稍后重试".into();
    }
    if matches!(exit_code, Some(6 | 7 | 35 | 52 | 56 | 60))
        || lower.contains("could not resolve")
        || lower.contains("failed to connect")
        || lower.contains("connection refused")
        || lower.contains("ssl")
        || lower.contains("tls")
        || lower.contains("network")
    {
        return "无法连接 DeepSeek API，请检查网络或代理设置后重试".into();
    }
    "DeepSeek 余额网络请求失败，请稍后重试".into()
}

pub async fn query_balance_at(url: &str, api_key: &str, limit: Duration) -> Result<Quota> {
    query_balance_with_curl_bin(Path::new("/usr/bin/curl"), url, api_key, limit).await
}

pub async fn query_balance_with_curl_bin(
    curl_bin: &Path,
    url: &str,
    api_key: &str,
    limit: Duration,
) -> Result<Quota> {
    let clean_key = validate_api_key(api_key)?;
    let max_time = limit.as_secs().max(1).to_string();
    let mut child = TokioCommand::new(curl_bin)
        .args([
            "--silent",
            "--show-error",
            "--location",
            "--max-time",
            &max_time,
            "--config",
            "-",
            "--write-out",
            "\n%{http_code}",
            url,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("无法启动网络请求工具查询 DeepSeek 余额")?;

    if let Some(mut stdin) = child.stdin.take() {
        let escaped_key = clean_key.replace('\\', "\\\\").replace('"', "\\\"");
        let cfg = format!(
            "header = \"Authorization: Bearer {escaped_key}\"\nheader = \"Accept: application/json\"\n"
        );
        stdin
            .write_all(cfg.as_bytes())
            .await
            .context("传递 DeepSeek 鉴权请求头失败")?;
        stdin.shutdown().await.ok();
    }

    let output = timeout(limit + Duration::from_secs(2), child.wait_with_output())
        .await
        .map_err(|_| anyhow!("DeepSeek 余额查询超时，请稍后重试"))?
        .context("等待 DeepSeek 余额响应失败")?;

    if !output.status.success() {
        let stderr = sanitize_secret(&String::from_utf8_lossy(&output.stderr), &clean_key);
        bail!("{}", classify_curl_transport_error(output.status.code(), &stderr));
    }

    let raw_out = String::from_utf8_lossy(&output.stdout);
    let (body, status_str) = raw_out
        .rsplit_once('\n')
        .context("DeepSeek 余额响应格式异常")?;
    let status_code: u16 = status_str
        .trim()
        .parse()
        .context("无法解析 DeepSeek HTTP 状态码")?;

    if status_code != 200 {
        bail!("{}", classify_balance_http_error(status_code));
    }

    let parsed: Value = serde_json::from_str(body.trim())
        .map_err(|_| anyhow!("DeepSeek 余额接口返回了无法解析的 JSON 数据"))?;
    let account_id = key_fingerprint(&clean_key);
    parse_balance_response_value(&parsed, account_id, chrono::Utc::now().timestamp())
        .map_err(|e| anyhow!("{}", sanitize_secret(&e.to_string(), &clean_key)))
}

pub fn cached_balance_for_current_key(
    store: &Store,
    key_store: &dyn DeepSeekKeyStore,
    env_override: Option<&str>,
) -> Result<Option<Quota>> {
    let Some((api_key, _)) = resolve_api_key(key_store, env_override)? else {
        return Ok(None);
    };
    let account_id = key_fingerprint(&api_key);
    let cached = store.cached_quota_for("deepseek", account_id.as_deref())?;
    Ok(cached)
}

/// Production entry point: strictly locked to official `https://api.deepseek.com/user/balance`
/// so real API keys are never sent to any overridden endpoint.
pub async fn refresh_official_balance_with_store(
    store: &Store,
    key_store: &dyn DeepSeekKeyStore,
    env_override: Option<&str>,
    limit: Duration,
) -> Result<QuotaRefreshResult> {
    refresh_balance_with_curl_bin(
        store,
        key_store,
        env_override,
        Path::new("/usr/bin/curl"),
        DEFAULT_BALANCE_URL,
        limit,
    )
    .await
}

pub async fn refresh_balance_with_store(
    store: &Store,
    key_store: &dyn DeepSeekKeyStore,
    env_override: Option<&str>,
    balance_url: &str,
    limit: Duration,
) -> Result<QuotaRefreshResult> {
    refresh_balance_with_curl_bin(
        store,
        key_store,
        env_override,
        Path::new("/usr/bin/curl"),
        balance_url,
        limit,
    )
    .await
}

pub async fn refresh_balance_with_curl_bin(
    store: &Store,
    key_store: &dyn DeepSeekKeyStore,
    env_override: Option<&str>,
    curl_bin: &Path,
    balance_url: &str,
    limit: Duration,
) -> Result<QuotaRefreshResult> {
    store.enabled_agent("deepseek")?;
    let start_gen = store.quota_generation("deepseek")?;
    let Some((api_key, _)) = resolve_api_key(key_store, env_override)? else {
        return Ok(QuotaRefreshResult {
            quota: None,
            fresh: false,
            message: Some("尚未配置 DeepSeek API Key，请在「平台与设置」中连接 DeepSeek API".into()),
            error: None,
            retry_after_secs: None,
            stale: false,
        });
    };

    let account_id = key_fingerprint(&api_key);
    let is_still_current = || -> Result<bool> {
        if store.quota_generation("deepseek")? != start_gen {
            return Ok(false);
        }
        let current_fp = resolve_api_key(key_store, env_override)?
            .and_then(|(k, _)| key_fingerprint(&k));
        Ok(current_fp == account_id)
    };

    match query_balance_with_curl_bin(curl_bin, balance_url, &api_key, limit).await {
        Ok(live_q) => {
            if !is_still_current()? {
                return Ok(QuotaRefreshResult {
                    quota: None,
                    fresh: false,
                    message: None,
                    error: None,
                    retry_after_secs: None,
                    stale: true,
                });
            }
            let (effective, _updated, _note, stale) =
                store.merge_quota_for_generation("deepseek", start_gen, &live_q)?;
            if stale || !is_still_current()? {
                return Ok(QuotaRefreshResult {
                    quota: None,
                    fresh: false,
                    message: None,
                    error: None,
                    retry_after_secs: None,
                    stale: true,
                });
            }
            Ok(QuotaRefreshResult {
                quota: effective.or(Some(live_q)),
                fresh: true,
                message: None,
                error: None,
                retry_after_secs: None,
                stale: false,
            })
        }
        Err(err) => {
            if !is_still_current()? {
                return Ok(QuotaRefreshResult {
                    quota: None,
                    fresh: false,
                    message: None,
                    error: None,
                    retry_after_secs: None,
                    stale: true,
                });
            }
            let err_msg = sanitize_secret(&err.to_string(), &api_key);
            let retry_after_secs = if err_msg.contains("限流") {
                Some(300)
            } else {
                Some(120)
            };
            let cached = store.cached_quota_for("deepseek", account_id.as_deref())?;
            if !is_still_current()? {
                return Ok(QuotaRefreshResult {
                    quota: None,
                    fresh: false,
                    message: None,
                    error: None,
                    retry_after_secs: None,
                    stale: true,
                });
            }
            let note = if cached.is_some() {
                format!("{err_msg}，已保留上次查询余额")
            } else {
                err_msg.clone()
            };
            Ok(QuotaRefreshResult {
                quota: cached,
                fresh: false,
                message: Some(note),
                error: Some(err_msg),
                retry_after_secs,
                stale: false,
            })
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedDeepSeekRecord {
    pub session: String,
    pub response_id: String,
    pub at: i64,
    pub at_ns: i64,
    pub tokens: i64,
    pub input: Option<i64>,
    pub cache_read: Option<i64>,
    pub cache_write: Option<i64>,
    pub output: Option<i64>,
    pub reasoning: Option<i64>,
    pub model: Option<String>,
    pub project: Option<String>,
    pub source_code: &'static str,
    pub is_final: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeepSeekImportResult {
    pub imported: usize,
    pub updated: usize,
    pub in_progress: usize,
    pub duplicates: usize,
    pub cross_client_overlaps: usize,
    pub skipped_other_platform: usize,
    pub unverifiable: usize,
    pub malformed_lines: usize,
    pub total_tokens_imported: i64,
}

fn parse_timestamp_pair(val: Option<&Value>) -> Option<(i64, i64)> {
    let v = val?;
    if let Some(raw) = v.as_str() {
        let dt = chrono::DateTime::parse_from_rfc3339(raw.trim()).ok()?;
        let at = dt.timestamp();
        let at_ns = dt.timestamp_nanos_opt().unwrap_or(at.saturating_mul(1_000_000_000));
        return Some((at, at_ns));
    }
    if let Some(num) = v.as_i64().filter(|&n| n > 0) {
        if num >= 10_000_000_000 {
            // Milliseconds Unix epoch
            let at = num / 1000;
            let rem_ms = num % 1000;
            let at_ns = at
                .saturating_mul(1_000_000_000)
                .saturating_add(rem_ms.saturating_mul(1_000_000));
            return Some((at, at_ns));
        }
        return Some((num, num.saturating_mul(1_000_000_000)));
    }
    if let Some(num_f) = v.as_f64().filter(|n| n.is_finite() && *n > 0.0) {
        let at = num_f as i64;
        return Some((at, at.saturating_mul(1_000_000_000)));
    }
    None
}

fn nonneg_i64(obj: &serde_json::Map<String, Value>, key: &str) -> Option<i64> {
    obj.get(key).and_then(|v| v.as_i64()).filter(|&n| n >= 0)
}

/// Extracts official DeepSeek token usage without ever double-counting sub-fields
/// (`prompt_cache_hit_tokens` is already included in `prompt_tokens`;
/// `input_tokens_details.cached_tokens` is already included in `input_tokens`;
/// `reasoning_tokens` is already included in `completion_tokens`/`output_tokens`).
fn extract_usage_tokens(usage: &Value) -> Option<(i64, Option<i64>, Option<i64>, Option<i64>)> {
    let u = usage.as_object()?;
    // A malformed counter must not disappear into a fallback total.
    for key in [
        "total_tokens",
        "prompt_tokens",
        "completion_tokens",
        "input_tokens",
        "output_tokens",
        "prompt_cache_hit_tokens",
        "prompt_cache_miss_tokens",
        "cached_input_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
    ] {
        if u.get(key)
            .is_some_and(|v| !v.is_null() && v.as_i64().is_none_or(|n| n < 0))
        {
            return None;
        }
    }
    for details in ["prompt_tokens_details", "input_tokens_details"] {
        if let Some(v) = u.get(details).and_then(|v| v.get("cached_tokens")) {
            if !v.is_null() && v.as_i64().is_none_or(|n| n < 0) {
                return None;
            }
        }
    }

    let prompt_tokens = nonneg_i64(u, "prompt_tokens");
    let completion_tokens = nonneg_i64(u, "completion_tokens");
    let input_tokens = nonneg_i64(u, "input_tokens");
    let output_tokens = nonneg_i64(u, "output_tokens");

    let cache_hit = nonneg_i64(u, "prompt_cache_hit_tokens")
        .or_else(|| {
            u.get("prompt_tokens_details")
                .and_then(|d| d.as_object())
                .and_then(|d| nonneg_i64(d, "cached_tokens"))
        })
        .or_else(|| {
            u.get("input_tokens_details")
                .and_then(|d| d.as_object())
                .and_then(|d| nonneg_i64(d, "cached_tokens"))
        })
        .or_else(|| nonneg_i64(u, "cached_input_tokens"))
        .or_else(|| nonneg_i64(u, "cache_read_input_tokens"));
    let cache_miss = nonneg_i64(u, "prompt_cache_miss_tokens");
    let cache_create_anthropic = nonneg_i64(u, "cache_creation_input_tokens");
    let cache_read_anthropic = nonneg_i64(u, "cache_read_input_tokens");

    let effective_input =
        prompt_tokens
            .or(input_tokens)
            .or_else(|| match (cache_hit, cache_miss) {
                (Some(h), Some(m)) => h.checked_add(m),
                _ => None,
            });
    let effective_output = completion_tokens.or(output_tokens);

    // Priority 1: Always trust official `total_tokens` when present.
    if let Some(total) = nonneg_i64(u, "total_tokens") {
        return Some((total, effective_input, cache_hit, effective_output));
    }

    // Priority 2: Protocol-specific summation without double-counting nested breakdowns.
    // Chat Completions API: prompt_tokens (already includes cache hit+miss) + completion_tokens (already includes reasoning).
    if let (Some(p), Some(c)) = (prompt_tokens, completion_tokens) {
        return Some((p.checked_add(c)?, Some(p), cache_hit, Some(c)));
    }

    // Anthropic-compatible API (/anthropic/v1/messages): input_tokens excludes cache_read/cache_creation.
    if cache_read_anthropic.is_some() || cache_create_anthropic.is_some() {
        if let (Some(i), Some(o)) = (input_tokens, output_tokens) {
            let total = i
                .checked_add(o)?
                .checked_add(cache_read_anthropic.unwrap_or(0))?
                .checked_add(cache_create_anthropic.unwrap_or(0))?;
            return Some((total, Some(i), cache_read_anthropic, Some(o)));
        }
    }

    // Responses API (/responses): input_tokens (already includes cached_tokens) + output_tokens (already includes reasoning_tokens).
    if let (Some(i), Some(o)) = (input_tokens, output_tokens) {
        return Some((i.checked_add(o)?, Some(i), cache_hit, Some(o)));
    }

    // Fallback when only prompt_cache_hit_tokens + prompt_cache_miss_tokens + completion_tokens are reported.
    if let (Some(h), Some(m), Some(c)) = (cache_hit, cache_miss, effective_output) {
        let inp = h.checked_add(m)?;
        return Some((inp.checked_add(c)?, Some(inp), Some(h), Some(c)));
    }

    None
}

const MODEL_KEYS: &[&str] = &["model", "model_name", "modelName", "model_id", "modelId"];
const PROVIDER_KEYS: &[&str] = &[
    "provider",
    "vendor",
    "api_provider",
    "apiProvider",
    "model_provider",
    "modelProvider",
    "provider_id",
    "providerId",
];
const ENDPOINT_KEYS: &[&str] = &[
    "base_url",
    "baseUrl",
    "endpoint",
    "url",
    "api_base",
    "apiBase",
    "api_url",
    "apiUrl",
    "endpoint_url",
    "endpointUrl",
    "request_url",
    "requestUrl",
];

fn is_deepseek_model(model: &str) -> bool {
    model.trim().to_ascii_lowercase().contains("deepseek")
}

fn extract_endpoint_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return None;
    }
    let after_scheme = if let Some((scheme, rest)) = trimmed.split_once("://") {
        if !matches!(scheme, "https" | "http") {
            return None;
        }
        rest
    } else if trimmed.contains('.') && !trimmed.contains(char::is_whitespace) {
        trimmed.as_str()
    } else {
        return None;
    };
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim();
    if authority.is_empty()
        || authority
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, hp)| hp)
        .unwrap_or(authority);
    let (host, port) = if let Some(rest) = host_port.strip_prefix('[') {
        let (ipv6_host, after_bracket) = rest.split_once(']')?;
        ipv6_host.parse::<std::net::Ipv6Addr>().ok()?;
        let port = if after_bracket.is_empty() {
            None
        } else {
            Some(after_bracket.strip_prefix(':')?)
        };
        (ipv6_host, port)
    } else if let Some((h, port)) = host_port.split_once(':') {
        (h, Some(port))
    } else {
        (host_port, None)
    };
    if let Some(port) = port {
        if !port.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        port.parse::<u16>().ok()?;
    }
    let host = host.trim_end_matches('.');
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

fn host_matches_domain(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

fn is_official_deepseek_host(host: &str) -> bool {
    host_matches_domain(host, "deepseek.com")
}

/// Pure host-only classifier (leaf function; never recurses).
/// - `Some(true)`  -> official DeepSeek domain (`deepseek.com` or `*.deepseek.com`)
/// - `Some(false)` -> explicit competing platform domain/host
/// - `None`        -> neutral/custom proxy or unrecognized host
fn classify_url_host(host: &str) -> Option<bool> {
    if is_official_deepseek_host(host) {
        return Some(true);
    }
    const OTHER_PLATFORM_DOMAINS: &[&str] = &[
        "openai.com",
        "anthropic.com",
        "googleapis.com",
        "dashscope.aliyuncs.com",
        "dashscope-intl.aliyuncs.com",
        "moonshot.cn",
        "moonshot.ai",
        "bigmodel.cn",
        "baichuan-ai.com",
        "minimax.chat",
        "minimaxi.com",
        "mistral.ai",
        "cohere.ai",
        "cohere.com",
        "x.ai",
        "perplexity.ai",
        "groq.com",
    ];
    if OTHER_PLATFORM_DOMAINS
        .iter()
        .any(|d| host_matches_domain(host, d))
    {
        return Some(false);
    }
    const OTHER_HOST_TOKENS: &[&str] = &[
        "openai",
        "anthropic",
        "claude",
        "gemini",
        "vertex",
        "dashscope",
        "moonshot",
        "bigmodel",
        "baichuan",
        "minimax",
        "mistral",
        "cohere",
        "perplexity",
    ];
    if OTHER_HOST_TOKENS.iter().any(|tok| host.contains(tok)) {
        return Some(false);
    }
    None
}

/// Pure non-URL provider/vendor label classifier (leaf function; never handles URLs or recurses).
fn classify_provider_label(lower: &str) -> Option<bool> {
    if lower.is_empty() {
        return None;
    }
    if lower.contains("deepseek") {
        return Some(true);
    }
    if matches!(
        lower,
        "custom"
            | "openai-compatible"
            | "openai_compatible"
            | "openai compatible"
            | "anthropic-compatible"
            | "anthropic_compatible"
            | "anthropic compatible"
    ) {
        return None;
    }
    const OTHER_PLATFORMS: &[&str] = &[
        "openai",
        "api.openai.com",
        "anthropic",
        "api.anthropic.com",
        "claude",
        "google",
        "gemini",
        "generativelanguage.googleapis.com",
        "vertex",
        "qwen",
        "dashscope",
        "moonshot",
        "kimi",
        "zhipu",
        "bigmodel",
        "baichuan",
        "minimax",
        "mistral",
        "cohere",
        "xai",
        "api.x.ai",
        "grok",
        "perplexity",
    ];
    if OTHER_PLATFORMS.iter().any(|p| lower.contains(p)) {
        return Some(false);
    }
    None
}

/// Provider and endpoint fields may both contain a URL, bare host or label.
/// Invalid addresses must not fall back to substring matching on the label.
fn classify_provider_hint(raw: &str) -> Option<bool> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("://") || trimmed.contains('.') {
        return extract_endpoint_host(trimmed).and_then(|host| classify_url_host(&host));
    }
    classify_provider_label(&trimmed.to_ascii_lowercase())
}

fn collect_nonempty_strs<'a>(
    obj: &'a serde_json::Map<String, Value>,
    inner: Option<&'a serde_json::Map<String, Value>>,
    keys: &[&str],
) -> Vec<&'a str> {
    let mut containers: Vec<&'a serde_json::Map<String, Value>> = vec![obj];
    if let Some(inner_obj) = inner {
        containers.push(inner_obj);
    }
    for sub_key in ["request", "metadata", "meta"] {
        if let Some(sub) = obj.get(sub_key).and_then(|v| v.as_object()) {
            containers.push(sub);
        }
        if let Some(inner_obj) = inner {
            if let Some(sub) = inner_obj.get(sub_key).and_then(|v| v.as_object()) {
                containers.push(sub);
            }
        }
    }

    let mut out = Vec::new();
    for container in containers {
        for &k in keys {
            if let Some(s) = container
                .get(k)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                out.push(s);
            }
        }
    }
    out
}

#[derive(Default)]
struct AttributionSignals {
    has_other_model: bool,
    has_deepseek_model: bool,
    has_other_provider: bool,
    has_deepseek_provider: bool,
    has_other_endpoint: bool,
    has_deepseek_endpoint: bool,
}

impl AttributionSignals {
    fn inspect(
        obj: &serde_json::Map<String, Value>,
        inner: Option<&serde_json::Map<String, Value>>,
    ) -> Self {
        let mut sig = Self::default();
        for m in collect_nonempty_strs(obj, inner, MODEL_KEYS) {
            if is_deepseek_model(m) {
                sig.has_deepseek_model = true;
            } else {
                sig.has_other_model = true;
            }
        }
        for p in collect_nonempty_strs(obj, inner, PROVIDER_KEYS) {
            match classify_provider_hint(p) {
                Some(true) => sig.has_deepseek_provider = true,
                Some(false) => sig.has_other_provider = true,
                None => {}
            }
        }
        for u in collect_nonempty_strs(obj, inner, ENDPOINT_KEYS) {
            match classify_provider_hint(u) {
                Some(true) => sig.has_deepseek_endpoint = true,
                Some(false) => sig.has_other_endpoint = true,
                None => {}
            }
        }
        sig
    }

    fn is_other_platform(&self) -> bool {
        self.has_other_model || self.has_other_provider || self.has_other_endpoint
    }

    fn has_strong_deepseek_evidence(&self) -> bool {
        self.has_deepseek_model || self.has_deepseek_provider || self.has_deepseek_endpoint
    }
}

fn first_nonempty_str<'a>(
    obj: &'a serde_json::Map<String, Value>,
    inner: Option<&'a serde_json::Map<String, Value>>,
    keys: &[&str],
) -> Option<&'a str> {
    for &k in keys {
        if let Some(s) = obj
            .get(k)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s);
        }
        if let Some(inner_obj) = inner {
            if let Some(s) = inner_obj
                .get(k)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(s);
            }
        }
    }
    None
}

fn detect_is_final(
    obj: &serde_json::Map<String, Value>,
    inner: Option<&serde_json::Map<String, Value>>,
    event_type: &str,
) -> bool {
    // 1. Explicit boolean finality flags always win.
    for key in ["is_final", "final", "stream_finished", "done"] {
        if let Some(b) = obj
            .get(key)
            .or_else(|| inner.and_then(|r| r.get(key)))
            .and_then(|v| v.as_bool())
        {
            return b;
        }
    }
    for key in ["in_progress", "partial"] {
        if obj
            .get(key)
            .or_else(|| inner.and_then(|r| r.get(key)))
            .and_then(|v| v.as_bool())
            == Some(true)
        {
            return false;
        }
    }

    // 2. Explicit streaming event types.
    let et = event_type.trim().to_ascii_lowercase();
    if matches!(
        et.as_str(),
        "response.in_progress"
            | "response.created"
            | "response.queued"
            | "response.output_item.added"
            | "response.content_part.added"
            | "response.output_text.delta"
            | "message_start"
            | "content_block_delta"
    ) {
        return false;
    }
    if et == "message_delta" {
        let stop_reason = obj
            .get("delta")
            .and_then(|d| d.as_object())
            .and_then(|d| d.get("stop_reason"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        return stop_reason.is_some();
    }
    if matches!(et.as_str(), "response.completed" | "message_stop") {
        return true;
    }

    // 3. Explicit status strings.
    if let Some(st) = first_nonempty_str(obj, inner, &["status", "state"]) {
        let lower = st.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "in_progress"
                | "streaming"
                | "partial"
                | "queued"
                | "running"
                | "pending"
                | "incomplete"
        ) {
            return false;
        }
        if matches!(
            lower.as_str(),
            "completed" | "done" | "finished" | "succeeded"
        ) {
            return true;
        }
    }

    // Usage-only terminal chunks have an explicit empty list. Every choice in
    // a nonempty chunk must have finished. Missing or malformed choices are pending.
    let object_kind = first_nonempty_str(obj, inner, &["object"]).unwrap_or("");
    if object_kind.eq_ignore_ascii_case("chat.completion.chunk") {
        let Some(choices) = obj
            .get("choices")
            .or_else(|| inner.and_then(|r| r.get("choices")))
            .and_then(Value::as_array)
        else {
            return false;
        };
        return choices.iter().all(|choice| {
            choice
                .get("finish_reason")
                .and_then(Value::as_str)
                .is_some_and(|reason| !reason.trim().is_empty())
        });
    }

    true
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EventParseOutcome {
    Accepted(ParsedDeepSeekRecord),
    OtherPlatform,
    Unverifiable,
}

fn event_looks_other_platform(val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    let event_type = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let inner = match event_type {
        "token_usage_record" => obj.get("payload").and_then(|v| v.as_object()),
        "assistant" => obj.get("message").and_then(|v| v.as_object()),
        _ => obj.get("response").and_then(|v| v.as_object()),
    };
    AttributionSignals::inspect(obj, inner).is_other_platform()
}

fn verify_deepseek_attribution(
    obj: &serde_json::Map<String, Value>,
    inner: Option<&serde_json::Map<String, Value>>,
    raw_source: Option<&str>,
    source_code: &'static str,
    is_third_party_format: bool,
    batch_has_other_platform: bool,
) -> Option<EventParseOutcome> {
    let signals = AttributionSignals::inspect(obj, inner);

    // 1. Explicit other model, competing provider, or competing endpoint -> skip as OtherPlatform.
    if signals.is_other_platform() {
        return Some(EventParseOutcome::OtherPlatform);
    }

    // 2. Strong positive DeepSeek evidence across model, provider, or official DeepSeek endpoint.
    if signals.has_strong_deepseek_evidence() {
        return None;
    }

    // 3. No DeepSeek model, provider, or official endpoint:
    // Any third-party client record, third-party format (`token_usage_record`/`assistant`),
    // mixed log containing other platforms, or record without explicit source attribution
    // MUST be marked "无法核验" (Unverifiable) instead of silently attributing to DeepSeek!
    if is_third_party_format
        || source_code == SOURCE_THIRD_PARTY_CLIENT
        || batch_has_other_platform
    {
        return Some(EventParseOutcome::Unverifiable);
    }
    let Some(rs) = raw_source.map(str::trim).filter(|s| !s.is_empty()) else {
        return Some(EventParseOutcome::Unverifiable);
    };
    let rs_lower = rs.to_ascii_lowercase();
    if matches!(
        rs_lower.as_str(),
        "open_platform_api" | "web_or_desktop" | "deepseek_api" | "deepseek_web" | "deepseek_desktop"
    ) || rs_lower.contains("deepseek")
    {
        return None;
    }

    Some(EventParseOutcome::Unverifiable)
}

fn parse_single_event(
    val: &Value,
    default_source: &str,
    batch_has_other_platform: bool,
) -> EventParseOutcome {
    let Some(obj) = val.as_object() else {
        return EventParseOutcome::Unverifiable;
    };
    let event_type = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");

    // Support Codex `token_usage_record` / Claude `assistant` third-party exports ONLY when
    // model or provider/endpoint proves DeepSeek attribution.
    if event_type == "token_usage_record" {
        let Some(p) = obj.get("payload").and_then(|v| v.as_object()) else {
            return EventParseOutcome::Unverifiable;
        };
        if let Some(reject) = verify_deepseek_attribution(
            obj,
            Some(p),
            None,
            SOURCE_THIRD_PARTY_CLIENT,
            true,
            batch_has_other_platform,
        ) {
            return reject;
        }
        let Some(response_id) = p
            .get("response_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
        else {
            return EventParseOutcome::Unverifiable;
        };
        let Some((at, at_ns)) = parse_timestamp_pair(obj.get("timestamp")) else {
            return EventParseOutcome::Unverifiable;
        };
        let Some(usage) = p.get("usage") else {
            return EventParseOutcome::Unverifiable;
        };
        let Some((tokens, input, cache_read, output)) = extract_usage_tokens(usage) else {
            return EventParseOutcome::Unverifiable;
        };
        let session = p
            .get("session_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(SOURCE_THIRD_PARTY_CLIENT)
            .to_string();
        let is_final = detect_is_final(obj, Some(p), event_type);
        let model = first_nonempty_str(obj, Some(p), MODEL_KEYS).map(String::from);
        let project = first_nonempty_str(obj, Some(p), &["cwd", "project", "workspace"])
            .map(|c| crate::analytics::mask_project_label(Some(c)).0)
            .filter(|s| s != "unknown");
        let cache_write = usage
            .as_object()
            .and_then(|u| nonneg_i64(u, "cache_creation_input_tokens"));
        let reasoning = usage.as_object().and_then(|u| {
            nonneg_i64(u, "reasoning_tokens")
                .or_else(|| {
                    u.get("output_tokens_details")
                        .and_then(|d| d.as_object())
                        .and_then(|d| nonneg_i64(d, "reasoning_tokens"))
                })
                .or_else(|| {
                    u.get("completion_tokens_details")
                        .and_then(|d| d.as_object())
                        .and_then(|d| nonneg_i64(d, "reasoning_tokens"))
                })
        });
        return EventParseOutcome::Accepted(ParsedDeepSeekRecord {
            session,
            response_id,
            at,
            at_ns,
            tokens,
            input,
            cache_read,
            cache_write,
            output,
            reasoning,
            model,
            project,
            source_code: SOURCE_THIRD_PARTY_CLIENT,
            is_final,
        });
    }

    if event_type == "assistant" {
        let Some(m) = obj.get("message").and_then(|v| v.as_object()) else {
            return EventParseOutcome::Unverifiable;
        };
        if let Some(reject) = verify_deepseek_attribution(
            obj,
            Some(m),
            None,
            SOURCE_THIRD_PARTY_CLIENT,
            true,
            batch_has_other_platform,
        ) {
            return reject;
        }
        let Some(response_id) = m
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
        else {
            return EventParseOutcome::Unverifiable;
        };
        let Some((at, at_ns)) = parse_timestamp_pair(obj.get("timestamp")) else {
            return EventParseOutcome::Unverifiable;
        };
        let Some(usage) = m.get("usage") else {
            return EventParseOutcome::Unverifiable;
        };
        let Some((tokens, input, cache_read, output)) = extract_usage_tokens(usage) else {
            return EventParseOutcome::Unverifiable;
        };
        let session = obj
            .get("sessionId")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(SOURCE_THIRD_PARTY_CLIENT)
            .to_string();
        let is_final = detect_is_final(obj, Some(m), event_type);
        let model = first_nonempty_str(obj, Some(m), MODEL_KEYS).map(String::from);
        let project = first_nonempty_str(obj, Some(m), &["cwd", "project", "workspace"])
            .map(|c| crate::analytics::mask_project_label(Some(c)).0)
            .filter(|s| s != "unknown");
        let cache_write = usage
            .as_object()
            .and_then(|u| nonneg_i64(u, "cache_creation_input_tokens"));
        let reasoning = usage.as_object().and_then(|u| {
            nonneg_i64(u, "reasoning_tokens").or_else(|| {
                u.get("completion_tokens_details")
                    .and_then(|d| d.as_object())
                    .and_then(|d| nonneg_i64(d, "reasoning_tokens"))
            })
        });
        return EventParseOutcome::Accepted(ParsedDeepSeekRecord {
            session,
            response_id,
            at,
            at_ns,
            tokens,
            input,
            cache_read,
            cache_write,
            output,
            reasoning,
            model,
            project,
            source_code: SOURCE_THIRD_PARTY_CLIENT,
            is_final,
        });
    }

    // Standard DeepSeek Chat Completions, Responses API (including response.completed stream event),
    // or normalized DeepSeek usage record JSON.
    let inner_resp = obj.get("response").and_then(|v| v.as_object());

    let raw_source = first_nonempty_str(
        obj,
        inner_resp,
        &["source", "source_type", "origin", "client"],
    );
    let source_code = normalize_source_code(raw_source, default_source);

    if let Some(reject) = verify_deepseek_attribution(
        obj,
        inner_resp,
        raw_source,
        source_code,
        false,
        batch_has_other_platform,
    ) {
        return reject;
    }

    let Some(usage) = obj
        .get("usage")
        .filter(|v| v.is_object())
        .or_else(|| inner_resp.and_then(|r| r.get("usage")).filter(|v| v.is_object()))
    else {
        return EventParseOutcome::Unverifiable;
    };

    // An envelope's id identifies the event, not the response it carries.
    let explicit = first_nonempty_str(obj, inner_resp, &["response_id"]);
    let nested = inner_resp.and_then(|r| first_nonempty_str(r, None, &["id"]));
    if matches!((explicit, nested), (Some(a), Some(b)) if a != b) {
        return EventParseOutcome::Unverifiable;
    }
    let root_id = if inner_resp.is_none() {
        first_nonempty_str(obj, None, &["id"])
    } else {
        None
    };
    let Some(response_id) = explicit.or(nested).or(root_id).map(String::from) else {
        return EventParseOutcome::Unverifiable;
    };

    let Some((at, at_ns)) = parse_timestamp_pair(
        obj.get("timestamp")
            .or_else(|| obj.get("created_at"))
            .or_else(|| obj.get("created"))
            .or_else(|| inner_resp.and_then(|r| r.get("created_at")))
            .or_else(|| inner_resp.and_then(|r| r.get("created"))),
    ) else {
        return EventParseOutcome::Unverifiable;
    };

    let Some((tokens, input, cache_read, output)) = extract_usage_tokens(usage) else {
        return EventParseOutcome::Unverifiable;
    };

    let session = obj
        .get("session_id")
        .or_else(|| obj.get("conversation_id"))
        .or_else(|| inner_resp.and_then(|r| r.get("conversation_id")))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(source_code)
        .to_string();

    let is_final = detect_is_final(obj, inner_resp, event_type);
    let model = first_nonempty_str(obj, inner_resp, MODEL_KEYS).map(String::from);
    let project = first_nonempty_str(obj, inner_resp, &["cwd", "project", "workspace"])
        .map(|c| crate::analytics::mask_project_label(Some(c)).0)
        .filter(|s| s != "unknown");
    let cache_write = usage
        .as_object()
        .and_then(|u| nonneg_i64(u, "cache_creation_input_tokens"));
    let reasoning = usage.as_object().and_then(|u| {
        nonneg_i64(u, "reasoning_tokens")
            .or_else(|| {
                u.get("completion_tokens_details")
                    .and_then(|d| d.as_object())
                    .and_then(|d| nonneg_i64(d, "reasoning_tokens"))
            })
            .or_else(|| {
                u.get("output_tokens_details")
                    .and_then(|d| d.as_object())
                    .and_then(|d| nonneg_i64(d, "reasoning_tokens"))
            })
    });

    EventParseOutcome::Accepted(ParsedDeepSeekRecord {
        session,
        response_id,
        at,
        at_ns,
        tokens,
        input,
        cache_read,
        cache_write,
        output,
        reasoning,
        model,
        project,
        source_code,
        is_final,
    })
}

fn split_array_objects(arr: &[Value]) -> (Vec<Value>, usize) {
    let mut out = Vec::with_capacity(arr.len());
    let mut malformed = 0usize;
    for item in arr {
        if item.is_object() {
            out.push(item.clone());
        } else {
            malformed += 1;
        }
    }
    (out, malformed)
}

fn looks_like_sse(trimmed: &str) -> bool {
    trimmed.lines().any(|line| {
        let s = line.trim();
        s == "data" || s.starts_with("data:")
    })
}

fn attach_sse_event_type_if_known(val: &mut Value, event_name: Option<&str>) {
    let Some(ev) = event_name.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    let lower = ev.to_ascii_lowercase();
    let is_lifecycle = lower.starts_with("response.")
        || matches!(
            lower.as_str(),
            "message_start" | "message_delta" | "message_stop" | "content_block_delta"
        );
    if !is_lifecycle {
        return;
    }
    if let Some(obj) = val.as_object_mut() {
        if !obj.contains_key("type") {
            obj.insert("type".into(), Value::String(ev.to_string()));
        }
    }
}

fn flush_sse_event(
    data_lines: &mut Vec<String>,
    current_event: &mut Option<String>,
    out: &mut Vec<Value>,
    malformed_lines: &mut usize,
) {
    if data_lines.is_empty() {
        *current_event = None;
        return;
    }
    let lines = std::mem::take(data_lines);
    let event_name = current_event.take();

    let joined = lines.join("\n");
    let joined_trimmed = joined.trim();
    if joined_trimmed.is_empty() || joined_trimmed == "[DONE]" {
        return;
    }

    // 1. Standard W3C SSE event: single `data:` line or multi-line JSON payload joined with `\n`.
    match serde_json::from_str::<Value>(joined_trimmed) {
        Ok(mut val) if val.is_object() => {
            attach_sse_event_type_if_known(&mut val, event_name.as_deref());
            out.push(val);
            return;
        }
        Ok(_) => {
            *malformed_lines += 1;
            return;
        }
        Err(_) => {}
    }

    // 2. Compact SSE stream without blank lines separating consecutive `data: {...}` events.
    if lines.len() > 1 {
        let mut line_objects = Vec::new();
        let mut line_malformed = 0usize;
        let mut saw_done = false;
        for dl in &lines {
            let s = dl.trim();
            if s.is_empty() {
                continue;
            }
            if s == "[DONE]" {
                saw_done = true;
                continue;
            }
            match serde_json::from_str::<Value>(s) {
                Ok(mut val) if val.is_object() => {
                    attach_sse_event_type_if_known(&mut val, event_name.as_deref());
                    line_objects.push(val);
                }
                _ => line_malformed += 1,
            }
        }
        if !line_objects.is_empty() || saw_done {
            out.extend(line_objects);
            *malformed_lines += line_malformed;
            return;
        }
    }

    // Single malformed SSE event payload (either 1 broken line or broken multi-line JSON).
    *malformed_lines += 1;
}

fn parse_sse_values(trimmed: &str) -> (Vec<Value>, usize) {
    let mut out = Vec::new();
    let mut malformed_lines = 0usize;
    let mut data_lines: Vec<String> = Vec::new();
    let mut current_event: Option<String> = None;

    for raw_line in trimmed.lines() {
        let s = raw_line.trim();
        if s.is_empty() {
            flush_sse_event(&mut data_lines, &mut current_event, &mut out, &mut malformed_lines);
            continue;
        }
        // SSE comment line
        if s.starts_with(':') {
            continue;
        }
        // SSE `data` field
        if s == "data" {
            data_lines.push(String::new());
            continue;
        }
        if let Some(rest) = s.strip_prefix("data:") {
            let payload = rest.strip_prefix(' ').unwrap_or(rest);
            data_lines.push(payload.to_string());
            continue;
        }
        // SSE `event` control field
        if s == "event" {
            if !data_lines.is_empty() && current_event.is_some() {
                flush_sse_event(&mut data_lines, &mut current_event, &mut out, &mut malformed_lines);
            }
            current_event = Some(String::new());
            continue;
        }
        if let Some(rest) = s.strip_prefix("event:") {
            if !data_lines.is_empty() && current_event.is_some() {
                flush_sse_event(&mut data_lines, &mut current_event, &mut out, &mut malformed_lines);
            }
            current_event = Some(rest.trim().to_string());
            continue;
        }
        // Mixed exports can contain standalone JSONL records. Ignore SSE metadata
        // (id, retry and extension fields) without splitting the current event.
        match serde_json::from_str::<Value>(s) {
            Ok(val) if val.is_object() => {
                flush_sse_event(&mut data_lines, &mut current_event, &mut out, &mut malformed_lines);
                out.push(val);
            }
            Ok(_) => malformed_lines += 1,
            Err(_) if s.starts_with(['{', '[']) => malformed_lines += 1,
            Err(_) => continue,
        }
    }

    flush_sse_event(&mut data_lines, &mut current_event, &mut out, &mut malformed_lines);
    (out, malformed_lines)
}

fn collect_raw_values(content: &str) -> Result<(Vec<Value>, usize)> {
    let trimmed = content.trim().trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        bail!("导入内容为空");
    }

    // Try whole-document JSON first (single object, array, or wrapper with records/data/items).
    if let Ok(root) = serde_json::from_str::<Value>(trimmed) {
        if let Some(arr) = root.as_array() {
            let (out, malformed) = split_array_objects(arr);
            if !arr.is_empty() && out.is_empty() {
                bail!(
                    "未识别到有效的 JSON 或 JSONL 记录（格式错误 {malformed} 条），请确认导入文件格式"
                );
            }
            return Ok((out, malformed));
        }
        if let Some(obj) = root.as_object() {
            for key in ["records", "data", "items"] {
                if let Some(arr) = obj.get(key).and_then(|v| v.as_array()) {
                    let (out, malformed) = split_array_objects(arr);
                    if !arr.is_empty() && out.is_empty() {
                        bail!(
                            "未识别到有效的 JSON 或 JSONL 记录（格式错误 {malformed} 条），请确认导入文件格式"
                        );
                    }
                    return Ok((out, malformed));
                }
            }
            return Ok((vec![root], 0));
        }
        bail!("未识别到有效的 JSON 或 JSONL 记录（格式错误 1 条），请确认导入文件格式");
    }

    // Parse SSE (`text/event-stream`) by events when `data:` lines are present; otherwise parse JSONL line-by-line.
    let (out, malformed_lines) = if looks_like_sse(trimmed) {
        parse_sse_values(trimmed)
    } else {
        let mut vals = Vec::new();
        let mut malformed = 0usize;
        for line in trimmed.lines() {
            let s = line.trim();
            if s.is_empty() {
                continue;
            }
            match serde_json::from_str::<Value>(s) {
                Ok(val) if val.is_object() => vals.push(val),
                _ => malformed += 1,
            }
        }
        (vals, malformed)
    };
    if out.is_empty() {
        if malformed_lines > 0 {
            bail!(
                "未识别到有效的 JSON 或 JSONL 记录（格式错误 {malformed_lines} 条），请确认导入文件格式"
            );
        }
        bail!("未识别到有效的 JSON 或 JSONL 记录，请确认导入文件格式");
    }
    Ok((out, malformed_lines))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUsageBatch {
    pub records: Vec<ParsedDeepSeekRecord>,
    pub skipped_other_platform: usize,
    pub unverifiable: usize,
    pub malformed_lines: usize,
}

fn should_replace_stream_record(
    existing: &ParsedDeepSeekRecord,
    incoming: &ParsedDeepSeekRecord,
) -> bool {
    if incoming.is_final && !existing.is_final {
        return true;
    }
    if !incoming.is_final && existing.is_final {
        return false;
    }
    incoming.tokens > existing.tokens
        || (incoming.tokens == existing.tokens && incoming.at_ns >= existing.at_ns)
}

/// Parses verified DeepSeek usage records, rejecting other platforms, flagging unattributed
/// third-party/mixed records as unverifiable, counting malformed JSONL lines explicitly,
/// and collapsing streaming chunks with identical `response_id` down to the final usage record.
pub fn parse_usage_batch(content: &str, default_source: &str) -> Result<ParsedUsageBatch> {
    parse_batch(content, default_source, &mut ImportEvidence::default())
}

// Pre-v8 rows didn't retain the event envelope or stream markers. Only an
// accepted source record can supply the missing evidence on re-import.
#[derive(Default)]
struct ImportEvidence {
    envelopes: Vec<(String, ParsedDeepSeekRecord)>,
    final_chunks: std::collections::HashSet<String>,
}

fn parse_batch(
    content: &str,
    default_source: &str,
    evidence: &mut ImportEvidence,
) -> Result<ParsedUsageBatch> {
    let (raw_values, malformed_lines) = collect_raw_values(content)?;
    let batch_has_other_platform = raw_values.iter().any(event_looks_other_platform);

    let mut by_response: HashMap<String, ParsedDeepSeekRecord> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut skipped_other_platform = 0usize;
    let mut unverifiable = 0usize;

    for val in &raw_values {
        match parse_single_event(val, default_source, batch_has_other_platform) {
            EventParseOutcome::Accepted(rec) => {
                if val["response"].is_object() && val.get("response_id").is_none() {
                    if let Some(id) = val["id"]
                        .as_str()
                        .map(str::trim)
                        .filter(|id| !id.is_empty() && *id != rec.response_id)
                    {
                        evidence.envelopes.push((id.to_owned(), rec.clone()));
                    }
                }
                if rec.is_final
                    && val["object"]
                        .as_str()
                        .or_else(|| val["response"]["object"].as_str())
                        .is_some_and(|kind| {
                            kind.trim().eq_ignore_ascii_case("chat.completion.chunk")
                        })
                {
                    evidence.final_chunks.insert(rec.response_id.clone());
                }
                if !by_response.contains_key(&rec.response_id) {
                    order.push(rec.response_id.clone());
                }
                by_response
                    .entry(rec.response_id.clone())
                    .and_modify(|existing| {
                        if should_replace_stream_record(existing, &rec) {
                            *existing = rec.clone();
                        }
                    })
                    .or_insert(rec);
            }
            EventParseOutcome::OtherPlatform => {
                skipped_other_platform += 1;
            }
            EventParseOutcome::Unverifiable => {
                unverifiable += 1;
            }
        }
    }

    let records = order
        .into_iter()
        .filter_map(|id| by_response.remove(&id))
        .collect();
    Ok(ParsedUsageBatch {
        records,
        skipped_other_platform,
        unverifiable,
        malformed_lines,
    })
}

pub fn parse_usage_records(
    content: &str,
    default_source: &str,
) -> Result<(Vec<ParsedDeepSeekRecord>, usize)> {
    let batch = parse_usage_batch(content, default_source)?;
    Ok((
        batch.records,
        batch.skipped_other_platform + batch.unverifiable + batch.malformed_lines,
    ))
}

pub fn import_usage_records(
    store: &Store,
    content: &str,
    default_source: &str,
) -> Result<DeepSeekImportResult> {
    let mut evidence = ImportEvidence::default();
    let batch = parse_batch(content, default_source, &mut evidence)?;
    let mut db = store.connect()?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

    let mut imported = 0usize;
    let mut updated = 0usize;
    let mut in_progress = 0usize;
    let mut duplicates = 0usize;
    let mut cross_client_overlaps = 0usize;
    let mut total_tokens_imported = 0i64;

    // Only replace exact copies produced by the old envelope parser. The
    // canonical record is written below in the same transaction.
    for (event_id, rec) in evidence.envelopes {
        let removed = tx.execute(
            "DELETE FROM usage WHERE provider='deepseek' AND deepseek_checked=0
             AND response=?1 AND session=?2 AND at_ns=?3 AND tokens=?4 AND source_label=?5
             AND input_tokens IS ?6 AND cache_read_tokens IS ?7 AND output_tokens IS ?8
             AND complete=?9 AND legacy=0",
            params![
                event_id,
                rec.session,
                rec.at_ns,
                rec.tokens,
                rec.source_code,
                rec.input,
                rec.cache_read,
                rec.output,
                rec.is_final
            ],
        )?;
        if removed > 0 && rec.is_final {
            total_tokens_imported = total_tokens_imported.saturating_sub(rec.tokens);
        }
    }

    for rec in batch.records {
        let existing: Option<(i64, bool, bool, i64, String)> = tx
            .query_row(
                "SELECT tokens, complete, deepseek_checked, COALESCE(at_ns, at * 1000000000),
                        COALESCE(source_label, 'open_platform_api')
                 FROM usage
                 WHERE provider='deepseek' AND response=?1
                 ORDER BY complete DESC, tokens DESC LIMIT 1",
                [&rec.response_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;

        let mut prior_verified = 0;
        if let Some((tokens, complete, checked, at_ns, ref existing_src)) = existing {
            if existing_src.as_str() == crate::dsh::SOURCE && complete && rec.is_final && rec.tokens != tokens
            {
                // Manual import vs DSH auto-sync value conflict: never sum or mechanically take max.
                let now_sec = chrono::Utc::now().timestamp();
                tx.execute(
                    "INSERT OR REPLACE INTO usage_conflicts(
                        provider, response, chosen_tokens, chosen_source,
                        conflicting_tokens, conflicting_source, reason, detected_at
                     ) VALUES('deepseek',?1,?2,'dsh',?3,?4,?5,?6)",
                    params![
                        &rec.response_id,
                        tokens,
                        rec.tokens,
                        rec.source_code,
                        format!(
                            "DSH 自动同步（{}）与手动导入（{}）对同一响应记录了不同数值，缺少终态或先后覆盖证据，已保留原记录未叠加",
                            tokens, rec.tokens
                        ),
                        now_sec
                    ],
                )?;
                duplicates += 1;
                continue;
            }
            let upgrade = rec.is_final && !complete;
            let larger = rec.is_final == complete && rec.tokens > tokens;
            // A confirmed final chunk may be smaller than a previously
            // misclassified partial, even when both have the same timestamp.
            let correct_old_chunk = !checked
                && complete
                && rec.is_final
                && rec.at_ns >= at_ns
                && evidence.final_chunks.contains(&rec.response_id);
            if correct_old_chunk && rec.tokens == tokens {
                // Confirming an unchanged total must not discard its breakdown
                // or allow a later replay to lower the verified amount.
                tx.execute(
                    "UPDATE usage
                     SET deepseek_checked=1,
                         model=COALESCE(model, ?2),
                         project=COALESCE(project, ?3),
                         cache_write_tokens=COALESCE(cache_write_tokens, ?4),
                         reasoning_tokens=COALESCE(reasoning_tokens, ?5)
                     WHERE provider='deepseek' AND response=?1",
                    params![&rec.response_id, rec.model, rec.project, rec.cache_write, rec.reasoning],
                )?;
            }
            if !upgrade && !larger && !(correct_old_chunk && rec.tokens < tokens) {
                duplicates += 1;
                continue;
            }
            if complete {
                prior_verified = tokens;
            }
            // Imports are keyed by response across sessions and source types.
            tx.execute(
                "DELETE FROM usage WHERE provider='deepseek' AND response=?1",
                [&rec.response_id],
            )?;
        }
        tx.execute(
            "INSERT INTO usage(
                provider,session,response,at,tokens,at_ns,complete,input_tokens,
                cache_read_tokens,cache_write_tokens,output_tokens,reasoning_tokens,
                model,project,legacy,input_at_ns,cache_read_at_ns,
                output_at_ns,source_label,deepseek_checked
             ) VALUES('deepseek',?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,0,?5,?5,?5,?14,1)",
            params![
                rec.session,
                rec.response_id,
                rec.at,
                rec.tokens,
                rec.at_ns,
                rec.is_final,
                rec.input,
                rec.cache_read,
                rec.cache_write,
                rec.output,
                rec.reasoning,
                rec.model,
                rec.project,
                rec.source_code
            ],
        )?;
        if !rec.is_final {
            in_progress += 1;
            continue;
        }
        if existing.is_some() {
            updated += 1;
        } else {
            imported += 1;
        }
        let overlaps: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM usage WHERE provider IN ('codex','claude') AND response=?1)",
            [&rec.response_id],
            |r| r.get(0),
        )?;
        if overlaps {
            cross_client_overlaps += 1;
        }
        total_tokens_imported = total_tokens_imported.saturating_add(rec.tokens - prior_verified);
    }

    if imported > 0 || updated > 0 || in_progress > 0 {
        Store::bump_usage_data_version_tx(&tx)?;
    }
    tx.commit()?;
    Ok(DeepSeekImportResult {
        imported,
        updated,
        in_progress,
        duplicates,
        cross_client_overlaps,
        skipped_other_platform: batch.skipped_other_platform,
        unverifiable: batch.unverifiable,
        malformed_lines: batch.malformed_lines,
        total_tokens_imported,
    })
}

pub fn usage_source_summaries(store: &Store) -> Result<Vec<DeepSeekSourceSummary>> {
    let db = store.connect()?;
    let mut stmt = db.prepare(
        "SELECT COALESCE(NULLIF(TRIM(source_label), ''), 'open_platform_api') AS src,
                COUNT(*),
                COALESCE(SUM(tokens), 0)
         FROM usage
         WHERE provider='deepseek' AND complete=1 AND legacy=0
         GROUP BY src
         ORDER BY src",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
    })?;
    let mut grouped: BTreeMap<&'static str, (i64, i64)> = BTreeMap::new();
    for row in rows {
        let (raw_src, cnt, toks) = row?;
        let norm = if raw_src == crate::dsh::SOURCE {
            crate::dsh::SOURCE
        } else {
            normalize_source_code(Some(&raw_src), SOURCE_OPEN_PLATFORM_API)
        };
        let entry = grouped.entry(norm).or_insert((0, 0));
        entry.0 += cnt;
        entry.1 = entry.1.saturating_add(toks);
    }
    Ok(grouped
        .into_iter()
        .map(|(code, (records, tokens))| DeepSeekSourceSummary {
            source: code.to_string(),
            label: source_display_name(code).to_string(),
            records,
            tokens,
        })
        .collect())
}
