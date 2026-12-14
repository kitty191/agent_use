use crate::analytics::{create_consistent_backup, mask_project_label, list_project_aliases};
use crate::history::{local_day_start_sec, provider_meta, redact_response_id};
use crate::store::{Store, CURRENT_SCHEMA_VERSION};
use anyhow::{anyhow, bail, ensure, Context, Result};
use chrono::{Local, NaiveDate, TimeZone};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub const UNKNOWN_ACCOUNT_KEY: &str = "__unknown__";
pub const UNKNOWN_ACCOUNT_LABEL: &str = "本机 · 账号未知";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountUsageBucket {
    pub provider: String,
    pub provider_name: String,
    pub account_key: String,
    pub account_label: String,
    pub verified_tokens: i64,
    pub verified_steps: i64,
    pub incomplete_steps: i64,
    pub legacy_steps: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomLogDir {
    pub id: i64,
    pub provider: String,
    pub path: String,
    pub enabled: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirPreview {
    pub path: String,
    pub exists: bool,
    pub is_dir: bool,
    pub readable: bool,
    pub error: Option<String>,
    pub sample_files: usize,
    pub matching_files: usize,
    pub unreadable_files: usize,
    pub overlap_warnings: Vec<String>,
    pub detected_formats: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteImpactPreview {
    pub provider: String,
    pub range_start: Option<String>,
    pub range_end: Option<String>,
    pub delete_quota_snapshots: bool,
    pub delete_cursors: bool,
    pub usage_rows: i64,
    pub verified_tokens: i64,
    pub dsh_candidate_rows: i64,
    pub quota_snapshot_rows: i64,
    pub cursor_rows: i64,
    pub preview_token: String,
    pub external_files_note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteResult {
    pub deleted_usage_rows: i64,
    pub tombstoned_rows: i64,
    pub deleted_quota_rows: i64,
    pub deleted_cursor_rows: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportResult {
    pub format: String,
    pub row_count: usize,
    pub verified_tokens_sum: i64,
    pub content: String,
    pub privacy_note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupInfo {
    pub path: String,
    pub schema_version: i32,
    pub compatible: bool,
    pub integrity_ok: bool,
    pub usage_rows: i64,
    pub verified_tokens: i64,
    pub earliest_at: Option<i64>,
    pub latest_at: Option<i64>,
    #[serde(default)]
    pub backup_fingerprint: String,
    #[serde(default)]
    pub incompatible_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformDiagnostic {
    pub provider: String,
    pub provider_name: String,
    pub last_activity_at: Option<i64>,
    pub source_dir_count: usize,
    pub total_files: usize,
    pub readable_files: usize,
    pub unreadable_files: usize,
    pub unreadable_reasons: Vec<String>,
    pub duplicate_merges: i64,
    pub conflict_count: i64,
    pub incomplete_rows: i64,
    pub legacy_rows: i64,
    pub missing_model_rows: i64,
    pub tombstoned_rows: i64,
    #[serde(default)]
    pub user_deleted_tombstones: i64,
    #[serde(default)]
    pub ambiguous_tombstones: i64,
    #[serde(default)]
    pub legacy_tombstones: i64,
    pub remediation_hints: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticsReport {
    pub generated_at: i64,
    pub schema_version: i32,
    pub platforms: Vec<PlatformDiagnostic>,
    pub redacted_report_json: String,
}

pub fn mask_account_label(raw: Option<&str>) -> (String, String) {
    let trimmed = raw.map(str::trim).filter(|s| !s.is_empty());
    let Some(val) = trimmed else {
        return (UNKNOWN_ACCOUNT_KEY.into(), UNKNOWN_ACCOUNT_LABEL.into());
    };
    if let Some((local, domain)) = val.split_once('@') {
        let first = local.chars().next().unwrap_or('*');
        return (val.to_string(), format!("{first}***@{domain}"));
    }
    let chars: Vec<char> = val.chars().collect();
    let masked = if chars.len() <= 4 {
        "***".to_string()
    } else {
        format!(
            "{}***{}",
            chars.iter().take(2).collect::<String>(),
            chars[chars.len() - 2..].iter().collect::<String>()
        )
    };
    (val.to_string(), masked)
}

// ---------------------------------------------------------------------------
// Item 39: Account-Isolated Usage Queries
// ---------------------------------------------------------------------------

pub fn query_account_usage(
    store: &Store,
    provider: Option<&str>,
    range_start: Option<&str>,
    range_end: Option<&str>,
) -> Result<Vec<AccountUsageBucket>> {
    let rs = range_start
        .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").context("无效起始日期"))
        .transpose()?;
    let re = range_end
        .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").context("无效结束日期"))
        .transpose()?;
    query_account_usage_with_tz(store, provider, rs, re, &Local)
}

pub fn query_account_usage_with_tz<Tz: TimeZone>(
    store: &Store,
    provider: Option<&str>,
    range_start: Option<NaiveDate>,
    range_end: Option<NaiveDate>,
    tz: &Tz,
) -> Result<Vec<AccountUsageBucket>> {
    let prov_filter = provider.map(str::trim).filter(|s| !s.is_empty() && *s != "all" && *s != "enabled");
    let today = chrono::Utc::now().with_timezone(tz).date_naive();
    let today_cap = crate::history::valid_usage_upper_bound(today, tz)?;
    let start_sec = match range_start {
        Some(d) => local_day_start_sec(d, tz)?.max(1),
        None => 1,
    };
    let end_sec = match range_end {
        Some(d) => local_day_start_sec(d.succ_opt().ok_or_else(|| anyhow!("日期溢出"))?, tz)?,
        None => today_cap,
    };

    let db = store.connect()?;
    #[derive(Default)]
    struct Acc {
        label: String,
        verified_tokens: i64,
        verified_steps: i64,
        incomplete_steps: i64,
        legacy_steps: i64,
    }
    let mut map: BTreeMap<(String, String), Acc> = BTreeMap::new();
    let mut stmt = db.prepare(
        "SELECT provider, account_id, tokens, complete, legacy
         FROM usage
         WHERE conflict=0 AND at>=?1 AND at<?2",
    )?;
    let rows = stmt.query_map(params![start_sec, end_sec], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, i64>(4)?,
        ))
    })?;
    for row in rows {
        let (prov, acc_opt, tokens, complete, legacy) = row?;
        if let Some(pf) = prov_filter {
            if prov != pf {
                continue;
            }
        }
        let (acc_key, acc_label) = mask_account_label(acc_opt.as_deref());
        let entry = map.entry((prov, acc_key)).or_insert_with(|| Acc {
            label: acc_label,
            ..Default::default()
        });
        if legacy == 1 {
            entry.legacy_steps += 1;
        } else if complete == 1 {
            entry.verified_steps += 1;
            entry.verified_tokens = entry.verified_tokens.saturating_add(tokens);
        } else {
            entry.incomplete_steps += 1;
        }
    }

    let mut out: Vec<AccountUsageBucket> = map
        .into_iter()
        .map(|((prov, acc_key), a)| {
            let (pname, _) = provider_meta(&prov);
            AccountUsageBucket {
                provider: prov,
                provider_name: pname,
                account_key: acc_key,
                account_label: a.label,
                verified_tokens: a.verified_tokens,
                verified_steps: a.verified_steps,
                incomplete_steps: a.incomplete_steps,
                legacy_steps: a.legacy_steps,
            }
        })
        .collect();
    out.sort_by(|a, b| b.verified_tokens.cmp(&a.verified_tokens).then_with(|| a.account_key.cmp(&b.account_key)));
    Ok(out)
}

// ---------------------------------------------------------------------------
// Item 40: Custom Log Directories + Overlap & Readability Preview
// ---------------------------------------------------------------------------

pub fn list_custom_log_dirs(store: &Store, provider: Option<&str>) -> Result<Vec<CustomLogDir>> {
    let db = store.connect()?;
    let mut stmt = db.prepare(
        "SELECT id, provider, path, enabled, created_at FROM custom_log_dirs ORDER BY provider ASC, id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(CustomLogDir {
            id: r.get(0)?,
            provider: r.get(1)?,
            path: r.get(2)?,
            enabled: r.get::<_, i64>(3)? != 0,
            created_at: r.get(4)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        let item = r?;
        if let Some(pf) = provider.filter(|s| !s.trim().is_empty()) {
            if item.provider != pf {
                continue;
            }
        }
        out.push(item);
    }
    Ok(out)
}

pub fn add_custom_log_dir(store: &Store, provider: &str, path: &str) -> Result<CustomLogDir> {
    let prov = provider.trim();
    let raw = path.trim();
    ensure!(!prov.is_empty(), "平台标识不能为空");
    ensure!(!raw.is_empty(), "日志目录路径不能为空");
    let canonical = std::fs::canonicalize(raw).unwrap_or_else(|_| PathBuf::from(raw));
    let norm = canonical.to_string_lossy().into_owned();
    let now = chrono::Utc::now().timestamp();
    let db = store.connect()?;
    db.execute(
        "INSERT OR REPLACE INTO custom_log_dirs(provider, path, enabled, created_at) VALUES(?1,?2,1,?3)",
        params![prov, norm, now],
    )?;
    let id = db.query_row(
        "SELECT id FROM custom_log_dirs WHERE provider=?1 AND path=?2",
        params![prov, norm],
        |r| r.get(0),
    )?;
    Ok(CustomLogDir {
        id,
        provider: prov.into(),
        path: norm,
        enabled: true,
        created_at: now,
    })
}

pub fn remove_custom_log_dir(store: &Store, id: i64) -> Result<()> {
    let db = store.connect()?;
    db.execute("DELETE FROM custom_log_dirs WHERE id=?1", [id])?;
    Ok(())
}

pub fn preview_log_directory(
    provider: &str,
    path: &str,
    existing_paths: &[PathBuf],
) -> DirPreview {
    let p = PathBuf::from(path.trim());
    let norm = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
    let mut overlap_warnings = Vec::new();
    for ex in existing_paths {
        let ex_norm = std::fs::canonicalize(ex).unwrap_or_else(|_| ex.clone());
        if ex_norm == norm {
            overlap_warnings.push(format!("与已有目录完全重复：{}", ex.display()));
        } else if norm.starts_with(&ex_norm) {
            overlap_warnings.push(format!("该路径已被上级目录包含：{}", ex.display()));
        } else if ex_norm.starts_with(&norm) {
            overlap_warnings.push(format!("该路径包含已有子目录：{}", ex.display()));
        }
    }

    let meta = match std::fs::metadata(&p) {
        Ok(m) => m,
        Err(e) => {
            return DirPreview {
                path: p.to_string_lossy().into_owned(),
                exists: false,
                is_dir: false,
                readable: false,
                error: Some(format!("路径无法访问：{e}")),
                sample_files: 0,
                matching_files: 0,
                unreadable_files: 0,
                overlap_warnings,
                detected_formats: vec![],
            };
        }
    };
    if !meta.is_dir() {
        return DirPreview {
            path: p.to_string_lossy().into_owned(),
            exists: true,
            is_dir: false,
            readable: false,
            error: Some("所选路径不是目录".into()),
            sample_files: 0,
            matching_files: 0,
            unreadable_files: 0,
            overlap_warnings,
            detected_formats: vec![],
        };
    }
    if let Err(e) = std::fs::read_dir(&p) {
        return DirPreview {
            path: p.to_string_lossy().into_owned(),
            exists: true,
            is_dir: true,
            readable: false,
            error: Some(format!("目录不可读：{e}")),
            sample_files: 0,
            matching_files: 0,
            unreadable_files: 1,
            overlap_warnings,
            detected_formats: vec![],
        };
    }

    let mut sample_files = 0usize;
    let mut matching_files = 0usize;
    let mut unreadable_files = 0usize;
    let mut formats = BTreeSet::new();
    for entry in WalkDir::new(&p).max_depth(6).into_iter() {
        if sample_files >= 50 {
            break;
        }
        match entry {
            Err(_) => unreadable_files += 1,
            Ok(ent) if ent.file_type().is_file() => {
                sample_files += 1;
                let fp = ent.path();
                let ext = fp.extension().and_then(|s| s.to_str()).unwrap_or("");
                let is_match = match provider {
                    "deepseek" => ext == "zstd" || ext == "zst" || ext == "jsonl" || ext == "json",
                    "antigravity" => fp.file_name().and_then(|s| s.to_str()) == Some("transcript.jsonl"),
                    _ => ext == "jsonl" || ext == "json",
                };
                if is_match {
                    matching_files += 1;
                    if std::fs::File::open(fp).is_err() {
                        unreadable_files += 1;
                    } else if !ext.is_empty() {
                        formats.insert(ext.to_ascii_lowercase());
                    }
                }
            }
            _ => {}
        }
    }

    DirPreview {
        path: norm.to_string_lossy().into_owned(),
        exists: true,
        is_dir: true,
        readable: true,
        error: None,
        sample_files,
        matching_files,
        unreadable_files,
        overlap_warnings,
        detected_formats: formats.into_iter().collect(),
    }
}

// ---------------------------------------------------------------------------
// Item 41: Separate Pause / Credentials / Local History Deletion + Tombstones
// ---------------------------------------------------------------------------

pub(crate) fn is_tombstoned_tx(
    tx: &rusqlite::Transaction<'_>,
    provider: &str,
    session: &str,
    response: &str,
) -> Result<bool> {
    let found: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM deleted_tombstones WHERE provider=?1 AND session=?2 AND response=?3 LIMIT 1",
            params![provider, session, response],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

/// Account-scoped tombstone check for DSH DeepSeek records:
/// - Exact canonical match (`X#acct:A` for Account A, `X` for Unknown Account `""`).
/// - NEVER treats a scoped unknown-account tombstone (`account_scope = ''`) as a wildcard for
///   known accounts (`A`, `B`).
/// - Conservatively honors genuinely legacy unscoped tombstones (`account_scope IS NULL`)
///   from pre-v10 databases whose account ownership cannot be safely disambiguated, so
///   previously deleted user data is never silently resurrected.
pub(crate) fn is_dsh_tombstoned_tx(
    tx: &rusqlite::Transaction<'_>,
    session: &str,
    base_response: &str,
    account_scope: &str,
) -> Result<bool> {
    let canonical = crate::dsh::usage_response_key(base_response, account_scope);
    if is_tombstoned_tx(tx, "deepseek", session, &canonical)? {
        return Ok(true);
    }
    if !account_scope.is_empty() {
        let legacy_unscoped: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM deleted_tombstones
                 WHERE provider='deepseek' AND session=?1 AND response=?2 AND account_scope IS NULL
                 LIMIT 1",
                params![session, base_response],
                |r| r.get(0),
            )
            .optional()?;
        if legacy_unscoped.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn preview_delete_history(
    store: &Store,
    provider: &str,
    range_start: Option<&str>,
    range_end: Option<&str>,
    delete_quota_snapshots: bool,
    delete_cursors: bool,
) -> Result<DeleteImpactPreview> {
    let rs = range_start
        .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").context("无效起始日期"))
        .transpose()?;
    let re = range_end
        .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").context("无效结束日期"))
        .transpose()?;
    preview_delete_history_with_tz(store, provider, rs, re, delete_quota_snapshots, delete_cursors, &Local)
}

#[allow(clippy::too_many_arguments)]
fn compute_delete_impact_conn(
    conn: &Connection,
    provider: &str,
    range_start: Option<NaiveDate>,
    range_end: Option<NaiveDate>,
    start_sec: i64,
    end_sec: i64,
    delete_quota_snapshots: bool,
    delete_cursors: bool,
) -> Result<DeleteImpactPreview> {
    let (usage_rows, verified_tokens): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(CASE WHEN complete=1 AND legacy=0 AND conflict=0 THEN tokens ELSE 0 END), 0)
         FROM usage WHERE provider=?1 AND at>=?2 AND at<?3",
        params![provider, start_sec, end_sec],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let dsh_candidate_rows: i64 = if provider == "deepseek" {
        conn.query_row(
            "SELECT COUNT(*) FROM dsh_candidates WHERE at>=?1 AND at<?2",
            params![start_sec, end_sec],
            |r| r.get(0),
        )?
    } else {
        0
    };
    let quota_snapshot_rows: i64 = if delete_quota_snapshots {
        conn.query_row(
            "SELECT COUNT(*) FROM quota_snapshots WHERE provider=?1",
            [provider],
            |r| r.get(0),
        )?
    } else {
        0
    };
    let cursor_rows: i64 = if delete_cursors {
        if provider == "deepseek" {
            conn.query_row(
                "SELECT COUNT(*) FROM cursors WHERE provider IN ('deepseek', 'dsh')",
                [],
                |r| r.get(0),
            )?
        } else {
            conn.query_row(
                "SELECT COUNT(*) FROM cursors WHERE provider=?1",
                [provider],
                |r| r.get(0),
            )?
        }
    } else {
        0
    };
    let data_ver: i64 = conn
        .query_row(
            "SELECT value FROM meta WHERE key=?1",
            [crate::store::USAGE_DATA_VERSION_KEY],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let db_epoch: String = conn
        .query_row(
            "SELECT value FROM meta WHERE key=?1",
            [crate::store::DB_INSTANCE_EPOCH_KEY],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .unwrap_or_default();

    // Digest exact matched rows/keys so preview tokens bind to concrete target entities even if
    // counts and totals happen to match another database or replacement set.
    let mut rows_sha = crate::updater::Sha256::new();
    {
        let mut stmt = conn.prepare(
            "SELECT session, response, at, tokens, complete, legacy
             FROM usage WHERE provider=?1 AND at>=?2 AND at<?3
             ORDER BY session ASC, response ASC",
        )?;
        let rows = stmt.query_map(params![provider, start_sec, end_sec], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })?;
        for row in rows {
            let (s, resp, at, tok, c, l) = row?;
            rows_sha.update(s.as_bytes());
            rows_sha.update(b"\x1f");
            rows_sha.update(resp.as_bytes());
            rows_sha.update(b"\x1f");
            rows_sha.update(&at.to_le_bytes());
            rows_sha.update(&tok.to_le_bytes());
            rows_sha.update(&c.to_le_bytes());
            rows_sha.update(&l.to_le_bytes());
            rows_sha.update(b"\n");
        }
    }
    if delete_quota_snapshots {
        let mut stmt = conn.prepare(
            "SELECT account_key, updated_at FROM quota_snapshots WHERE provider=?1 ORDER BY account_key ASC",
        )?;
        let rows = stmt.query_map([provider], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (k, u) = row?;
            rows_sha.update(b"Q:");
            rows_sha.update(k.as_bytes());
            rows_sha.update(&u.to_le_bytes());
        }
    }
    if delete_cursors {
        let sql = if provider == "deepseek" {
            "SELECT provider, path, pos FROM cursors WHERE provider IN ('deepseek', 'dsh') ORDER BY provider ASC, path ASC"
        } else {
            "SELECT provider, path, pos FROM cursors WHERE provider=?1 ORDER BY provider ASC, path ASC"
        };
        let mut stmt = conn.prepare(sql)?;
        let handle = |row: &rusqlite::Row<'_>| -> rusqlite::Result<(String, String, i64)> {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        };
        if provider == "deepseek" {
            for row in stmt.query_map([], handle)? {
                let (p, path, pos) = row?;
                rows_sha.update(b"C:");
                rows_sha.update(p.as_bytes());
                rows_sha.update(path.as_bytes());
                rows_sha.update(&pos.to_le_bytes());
            }
        } else {
            for row in stmt.query_map([provider], handle)? {
                let (p, path, pos) = row?;
                rows_sha.update(b"C:");
                rows_sha.update(p.as_bytes());
                rows_sha.update(path.as_bytes());
                rows_sha.update(&pos.to_le_bytes());
            }
        }
    }
    let rows_digest = rows_sha.finalize_hex();

    let rs_str = range_start.map(|d| d.format("%Y-%m-%d").to_string());
    let re_str = range_end.map(|d| d.format("%Y-%m-%d").to_string());
    let fingerprint = format!(
        "{db_epoch}|{provider}|{rs}|{re}|{q}|{c}|{usage_rows}|{verified_tokens}|{dsh_candidate_rows}|{quota_snapshot_rows}|{cursor_rows}|{data_ver}|{rows_digest}",
        rs = rs_str.as_deref().unwrap_or(""),
        re = re_str.as_deref().unwrap_or(""),
        q = i64::from(delete_quota_snapshots),
        c = i64::from(delete_cursors),
    );
    let preview_token = crate::updater::sha256_hex(fingerprint.as_bytes());
    Ok(DeleteImpactPreview {
        provider: provider.into(),
        range_start: rs_str,
        range_end: re_str,
        delete_quota_snapshots,
        delete_cursors,
        usage_rows,
        verified_tokens,
        dsh_candidate_rows,
        quota_snapshot_rows,
        cursor_rows,
        preview_token,
        external_files_note: "仅删除 Agent Use 本地数据库中的记录，绝不修改或删除任何外部原始日志文件。已删记录将写入排除标记（tombstone），后续自动扫描不会静默恢复，仅当您执行「显式重新导入」时才恢复。".into(),
    })
}

pub fn preview_delete_history_with_tz<Tz: TimeZone>(
    store: &Store,
    provider: &str,
    range_start: Option<NaiveDate>,
    range_end: Option<NaiveDate>,
    delete_quota_snapshots: bool,
    delete_cursors: bool,
    tz: &Tz,
) -> Result<DeleteImpactPreview> {
    let today = chrono::Utc::now().with_timezone(tz).date_naive();
    let today_cap = crate::history::valid_usage_upper_bound(today, tz)?;
    let start_sec = match range_start {
        Some(d) => local_day_start_sec(d, tz)?.max(1),
        None => 1,
    };
    let end_sec = match range_end {
        Some(d) => local_day_start_sec(d.succ_opt().ok_or_else(|| anyhow!("日期溢出"))?, tz)?,
        None => today_cap,
    };
    let db = store.connect()?;
    compute_delete_impact_conn(
        &db,
        provider,
        range_start,
        range_end,
        start_sec,
        end_sec,
        delete_quota_snapshots,
        delete_cursors,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn delete_local_history(
    store: &Store,
    provider: &str,
    range_start: Option<&str>,
    range_end: Option<&str>,
    delete_quota_snapshots: bool,
    delete_cursors: bool,
    expected_preview_token: Option<&str>,
) -> Result<DeleteResult> {
    let rs = range_start
        .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").context("无效起始日期"))
        .transpose()?;
    let re = range_end
        .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").context("无效结束日期"))
        .transpose()?;
    delete_local_history_with_tz(
        store,
        provider,
        rs,
        re,
        delete_quota_snapshots,
        delete_cursors,
        expected_preview_token,
        &Local,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn delete_local_history_with_tz<Tz: TimeZone>(
    store: &Store,
    provider: &str,
    range_start: Option<NaiveDate>,
    range_end: Option<NaiveDate>,
    delete_quota_snapshots: bool,
    delete_cursors: bool,
    expected_preview_token: Option<&str>,
    tz: &Tz,
) -> Result<DeleteResult> {
    let expected = expected_preview_token
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("缺少删除预览凭据，请先执行「预览影响」后再确认删除"))?;
    let today = chrono::Utc::now().with_timezone(tz).date_naive();
    let today_cap = crate::history::valid_usage_upper_bound(today, tz)?;
    let start_sec = match range_start {
        Some(d) => local_day_start_sec(d, tz)?.max(1),
        None => 1,
    };
    let end_sec = match range_end {
        Some(d) => local_day_start_sec(d.succ_opt().ok_or_else(|| anyhow!("日期溢出"))?, tz)?,
        None => today_cap,
    };
    let now = chrono::Utc::now().timestamp();
    let mut db = store.connect()?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

    // Re-verify impact preview atomically inside the SAME IMMEDIATE transaction!
    let current = compute_delete_impact_conn(
        &tx,
        provider,
        range_start,
        range_end,
        start_sec,
        end_sec,
        delete_quota_snapshots,
        delete_cursors,
    )?;
    if current.preview_token != expected {
        bail!("删除预览已失效（筛选条件、数据库实例或底层数据已发生变化），请重新点击「预览影响」后再确认");
    }

    // Write tombstones FIRST using unified account-scoped canonical keys so subsequent
    // automatic scans/restarts never re-import deleted rows AND never affect other accounts!
    let tombstoned_rows = tx.execute(
        "INSERT OR REPLACE INTO deleted_tombstones(provider, session, response, deleted_at, reason, account_scope)
         SELECT provider,
                session,
                response,
                ?4,
                'user_deleted',
                CASE
                  WHEN provider='deepseek' AND instr(response, '#acct:') > 0
                    THEN substr(response, instr(response, '#acct:') + 6)
                  ELSE COALESCE(account_id, '')
                END
         FROM usage WHERE provider=?1 AND at>=?2 AND at<?3",
        params![provider, start_sec, end_sec, now],
    )? as i64;
    if provider == "deepseek" {
        let _ = tx.execute(
            "INSERT OR REPLACE INTO deleted_tombstones(provider, session, response, deleted_at, reason, account_scope)
             SELECT 'deepseek',
                    session,
                    CASE
                      WHEN account_scope = '' THEN response
                      ELSE response || '#acct:' || account_scope
                    END,
                    ?3,
                    'user_deleted',
                    account_scope
             FROM dsh_candidates WHERE at>=?1 AND at<?2",
            params![start_sec, end_sec, now],
        )?;
        let _ = tx.execute(
            "DELETE FROM dsh_candidates WHERE at>=?1 AND at<?2",
            params![start_sec, end_sec],
        )?;
    }
    let deleted_usage_rows = tx.execute(
        "DELETE FROM usage WHERE provider=?1 AND at>=?2 AND at<?3",
        params![provider, start_sec, end_sec],
    )? as i64;
    let deleted_quota_rows = if delete_quota_snapshots {
        let mut n = tx.execute("DELETE FROM quota_snapshots WHERE provider=?1", [provider])? as i64;
        let _ = tx.execute(
            "DELETE FROM meta WHERE key=?1 OR key=?2",
            params![
                format!("quota_active_account:{provider}"),
                format!("quota_active_account_at:{provider}"),
            ],
        );
        if provider == "codex" {
            n += tx.execute("DELETE FROM last_quota", [])? as i64;
        }
        n
    } else {
        0
    };
    let deleted_cursor_rows = if delete_cursors {
        if provider == "deepseek" {
            tx.execute(
                "DELETE FROM cursors WHERE provider IN ('deepseek', 'dsh')",
                [],
            )? as i64
        } else {
            tx.execute("DELETE FROM cursors WHERE provider=?1", [provider])? as i64
        }
    } else {
        0
    };
    let _ = Store::bump_usage_data_version_tx(&tx);
    tx.commit()?;
    Ok(DeleteResult {
        deleted_usage_rows,
        tombstoned_rows,
        deleted_quota_rows,
        deleted_cursor_rows,
    })
}

#[derive(Debug, Serialize)]
pub struct ReimportPreview {
    pub provider: String,
    pub tombstoned_rows: i64,
    pub user_deleted_tombstones: i64,
    pub ambiguous_tombstones: i64,
    pub legacy_tombstones: i64,
    pub preview_token: String,
}

struct MarkerCounts {
    total: i64,
    manual: i64,
    unscoped: i64,
    ambiguous: i64,
    pending: i64,
    unmatched: i64,
}

// The modal and diagnostics must categorize the same markers, even during a rescan.
fn marker_counts(db: &Connection, provider: &str) -> Result<MarkerCounts> {
    Ok(db.query_row(
        "SELECT COUNT(*),
                COUNT(*) FILTER (WHERE account_scope IS NOT NULL AND reason='user_deleted'),
                COUNT(*) FILTER (WHERE account_scope IS NULL),
                COUNT(*) FILTER (WHERE account_scope IS NOT NULL AND reason='v9_ambiguous_empty_scope'),
                COUNT(*) FILTER (WHERE account_scope IS NOT NULL AND reason='migrated_v9_scoped_empty'),
                COUNT(*) FILTER (WHERE account_scope IS NOT NULL AND reason='migrated_v9_empty_unmatched')
         FROM deleted_tombstones WHERE provider=?1",
        [provider],
        |r| Ok(MarkerCounts {
            total: r.get(0)?,
            manual: r.get(1)?,
            unscoped: r.get(2)?,
            ambiguous: r.get(3)?,
            pending: r.get(4)?,
            unmatched: r.get(5)?,
        }),
    )?)
}

fn reimport_preview_tx(tx: &rusqlite::Transaction<'_>, provider: &str) -> Result<ReimportPreview> {
    let epoch: String = tx.query_row(
        "SELECT value FROM meta WHERE key=?1",
        [crate::store::DB_INSTANCE_EPOCH_KEY],
        |r| r.get(0),
    )?;
    ensure!(!epoch.is_empty() && !provider.trim().is_empty(), "缺少数据库或平台标识");
    let counts = marker_counts(tx, provider)?;
    // Bind the preview to the exact set, not the changing usage/cursor positions.
    let mut hash = crate::updater::Sha256::new();
    hash.update(&serde_json::to_vec(&("reimport", epoch, provider))?);
    let mut stmt = tx.prepare(
        "SELECT session, response, deleted_at, reason, account_scope
         FROM deleted_tombstones WHERE provider=?1 ORDER BY session, response",
    )?;
    let mut rows = stmt.query([provider])?;
    while let Some(row) = rows.next()? {
        hash.update(&serde_json::to_vec(&(
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, Option<String>>(4)?,
        ))?);
    }
    let ambiguous = counts.unscoped + counts.ambiguous;
    Ok(ReimportPreview {
        provider: provider.into(),
        tombstoned_rows: counts.total,
        user_deleted_tombstones: counts.manual,
        ambiguous_tombstones: ambiguous,
        legacy_tombstones: ambiguous + counts.pending + counts.unmatched,
        preview_token: hash.finalize_hex(),
    })
}

pub fn preview_reimport_deleted(store: &Store, provider: &str) -> Result<ReimportPreview> {
    let mut db = store.connect()?;
    let tx = db.transaction()?;
    let preview = reimport_preview_tx(&tx, provider)?;
    tx.commit()?;
    Ok(preview)
}

pub fn allow_reimport_deleted(
    store: &Store,
    provider: &str,
    expected_preview_token: &str,
) -> Result<(i64, i64)> {
    let mut db = store.connect()?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let current = reimport_preview_tx(&tx, provider)?;
    ensure!(
        current.preview_token == expected_preview_token && current.tombstoned_rows > 0,
        "排除标记或数据库已变化，请重新核对后再确认"
    );
    let cleared_tombstones = tx.execute("DELETE FROM deleted_tombstones WHERE provider=?1", [provider])? as i64;
    let mut cleared_cursors = tx.execute("DELETE FROM cursors WHERE provider=?1", [provider])? as i64;
    if provider == "deepseek" {
        cleared_cursors += tx.execute("DELETE FROM cursors WHERE provider='dsh'", [])? as i64;
        let _ = tx.execute("DELETE FROM dsh_repair_sessions", [])?;
    }
    Store::bump_usage_data_version_tx(&tx)?;
    tx.commit()?;
    Ok((cleared_tombstones, cleared_cursors))
}

/// Resets cursors for one platform ONLY (preserving user deletion tombstones!) for localized rescan.
pub fn rescan_platform_only(store: &Store, provider: &str) -> Result<i64> {
    let mut db = store.connect()?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut n = tx.execute("DELETE FROM cursors WHERE provider=?1", [provider])? as i64;
    if provider == "deepseek" {
        n += tx.execute("DELETE FROM cursors WHERE provider='dsh'", [])? as i64;
    }
    tx.commit()?;
    Ok(n)
}

// ---------------------------------------------------------------------------
// Item 42: Exact-Integer CSV / JSON Export & Consistent Backup / Restore
// ---------------------------------------------------------------------------

fn csv_escape(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

pub fn export_usage_filtered(
    store: &Store,
    provider: Option<&str>,
    include_disabled: bool,
    range_start: Option<&str>,
    range_end: Option<&str>,
    format: &str,
) -> Result<ExportResult> {
    let rs = range_start
        .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").context("无效起始日期"))
        .transpose()?;
    let re = range_end
        .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").context("无效结束日期"))
        .transpose()?;
    export_usage_filtered_with_tz(store, provider, include_disabled, rs, re, format, &Local)
}

#[allow(clippy::too_many_arguments)]
pub fn export_usage_filtered_with_tz<Tz: TimeZone>(
    store: &Store,
    provider: Option<&str>,
    include_disabled: bool,
    range_start: Option<NaiveDate>,
    range_end: Option<NaiveDate>,
    format: &str,
    tz: &Tz,
) -> Result<ExportResult> {
    let fmt = format.trim().to_ascii_lowercase();
    ensure!(fmt == "csv" || fmt == "json", "仅支持导出 csv 或 json 格式");
    let prov_filter = provider.map(str::trim).filter(|s| !s.is_empty() && *s != "all" && *s != "enabled");
    let effective_inc = prov_filter.is_some() || include_disabled;
    let aliases = list_project_aliases(store)?;
    let today = chrono::Utc::now().with_timezone(tz).date_naive();
    let today_cap = crate::history::valid_usage_upper_bound(today, tz)?;
    let start_sec = match range_start {
        Some(d) => local_day_start_sec(d, tz)?.max(1),
        None => 1,
    };
    let end_sec = match range_end {
        Some(d) => local_day_start_sec(d.succ_opt().ok_or_else(|| anyhow!("日期溢出"))?, tz)?,
        None => today_cap,
    };
    let dedup_cap = match range_end {
        Some(re) if re > today => end_sec,
        _ => today_cap,
    };

    let db = store.connect()?;
    let enabled_set: std::collections::HashSet<String> = {
        let raw: Option<String> = db
            .query_row("SELECT data FROM settings WHERE id=1", [], |r| r.get(0))
            .optional()?;
        raw.and_then(|s| serde_json::from_str::<crate::store::Settings>(&s).ok())
            .map(|s| s.enabled.into_iter().collect())
            .unwrap_or_default()
    };
    let scope_filter = if prov_filter.is_some() || effective_inc {
        None
    } else {
        Some(&enabled_set)
    };
    let dedup = if prov_filter.is_some() {
        crate::history::CrossClientDedupSets::default()
    } else {
        crate::history::load_cross_client_dedup_sets(&db, scope_filter, dedup_cap)?
    };

    #[derive(Serialize)]
    struct ExportRow {
        date: String,
        timestamp: i64,
        provider: String,
        provider_name: String,
        account_bucket: String,
        model: String,
        project: String,
        redacted_session_id: String,
        redacted_response_id: String,
        status: String,
        tokens_exact: i64,
        input_tokens: Option<i64>,
        cache_read_tokens: Option<i64>,
        cache_write_tokens: Option<i64>,
        output_tokens: Option<i64>,
        reasoning_tokens: Option<i64>,
    }

    let mut rows_out: Vec<ExportRow> = Vec::new();
    let mut verified_sum: i64 = 0;

    let mut stmt = db.prepare(
        "SELECT provider, session, response, at, tokens, complete, legacy,
                input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, reasoning_tokens,
                model, project, account_id
         FROM usage
         WHERE conflict=0 AND at>=?1 AND at<?2
         ORDER BY at ASC, provider ASC, session ASC, response ASC",
    )?;
    let rows = stmt.query_map(params![start_sec, end_sec], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, i64>(6)?,
            r.get::<_, Option<i64>>(7)?,
            r.get::<_, Option<i64>>(8)?,
            r.get::<_, Option<i64>>(9)?,
            r.get::<_, Option<i64>>(10)?,
            r.get::<_, Option<i64>>(11)?,
            r.get::<_, Option<String>>(12)?,
            r.get::<_, Option<String>>(13)?,
            r.get::<_, Option<String>>(14)?,
        ))
    })?;

    for row in rows {
        let (prov, sess, resp, at, tokens, comp, leg, inp, cr, cw, out, rsn, model_opt, proj_opt, acc_opt) = row?;
        if let Some(pf) = prov_filter {
            if prov != pf {
                continue;
            }
        } else if !effective_inc && !enabled_set.contains(&prov) {
            continue;
        }
        if prov_filter.is_none()
            && crate::history::should_skip_cross_client_row(&prov, &resp, comp, leg, &dedup)
        {
            continue;
        }
        let date = tz
            .timestamp_opt(at, 0)
            .single()
            .map(|dt| dt.date_naive().format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| "1970-01-01".into());
        let (pname, _) = provider_meta(&prov);
        let (_, acc_label) = mask_account_label(acc_opt.as_deref());
        let (proj_key, _) = mask_project_label(proj_opt.as_deref());
        let proj_display = aliases.get(&proj_key).cloned().unwrap_or_else(|| {
            if proj_key == "unknown" { "未归属项目".into() } else { proj_key }
        });
        let model = model_opt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("未知模型")
            .to_string();
        let status = if leg == 1 {
            "legacy_unverified"
        } else if comp == 1 {
            verified_sum = verified_sum.saturating_add(tokens);
            "verified"
        } else {
            "incomplete"
        };
        rows_out.push(ExportRow {
            date,
            timestamp: at,
            provider: prov,
            provider_name: pname,
            account_bucket: acc_label,
            model,
            project: proj_display,
            redacted_session_id: redact_response_id(&sess),
            redacted_response_id: redact_response_id(&resp),
            status: status.into(),
            tokens_exact: tokens,
            input_tokens: inp,
            cache_read_tokens: cr,
            cache_write_tokens: cw,
            output_tokens: out,
            reasoning_tokens: rsn,
        });
    }

    let content = if fmt == "json" {
        serde_json::to_string_pretty(&serde_json::json!({
            "exported_at": chrono::Utc::now().timestamp(),
            "privacy": "已默认脱敏账号与项目路径，不含密钥、邮箱明文与原始本机路径",
            "verified_tokens_exact_sum": verified_sum,
            "row_count": rows_out.len(),
            "rows": rows_out,
        }))?
    } else {
        let mut lines = Vec::with_capacity(rows_out.len() + 1);
        lines.push("date,timestamp,provider,provider_name,account_bucket,model,project,redacted_session_id,redacted_response_id,status,tokens_exact,input_tokens,cache_read_tokens,cache_write_tokens,output_tokens,reasoning_tokens".to_string());
        for r in &rows_out {
            let opt = |v: Option<i64>| v.map(|n| n.to_string()).unwrap_or_default();
            lines.push(format!(
                "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
                r.date,
                r.timestamp,
                csv_escape(&r.provider),
                csv_escape(&r.provider_name),
                csv_escape(&r.account_bucket),
                csv_escape(&r.model),
                csv_escape(&r.project),
                csv_escape(&r.redacted_session_id),
                csv_escape(&r.redacted_response_id),
                r.status,
                r.tokens_exact,
                opt(r.input_tokens),
                opt(r.cache_read_tokens),
                opt(r.cache_write_tokens),
                opt(r.output_tokens),
                opt(r.reasoning_tokens),
            ));
        }
        lines.join("\n")
    };

    Ok(ExportResult {
        format: fmt,
        row_count: rows_out.len(),
        verified_tokens_sum: verified_sum,
        content,
        privacy_note: "所有 Token 均以精确整数导出；已默认脱敏账号、隐藏原始目录并排除任何密钥。".into(),
    })
}

pub fn create_database_backup(store: &Store, backup_dir: &Path) -> Result<BackupInfo> {
    let now = chrono::Utc::now();
    let target = backup_dir.join(format!(
        "agent_use_backup_{}_{}_{}.sqlite",
        now.timestamp(),
        now.timestamp_subsec_nanos(),
        std::process::id()
    ));
    create_consistent_backup(store, &target)?;
    inspect_backup_file(&target)
}

fn check_core_usage_columns(conn: &Connection) -> Result<bool> {
    let mut cols = std::collections::HashSet::new();
    let mut stmt = conn.prepare("PRAGMA table_info(usage)")?;
    for col in stmt.query_map([], |r| r.get::<_, String>(1))? {
        cols.insert(col?);
    }
    Ok(["provider", "session", "response", "at", "tokens"]
        .iter()
        .all(|c| cols.contains(*c)))
}

fn is_same_file(a: &Path, b: &Path) -> bool {
    let ca = std::fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let cb = std::fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    if ca == cb {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(ma), Ok(mb)) = (std::fs::metadata(&ca), std::fs::metadata(&cb)) {
            return ma.dev() == mb.dev() && ma.ino() == mb.ino();
        }
    }
    false
}

/// Consolidates a source backup (even if accompanied by `-wal`/`-shm` sidecars) into a
/// clean self-contained SQLite file inside `staging_dir` without modifying the source file.
fn stage_backup_copy(backup_path: &Path, staging_dir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(staging_dir)?;
    let raw_copy = staging_dir.join("raw_source.sqlite");
    std::fs::copy(backup_path, &raw_copy)
        .with_context(|| format!("复制待恢复备份失败: {}", backup_path.display()))?;
    for suffix in ["-wal", "-shm"] {
        let src_sidecar = PathBuf::from(format!("{}{suffix}", backup_path.display()));
        if src_sidecar.is_file() {
            let dst_sidecar = PathBuf::from(format!("{}{suffix}", raw_copy.display()));
            std::fs::copy(&src_sidecar, &dst_sidecar)
                .with_context(|| format!("复制备份 WAL 侧文件失败: {}", src_sidecar.display()))?;
        }
    }
    let consolidated = staging_dir.join("staged_clean.sqlite");
    {
        let conn = Connection::open(&raw_copy)
            .with_context(|| format!("无法打开待恢复备份文件: {}", backup_path.display()))?;
        let integrity: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        ensure!(
            integrity.eq_ignore_ascii_case("ok"),
            "备份文件 SQLite 完整性校验失败: {integrity}"
        );
        conn.execute("VACUUM INTO ?1", [consolidated.to_string_lossy().as_ref()])
            .with_context(|| "整理待恢复备份文件失败（可能已损坏）")?;
    }
    Ok(consolidated)
}

struct TempStageDir(PathBuf);

impl TempStageDir {
    fn new_in(parent: &Path, prefix: &str) -> Result<Self> {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let now = chrono::Utc::now();
        let dir = parent.join(format!(
            "{prefix}{}_{}_{}_{n}",
            now.timestamp(),
            now.timestamp_subsec_nanos(),
            std::process::id()
        ));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempStageDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn compute_backup_file_fingerprint(backup_path: &Path) -> Result<String> {
    use std::io::Read;
    let mut sha = crate::updater::Sha256::new();
    let mut buf = [0u8; 65536];
    let mut hash_file = |tag: &[u8], path: &Path| -> Result<()> {
        let mut f = std::fs::File::open(path)
            .with_context(|| format!("读取备份文件失败: {}", path.display()))?;
        sha.update(tag);
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            sha.update(&buf[..n]);
        }
        Ok(())
    };
    hash_file(b"MAIN:", backup_path)?;
    let wal = PathBuf::from(format!("{}-wal", backup_path.display()));
    if wal.is_file() {
        hash_file(b"WAL:", &wal)?;
    }
    Ok(sha.finalize_hex())
}

/// Shared production-format health check used by backup inspection, pre-swap staging,
/// AND post-swap live verification (triggering automatic rollback on failure).
fn verify_store_health(store: &Store) -> Result<()> {
    store.verify_stored_json_integrity()?;
    {
        let db = store.connect()?;
        let fk_issues: i64 = db
            .prepare("PRAGMA foreign_key_check")?
            .query_map([], |_| Ok(1i64))?
            .count() as i64;
        ensure!(fk_issues == 0, "数据库外键一致性校验失败（{fk_issues} 处异常）");
    }
    let _ = crate::history::dashboard_stats(store, None)
        .context("总览查询校验失败")?;
    let _ = crate::history::query_with_scope_and_drill(
        store,
        crate::history::Granularity::Day,
        0,
        None,
        true,
        None,
        None,
        None,
    )
    .context("历史查询校验失败")?;
    let _ = crate::analytics::query_analytics_with_tz(
        store,
        None,
        true,
        None,
        None,
        None,
        None,
        &Local,
        Some(5),
    )
    .context("分析查询校验失败")?;
    let _ = crate::economics::query_cost_report_with_tz(store, None, true, None, None, &Local)
        .context("费用查询校验失败")?;
    let _ = crate::economics::evaluate_budgets(store).context("预算评估校验失败")?;
    let _ = list_custom_log_dirs(store, None).context("自定义目录查询校验失败")?;
    let _ = query_account_usage(store, None, None, None).context("账号隔离统计校验失败")?;
    Ok(())
}

/// Shared staging pipeline for BOTH `inspect_backup_file` and `restore_database_backup_*`:
/// consolidates WAL/SHM into `staging_dir`, runs real `Store::open` migration, and verifies
/// production `Settings` JSON, quota snapshots, required schema, and all key page queries.
fn stage_and_validate_backup(
    backup_path: &Path,
    staging_dir: &Path,
) -> Result<(BackupInfo, Option<PathBuf>)> {
    ensure!(backup_path.is_file(), "备份文件不存在: {}", backup_path.display());
    let backup_fingerprint = compute_backup_file_fingerprint(backup_path)?;
    let consolidated = stage_backup_copy(backup_path, staging_dir)?;
    let (integrity_ok, schema_version, has_core_cols, usage_rows, verified_tokens, earliest_at, latest_at) = {
        let conn = Connection::open_with_flags(&consolidated, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("无法打开 SQLite 备份文件: {}", backup_path.display()))?;
        let integrity: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        let integrity_ok = integrity.eq_ignore_ascii_case("ok");
        let schema_version: i32 = conn
            .pragma_query_value(None, "user_version", |r| r.get::<_, i32>(0))
            .unwrap_or(0);
        let has_core_cols = check_core_usage_columns(&conn).unwrap_or(false);
        let (usage_rows, verified_tokens, earliest_at, latest_at): (
            i64,
            i64,
            Option<i64>,
            Option<i64>,
        ) = conn
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(CASE WHEN complete=1 AND legacy=0 THEN tokens ELSE 0 END), 0), MIN(at), MAX(at)
                 FROM usage",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap_or((0, 0, None, None));
        (
            integrity_ok,
            schema_version,
            has_core_cols,
            usage_rows,
            verified_tokens,
            earliest_at,
            latest_at,
        )
    };

    let mut incompatible_reason: Option<String> = None;
    if !integrity_ok {
        incompatible_reason = Some("备份文件 SQLite 完整性校验未通过".into());
    } else if schema_version <= 0 || schema_version > CURRENT_SCHEMA_VERSION {
        incompatible_reason = Some(format!(
            "备份文件架构版本 (v{schema_version}) 不兼容（支持 v1–v{CURRENT_SCHEMA_VERSION}）"
        ));
    } else if !has_core_cols {
        incompatible_reason = Some("备份文件 usage 表缺少核心字段（provider/session/response/at/tokens）".into());
    } else {
        // Actually migrate in staging and verify production Settings JSON + core queries!
        match Store::open(&consolidated)
            .context("暂存库架构迁移失败")
            .and_then(|staged_store| verify_store_health(&staged_store))
        {
            Ok(()) => {}
            Err(err) => {
                incompatible_reason = Some(format!("{err:#}"));
            }
        }
    }

    let compatible = incompatible_reason.is_none();
    let info = BackupInfo {
        path: backup_path.to_string_lossy().into_owned(),
        schema_version,
        compatible,
        integrity_ok,
        usage_rows,
        verified_tokens,
        earliest_at,
        latest_at,
        backup_fingerprint,
        incompatible_reason,
    };
    Ok((info, compatible.then_some(consolidated)))
}

pub fn inspect_backup_file(path: &Path) -> Result<BackupInfo> {
    ensure!(path.is_file(), "备份文件不存在: {}", path.display());
    let stage_tmp = TempStageDir::new_in(&std::env::temp_dir(), "agent_use_inspect_")
        .context("创建备份检查临时目录失败")?;
    let (info, _) = stage_and_validate_backup(path, stage_tmp.path())?;
    Ok(info)
}

pub fn restore_database_backup(
    store: &Store,
    backup_path: &Path,
    safety_backup_dir: &Path,
) -> Result<(BackupInfo, PathBuf)> {
    restore_database_backup_checked_with_hook(store, backup_path, safety_backup_dir, None, || Ok(()))
}

pub fn restore_database_backup_checked(
    store: &Store,
    backup_path: &Path,
    safety_backup_dir: &Path,
    expected_fingerprint: Option<&str>,
) -> Result<(BackupInfo, PathBuf)> {
    restore_database_backup_checked_with_hook(
        store,
        backup_path,
        safety_backup_dir,
        expected_fingerprint,
        || Ok(()),
    )
}

pub fn restore_database_backup_with_hook(
    store: &Store,
    backup_path: &Path,
    safety_backup_dir: &Path,
    after_swap_hook: impl FnOnce() -> Result<()>,
) -> Result<(BackupInfo, PathBuf)> {
    restore_database_backup_checked_with_hook(
        store,
        backup_path,
        safety_backup_dir,
        None,
        after_swap_hook,
    )
}

/// Safe transactional restore:
/// 1. Rejects restoring the live DB onto itself.
/// 2. Stages a consolidated copy in a same-directory temp folder, verifies optional content
///    fingerprint, runs real `Store::open` migration, strict `Settings` & JSON deserialization,
///    required schema checks, and live business queries BEFORE touching live DB.
/// 3. Rotates `db_instance_epoch` + bumps `usage_data_version` on the staged DB so NO pre-restore
///    delete preview token can ever survive a restore (even with identical totals/counts).
/// 4. Takes a unique verified pre-restore safety backup.
/// 5. Replaces live DB via same-filesystem atomic rename + WAL/SHM cleanup; runs post-swap hook
///    and full `verify_store_health`; if ANY step fails, AUTOMATICALLY rolls back!
pub fn restore_database_backup_checked_with_hook(
    store: &Store,
    backup_path: &Path,
    safety_backup_dir: &Path,
    expected_fingerprint: Option<&str>,
    after_swap_hook: impl FnOnce() -> Result<()>,
) -> Result<(BackupInfo, PathBuf)> {
    ensure!(backup_path.is_file(), "备份文件不存在: {}", backup_path.display());
    let live_path = store.db_path().to_path_buf();
    if is_same_file(backup_path, &live_path) {
        bail!("恢复源不能与当前工作数据库为同一文件");
    }

    let live_parent = live_path
        .parent()
        .ok_or_else(|| anyhow!("无法确定工作数据库所在目录"))?;
    let staging_dir = TempStageDir::new_in(live_parent, ".agent_use_restore_stage_")
        .context("创建同目录恢复暂存区失败")?;

    // Step 1: Run the EXACT SAME staging migration + Settings JSON + business query check as inspect!
    let (staged_info, staged_clean_opt) = stage_and_validate_backup(backup_path, staging_dir.path())?;
    if let Some(exp_fp) = expected_fingerprint {
        let exp = exp_fp.trim();
        ensure!(
            !exp.is_empty() && exp == staged_info.backup_fingerprint,
            "备份文件内容与预览时不一致（文件可能已被替换或修改），请重新点击「校验并预览」后再恢复"
        );
    }
    let staged_clean = match staged_clean_opt {
        Some(p) if staged_info.compatible => p,
        _ => {
            let reason = staged_info
                .incompatible_reason
                .as_deref()
                .unwrap_or("备份校验未通过");
            bail!("备份校验未通过，已中止恢复且未改动原数据库：{reason}");
        }
    };

    // Rotate db_instance_epoch & bump usage_data_version on the staged DB so every successful
    // restore gets a globally unique, non-reusable database instance generation!
    let staged_store = Store::open(&staged_clean)?;
    {
        let mut sdb = staged_store.connect()?;
        let tx = sdb.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let _ = Store::rotate_instance_epoch_tx(&tx)?;
        let _ = Store::bump_usage_data_version_tx(&tx)?;
        tx.commit()?;
    }

    // Repack migrated staged DB into a single clean WAL-free file ready for atomic rename!
    let staged_ready = staging_dir.path().join("ready_for_swap.sqlite");
    create_consistent_backup(&staged_store, &staged_ready)
        .context("生成待切换一致性库文件失败")?;
    drop(staged_store);

    // Step 2: Create a unique, verified pre-restore safety backup BEFORE touching live DB!
    let now = chrono::Utc::now();
    let safety_path = safety_backup_dir.join(format!(
        "pre_restore_safety_{}_{}_{}.sqlite",
        now.timestamp(),
        now.timestamp_subsec_nanos(),
        std::process::id()
    ));
    create_consistent_backup(store, &safety_path)
        .context("创建恢复前安全备份失败，已中止恢复")?;
    {
        let sconn = Connection::open_with_flags(&safety_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let ok: String = sconn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        ensure!(ok.eq_ignore_ascii_case("ok"), "恢复前安全备份校验失败，已中止恢复");
    }

    // Step 3: Swap live DB atomically with full automatic rollback on any error!
    let wal_path = PathBuf::from(format!("{}-wal", live_path.display()));
    let shm_path = PathBuf::from(format!("{}-shm", live_path.display()));

    let rollback = |reason: anyhow::Error| -> anyhow::Error {
        let _ = std::fs::remove_file(&wal_path);
        let _ = std::fs::remove_file(&shm_path);
        let rb_res = std::fs::copy(&safety_path, &live_path)
            .map_err(anyhow::Error::from)
            .and_then(|_| {
                let reopened = Store::open(&live_path)?;
                verify_store_health(&reopened)
            });
        match rb_res {
            Ok(()) => anyhow!("{reason}（已自动回滚至恢复前数据库）"),
            Err(rb_err) => anyhow!(
                "{reason}；自动回滚失败: {rb_err}（恢复前完整备份位于: {}）",
                safety_path.display()
            ),
        }
    };

    let swap_result: Result<()> = (|| {
        // Flush and switch live DB out of WAL BEFORE renaming so no stale `-wal`/`-shm` sidecars
        // can ever be paired with the newly swapped file!
        if let Ok(live_conn) = store.connect() {
            let _ = live_conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;");
        }
        let _ = std::fs::remove_file(&wal_path);
        let _ = std::fs::remove_file(&shm_path);
        // Rename staged file over live DB on the same filesystem (atomic on POSIX).
        if let Err(_rename_err) = std::fs::rename(&staged_ready, &live_path) {
            std::fs::copy(&staged_ready, &live_path)
                .with_context(|| format!("恢复备份写入失败: {}", live_path.display()))?;
        }
        let _ = std::fs::remove_file(&wal_path);
        let _ = std::fs::remove_file(&shm_path);
        after_swap_hook()?;
        let reopened = Store::open(&live_path)?;
        verify_store_health(&reopened).context("恢复切换后健康校验失败")?;
        Ok(())
    })();

    if let Err(err) = swap_result {
        return Err(rollback(err));
    }

    Ok((staged_info, safety_path))
}

// ---------------------------------------------------------------------------
// Item 43: Per-Platform Data Source Diagnostics & Redacted Report
// ---------------------------------------------------------------------------

pub fn diagnose_data_sources(
    store: &Store,
    roots_by_provider: &BTreeMap<String, Vec<PathBuf>>,
) -> Result<DiagnosticsReport> {
    let db = store.connect()?;
    let mut providers: BTreeSet<String> = roots_by_provider.keys().cloned().collect();
    {
        let mut stmt = db.prepare("SELECT DISTINCT provider FROM usage")?;
        for r in stmt.query_map([], |r| r.get::<_, String>(0))? {
            providers.insert(r?);
        }
    }

    let mut platforms = Vec::new();
    for prov in providers {
        let (pname, _) = provider_meta(&prov);
        let dirs = roots_by_provider.get(&prov).cloned().unwrap_or_default();
        let mut total_files = 0usize;
        let mut readable_files = 0usize;
        let mut unreadable_files = 0usize;
        let mut unreadable_reasons = Vec::new();

        for d in &dirs {
            if !d.exists() {
                continue;
            }
            if let Err(e) = std::fs::read_dir(d) {
                unreadable_files += 1;
                unreadable_reasons.push(format!("目录不可读：{}", e.kind()));
                continue;
            }
            for ent in WalkDir::new(d).max_depth(6).into_iter() {
                match ent {
                    Err(e) => {
                        unreadable_files += 1;
                        if unreadable_reasons.len() < 5 {
                            unreadable_reasons.push(format!("遍历失败：{}", e.io_error().map(|io| io.kind().to_string()).unwrap_or_else(|| "unknown".into())));
                        }
                    }
                    Ok(entry) if entry.file_type().is_file() => {
                        let p = entry.path();
                        let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
                        let relevant = match prov.as_str() {
                            "deepseek" => ext == "zstd" || ext == "zst" || ext == "jsonl",
                            "antigravity" => p.file_name().and_then(|s| s.to_str()) == Some("transcript.jsonl"),
                            _ => ext == "jsonl",
                        };
                        if !relevant {
                            continue;
                        }
                        total_files += 1;
                        match std::fs::File::open(p) {
                            Ok(_) => readable_files += 1,
                            Err(e) => {
                                unreadable_files += 1;
                                if unreadable_reasons.len() < 5 {
                                    unreadable_reasons.push(format!("文件权限/读取受限：{}", e.kind()));
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        let last_activity_at: Option<i64> = db
            .query_row("SELECT MAX(at) FROM usage WHERE provider=?1", [&prov], |r| r.get(0))
            .optional()?
            .flatten();
        let incomplete_rows: i64 = db.query_row(
            "SELECT COUNT(*) FROM usage WHERE provider=?1 AND complete=0 AND legacy=0",
            [&prov],
            |r| r.get(0),
        )?;
        let legacy_rows: i64 = db.query_row(
            "SELECT COUNT(*) FROM usage WHERE provider=?1 AND legacy=1",
            [&prov],
            |r| r.get(0),
        )?;
        let missing_model_rows: i64 = db.query_row(
            "SELECT COUNT(*) FROM usage WHERE provider=?1 AND (model IS NULL OR TRIM(model)='')",
            [&prov],
            |r| r.get(0),
        )?;
        let conflict_count: i64 = db.query_row(
            "SELECT COUNT(*) FROM usage_conflicts WHERE provider=?1",
            [&prov],
            |r| r.get(0),
        )?;
        let MarkerCounts {
            total: tombstoned_rows,
            manual: user_deleted_tombstones,
            unscoped: legacy_unscoped_tombstones,
            ambiguous: ambiguous_empty_tombstones,
            pending: legacy_pending_tombstones,
            unmatched: legacy_unmatched_tombstones,
        } = marker_counts(&db, &prov)?;
        let ambiguous_tombstones = legacy_unscoped_tombstones + ambiguous_empty_tombstones;
        let legacy_tombstones =
            ambiguous_tombstones + legacy_pending_tombstones + legacy_unmatched_tombstones;
        let duplicate_merges: i64 = if prov == "deepseek" {
            db.query_row(
                "SELECT COALESCE(SUM(duplicate_copies), 0) FROM dsh_candidates",
                [],
                |r| r.get(0),
            )?
        } else {
            0
        };

        let mut hints = Vec::new();
        if unreadable_files > 0 {
            hints.push("存在不可读日志文件，请检查目录/文件读权限后执行局部重扫。".into());
        }
        if missing_model_rows > 0 {
            hints.push("存在缺少模型名称的历史记录，可在「模型与项目」页点击「备份并补齐元数据」。".into());
        }
        if conflict_count > 0 {
            hints.push("检测到响应数值冲突，请点击总览「核对用量」查看冲突明细。".into());
        }
        if tombstoned_rows > 0 {
            let other_non_user = tombstoned_rows
                .saturating_sub(user_deleted_tombstones)
                .saturating_sub(legacy_tombstones);
            if legacy_tombstones == 0 && other_non_user == 0 {
                hints.push(format!(
                    "当前有 {user_deleted_tombstones} 条已确认手动删除的历史用量排除标记；如确认需要恢复，可使用「显式重新导入」（会解除该平台全部历史用量排除标记并重新扫描本地原始日志，此前主动删除的记录也会重新出现，操作前请确认影响范围）。"
                ));
            } else {
                let mut parts: Vec<String> = Vec::new();
                if user_deleted_tombstones > 0 {
                    parts.push(format!("{user_deleted_tombstones} 条可确认由您手动删除"));
                }
                if legacy_unscoped_tombstones > 0 {
                    parts.push(format!(
                        "{legacy_unscoped_tombstones} 条为旧版无账号归属排除标记，因历史证据不足暂时保守排除，以避免错误恢复数据"
                    ));
                }
                if ambiguous_empty_tombstones > 0 {
                    parts.push(format!(
                        "{ambiguous_empty_tombstones} 条因旧版本历史证据不足，暂时保留排除状态，以避免错误恢复数据"
                    ));
                }
                if legacy_pending_tombstones > 0 {
                    parts.push(format!(
                        "{legacy_pending_tombstones} 条为旧版本遗留排除标记（待扫描本地原始日志核验归属）"
                    ));
                }
                if legacy_unmatched_tombstones > 0 {
                    parts.push(format!(
                        "{legacy_unmatched_tombstones} 条为旧版本遗留排除标记（本地日志无对应无账号记录，不影响正常已知账号统计）"
                    ));
                }
                if other_non_user > 0 {
                    parts.push(format!("{other_non_user} 条为其他历史排除标记"));
                }
                hints.push(format!(
                    "当前有 {tombstoned_rows} 条历史用量排除标记，其中 {}。",
                    parts.join("；")
                ));
                hints.push(
                    "如确认需要恢复，可使用「显式重新导入」（会解除该平台全部历史用量排除标记并重新扫描本地原始日志，此前主动删除的记录也可能一并重新出现，操作前请确认影响范围）。"
                        .into(),
                );
            }
        }
        if hints.is_empty() {
            hints.push("数据源状态正常，未检测到权限错误或冲突。".into());
        }

        platforms.push(PlatformDiagnostic {
            provider: prov,
            provider_name: pname,
            last_activity_at,
            source_dir_count: dirs.len(),
            total_files,
            readable_files,
            unreadable_files,
            unreadable_reasons,
            duplicate_merges,
            conflict_count,
            incomplete_rows,
            legacy_rows,
            missing_model_rows,
            tombstoned_rows,
            user_deleted_tombstones,
            ambiguous_tombstones,
            legacy_tombstones,
            remediation_hints: hints,
        });
    }

    let generated_at = chrono::Utc::now().timestamp();
    let redacted_report_json = serde_json::to_string_pretty(&serde_json::json!({
        "generated_at": generated_at,
        "schema_version": CURRENT_SCHEMA_VERSION,
        "privacy": "脱敏诊断报告：不含任何本机绝对路径、账号邮箱、API Key 或对话正文",
        "platforms": &platforms,
    }))?;

    Ok(DiagnosticsReport {
        generated_at,
        schema_version: CURRENT_SCHEMA_VERSION,
        platforms,
        redacted_report_json,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::Agent;
    use chrono::FixedOffset;
    use tempfile::tempdir;

    #[test]
    fn phase6_account_isolation_custom_dirs_tombstone_delete_export_backup_restore_and_diag() -> Result<()> {
        let dir = tempdir()?;
        let store = Store::open(&dir.path().join("p6.sqlite"))?;
        store.settings(false, || {
            ["codex", "deepseek"]
                .map(|id| Agent {
                    id: id.into(),
                    name: id.into(),
                    status: "installed".into(),
                    binary: None,
                })
                .to_vec()
        })?;
        store.select(vec!["codex".into(), "deepseek".into()])?;

        let tz = FixedOffset::east_opt(8 * 3600).unwrap();
        let ts = chrono::DateTime::parse_from_rfc3339("2026-12-13T11:00:00+08:00")?.timestamp();
        {
            let con = store.connect()?;
            // Account A, Account B, and Unknown account — NEVER auto-migrated!
            con.execute(
                "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy,input_tokens,output_tokens,model,project,account_id)
                 VALUES('codex','sA','rA',?1,1000,1,0,600,400,'gpt-5','/Users/secret/proj-alpha','alice@example.com')",
                params![ts],
            )?;
            con.execute(
                "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy,input_tokens,output_tokens,model,project,account_id)
                 VALUES('codex','sB','rB',?1,2500,1,0,1500,1000,'gpt-5','/Users/secret/proj-beta','bob@example.com')",
                params![ts + 60],
            )?;
            con.execute(
                "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy,input_tokens,output_tokens,model,account_id)
                 VALUES('codex','sU','rU',?1,400,1,0,200,200,'gpt-5',NULL)",
                params![ts + 120],
            )?;
        }

        // Item 39: 3 isolated buckets (Account A, Account B, 本机 · 账号未知)
        let buckets = query_account_usage_with_tz(&store, Some("codex"), None, None, &tz)?;
        assert_eq!(buckets.len(), 3);
        assert!(buckets.iter().any(|b| b.account_label == "a***@example.com" && b.verified_tokens == 1000));
        assert!(buckets.iter().any(|b| b.account_label == "b***@example.com" && b.verified_tokens == 2500));
        assert!(buckets.iter().any(|b| b.account_label == UNKNOWN_ACCOUNT_LABEL && b.verified_tokens == 400));

        // Item 40: Custom log directory preview catches overlap & counts readable jsonl files
        let logs = dir.path().join("custom_logs");
        let sub = logs.join("nested");
        std::fs::create_dir_all(&sub)?;
        std::fs::write(sub.join("sample.jsonl"), "{}\n")?;
        let prev_ok = preview_log_directory("codex", &logs.to_string_lossy(), &[]);
        assert!(prev_ok.readable && prev_ok.matching_files == 1 && prev_ok.overlap_warnings.is_empty());
        let prev_overlap = preview_log_directory("codex", &sub.to_string_lossy(), std::slice::from_ref(&logs));
        assert!(!prev_overlap.overlap_warnings.is_empty(), "nested subdir must warn about parent overlap");
        let added = add_custom_log_dir(&store, "codex", &logs.to_string_lossy())?;
        assert_eq!(list_custom_log_dirs(&store, Some("codex"))?.len(), 1);
        remove_custom_log_dir(&store, added.id)?;
        assert!(list_custom_log_dirs(&store, Some("codex"))?.is_empty());

        // Item 42: Exact-integer CSV & JSON export (no raw email, no raw host path!)
        let csv = export_usage_filtered_with_tz(&store, Some("codex"), false, None, None, "csv", &tz)?;
        assert_eq!(csv.row_count, 3);
        assert_eq!(csv.verified_tokens_sum, 3900);
        assert!(!csv.content.contains("alice@example.com"), "raw email must be masked");
        assert!(!csv.content.contains("/Users/secret"), "raw host path must be masked");
        let json_exp = export_usage_filtered_with_tz(&store, Some("codex"), false, None, None, "json", &tz)?;
        assert_eq!(json_exp.verified_tokens_sum, 3900);

        // Item 42: Consistent backup + inspect + restore round-trip
        let backups = dir.path().join("backups");
        let binfo = create_database_backup(&store, &backups)?;
        assert!(binfo.integrity_ok && binfo.compatible && binfo.usage_rows == 3 && binfo.verified_tokens == 3900);

        // Item 41: Delete local history writes tombstones & never touches external file!
        let ext_log = logs.join("rollout.jsonl");
        let line = serde_json::json!({
            "type": "token_usage_record",
            "timestamp": "2026-12-13T11:00:00+08:00",
            "payload": {"session_id": "sA", "response_id": "rA", "usage": {"total_tokens": 1000}}
        })
        .to_string()
            + "\n";
        std::fs::write(&ext_log, &line)?;

        let impact = preview_delete_history_with_tz(&store, "codex", None, None, false, true, &tz)?;
        assert_eq!(impact.usage_rows, 3);
        assert_eq!(impact.verified_tokens, 3900);
        let del = delete_local_history_with_tz(
            &store,
            "codex",
            None,
            None,
            false,
            true,
            Some(&impact.preview_token),
            &tz,
        )?;
        assert_eq!(del.deleted_usage_rows, 3);
        assert_eq!(del.tombstoned_rows, 3);
        assert!(ext_log.is_file(), "external log file MUST NEVER be deleted");

        // Re-running automatic Codex monitor MUST NOT silently re-import tombstoned rA!
        let mut mon = crate::usage::Monitor::default();
        let after_poll = mon.update(&store, "codex", &logs)?;
        assert_ne!(after_poll.today, Some(1000), "tombstoned record must stay excluded on automatic scan");

        // Explicit re-import clears tombstones and recovers rA from external log!
        let reimport = preview_reimport_deleted(&store, "codex")?;
        let (cleared_t, _) = allow_reimport_deleted(&store, "codex", &reimport.preview_token)?;
        assert_eq!(cleared_t, 3);
        let mut mon2 = crate::usage::Monitor::default();
        let after_reimport = mon2.update(&store, "codex", &logs)?;
        assert_eq!(after_reimport.latest, Some(1000));

        // Restore original backup (3900 tokens) and verify safety backup created!
        let (restored, safety) = restore_database_backup(&store, Path::new(&binfo.path), &backups)?;
        assert_eq!(restored.verified_tokens, 3900);
        assert!(safety.is_file());
        let after_restore = export_usage_filtered_with_tz(&store, Some("codex"), false, None, None, "json", &tz)?;
        assert_eq!(after_restore.verified_tokens_sum, 3900);

        // Item 43: Diagnostics report is redacted and lists counts accurately
        let mut roots = BTreeMap::new();
        roots.insert("codex".into(), vec![logs.clone()]);
        let diag = diagnose_data_sources(&store, &roots)?;
        assert!(!diag.redacted_report_json.contains(&logs.to_string_lossy().to_string()));
        assert!(diag.platforms.iter().any(|p| p.provider == "codex" && p.readable_files >= 2));
        Ok(())
    }
}
