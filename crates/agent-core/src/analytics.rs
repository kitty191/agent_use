//! Phase 3 analytics (v0.3.0, Items 17-23):
//! Model breakdown, Token component splits & inclusion rules, Project ranking & aliases,
//! Active session details, Peak high-consumption drilldown, Cache hit rate, and
//! Safe backup-first historical metadata backfill.
use crate::{
    history::{local_day_start_sec, provider_meta, redact_response_id},
    store::{Settings, Store},
};
use anyhow::{Context, Result};
use chrono::{Local, NaiveDate, TimeZone};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelUsageRow {
    pub model: String,
    pub providers: Vec<String>,
    pub verified_tokens: i64,
    pub share_pct: f64,
    pub calls: i64,
    pub input_tokens: Option<i64>,
    pub cache_read_tokens: Option<i64>,
    pub cache_write_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub reasoning_tokens: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenSplitSummary {
    pub total_verified_tokens: i64,
    pub input_tokens: Option<i64>,
    pub cache_read_tokens: Option<i64>,
    pub cache_write_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub reasoning_tokens: Option<i64>,
    pub non_cached_input_tokens: Option<i64>,
    pub cache_hit_rate_pct: Option<f64>,
    pub cache_note: String,
    pub inclusion_rules: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectUsageRow {
    pub project_key: String,
    pub display_name: String,
    pub nickname: Option<String>,
    pub verified_tokens: i64,
    pub share_pct: f64,
    pub calls: i64,
    pub session_count: i64,
    pub last_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionDetailRow {
    pub provider: String,
    pub provider_name: String,
    pub redacted_session_id: String,
    pub project_key: String,
    pub project_display: String,
    pub models: Vec<String>,
    pub first_at: i64,
    pub last_at: i64,
    pub calls: i64,
    pub total_tokens: i64,
    pub peak_single_tokens: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeakResponseRow {
    pub provider: String,
    pub provider_name: String,
    pub unit: String,
    pub redacted_session_id: String,
    pub redacted_response_id: String,
    pub model: String,
    pub project_display: String,
    pub at: i64,
    pub tokens: i64,
    pub input_tokens: Option<i64>,
    pub cache_read_tokens: Option<i64>,
    pub cache_write_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub reasoning_tokens: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalyticsReport {
    pub range_start: Option<String>,
    pub range_end: Option<String>,
    pub provider: Option<String>,
    pub include_disabled: bool,
    pub filter_model: Option<String>,
    pub filter_project: Option<String>,
    pub total_verified_tokens: i64,
    pub total_calls: i64,
    pub token_split: TokenSplitSummary,
    pub models: Vec<ModelUsageRow>,
    pub projects: Vec<ProjectUsageRow>,
    pub sessions: Vec<SessionDetailRow>,
    pub peak_responses: Vec<PeakResponseRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackfillReport {
    pub backup_path: String,
    pub total_rows: i64,
    pub backfilled_rows: i64,
    pub coverage_pct: f64,
    pub verified_tokens_before: i64,
    pub verified_tokens_after: i64,
    pub delta_tokens: i64,
}

pub fn set_project_nickname(store: &Store, project_key: &str, nickname: &str) -> Result<()> {
    let key = project_key.trim();
    anyhow::ensure!(!key.is_empty(), "项目标识不能为空");
    let nick = nickname.trim();
    let db = store.connect()?;
    if nick.is_empty() {
        db.execute("DELETE FROM project_aliases WHERE project_key=?1", [key])?;
    } else {
        let now = chrono::Utc::now().timestamp();
        db.execute(
            "INSERT OR REPLACE INTO project_aliases(project_key, nickname, updated_at) VALUES(?1,?2,?3)",
            params![key, nick, now],
        )?;
    }
    Ok(())
}

pub fn list_project_aliases(store: &Store) -> Result<BTreeMap<String, String>> {
    let db = store.connect()?;
    let mut stmt = db.prepare("SELECT project_key, nickname FROM project_aliases ORDER BY project_key")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut map = BTreeMap::new();
    for row in rows {
        let (k, v) = row?;
        map.insert(k, v);
    }
    Ok(map)
}

pub fn mask_project_label(raw: Option<&str>) -> (String, String) {
    let trimmed = raw.map(str::trim).filter(|s| !s.is_empty());
    let Some(val) = trimmed else {
        return ("unknown".into(), "未归属项目".into());
    };
    // Never leak full host directory paths; retain only the last path segment / sanitized folder name.
    let base = Path::new(val)
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(val);
    (base.to_string(), base.to_string())
}

#[allow(clippy::too_many_arguments)]
pub fn query_analytics(
    store: &Store,
    provider: Option<&str>,
    include_disabled: bool,
    range_start: Option<&str>,
    range_end: Option<&str>,
    filter_model: Option<&str>,
    filter_project: Option<&str>,
    limit: Option<u32>,
) -> Result<AnalyticsReport> {
    let rs = range_start
        .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").context("无效起始日期"))
        .transpose()?;
    let re = range_end
        .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").context("无效结束日期"))
        .transpose()?;
    query_analytics_with_tz(
        store,
        provider,
        include_disabled,
        rs,
        re,
        filter_model,
        filter_project,
        &Local,
        limit,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn query_analytics_with_tz<Tz: TimeZone>(
    store: &Store,
    provider: Option<&str>,
    include_disabled: bool,
    range_start: Option<NaiveDate>,
    range_end: Option<NaiveDate>,
    filter_model: Option<&str>,
    filter_project: Option<&str>,
    tz: &Tz,
    limit: Option<u32>,
) -> Result<AnalyticsReport> {
    let mut db = store.connect()?;
    db.pragma_update(None, "query_only", true)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;

    let enabled_set: HashSet<String> = tx
        .query_row("SELECT data FROM settings WHERE id=1", [], |r| r.get::<_, String>(0))
        .optional()?
        .and_then(|raw| serde_json::from_str::<Settings>(&raw).ok())
        .map(|s| s.enabled.into_iter().collect())
        .unwrap_or_default();

    let mut aliases: HashMap<String, String> = HashMap::new();
    {
        let mut stmt = tx.prepare("SELECT project_key, nickname FROM project_aliases")?;
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (k, v) = row?;
            aliases.insert(k, v);
        }
    }

    let prov_filter = provider.filter(|p| !p.is_empty() && *p != "all" && *p != "enabled");
    let effective_inc = prov_filter.is_some() || include_disabled;
    let scope_filter = if prov_filter.is_none() && !effective_inc {
        Some(&enabled_set)
    } else {
        None
    };
    let model_filter = filter_model.map(str::trim).filter(|s| !s.is_empty());
    let project_filter = filter_project.map(str::trim).filter(|s| !s.is_empty());

    let today = chrono::Utc::now().with_timezone(tz).date_naive();
    let today_cap = crate::history::valid_usage_upper_bound(today, tz)?;
    let start_sec = range_start.map(|d| local_day_start_sec(d, tz)).transpose()?;
    let end_sec = range_end
        .map(|d| local_day_start_sec(d.succ_opt().context("日期溢出")?, tz))
        .transpose()?;
    let effective_end_sec = end_sec.unwrap_or(today_cap);
    let dedup_cap = match range_end {
        Some(re) if re > today => effective_end_sec,
        _ => today_cap,
    };

    let dedup = if prov_filter.is_some() {
        crate::history::CrossClientDedupSets::default()
    } else {
        crate::history::load_cross_client_dedup_sets(&tx, scope_filter, dedup_cap)?
    };

    #[derive(Default)]
    struct PartAcc {
        inp_cnt: i64,
        inp_sum: i64,
        cr_cnt: i64,
        cr_sum: i64,
        cw_cnt: i64,
        cw_sum: i64,
        out_cnt: i64,
        out_sum: i64,
        rsn_cnt: i64,
        rsn_sum: i64,
        // Cache rate denominator accumulators (strictly from rows where both input & cache_read are known)
        cache_eligible_read: i64,
        cache_eligible_non_cached_inp: i64,
        cache_eligible_rows: i64,
    }
    impl PartAcc {
        fn add(
            &mut self,
            prov: &str,
            source_label: Option<&str>,
            tokens: i64,
            inp: Option<i64>,
            cr: Option<i64>,
            cw: Option<i64>,
            out: Option<i64>,
            rsn: Option<i64>,
        ) {
            if let Some(v) = inp {
                self.inp_cnt += 1;
                self.inp_sum = self.inp_sum.saturating_add(v);
            }
            if let Some(v) = cr {
                self.cr_cnt += 1;
                self.cr_sum = self.cr_sum.saturating_add(v);
            }
            if let Some(v) = cw {
                self.cw_cnt += 1;
                self.cw_sum = self.cw_sum.saturating_add(v);
            }
            if let Some(v) = out {
                self.out_cnt += 1;
                self.out_sum = self.out_sum.saturating_add(v);
            }
            if let Some(v) = rsn {
                self.rsn_cnt += 1;
                self.rsn_sum = self.rsn_sum.saturating_add(v);
            }
            if let (Some(i_val), Some(cr_val)) = (inp, cr) {
                let non_cached = crate::economics::effective_non_cached_input(
                    prov,
                    source_label,
                    tokens,
                    i_val,
                    cr_val,
                    cw.unwrap_or(0),
                    out.unwrap_or(0),
                );
                if non_cached + cr_val > 0 {
                    self.cache_eligible_rows += 1;
                    self.cache_eligible_read = self.cache_eligible_read.saturating_add(cr_val);
                    self.cache_eligible_non_cached_inp =
                        self.cache_eligible_non_cached_inp.saturating_add(non_cached);
                }
            }
        }
    }

    #[derive(Default)]
    struct ModelAcc {
        providers: BTreeSet<String>,
        tokens: i64,
        calls: i64,
        parts: PartAcc,
    }
    #[derive(Default)]
    struct ProjectAcc {
        tokens: i64,
        calls: i64,
        sessions: HashSet<String>,
        last_at: i64,
    }
    struct SessionAcc {
        project_key: String,
        models: BTreeSet<String>,
        first_at: i64,
        last_at: i64,
        calls: i64,
        total_tokens: i64,
        peak_single_tokens: i64,
    }

    let mut total_tokens: i64 = 0;
    let mut total_calls: i64 = 0;
    let mut global_parts = PartAcc::default();
    let mut by_model: BTreeMap<String, ModelAcc> = BTreeMap::new();
    let mut by_project: BTreeMap<String, ProjectAcc> = BTreeMap::new();
    let mut by_session: BTreeMap<(String, String), SessionAcc> = BTreeMap::new();
    let mut peaks: Vec<PeakResponseRow> = Vec::new();
    let mut seen_providers: BTreeSet<String> = BTreeSet::new();

    // Disambiguate colliding basenames across distinct full paths without leaking full paths.
    let mut base_to_raws: HashMap<String, BTreeSet<String>> = HashMap::new();
    {
        let mut p_stmt = tx.prepare("SELECT DISTINCT project FROM usage WHERE project IS NOT NULL AND TRIM(project) != ''")?;
        for r in p_stmt.query_map([], |r| r.get::<_, String>(0))? {
            let raw = r?;
            let (base, _) = mask_project_label(Some(&raw));
            base_to_raws.entry(base).or_default().insert(raw.trim().to_string());
        }
    }
    let resolve_project_key = |raw_opt: Option<&str>| -> (String, String) {
        let (base, label) = mask_project_label(raw_opt);
        if base == "unknown" {
            return (base, label);
        }
        if let Some(raw_str) = raw_opt.map(str::trim).filter(|s| !s.is_empty()) {
            if base_to_raws.get(&base).is_some_and(|set| set.len() > 1) {
                let short = &crate::updater::sha256_hex(raw_str.as_bytes())[..6];
                let key = format!("{base}#{short}");
                return (key.clone(), key);
            }
        }
        (base, label)
    };

    {
        let mut stmt = tx.prepare(
            "SELECT provider, session, response, at, tokens,
                    input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, reasoning_tokens,
                    model, project, source_label
             FROM usage
             WHERE complete=1 AND legacy=0 AND conflict=0
             ORDER BY tokens DESC, at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, Option<i64>>(7)?,
                r.get::<_, Option<i64>>(8)?,
                r.get::<_, Option<i64>>(9)?,
                r.get::<_, Option<String>>(10)?,
                r.get::<_, Option<String>>(11)?,
                r.get::<_, Option<String>>(12)?,
            ))
        })?;
        let max_peaks = limit.unwrap_or(50).clamp(1, 200) as usize;
        for row in rows {
            let (prov, sess, resp, at, tokens, inp, cr, cw, out, rsn, mdl_raw, proj_raw, src_lbl) = row?;
            if at <= 0 || at >= effective_end_sec {
                continue;
            }
            if let Some(s) = start_sec {
                if at < s {
                    continue;
                }
            }
            if let Some(p) = prov_filter {
                if prov != p {
                    continue;
                }
            }
            if let Some(allowed) = scope_filter {
                if !allowed.contains(&prov) {
                    continue;
                }
            }
            if prov_filter.is_none()
                && crate::history::should_skip_cross_client_row(&prov, &resp, 1, 0, &dedup)
            {
                continue;
            }

            let model_name = mdl_raw
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("未知模型")
                .to_string();
            let (proj_key, proj_base) = resolve_project_key(proj_raw.as_deref());
            let proj_display = aliases
                .get(&proj_key)
                .cloned()
                .unwrap_or(proj_base);

            if let Some(mf) = model_filter {
                if model_name != mf {
                    continue;
                }
            }
            if let Some(pf) = project_filter {
                if proj_key != pf && proj_display != pf {
                    continue;
                }
            }

            seen_providers.insert(prov.clone());
            total_tokens = total_tokens.saturating_add(tokens);
            total_calls += 1;
            global_parts.add(&prov, src_lbl.as_deref(), tokens, inp, cr, cw, out, rsn);

            let m_acc = by_model.entry(model_name.clone()).or_default();
            m_acc.providers.insert(prov.clone());
            m_acc.tokens = m_acc.tokens.saturating_add(tokens);
            m_acc.calls += 1;
            m_acc.parts.add(&prov, src_lbl.as_deref(), tokens, inp, cr, cw, out, rsn);

            let p_acc = by_project.entry(proj_key.clone()).or_default();
            p_acc.tokens = p_acc.tokens.saturating_add(tokens);
            p_acc.calls += 1;
            p_acc.sessions.insert(format!("{prov}:{sess}"));
            p_acc.last_at = p_acc.last_at.max(at);

            by_session
                .entry((prov.clone(), sess.clone()))
                .and_modify(|sa| {
                    sa.models.insert(model_name.clone());
                    sa.first_at = sa.first_at.min(at);
                    sa.last_at = sa.last_at.max(at);
                    sa.calls += 1;
                    sa.total_tokens = sa.total_tokens.saturating_add(tokens);
                    sa.peak_single_tokens = sa.peak_single_tokens.max(tokens);
                })
                .or_insert_with(|| {
                    let mut models = BTreeSet::new();
                    models.insert(model_name.clone());
                    SessionAcc {
                        project_key: proj_key.clone(),
                        models,
                        first_at: at,
                        last_at: at,
                        calls: 1,
                        total_tokens: tokens,
                        peak_single_tokens: tokens,
                    }
                });

            if peaks.len() < max_peaks {
                let (pname, unit) = provider_meta(&prov);
                peaks.push(PeakResponseRow {
                    provider: prov,
                    provider_name: pname,
                    unit,
                    redacted_session_id: redact_response_id(&sess),
                    redacted_response_id: redact_response_id(&resp),
                    model: model_name,
                    project_display: proj_display,
                    at,
                    tokens,
                    input_tokens: inp,
                    cache_read_tokens: cr,
                    cache_write_tokens: cw,
                    output_tokens: out,
                    reasoning_tokens: rsn,
                });
            }
        }
    }

    let denom_cache = global_parts
        .cache_eligible_read
        .saturating_add(global_parts.cache_eligible_non_cached_inp);
    let (cache_hit_rate_pct, non_cached_input_tokens, cache_note) = if denom_cache > 0 {
        let rate = (global_parts.cache_eligible_read as f64 / denom_cache as f64) * 100.0;
        (
            Some((rate * 100.0).round() / 100.0),
            Some(global_parts.cache_eligible_non_cached_inp),
            format!(
                "基于 {} 条同时含输入与缓存读取字段的记录计算（非缓存输入 {}）",
                global_parts.cache_eligible_rows, global_parts.cache_eligible_non_cached_inp
            ),
        )
    } else {
        (
            None,
            None,
            "当前范围内缺少完整的输入/缓存读取分项，暂不估算缓存命中率".into(),
        )
    };

    let mut inclusion_rules = Vec::new();
    if seen_providers.contains("deepseek") {
        inclusion_rules.push("DeepSeek / DSH：reasoningTokens 已包含在 outputTokens 中，不重复叠加".into());
    }
    if seen_providers.contains("antigravity") {
        inclusion_rules.push("Antigravity：总计 = input + cache_read + output（三项齐全计为核验完整）".into());
    }
    if seen_providers.contains("claude") {
        inclusion_rules.push("Claude Code：总计 = input + cache_read + cache_creation + output".into());
    }
    if seen_providers.contains("codex") {
        inclusion_rules.push("OpenAI Codex：优先使用官方 total_tokens，reasoning 已含于输出".into());
    }

    let mut models: Vec<ModelUsageRow> = by_model
        .into_iter()
        .map(|(model, acc)| ModelUsageRow {
            model,
            providers: acc.providers.into_iter().collect(),
            verified_tokens: acc.tokens,
            share_pct: if total_tokens > 0 {
                ((acc.tokens as f64 / total_tokens as f64) * 10000.0).round() / 100.0
            } else {
                0.0
            },
            calls: acc.calls,
            input_tokens: (acc.parts.inp_cnt > 0).then_some(acc.parts.inp_sum),
            cache_read_tokens: (acc.parts.cr_cnt > 0).then_some(acc.parts.cr_sum),
            cache_write_tokens: (acc.parts.cw_cnt > 0).then_some(acc.parts.cw_sum),
            output_tokens: (acc.parts.out_cnt > 0).then_some(acc.parts.out_sum),
            reasoning_tokens: (acc.parts.rsn_cnt > 0).then_some(acc.parts.rsn_sum),
        })
        .collect();
    models.sort_by(|a, b| b.verified_tokens.cmp(&a.verified_tokens).then_with(|| a.model.cmp(&b.model)));

    let mut projects: Vec<ProjectUsageRow> = by_project
        .into_iter()
        .map(|(key, acc)| {
            let nick = aliases.get(&key).cloned();
            let display_name = nick
                .clone()
                .unwrap_or_else(|| if key == "unknown" { "未归属项目".into() } else { key.clone() });
            ProjectUsageRow {
                project_key: key,
                display_name,
                nickname: nick,
                verified_tokens: acc.tokens,
                share_pct: if total_tokens > 0 {
                    ((acc.tokens as f64 / total_tokens as f64) * 10000.0).round() / 100.0
                } else {
                    0.0
                },
                calls: acc.calls,
                session_count: acc.sessions.len() as i64,
                last_at: acc.last_at,
            }
        })
        .collect();
    projects.sort_by(|a, b| b.verified_tokens.cmp(&a.verified_tokens).then_with(|| a.project_key.cmp(&b.project_key)));

    let mut sessions: Vec<SessionDetailRow> = by_session
        .into_iter()
        .map(|((prov, sess), acc)| {
            let (pname, _) = provider_meta(&prov);
            let proj_display = aliases.get(&acc.project_key).cloned().unwrap_or_else(|| {
                if acc.project_key == "unknown" {
                    "未归属项目".into()
                } else {
                    acc.project_key.clone()
                }
            });
            SessionDetailRow {
                provider: prov,
                provider_name: pname,
                redacted_session_id: redact_response_id(&sess),
                project_key: acc.project_key,
                project_display: proj_display,
                models: acc.models.into_iter().collect(),
                first_at: acc.first_at,
                last_at: acc.last_at,
                calls: acc.calls,
                total_tokens: acc.total_tokens,
                peak_single_tokens: acc.peak_single_tokens,
            }
        })
        .collect();
    sessions.sort_by(|a, b| b.total_tokens.cmp(&a.total_tokens).then_with(|| b.last_at.cmp(&a.last_at)));
    sessions.truncate(limit.unwrap_or(50).clamp(1, 200) as usize);

    let token_split = TokenSplitSummary {
        total_verified_tokens: total_tokens,
        input_tokens: (global_parts.inp_cnt > 0).then_some(global_parts.inp_sum),
        cache_read_tokens: (global_parts.cr_cnt > 0).then_some(global_parts.cr_sum),
        cache_write_tokens: (global_parts.cw_cnt > 0).then_some(global_parts.cw_sum),
        output_tokens: (global_parts.out_cnt > 0).then_some(global_parts.out_sum),
        reasoning_tokens: (global_parts.rsn_cnt > 0).then_some(global_parts.rsn_sum),
        non_cached_input_tokens,
        cache_hit_rate_pct,
        cache_note,
        inclusion_rules,
    };

    Ok(AnalyticsReport {
        range_start: range_start.map(|d| d.format("%Y-%m-%d").to_string()),
        range_end: range_end.map(|d| d.format("%Y-%m-%d").to_string()),
        provider: prov_filter.map(String::from),
        include_disabled: effective_inc,
        filter_model: model_filter.map(String::from),
        filter_project: project_filter.map(String::from),
        total_verified_tokens: total_tokens,
        total_calls,
        token_split,
        models,
        projects,
        sessions,
        peak_responses: peaks,
    })
}

/// Creates a WAL-safe consistent SQLite snapshot using `VACUUM INTO`.
pub fn create_consistent_backup(store: &Store, target_path: &Path) -> Result<PathBuf> {
    if let Some(parent) = target_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if target_path.exists() {
        std::fs::remove_file(target_path)?;
    }
    let db = store.connect()?;
    db.execute("VACUUM INTO ?1", [target_path.to_string_lossy().as_ref()])
        .with_context(|| format!("创建一致性备份失败: {}", target_path.display()))?;
    Ok(target_path.to_path_buf())
}

/// Item 23: Backup-first metadata backfill for existing usage rows using `dsh_candidates`
/// and still-present Codex/Claude/Antigravity JSONL logs. Never modifies verified totals!
pub fn backfill_metadata_with_backup(
    store: &Store,
    backup_dir: &Path,
    log_roots: &[(&str, PathBuf)],
) -> Result<BackfillReport> {
    let ts = chrono::Utc::now().timestamp();
    let backup_path = backup_dir.join(format!("monitor_backup_{ts}.sqlite"));
    create_consistent_backup(store, &backup_path)?;

    let mut db = store.connect()?;
    let verified_tokens_before: i64 = db.query_row(
        "SELECT COALESCE(SUM(tokens), 0) FROM usage WHERE complete=1 AND legacy=0 AND conflict=0",
        [],
        |r| r.get(0),
    )?;
    let total_rows: i64 = db.query_row("SELECT COUNT(*) FROM usage", [], |r| r.get(0))?;

    let mut backfilled_rows: i64 = 0;

    // 1. Backfill DSH metadata directly from `dsh_candidates` (zero alteration of `tokens`/`complete`).
    {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE usage
             SET model = COALESCE(usage.model, (
                     SELECT c.model FROM dsh_candidates c
                     WHERE c.session = usage.session AND c.response = usage.response AND c.model IS NOT NULL LIMIT 1
                 )),
                 project = COALESCE(usage.project, (
                     SELECT c.project FROM dsh_candidates c
                     WHERE c.session = usage.session AND c.response = usage.response AND c.project IS NOT NULL LIMIT 1
                 )),
                 cache_write_tokens = COALESCE(usage.cache_write_tokens, (
                     SELECT c.cache_write_tokens FROM dsh_candidates c
                     WHERE c.session = usage.session AND c.response = usage.response AND c.cache_write_tokens IS NOT NULL LIMIT 1
                 )),
                 reasoning_tokens = COALESCE(usage.reasoning_tokens, (
                     SELECT c.reasoning_tokens FROM dsh_candidates c
                     WHERE c.session = usage.session AND c.response = usage.response AND c.reasoning_tokens IS NOT NULL LIMIT 1
                 ))
             WHERE provider='deepseek' AND source_label='dsh'
               AND (model IS NULL OR project IS NULL OR cache_write_tokens IS NULL OR reasoning_tokens IS NULL)",
            [],
        )? as i64;
        backfilled_rows += changed;
        tx.commit()?;
    }

    // 2. Scan still-present JSONL files (Codex / Claude) read-only for missing model/project/cache_write/reasoning.
    let mut meta_by_key: HashMap<(String, String), (Option<String>, Option<String>, Option<i64>, Option<i64>)> =
        HashMap::new();
    for (prov, root) in log_roots {
        if !root.is_dir() {
            continue;
        }
        for entry in walkdir::WalkDir::new(root).into_iter().flatten() {
            if !entry.file_type().is_file() {
                continue;
            }
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(p) else {
                continue;
            };
            let folder_proj = p
                .parent()
                .and_then(|d| d.file_name())
                .and_then(|s| s.to_str())
                .map(str::to_owned);
            for line in raw.lines() {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                    continue;
                };
                if *prov == "claude" && v["type"].as_str() == Some("assistant") {
                    if let Some(resp) = v["message"]["id"].as_str() {
                        let model = v["message"]["model"].as_str().map(str::to_owned);
                        let cw = v["message"]["usage"]["cache_creation_input_tokens"].as_i64();
                        let proj = v["cwd"]
                            .as_str()
                            .map(|c| mask_project_label(Some(c)).0)
                            .or_else(|| folder_proj.clone());
                        meta_by_key.insert(((*prov).to_string(), resp.to_string()), (model, proj, cw, None));
                    }
                } else if *prov == "codex" && v["type"].as_str() == Some("token_usage_record") {
                    if let Some(resp) = v["payload"]["response_id"].as_str() {
                        let model = v["payload"]["model"]
                            .as_str()
                            .or_else(|| v["model"].as_str())
                            .map(str::to_owned);
                        let rsn = v["payload"]["usage"]["output_tokens_details"]["reasoning_tokens"]
                            .as_i64()
                            .or_else(|| v["payload"]["usage"]["reasoning_tokens"].as_i64());
                        let proj = v["payload"]["cwd"]
                            .as_str()
                            .map(|c| mask_project_label(Some(c)).0)
                            .or_else(|| folder_proj.clone());
                        meta_by_key.insert(((*prov).to_string(), resp.to_string()), (model, proj, None, rsn));
                    }
                }
            }
        }
    }

    if !meta_by_key.is_empty() {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        {
            let mut stmt = tx.prepare(
                "UPDATE usage
                 SET model = COALESCE(model, ?3),
                     project = COALESCE(project, ?4),
                     cache_write_tokens = COALESCE(cache_write_tokens, ?5),
                     reasoning_tokens = COALESCE(reasoning_tokens, ?6)
                 WHERE provider=?1 AND response=?2
                   AND (model IS NULL OR project IS NULL OR cache_write_tokens IS NULL OR reasoning_tokens IS NULL)",
            )?;
            for ((prov, resp), (model, proj, cw, rsn)) in meta_by_key {
                let n = stmt.execute(params![prov, resp, model, proj, cw, rsn])? as i64;
                backfilled_rows += n;
            }
        }
        tx.commit()?;
    }

    if backfilled_rows > 0 {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        crate::store::Store::bump_usage_data_version_tx(&tx)?;
        tx.commit()?;
    }

    let verified_tokens_after: i64 = db.query_row(
        "SELECT COALESCE(SUM(tokens), 0) FROM usage WHERE complete=1 AND legacy=0 AND conflict=0",
        [],
        |r| r.get(0),
    )?;
    let with_model: i64 = db.query_row(
        "SELECT COUNT(*) FROM usage WHERE model IS NOT NULL AND TRIM(model) != ''",
        [],
        |r| r.get(0),
    )?;
    let coverage_pct = if total_rows > 0 {
        ((with_model as f64 / total_rows as f64) * 10000.0).round() / 100.0
    } else {
        100.0
    };

    Ok(BackfillReport {
        backup_path: backup_path.to_string_lossy().into_owned(),
        total_rows,
        backfilled_rows,
        coverage_pct,
        verified_tokens_before,
        verified_tokens_after,
        delta_tokens: verified_tokens_after - verified_tokens_before,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::Agent;
    use chrono::FixedOffset;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn phase3_models_splits_projects_sessions_cache_rate_and_safe_backfill() -> Result<()> {
        let dir = tempdir()?;
        let store = Store::open(&dir.path().join("p3.sqlite"))?;
        store.settings(false, || {
            ["deepseek", "claude", "codex"]
                .map(|id| Agent {
                    id: id.into(),
                    name: id.into(),
                    status: "installed".into(),
                    binary: None,
                })
                .to_vec()
        })?;
        store.select(vec!["deepseek".into(), "claude".into(), "codex".into()])?;

        let ts = chrono::DateTime::parse_from_rfc3339("2026-12-13T10:00:00+08:00")?.timestamp();
        {
            let con = store.connect()?;
            // DeepSeek row with full breakdown (reasoning included in output) + model + project
            con.execute(
                "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy,input_tokens,cache_read_tokens,cache_write_tokens,output_tokens,reasoning_tokens,model,project,source_label)
                 VALUES('deepseek','s-alpha','r1',?1,230,1,0,70,90,30,40,20,'deepseek-reasoner','/Users/secret/code/agent_use','dsh')",
                params![ts],
            )?;
            // Old row with NULL model & NULL project -> must show as 未知模型 / 未归属项目 without inventing names!
            con.execute(
                "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy,source_label)
                 VALUES('claude','s-old','c1',?1,500,1,0,NULL)",
                params![ts + 60],
            )?;
        }

        // Set project nickname for 'agent_use' (masked basename, never exposes /Users/secret/code/)
        set_project_nickname(&store, "agent_use", "核心监控")?;
        let tz = FixedOffset::east_opt(8 * 3600).unwrap();
        let report = query_analytics_with_tz(&store, None, false, None, None, None, None, &tz, Some(20))?;

        assert_eq!(report.total_verified_tokens, 730);
        assert_eq!(report.models.len(), 2);
        assert_eq!(report.models[0].model, "未知模型");
        assert_eq!(report.models[0].verified_tokens, 500);
        assert_eq!(report.models[1].model, "deepseek-reasoner");
        assert_eq!(report.models[1].verified_tokens, 230);
        assert_eq!(report.models[1].reasoning_tokens, Some(20));

        // Cache hit rate computed strictly on rows with known input+cache_read: 90 / (70 + 90) = 56.25%
        assert_eq!(report.token_split.cache_hit_rate_pct, Some(56.25));
        assert_eq!(report.token_split.non_cached_input_tokens, Some(70));

        // Project ranking uses nickname and never exposes raw host path
        let proj = report.projects.iter().find(|p| p.project_key == "agent_use").unwrap();
        assert_eq!(proj.display_name, "核心监控");
        assert!(!proj.display_name.contains("/Users/secret"));

        // Combined filter (model + project) locates peak response
        let filtered = query_analytics_with_tz(
            &store,
            None,
            false,
            None,
            None,
            Some("deepseek-reasoner"),
            Some("agent_use"),
            &tz,
            Some(10),
        )?;
        assert_eq!(filtered.total_verified_tokens, 230);
        assert_eq!(filtered.peak_responses.len(), 1);

        // Safe backup-first metadata backfill from Claude JSONL log preserves exact verified total (delta == 0!)
        let claude_root = dir.path().join("claude_logs");
        fs::create_dir_all(claude_root.join("my-proj"))?;
        fs::write(
            claude_root.join("my-proj/session.jsonl"),
            serde_json::json!({
                "type": "assistant",
                "cwd": "/private/work/my-proj",
                "message": {
                    "id": "c1",
                    "model": "claude-sonnet-4",
                    "usage": {"input_tokens": 100, "output_tokens": 200, "cache_creation_input_tokens": 200}
                }
            })
            .to_string()
                + "\n",
        )?;
        let bf = backfill_metadata_with_backup(
            &store,
            &dir.path().join("backups"),
            &[("claude", claude_root)],
        )?;
        assert!(Path::new(&bf.backup_path).is_file(), "backup file must exist before backfill");
        assert_eq!(bf.backfilled_rows, 1);
        assert_eq!(bf.delta_tokens, 0, "metadata backfill must NEVER change verified token totals");
        assert_eq!(bf.verified_tokens_after, 730);
        assert_eq!(bf.coverage_pct, 100.0);
        Ok(())
    }
}
