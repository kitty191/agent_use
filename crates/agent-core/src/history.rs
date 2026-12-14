use crate::{
    store::{Settings, Store},
    usage::TokenParts,
};
use anyhow::{bail, Context, Result};
use chrono::{Datelike, Duration, Local, LocalResult, NaiveDate, TimeZone};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Granularity {
    Day,
    Week,
    Month,
    Year,
}

impl Granularity {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "day" => Ok(Self::Day),
            "week" => Ok(Self::Week),
            "month" => Ok(Self::Month),
            "year" => Ok(Self::Year),
            _ => bail!("不支持的统计粒度: {raw}"),
        }
    }

    pub fn page_size(self) -> usize {
        let _ = self;
        1
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderOption {
    pub id: String,
    pub name: String,
    pub unit: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderBreakdown {
    pub id: String,
    pub name: String,
    pub unit: String,
    pub verified_tokens: Option<i64>,
    pub verified_steps: i64,
    pub incomplete_steps: i64,
    pub incomplete_known: Option<TokenParts>,
    pub legacy_steps: i64,
    pub legacy_tokens: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HistoryBucket {
    pub key: String,
    pub label: String,
    pub start_date: String,
    pub end_date: String,
    pub is_current: bool,
    pub verified_tokens: Option<i64>,
    pub verified_steps: i64,
    pub incomplete_steps: i64,
    pub incomplete_known: Option<TokenParts>,
    pub legacy_steps: i64,
    pub legacy_tokens: Option<i64>,
    pub providers: Vec<ProviderBreakdown>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HistorySummary {
    pub verified_tokens: Option<i64>,
    pub verified_steps: i64,
    pub incomplete_steps: i64,
    pub incomplete_known: Option<TokenParts>,
    pub legacy_steps: i64,
    pub legacy_tokens: Option<i64>,
    pub providers: Vec<ProviderBreakdown>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PeriodComparison {
    pub label: String,
    pub previous_start: String,
    pub previous_end: String,
    pub previous_tokens: Option<i64>,
    pub current_tokens: Option<i64>,
    pub delta_tokens: Option<i64>,
    pub change_pct: Option<f64>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HistoryPage {
    pub granularity: Granularity,
    pub bucket_granularity: Granularity,
    pub is_current: bool,
    pub offset: u32,
    pub provider: Option<String>,
    pub include_disabled: bool,
    pub range_start: String,
    pub range_end: String,
    pub earliest_date: Option<String>,
    pub has_older: bool,
    pub has_newer: bool,
    pub available_providers: Vec<ProviderOption>,
    pub summary: HistorySummary,
    pub buckets: Vec<HistoryBucket>,
    pub comparison: Option<PeriodComparison>,
    pub drill_key: Option<String>,
    pub drill: Option<Box<HistoryPage>>,
}

#[derive(Default, Clone)]
struct Accumulator {
    verified_steps: i64,
    verified_tokens: i64,
    incomplete_steps: i64,
    inc_in_cnt: i64,
    inc_in_sum: i64,
    inc_cr_cnt: i64,
    inc_cr_sum: i64,
    inc_out_cnt: i64,
    inc_out_sum: i64,
    legacy_steps: i64,
    legacy_tokens: i64,
}

impl Accumulator {
    fn add_row(
        &mut self,
        tokens: i64,
        complete: i64,
        input: Option<i64>,
        cache_read: Option<i64>,
        output: Option<i64>,
        legacy: i64,
    ) {
        if legacy == 1 {
            self.legacy_steps += 1;
            self.legacy_tokens = self.legacy_tokens.saturating_add(tokens);
        } else if complete == 1 {
            self.verified_steps += 1;
            self.verified_tokens = self.verified_tokens.saturating_add(tokens);
        } else {
            self.incomplete_steps += 1;
            if let Some(v) = input {
                self.inc_in_cnt += 1;
                self.inc_in_sum = self.inc_in_sum.saturating_add(v);
            }
            if let Some(v) = cache_read {
                self.inc_cr_cnt += 1;
                self.inc_cr_sum = self.inc_cr_sum.saturating_add(v);
            }
            if let Some(v) = output {
                self.inc_out_cnt += 1;
                self.inc_out_sum = self.inc_out_sum.saturating_add(v);
            }
        }
    }

    fn incomplete_known(&self) -> Option<TokenParts> {
        if self.incomplete_steps == 0
            || (self.inc_in_cnt == 0 && self.inc_cr_cnt == 0 && self.inc_out_cnt == 0)
        {
            return None;
        }
        Some(TokenParts {
            input: (self.inc_in_cnt > 0).then_some(self.inc_in_sum),
            cache_read: (self.inc_cr_cnt > 0).then_some(self.inc_cr_sum),
            output: (self.inc_out_cnt > 0).then_some(self.inc_out_sum),
        })
    }

    fn verified_tokens(&self) -> Option<i64> {
        (self.verified_steps > 0).then_some(self.verified_tokens)
    }

    fn legacy_tokens(&self) -> Option<i64> {
        (self.legacy_steps > 0).then_some(self.legacy_tokens)
    }

    fn to_breakdown(&self, id: &str) -> ProviderBreakdown {
        let (name, unit) = provider_meta(id);
        ProviderBreakdown {
            id: id.to_string(),
            name,
            unit,
            verified_tokens: self.verified_tokens(),
            verified_steps: self.verified_steps,
            incomplete_steps: self.incomplete_steps,
            incomplete_known: self.incomplete_known(),
            legacy_steps: self.legacy_steps,
            legacy_tokens: self.legacy_tokens(),
        }
    }
}

pub fn provider_meta(id: &str) -> (String, String) {
    match id {
        "codex" => ("OpenAI Codex".into(), "次响应".into()),
        "claude" => ("Claude Code".into(), "次响应".into()),
        "antigravity" => ("Antigravity".into(), "个模型步骤".into()),
        "deepseek" => ("DeepSeek".into(), "次响应".into()),
        "gemini" => ("Gemini CLI".into(), "次响应".into()),
        "opencode" => ("OpenCode".into(), "次响应".into()),
        "qwen" => ("Qwen Code".into(), "次响应".into()),
        "kimi" => ("Kimi CLI".into(), "次响应".into()),
        "cursor" => ("Cursor".into(), "条记录".into()),
        "trae" => ("Trae".into(), "条记录".into()),
        "aider" => ("Aider".into(), "条记录".into()),
        other => (other.to_string(), "条记录".into()),
    }
}

#[derive(Default)]
pub(crate) struct CrossClientDedupSets {
    /// Non-empty response IDs with a verified final DeepSeek record (`complete=1 AND legacy=0`).
    /// Only verified final DeepSeek records may supersede a verified Codex/Claude record.
    deepseek_verified: HashSet<String>,
    /// Non-empty response IDs with any DeepSeek record (verified, incomplete, or legacy).
    deepseek_any: HashSet<String>,
    /// Non-empty response IDs with a verified final Codex/Claude record in scope (`complete=1 AND legacy=0`).
    client_verified: HashSet<String>,
}

pub(crate) fn valid_usage_upper_bound<Tz: TimeZone>(today: NaiveDate, tz: &Tz) -> Result<i64> {
    let tomorrow = today.succ_opt().context("次日日期溢出")?;
    local_day_start_sec(tomorrow, tz)
}

pub(crate) fn load_cross_client_dedup_sets(
    db: &rusqlite::Connection,
    enabled_filter: Option<&HashSet<String>>,
    max_valid_at: i64,
) -> Result<CrossClientDedupSets> {
    let include_deepseek = enabled_filter.is_none_or(|s| s.contains("deepseek"));
    let include_codex = enabled_filter.is_none_or(|s| s.contains("codex"));
    let include_claude = enabled_filter.is_none_or(|s| s.contains("claude"));
    if !include_deepseek || (!include_codex && !include_claude) {
        return Ok(CrossClientDedupSets::default());
    }

    let mut sets = CrossClientDedupSets::default();
    {
        let mut stmt = db.prepare(
            "SELECT response, complete, legacy
             FROM usage
             WHERE provider='deepseek' AND response != '' AND conflict=0 AND at > 0 AND at < ?1",
        )?;
        let rows = stmt.query_map([max_valid_at], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (resp, complete, legacy) = row?;
            if complete == 1 && legacy == 0 {
                sets.deepseek_verified.insert(resp.clone());
            }
            sets.deepseek_any.insert(resp);
        }
    }

    let client_sql = match (include_codex, include_claude) {
        (true, true) => {
            "SELECT DISTINCT response FROM usage
             WHERE provider IN ('codex', 'claude') AND response != '' AND complete=1 AND legacy=0 AND conflict=0 AND at > 0 AND at < ?1"
        }
        (true, false) => {
            "SELECT DISTINCT response FROM usage
             WHERE provider='codex' AND response != '' AND complete=1 AND legacy=0 AND conflict=0 AND at > 0 AND at < ?1"
        }
        (false, true) => {
            "SELECT DISTINCT response FROM usage
             WHERE provider='claude' AND response != '' AND complete=1 AND legacy=0 AND conflict=0 AND at > 0 AND at < ?1"
        }
        (false, false) => unreachable!(),
    };
    {
        let mut stmt = db.prepare(client_sql)?;
        let rows = stmt.query_map([max_valid_at], |r| r.get::<_, String>(0))?;
        for row in rows {
            sets.client_verified.insert(row?);
        }
    }

    Ok(sets)
}

pub(crate) fn should_skip_cross_client_row(
    prov: &str,
    response: &str,
    complete: i64,
    legacy: i64,
    dedup: &CrossClientDedupSets,
) -> bool {
    if response.is_empty() {
        return false;
    }
    let is_verified = complete == 1 && legacy == 0;
    match prov {
        "codex" | "claude" => {
            if is_verified {
                dedup.deepseek_verified.contains(response)
            } else {
                dedup.deepseek_any.contains(response)
            }
        }
        "deepseek" => !is_verified && dedup.client_verified.contains(response),
        _ => false,
    }
}

/// Computes the exact Unix timestamp (seconds) for local `00:00:00` of `date` in `tz`.
/// Handles DST transitions safely without assuming a fixed 86,400-second day.
pub fn local_day_start_sec<Tz: TimeZone>(date: NaiveDate, tz: &Tz) -> Result<i64> {
    let midnight = date.and_hms_opt(0, 0, 0).context("无法构造本地零点")?;
    match tz.from_local_datetime(&midnight) {
        LocalResult::Single(dt) => Ok(dt.timestamp()),
        LocalResult::Ambiguous(earliest, _) => Ok(earliest.timestamp()),
        LocalResult::None => {
            // DST spring-forward gap right across midnight: step forward until first valid local instant.
            for mins in 1..=(24 * 60) {
                let candidate = midnight + Duration::minutes(mins);
                match tz.from_local_datetime(&candidate) {
                    LocalResult::Single(dt) => return Ok(dt.timestamp()),
                    LocalResult::Ambiguous(earliest, _) => return Ok(earliest.timestamp()),
                    LocalResult::None => continue,
                }
            }
            bail!("无法确定 {date} 的本地开始时间")
        }
    }
}

fn week_monday(date: NaiveDate) -> NaiveDate {
    date - Duration::days(i64::from(date.weekday().num_days_from_monday()))
}

fn shift_months(year: i32, month: u32, delta_months: i32) -> Result<(i32, u32)> {
    let zero_based = year * 12 + (month as i32 - 1) + delta_months;
    let next_year = zero_based.div_euclid(12);
    let next_month = (zero_based.rem_euclid(12) + 1) as u32;
    Ok((next_year, next_month))
}

fn month_bounds(year: i32, month: u32) -> Result<(NaiveDate, NaiveDate, NaiveDate)> {
    let start = NaiveDate::from_ymd_opt(year, month, 1).context("无效月份")?;
    let (ny, nm) = shift_months(year, month, 1)?;
    let next_start = NaiveDate::from_ymd_opt(ny, nm, 1).context("无效下月")?;
    let end_inclusive = next_start.pred_opt().context("无效月末")?;
    Ok((start, end_inclusive, next_start))
}

struct BucketSpec {
    key: String,
    label: String,
    start_date: NaiveDate,
    end_date: NaiveDate,
    start_sec: i64,
    end_sec: i64,
    is_current: bool,
}

fn build_day_specs<Tz: TimeZone>(
    start: NaiveDate,
    end_inclusive: NaiveDate,
    today: NaiveDate,
    tz: &Tz,
) -> Result<Vec<BucketSpec>> {
    let mut specs = Vec::new();
    let mut d = start;
    while d <= end_inclusive {
        let next = d.succ_opt().context("日期溢出")?;
        specs.push(BucketSpec {
            key: d.format("%Y-%m-%d").to_string(),
            label: d.format("%m/%d").to_string(),
            start_date: d,
            end_date: d,
            start_sec: local_day_start_sec(d, tz)?,
            end_sec: local_day_start_sec(next, tz)?,
            is_current: d == today,
        });
        d = next;
    }
    Ok(specs)
}

fn build_month_specs_range<Tz: TimeZone>(
    start: NaiveDate,
    end_inclusive: NaiveDate,
    today: NaiveDate,
    tz: &Tz,
) -> Result<Vec<BucketSpec>> {
    let mut specs = Vec::new();
    let mut y = start.year();
    let mut m = start.month();
    let end_ym = (end_inclusive.year(), end_inclusive.month());
    while (y, m) <= end_ym {
        if specs.len() >= 120 {
            bail!("单次月份明细范围不能超过 120 个月");
        }
        let (ms, me, _) = month_bounds(y, m)?;
        let effective_start = ms.max(start);
        let effective_end = me.min(end_inclusive);
        let exclusive_end = effective_end.succ_opt().context("日期溢出")?;
        let is_current = today >= effective_start && today <= effective_end;
        specs.push(BucketSpec {
            key: format!("{y:04}-{m:02}"),
            label: format!("{y}年{m}月"),
            start_date: effective_start,
            end_date: effective_end,
            start_sec: local_day_start_sec(effective_start, tz)?,
            end_sec: local_day_start_sec(exclusive_end, tz)?,
            is_current,
        });
        let (ny, nm) = shift_months(y, m, 1)?;
        y = ny;
        m = nm;
    }
    Ok(specs)
}

fn build_specs<Tz: TimeZone>(
    granularity: Granularity,
    offset: u32,
    range_start: Option<NaiveDate>,
    range_end: Option<NaiveDate>,
    today: NaiveDate,
    tz: &Tz,
) -> Result<Vec<BucketSpec>> {
    if let (Some(rs), Some(re)) = (range_start, range_end) {
        if rs > re {
            bail!("起始日期不能晚于结束日期");
        }
        return match granularity {
            Granularity::Month => build_month_specs_range(rs, re, today, tz),
            _ => {
                let span = (re - rs).num_days();
                if span > 366 {
                    bail!("单次日期明细范围不能超过 366 天");
                }
                build_day_specs(rs, re, today, tz)
            }
        };
    }

    match granularity {
        Granularity::Day => {
            let day = today - Duration::days(i64::from(offset));
            build_day_specs(day, day, today, tz)
        }
        Granularity::Week => {
            let mon = week_monday(today) - Duration::days(i64::from(offset) * 7);
            let sun = mon + Duration::days(6);
            let end = if offset == 0 && sun > today { today } else { sun };
            build_day_specs(mon, end, today, tz)
        }
        Granularity::Month => {
            let (y, m) = shift_months(today.year(), today.month(), -(offset as i32))?;
            let (start, end, _) = month_bounds(y, m)?;
            let clamped_end = if offset == 0 && end > today { today } else { end };
            build_day_specs(start, clamped_end, today, tz)
        }
        Granularity::Year => {
            let y = today.year() - (offset as i32);
            let start = NaiveDate::from_ymd_opt(y, 1, 1).context("无效年份")?;
            let end = NaiveDate::from_ymd_opt(y, 12, 31).context("无效年末")?;
            let clamped_end = if offset == 0 && end > today { today } else { end };
            build_month_specs_range(start, clamped_end, today, tz)
        }
    }
}

pub fn query(
    store: &Store,
    granularity: Granularity,
    offset: u32,
    provider: Option<&str>,
    range_start: Option<&str>,
    range_end: Option<&str>,
) -> Result<HistoryPage> {
    query_with_drill(
        store,
        granularity,
        offset,
        provider,
        range_start,
        range_end,
        None,
    )
}

pub fn query_with_drill(
    store: &Store,
    granularity: Granularity,
    offset: u32,
    provider: Option<&str>,
    range_start: Option<&str>,
    range_end: Option<&str>,
    drill_key: Option<&str>,
) -> Result<HistoryPage> {
    query_with_scope_and_drill(
        store,
        granularity,
        offset,
        provider,
        true,
        range_start,
        range_end,
        drill_key,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn query_with_scope_and_drill(
    store: &Store,
    granularity: Granularity,
    offset: u32,
    provider: Option<&str>,
    include_disabled: bool,
    range_start: Option<&str>,
    range_end: Option<&str>,
    drill_key: Option<&str>,
) -> Result<HistoryPage> {
    let today = Local::now().date_naive();
    let rs = range_start
        .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").context("无效起始日期"))
        .transpose()?;
    let re = range_end
        .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").context("无效结束日期"))
        .transpose()?;
    query_with_tz_scope_and_drill(
        store,
        granularity,
        offset,
        provider,
        include_disabled,
        rs,
        re,
        today,
        &Local,
        drill_key,
    )
}

pub fn query_with_tz<Tz: TimeZone>(
    store: &Store,
    granularity: Granularity,
    offset: u32,
    provider: Option<&str>,
    range_start: Option<NaiveDate>,
    range_end: Option<NaiveDate>,
    today: NaiveDate,
    tz: &Tz,
) -> Result<HistoryPage> {
    query_with_tz_scope_and_drill(
        store,
        granularity,
        offset,
        provider,
        true,
        range_start,
        range_end,
        today,
        tz,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn query_with_tz_and_drill<Tz: TimeZone>(
    store: &Store,
    granularity: Granularity,
    offset: u32,
    provider: Option<&str>,
    range_start: Option<NaiveDate>,
    range_end: Option<NaiveDate>,
    today: NaiveDate,
    tz: &Tz,
    drill_key: Option<&str>,
) -> Result<HistoryPage> {
    query_with_tz_scope_and_drill(
        store,
        granularity,
        offset,
        provider,
        true,
        range_start,
        range_end,
        today,
        tz,
        drill_key,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn query_with_tz_scope_and_drill<Tz: TimeZone>(
    store: &Store,
    granularity: Granularity,
    offset: u32,
    provider: Option<&str>,
    include_disabled: bool,
    range_start: Option<NaiveDate>,
    range_end: Option<NaiveDate>,
    today: NaiveDate,
    tz: &Tz,
    drill_key: Option<&str>,
) -> Result<HistoryPage> {
    query_with_tz_and_drill_with_hook(
        store,
        granularity,
        offset,
        provider,
        include_disabled,
        range_start,
        range_end,
        today,
        tz,
        drill_key,
        || {},
    )
}

#[allow(clippy::too_many_arguments)]
fn query_with_tz_and_drill_with_hook<Tz: TimeZone>(
    store: &Store,
    granularity: Granularity,
    offset: u32,
    provider: Option<&str>,
    include_disabled: bool,
    range_start: Option<NaiveDate>,
    range_end: Option<NaiveDate>,
    today: NaiveDate,
    tz: &Tz,
    drill_key: Option<&str>,
    mut between_queries_hook: impl FnMut(),
) -> Result<HistoryPage> {
    let mut db = store.connect()?;
    db.pragma_update(None, "query_only", true)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
    let mut page = query_page_on_tx(
        &tx,
        granularity,
        offset,
        provider,
        include_disabled,
        range_start,
        range_end,
        today,
        tz,
    )?;

    between_queries_hook();

    if let Some(key) = drill_key.filter(|k| !k.is_empty()) {
        if granularity != Granularity::Day && range_start.is_none() && range_end.is_none() {
            if let Some(bucket) = page.buckets.iter().find(|b| b.key == key) {
                let child_gran = match granularity {
                    Granularity::Year => Granularity::Month,
                    _ => Granularity::Day,
                };
                let bs = NaiveDate::parse_from_str(&bucket.start_date, "%Y-%m-%d")
                    .context("无效明细起始日期")?;
                let be = NaiveDate::parse_from_str(&bucket.end_date, "%Y-%m-%d")
                    .context("无效明细结束日期")?;
                let child = query_page_on_tx(
                    &tx,
                    child_gran,
                    0,
                    provider,
                    include_disabled,
                    Some(bs),
                    Some(be),
                    today,
                    tz,
                )?;
                page.drill_key = Some(key.to_string());
                page.drill = Some(Box::new(child));
            }
        }
    }

    Ok(page)
}

#[allow(clippy::too_many_arguments)]
fn query_page_on_tx<Tz: TimeZone>(
    db: &rusqlite::Connection,
    granularity: Granularity,
    offset: u32,
    provider: Option<&str>,
    include_disabled: bool,
    range_start: Option<NaiveDate>,
    range_end: Option<NaiveDate>,
    today: NaiveDate,
    tz: &Tz,
) -> Result<HistoryPage> {
    let enabled_set: HashSet<String> = db
        .query_row("SELECT data FROM settings WHERE id=1", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
        .and_then(|raw| serde_json::from_str::<Settings>(&raw).ok())
        .map(|s| s.enabled.into_iter().collect())
        .unwrap_or_default();

    let mut available_providers = Vec::new();
    {
        let mut stmt = db.prepare("SELECT DISTINCT provider FROM usage ORDER BY provider")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for row in rows {
            let id = row?;
            let (name, unit) = provider_meta(&id);
            let enabled = enabled_set.contains(&id);
            available_providers.push(ProviderOption {
                id,
                name,
                unit,
                enabled,
            });
        }
    }

    let filter = provider.filter(|p| !p.is_empty() && *p != "all" && *p != "enabled");
    let effective_include_disabled = filter.is_some() || include_disabled;
    let earliest_sec: Option<i64> = match filter {
        Some(p) => db
            .query_row("SELECT MIN(at) FROM usage WHERE provider=?1", [p], |r| {
                r.get::<_, Option<i64>>(0)
            })?,
        None if effective_include_disabled => db.query_row("SELECT MIN(at) FROM usage", [], |r| {
            r.get::<_, Option<i64>>(0)
        })?,
        None => {
            let mut min_at: Option<i64> = None;
            let mut stmt = db.prepare("SELECT provider, MIN(at) FROM usage GROUP BY provider")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?)))?;
            for row in rows {
                let (prov, at_opt) = row?;
                if enabled_set.contains(&prov) {
                    if let Some(at) = at_opt {
                        min_at = Some(min_at.map_or(at, |m| m.min(at)));
                    }
                }
            }
            min_at
        }
    };
    let earliest_date = earliest_sec
        .and_then(|sec| tz.timestamp_opt(sec, 0).single())
        .map(|dt| dt.date_naive());

    let specs = build_specs(granularity, offset, range_start, range_end, today, tz)?;
    let window_start_sec = specs.first().map(|s| s.start_sec).unwrap_or(0);
    let window_end_sec = specs.last().map(|s| s.end_sec).unwrap_or(0);

    let mut bucket_totals: Vec<Accumulator> = vec![Accumulator::default(); specs.len()];
    let mut bucket_providers: Vec<BTreeMap<String, Accumulator>> =
        vec![BTreeMap::new(); specs.len()];
    let mut summary_total = Accumulator::default();
    let mut summary_providers: BTreeMap<String, Accumulator> = BTreeMap::new();

    // Query SQLite directly for [window_start_sec, window_end_sec) without touching logs or monitors.
    let mut process_row = |prov: String,
                           at: i64,
                           tokens: i64,
                           complete: i64,
                           input: Option<i64>,
                           cache_read: Option<i64>,
                           output: Option<i64>,
                           legacy: i64| {
        // Binary search the bucket where `start_sec <= at < end_sec`.
        let idx = specs.partition_point(|s| s.start_sec <= at);
        if idx == 0 {
            return;
        }
        let b = idx - 1;
        if at >= specs[b].end_sec {
            return;
        }
        bucket_totals[b].add_row(tokens, complete, input, cache_read, output, legacy);
        bucket_providers[b]
            .entry(prov.clone())
            .or_default()
            .add_row(tokens, complete, input, cache_read, output, legacy);
        summary_total.add_row(tokens, complete, input, cache_read, output, legacy);
        summary_providers
            .entry(prov)
            .or_default()
            .add_row(tokens, complete, input, cache_read, output, legacy);
    };

    let today_cap = valid_usage_upper_bound(today, tz)?;
    let dedup_cap = match range_end {
        Some(re) if re > today => window_end_sec,
        _ => today_cap,
    };
    if let Some(p) = filter {
        let mut stmt = db.prepare(
            "SELECT provider, at, tokens, complete, input_tokens, cache_read_tokens, output_tokens, legacy
             FROM usage
             WHERE provider=?1 AND conflict=0 AND at>0 AND at>=?2 AND at<?3",
        )?;
        let rows = stmt.query_map(params![p, window_start_sec, window_end_sec], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, i64>(7)?,
            ))
        })?;
        for row in rows {
            let (prov, at, tokens, complete, inp, cr, out, legacy) = row?;
            process_row(prov, at, tokens, complete, inp, cr, out, legacy);
        }
    } else {
        // Apply enabled scope AND valid time bound BEFORE cross-client dedup so disabled or
        // future anomalous records neither contribute tokens nor suppress valid enabled records.
        let scope_filter = (!effective_include_disabled).then_some(&enabled_set);
        let dedup = load_cross_client_dedup_sets(db, scope_filter, dedup_cap)?;
        let mut stmt = db.prepare(
            "SELECT provider, response, at, tokens, complete, input_tokens, cache_read_tokens, output_tokens, legacy
             FROM usage
             WHERE conflict=0 AND at>0 AND at>=?1 AND at<?2",
        )?;
        let rows = stmt.query_map(params![window_start_sec, window_end_sec], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, Option<i64>>(7)?,
                r.get::<_, i64>(8)?,
            ))
        })?;
        for row in rows {
            let (prov, response, at, tokens, complete, inp, cr, out, legacy) = row?;
            if let Some(allowed) = scope_filter {
                if !allowed.contains(&prov) {
                    continue;
                }
            }
            if should_skip_cross_client_row(&prov, &response, complete, legacy, &dedup) {
                continue;
            }
            process_row(prov, at, tokens, complete, inp, cr, out, legacy);
        }
    }

    let first_start = specs.first().map(|s| s.start_date).unwrap_or(today);
    let last_end = specs.last().map(|s| s.end_date).unwrap_or(today);
    let is_drilldown = range_start.is_some() && range_end.is_some();

    let buckets = specs
        .into_iter()
        .zip(bucket_totals.into_iter())
        .zip(bucket_providers.into_iter())
        .map(|((spec, acc), prov_map)| HistoryBucket {
            key: spec.key,
            label: spec.label,
            start_date: spec.start_date.format("%Y-%m-%d").to_string(),
            end_date: spec.end_date.format("%Y-%m-%d").to_string(),
            is_current: spec.is_current,
            verified_tokens: acc.verified_tokens(),
            verified_steps: acc.verified_steps,
            incomplete_steps: acc.incomplete_steps,
            incomplete_known: acc.incomplete_known(),
            legacy_steps: acc.legacy_steps,
            legacy_tokens: acc.legacy_tokens(),
            providers: prov_map
                .into_iter()
                .map(|(id, pacc)| pacc.to_breakdown(&id))
                .collect(),
        })
        .collect();

    let summary = HistorySummary {
        verified_tokens: summary_total.verified_tokens(),
        verified_steps: summary_total.verified_steps,
        incomplete_steps: summary_total.incomplete_steps,
        incomplete_known: summary_total.incomplete_known(),
        legacy_steps: summary_total.legacy_steps,
        legacy_tokens: summary_total.legacy_tokens(),
        providers: summary_providers
            .into_iter()
            .map(|(id, pacc)| pacc.to_breakdown(&id))
            .collect(),
    };

    let bucket_granularity = match granularity {
        Granularity::Year => Granularity::Month,
        _ => Granularity::Day,
    };

    let comparison = compute_period_comparison_on_tx(
        db,
        granularity,
        is_drilldown,
        first_start,
        last_end,
        today,
        summary.verified_tokens,
        filter,
        effective_include_disabled,
        &enabled_set,
        tz,
    )?;

    Ok(HistoryPage {
        granularity,
        bucket_granularity,
        is_current: !is_drilldown && offset == 0,
        offset,
        provider: filter.map(String::from),
        include_disabled: effective_include_disabled,
        range_start: first_start.format("%Y-%m-%d").to_string(),
        range_end: last_end.format("%Y-%m-%d").to_string(),
        earliest_date: earliest_date.map(|d| d.format("%Y-%m-%d").to_string()),
        has_older: !is_drilldown && earliest_date.is_some_and(|e| e < first_start),
        has_newer: !is_drilldown && offset > 0,
        available_providers,
        summary,
        buckets,
        comparison,
        drill_key: None,
        drill: None,
    })
}

fn days_in_month_safe(year: i32, month: u32) -> u32 {
    let (ny, nm) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    let next_first = NaiveDate::from_ymd_opt(ny, nm, 1).unwrap();
    let first = NaiveDate::from_ymd_opt(year, month, 1).unwrap();
    (next_first - first).num_days() as u32
}

pub fn previous_comparable_range(
    granularity: Granularity,
    is_custom_range: bool,
    start: NaiveDate,
    end: NaiveDate,
) -> Option<(String, NaiveDate, NaiveDate)> {
    if is_custom_range {
        let len = (end - start).num_days().max(0) + 1;
        let prev_end = start.checked_sub_days(chrono::Days::new(1))?;
        let prev_start = prev_end.checked_sub_days(chrono::Days::new((len - 1) as u64))?;
        return Some(("较上一等长区间".into(), prev_start, prev_end));
    }
    match granularity {
        Granularity::Day => {
            let ps = start.checked_sub_days(chrono::Days::new(1))?;
            Some(("较昨日".into(), ps, ps))
        }
        Granularity::Week => {
            let ps = start.checked_sub_days(chrono::Days::new(7))?;
            let pe = end.checked_sub_days(chrono::Days::new(7))?;
            Some(("较上周同期".into(), ps, pe))
        }
        Granularity::Month => {
            let (py, pm) = if start.month() == 1 {
                (start.year() - 1, 12)
            } else {
                (start.year(), start.month() - 1)
            };
            let ps = NaiveDate::from_ymd_opt(py, pm, 1)?;
            let max_d = days_in_month_safe(py, pm);
            let target_day = end.day().min(max_d);
            let pe = NaiveDate::from_ymd_opt(py, pm, target_day)?;
            Some(("较上月同期".into(), ps, pe))
        }
        Granularity::Year => {
            let py = start.year() - 1;
            let ps = NaiveDate::from_ymd_opt(py, 1, 1)?;
            let max_d = days_in_month_safe(py, end.month());
            let pe = NaiveDate::from_ymd_opt(py, end.month(), end.day().min(max_d))?;
            Some(("较去年同期".into(), ps, pe))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_period_comparison_on_tx<Tz: TimeZone>(
    db: &rusqlite::Connection,
    granularity: Granularity,
    is_custom_range: bool,
    start: NaiveDate,
    end: NaiveDate,
    today: NaiveDate,
    current_tokens: Option<i64>,
    filter: Option<&str>,
    effective_include_disabled: bool,
    enabled_set: &HashSet<String>,
    tz: &Tz,
) -> Result<Option<PeriodComparison>> {
    let Some((mut label, prev_start, prev_end)) =
        previous_comparable_range(granularity, is_custom_range, start, end)
    else {
        return Ok(None);
    };
    if !is_custom_range {
        if granularity == Granularity::Day {
            label = if end == today {
                "较昨日全天".into()
            } else {
                "较前一日全天".into()
            };
        } else if end == today {
            label = match granularity {
                Granularity::Week => "较上周同日数全天".into(),
                Granularity::Month => "较上月同日数全天".into(),
                Granularity::Year => "较去年同日数全天".into(),
                Granularity::Day => label,
            };
        }
    }
    let ps_sec = local_day_start_sec(prev_start, tz)?;
    let pe_next = prev_end.succ_opt().context("对比期日期溢出")?;
    let pe_sec = local_day_start_sec(pe_next, tz)?;

    let mut prev_steps = 0i64;
    let mut prev_sum = 0i64;
    if let Some(prov_id) = filter {
        let mut stmt = db.prepare(
            "SELECT tokens FROM usage
             WHERE provider=?1 AND complete=1 AND legacy=0 AND conflict=0 AND at>=?2 AND at<?3",
        )?;
        let rows = stmt.query_map(params![prov_id, ps_sec, pe_sec], |r| r.get::<_, i64>(0))?;
        for r in rows {
            prev_steps += 1;
            prev_sum = prev_sum.saturating_add(r?);
        }
    } else {
        let scope_filter = (!effective_include_disabled).then_some(enabled_set);
        let today_cap = valid_usage_upper_bound(today, tz)?;
        let dedup = load_cross_client_dedup_sets(db, scope_filter, today_cap)?;
        let mut stmt = db.prepare(
            "SELECT provider, response, tokens, complete, legacy
             FROM usage WHERE complete=1 AND legacy=0 AND conflict=0 AND at>0 AND at>=?1 AND at<?2",
        )?;
        let rows = stmt.query_map(params![ps_sec, pe_sec], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?;
        for row in rows {
            let (prov, resp, tok, comp, leg) = row?;
            if let Some(allowed) = scope_filter {
                if !allowed.contains(&prov) {
                    continue;
                }
            }
            if should_skip_cross_client_row(&prov, &resp, comp, leg, &dedup) {
                continue;
            }
            prev_steps += 1;
            prev_sum = prev_sum.saturating_add(tok);
        }
    }

    let previous_tokens = (prev_steps > 0).then_some(prev_sum);
    let delta_tokens = match (current_tokens, previous_tokens) {
        (Some(c), Some(p)) => Some(c.saturating_sub(p)),
        _ => None,
    };
    let (change_pct, note) = match (current_tokens, previous_tokens) {
        (Some(c), Some(p)) if p > 0 => {
            let pct = (((c - p) as f64 / p as f64) * 1000.0).round() / 10.0;
            (Some(pct), None)
        }
        (_, None) => (None, Some("对比期无已核验记录，不计算变化率".into())),
        (_, Some(0)) => (None, Some("对比期为 0，不计算变化率".into())),
        _ => (None, Some("本周期暂无已核验记录".into())),
    };

    Ok(Some(PeriodComparison {
        label,
        previous_start: prev_start.format("%Y-%m-%d").to_string(),
        previous_end: prev_end.format("%Y-%m-%d").to_string(),
        previous_tokens,
        current_tokens,
        delta_tokens,
        change_pct,
        note,
    }))
}

#[derive(Debug, Clone, Serialize)]
pub struct DailyActivityPoint {
    pub date: String,
    pub month: u32,
    pub weekday: u32,
    pub is_today: bool,
    pub is_future: bool,
    pub tokens: i64,
    pub verified_steps: i64,
    pub incomplete_steps: i64,
    pub legacy_steps: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DashboardStats {
    pub provider: Option<String>,
    pub today_date: String,
    pub month_start: String,
    pub month_end: String,
    pub day30_start: String,
    pub day30_end: String,
    pub tokens_1d: Option<i64>,
    pub steps_1d: i64,
    pub incomplete_steps_1d: i64,
    pub legacy_steps_1d: i64,
    pub tokens_month: Option<i64>,
    pub tokens_30d: Option<i64>,
    pub steps_30d: i64,
    pub tokens_total: Option<i64>,
    pub steps_total: i64,
    pub incomplete_steps_total: i64,
    pub legacy_steps_total: i64,
    pub future_steps: i64,
    pub future_tokens: i64,
    pub daily_30d: Vec<DailyActivityPoint>,
    pub heatmap: Vec<DailyActivityPoint>,
    pub heatmap_prior_tokens: i64,
}

pub fn dashboard_stats(store: &Store, provider: Option<&str>) -> Result<DashboardStats> {
    let today = Local::now().date_naive();
    dashboard_stats_with_tz(store, provider, today, &Local)
}

pub fn dashboard_stats_with_tz<Tz: TimeZone>(
    store: &Store,
    provider: Option<&str>,
    today: NaiveDate,
    tz: &Tz,
) -> Result<DashboardStats> {
    let mut db = store.connect()?;
    db.pragma_update(None, "query_only", true)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;

    let filter = provider.filter(|p| !p.is_empty() && *p != "all");
    let current_mon = week_monday(today);
    let heatmap_weeks: i64 = 32;
    let heatmap_start = current_mon - Duration::days((heatmap_weeks - 1) * 7);
    let heatmap_end = current_mon + Duration::days(6);
    let day30_start = today - Duration::days(29);
    let grid_start = heatmap_start.min(day30_start);
    let grid_end = heatmap_end.max(today);

    let specs = build_day_specs(grid_start, grid_end, today, tz)?;
    let grid_start_sec = specs.first().map(|s| s.start_sec).unwrap_or(0);
    let grid_end_sec = specs.last().map(|s| s.end_sec).unwrap_or(0);
    let today_start_sec = local_day_start_sec(today, tz)?;
    let tomorrow_start_sec =
        local_day_start_sec(today.succ_opt().context("日期溢出")?, tz)?;
    let day30_start_sec = local_day_start_sec(day30_start, tz)?;
    let heatmap_start_sec = local_day_start_sec(heatmap_start, tz)?;

    let mut per_day: Vec<Accumulator> = vec![Accumulator::default(); specs.len()];
    let mut acc_1d = Accumulator::default();
    let mut acc_30d = Accumulator::default();
    let mut acc_total = Accumulator::default();
    let mut heatmap_prior_tokens: i64 = 0;
    let mut future_steps: i64 = 0;
    let mut future_tokens: i64 = 0;

    let mut process = |at: i64, tokens: i64, complete: i64, legacy: i64| {
        if at >= tomorrow_start_sec {
            future_steps += 1;
            if complete == 1 && legacy == 0 {
                future_tokens = future_tokens.saturating_add(tokens);
            }
            return;
        }
        acc_total.add_row(tokens, complete, None, None, None, legacy);
        if at >= today_start_sec && at < tomorrow_start_sec {
            acc_1d.add_row(tokens, complete, None, None, None, legacy);
        }
        if at >= day30_start_sec && at < tomorrow_start_sec {
            acc_30d.add_row(tokens, complete, None, None, None, legacy);
        }
        if at < heatmap_start_sec && legacy == 0 && complete == 1 {
            heatmap_prior_tokens = heatmap_prior_tokens.saturating_add(tokens);
        }
        if at >= grid_start_sec && at < grid_end_sec {
            let idx = specs.partition_point(|s| s.start_sec <= at);
            if idx > 0 {
                let b = idx - 1;
                if at < specs[b].end_sec {
                    per_day[b].add_row(tokens, complete, None, None, None, legacy);
                }
            }
        }
    };

    if let Some(p) = filter {
        let mut stmt = tx.prepare(
            "SELECT at, tokens, complete, legacy FROM usage WHERE provider=?1 AND conflict=0 AND at>0",
        )?;
        let rows = stmt.query_map([p], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        for row in rows {
            let (at, tokens, complete, legacy) = row?;
            process(at, tokens, complete, legacy);
        }
    } else {
        // Overview only aggregates currently enabled platforms; disabled platforms remain
        // queryable via the dedicated History view (`query_with_tz_and_drill`).
        let enabled_set: HashSet<String> = tx
            .query_row("SELECT data FROM settings WHERE id=1", [], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
            .and_then(|raw| serde_json::from_str::<Settings>(&raw).ok())
            .map(|s| s.enabled.into_iter().collect())
            .unwrap_or_default();
        if !enabled_set.is_empty() {
            // Isolate future/invalid timestamps BEFORE building cross-client dedup sets so an
            // anomalous future DeepSeek row can NEVER erase a valid today Codex/Claude row!
            let dedup = load_cross_client_dedup_sets(&tx, Some(&enabled_set), tomorrow_start_sec)?;
            let mut stmt = tx.prepare(
                "SELECT provider, response, at, tokens, complete, legacy FROM usage WHERE conflict=0 AND at>0",
            )?;
            let rows = stmt.query_map([], |r| {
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
                let (prov, response, at, tokens, complete, legacy) = row?;
                if !enabled_set.contains(&prov) {
                    continue;
                }
                if at >= tomorrow_start_sec {
                    process(at, tokens, complete, legacy);
                    continue;
                }
                if should_skip_cross_client_row(&prov, &response, complete, legacy, &dedup) {
                    continue;
                }
                process(at, tokens, complete, legacy);
            }
        }
    }

    let make_point = |spec: &BucketSpec, acc: &Accumulator| DailyActivityPoint {
        date: spec.key.clone(),
        month: spec.start_date.month(),
        weekday: spec.start_date.weekday().num_days_from_monday(),
        is_today: spec.start_date == today,
        is_future: spec.start_date > today,
        tokens: acc.verified_tokens,
        verified_steps: acc.verified_steps,
        incomplete_steps: acc.incomplete_steps,
        legacy_steps: acc.legacy_steps,
    };

    let month_start = today - Duration::days(i64::from(today.day0()));
    let mut tokens_month: Option<i64> = None;
    let mut daily_30d = Vec::with_capacity(30);
    let mut heatmap = Vec::with_capacity((heatmap_weeks * 7) as usize);
    for (spec, acc) in specs.iter().zip(per_day.iter()) {
        if spec.start_date >= month_start && spec.start_date <= today {
            if let Some(tokens) = acc.verified_tokens() {
                tokens_month = Some(tokens_month.unwrap_or(0).saturating_add(tokens));
            }
        }
        if spec.start_date >= day30_start && spec.start_date <= today {
            daily_30d.push(make_point(spec, acc));
        }
        if spec.start_date >= heatmap_start && spec.start_date <= heatmap_end {
            heatmap.push(make_point(spec, acc));
        }
    }

    let today_str = today.format("%Y-%m-%d").to_string();
    Ok(DashboardStats {
        provider: filter.map(String::from),
        today_date: today_str.clone(),
        month_start: month_start.format("%Y-%m-%d").to_string(),
        month_end: today_str.clone(),
        day30_start: day30_start.format("%Y-%m-%d").to_string(),
        day30_end: today_str,
        tokens_1d: acc_1d.verified_tokens(),
        steps_1d: acc_1d.verified_steps,
        incomplete_steps_1d: acc_1d.incomplete_steps,
        legacy_steps_1d: acc_1d.legacy_steps,
        tokens_month,
        tokens_30d: acc_30d.verified_tokens(),
        steps_30d: acc_30d.verified_steps,
        tokens_total: acc_total.verified_tokens(),
        steps_total: acc_total.verified_steps,
        incomplete_steps_total: acc_total.incomplete_steps,
        legacy_steps_total: acc_total.legacy_steps,
        future_steps,
        future_tokens,
        daily_30d,
        heatmap,
        heatmap_prior_tokens,
    })
}

pub fn redact_response_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "—".into();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 4 {
        return format!("***{}", chars.last().copied().unwrap_or('*'));
    }
    if chars.len() <= 10 {
        let head: String = chars.iter().take(2).collect();
        let tail: String = chars.iter().skip(chars.len() - 2).collect();
        return format!("{head}…{tail}");
    }
    let head: String = chars.iter().take(4).collect();
    let tail: String = chars.iter().skip(chars.len() - 4).collect();
    format!("{head}…{tail}")
}

#[derive(Debug, Clone, Serialize)]
pub struct ReconcileSourceRow {
    pub provider: String,
    pub provider_name: String,
    pub source_label: String,
    pub source_display: String,
    pub unit: String,
    pub raw_tokens: i64,
    pub effective_tokens: i64,
    pub verified_count: i64,
    pub incomplete_count: i64,
    pub legacy_count: i64,
    pub conflict_count: i64,
    pub dedup_suppressed_count: i64,
    pub merged_duplicates: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReconcileConflictRow {
    pub provider: String,
    pub redacted_response_id: String,
    pub chosen_tokens: i64,
    pub chosen_source: String,
    pub conflicting_tokens: i64,
    pub conflicting_source: String,
    pub reason: String,
    pub detected_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReconcileEntryRow {
    pub provider: String,
    pub provider_name: String,
    pub unit: String,
    pub source_display: String,
    pub redacted_response_id: String,
    pub at: i64,
    pub tokens: i64,
    pub status: String,
    pub input_tokens: Option<i64>,
    pub cache_read_tokens: Option<i64>,
    pub cache_write_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub reasoning_tokens: Option<i64>,
    pub model: Option<String>,
    pub attribution: Option<String>,
    pub duplicate_copies: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct UsageReconciliation {
    pub scope_label: String,
    pub provider: Option<String>,
    pub include_disabled: bool,
    pub range_start: Option<String>,
    pub range_end: Option<String>,
    pub exact_verified_tokens: i64,
    pub verified_steps: i64,
    pub model_steps: i64,
    pub response_steps: i64,
    pub incomplete_steps: i64,
    pub legacy_steps: i64,
    pub legacy_tokens: i64,
    pub conflict_steps: i64,
    pub cross_client_dedup_count: i64,
    pub dsh_duplicate_merges: i64,
    pub sources: Vec<ReconcileSourceRow>,
    pub conflicts: Vec<ReconcileConflictRow>,
    pub entries: Vec<ReconcileEntryRow>,
}

fn source_display_for(provider: &str, source_label: &str) -> String {
    if provider == "deepseek" {
        return crate::deepseek::source_display_name(source_label).to_string();
    }
    match provider {
        "codex" => "Codex 本机日志".into(),
        "claude" => "Claude Code 本机日志".into(),
        "antigravity" => "Antigravity 对话日志".into(),
        _ => {
            if source_label.is_empty() {
                "本机日志".into()
            } else {
                source_label.to_string()
            }
        }
    }
}

pub fn reconcile_usage(
    store: &Store,
    provider: Option<&str>,
    include_disabled: bool,
    range_start: Option<&str>,
    range_end: Option<&str>,
    limit: Option<u32>,
) -> Result<UsageReconciliation> {
    let rs = range_start
        .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").context("无效起始日期"))
        .transpose()?;
    let re = range_end
        .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").context("无效结束日期"))
        .transpose()?;
    reconcile_usage_with_tz(store, provider, include_disabled, rs, re, &Local, limit)
}

pub fn reconcile_usage_with_tz<Tz: TimeZone>(
    store: &Store,
    provider: Option<&str>,
    include_disabled: bool,
    range_start: Option<NaiveDate>,
    range_end: Option<NaiveDate>,
    tz: &Tz,
    limit: Option<u32>,
) -> Result<UsageReconciliation> {
    let mut db = store.connect()?;
    db.pragma_update(None, "query_only", true)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;

    let enabled_set: HashSet<String> = tx
        .query_row("SELECT data FROM settings WHERE id=1", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
        .and_then(|raw| serde_json::from_str::<Settings>(&raw).ok())
        .map(|s| s.enabled.into_iter().collect())
        .unwrap_or_default();

    let filter = provider.filter(|p| !p.is_empty() && *p != "all" && *p != "enabled");
    let effective_include_disabled = filter.is_some() || include_disabled;
    let scope_filter = if filter.is_none() && !effective_include_disabled {
        Some(&enabled_set)
    } else {
        None
    };

    let today = chrono::Utc::now().with_timezone(tz).date_naive();
    let today_cap = valid_usage_upper_bound(today, tz)?;
    let start_sec = range_start
        .map(|d| local_day_start_sec(d, tz))
        .transpose()?;
    let end_sec = range_end
        .map(|d| {
            let next = d.succ_opt().context("日期溢出")?;
            local_day_start_sec(next, tz)
        })
        .transpose()?;
    let effective_end_sec = end_sec.unwrap_or(today_cap);
    let dedup_cap = match range_end {
        Some(re) if re > today => effective_end_sec,
        _ => today_cap,
    };

    // Preload DSH duplicate counts per canonical response key (`response` or `response#acct:scope`).
    let mut dsh_dups_by_resp: BTreeMap<String, i64> = BTreeMap::new();
    {
        let mut stmt = tx.prepare(
            "SELECT response, account_scope, COUNT(*), COALESCE(SUM(duplicate_copies), 0)
             FROM dsh_candidates
             GROUP BY response, account_scope",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        for row in rows {
            let (resp, scope, cnt, inner_dups) = row?;
            let key = if scope.is_empty() {
                resp
            } else {
                format!("{resp}#acct:{scope}")
            };
            let merged = (cnt - 1).max(0).saturating_add(inner_dups.max(0));
            if merged > 0 {
                dsh_dups_by_resp.insert(key, merged);
            }
        }
    }

    let dedup = if filter.is_none() {
        load_cross_client_dedup_sets(&tx, scope_filter, dedup_cap)?
    } else {
        CrossClientDedupSets::default()
    };

    #[derive(Default)]
    struct SrcAcc {
        raw_tokens: i64,
        effective_tokens: i64,
        verified_count: i64,
        incomplete_count: i64,
        legacy_count: i64,
        conflict_count: i64,
        dedup_suppressed_count: i64,
        merged_duplicates: i64,
    }
    let mut by_source: BTreeMap<(String, String), SrcAcc> = BTreeMap::new();
    let mut exact_verified_tokens: i64 = 0;
    let mut verified_steps: i64 = 0;
    let mut model_steps: i64 = 0;
    let mut response_steps: i64 = 0;
    let mut incomplete_steps: i64 = 0;
    let mut legacy_steps: i64 = 0;
    let mut legacy_tokens: i64 = 0;
    let mut conflict_steps: i64 = 0;
    let mut cross_client_dedup_count: i64 = 0;
    let mut dsh_duplicate_merges: i64 = 0;
    let mut entries: Vec<ReconcileEntryRow> = Vec::new();

    {
        let mut stmt = tx.prepare(
            "SELECT provider, response, at, tokens, complete, legacy,
                    input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, reasoning_tokens,
                    COALESCE(source_label, ''), model, attribution, conflict
             FROM usage
             ORDER BY tokens DESC, at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, Option<i64>>(7)?,
                r.get::<_, Option<i64>>(8)?,
                r.get::<_, Option<i64>>(9)?,
                r.get::<_, Option<i64>>(10)?,
                r.get::<_, String>(11)?,
                r.get::<_, Option<String>>(12)?,
                r.get::<_, Option<String>>(13)?,
                r.get::<_, i64>(14)?,
            ))
        })?;
        let max_entries = limit.unwrap_or(80).clamp(1, 300) as usize;
        for row in rows {
            let (
                prov,
                resp,
                at,
                tokens,
                complete,
                legacy,
                input,
                cache_read,
                cache_write,
                output,
                reasoning,
                src_label,
                model,
                attribution,
                conflict,
            ) = row?;
            if let Some(p) = filter {
                if prov != p {
                    continue;
                }
            }
            if let Some(allowed) = scope_filter {
                if !allowed.contains(&prov) {
                    continue;
                }
            }
            if at <= 0 || at >= effective_end_sec {
                continue;
            }
            if let Some(s) = start_sec {
                if at < s {
                    continue;
                }
            }

            let norm_src = if prov == "deepseek" && src_label.is_empty() {
                "open_platform_api".to_string()
            } else {
                src_label
            };
            let dup_copies = if prov == "deepseek" && norm_src == crate::dsh::SOURCE {
                dsh_dups_by_resp.get(&resp).copied().unwrap_or(0)
            } else {
                0
            };
            let suppressed = filter.is_none()
                && should_skip_cross_client_row(&prov, &resp, complete, legacy, &dedup);

            let acc = by_source
                .entry((prov.clone(), norm_src.clone()))
                .or_default();
            acc.merged_duplicates = acc.merged_duplicates.saturating_add(dup_copies);
            dsh_duplicate_merges = dsh_duplicate_merges.saturating_add(dup_copies);

            let status_str = if suppressed {
                acc.dedup_suppressed_count += 1;
                if complete == 1 && legacy == 0 {
                    acc.raw_tokens = acc.raw_tokens.saturating_add(tokens);
                }
                cross_client_dedup_count += 1;
                "dedup_suppressed"
            } else if legacy == 1 {
                acc.legacy_count += 1;
                legacy_steps += 1;
                legacy_tokens = legacy_tokens.saturating_add(tokens);
                "legacy"
            } else if conflict == 1 {
                acc.conflict_count += 1;
                conflict_steps += 1;
                "conflict"
            } else if complete == 1 {
                acc.raw_tokens = acc.raw_tokens.saturating_add(tokens);
                acc.effective_tokens = acc.effective_tokens.saturating_add(tokens);
                acc.verified_count += 1;
                exact_verified_tokens = exact_verified_tokens.saturating_add(tokens);
                verified_steps += 1;
                if prov == "antigravity" {
                    model_steps += 1;
                } else {
                    response_steps += 1;
                }
                "verified"
            } else {
                acc.incomplete_count += 1;
                incomplete_steps += 1;
                "incomplete"
            };

            if entries.len() < max_entries {
                let (pname, unit) = provider_meta(&prov);
                entries.push(ReconcileEntryRow {
                    source_display: source_display_for(&prov, &norm_src),
                    provider: prov,
                    provider_name: pname,
                    unit,
                    redacted_response_id: redact_response_id(&resp),
                    at,
                    tokens,
                    status: status_str.to_string(),
                    input_tokens: input,
                    cache_read_tokens: cache_read,
                    cache_write_tokens: cache_write,
                    output_tokens: output,
                    reasoning_tokens: reasoning,
                    model,
                    attribution,
                    duplicate_copies: dup_copies,
                });
            }
        }
    }

    let mut conflicts = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT provider, response, chosen_tokens, chosen_source,
                    conflicting_tokens, conflicting_source, reason, detected_at
             FROM usage_conflicts
             ORDER BY detected_at DESC
             LIMIT 100",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, i64>(7)?,
            ))
        })?;
        for row in rows {
            let (prov, resp, ct, cs, xt, xs, reason, detected_at) = row?;
            if let Some(p) = filter {
                if prov != p {
                    continue;
                }
            }
            if let Some(allowed) = scope_filter {
                if !allowed.contains(&prov) {
                    continue;
                }
            }
            conflicts.push(ReconcileConflictRow {
                provider: prov,
                redacted_response_id: redact_response_id(&resp),
                chosen_tokens: ct,
                chosen_source: cs,
                conflicting_tokens: xt,
                conflicting_source: xs,
                reason,
                detected_at,
            });
        }
    }

    let sources = by_source
        .into_iter()
        .map(|((prov, src), acc)| {
            let (pname, unit) = provider_meta(&prov);
            ReconcileSourceRow {
                source_display: source_display_for(&prov, &src),
                provider: prov,
                provider_name: pname,
                source_label: src,
                unit,
                raw_tokens: acc.raw_tokens,
                effective_tokens: acc.effective_tokens,
                verified_count: acc.verified_count,
                incomplete_count: acc.incomplete_count,
                legacy_count: acc.legacy_count,
                conflict_count: acc.conflict_count,
                dedup_suppressed_count: acc.dedup_suppressed_count,
                merged_duplicates: acc.merged_duplicates,
            }
        })
        .collect();

    let scope_label = if let Some(p) = filter {
        provider_meta(p).0
    } else if effective_include_disabled {
        "全部有历史平台（含已停用）".into()
    } else {
        "已启用平台".into()
    };

    Ok(UsageReconciliation {
        scope_label,
        provider: filter.map(String::from),
        include_disabled: effective_include_disabled,
        range_start: range_start.map(|d| d.format("%Y-%m-%d").to_string()),
        range_end: range_end.map(|d| d.format("%Y-%m-%d").to_string()),
        exact_verified_tokens,
        verified_steps,
        model_steps,
        response_steps,
        incomplete_steps,
        legacy_steps,
        legacy_tokens,
        conflict_steps,
        cross_client_dedup_count,
        dsh_duplicate_merges,
        sources,
        conflicts,
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::Agent;
    use chrono::FixedOffset;
    use rusqlite::params;
    use tempfile::tempdir;

    #[test]
    fn snapshot_transaction_keeps_parent_and_drill_consistent_under_concurrent_write() -> Result<()> {
        let tz = FixedOffset::east_opt(8 * 3600).unwrap();
        let dir = tempdir()?;
        let store = Store::open(&dir.path().join("monitor.sqlite"))?;
        store.settings(false, || {
            vec![Agent {
                id: "codex".into(),
                name: "OpenAI Codex".into(),
                status: "installed".into(),
                binary: None,
            }]
        })?;
        store.select(vec!["codex".into()])?;

        let ts1 = chrono::DateTime::parse_from_rfc3339("2026-11-25T10:00:00+08:00")?.timestamp();
        store.connect()?.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy)
             VALUES('codex','s1','r1',?1,300,?2,1,0)",
            params![ts1, ts1 * 1_000_000_000],
        )?;

        let today = NaiveDate::from_ymd_opt(2026, 11, 26).unwrap();
        let mut injected = false;
        let page1 = query_with_tz_and_drill_with_hook(
            &store,
            Granularity::Year,
            0,
            None,
            true,
            None,
            None,
            today,
            &tz,
            Some("2026-11"),
            || {
                if !injected {
                    injected = true;
                    let ts2 = chrono::DateTime::parse_from_rfc3339("2026-11-26T10:00:00+08:00")
                        .unwrap()
                        .timestamp();
                    store
                        .connect()
                        .unwrap()
                        .execute(
                            "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy)
                             VALUES('codex','s1','r2',?1,250,?2,1,0)",
                            params![ts2, ts2 * 1_000_000_000],
                        )
                        .unwrap();
                }
            },
        )?;

        let parent_nov = page1.buckets.iter().find(|b| b.key == "2026-11").unwrap();
        let drill1 = page1.drill.as_ref().unwrap();
        // Same snapshot: summary (300), monthly bucket (300), and daily drill (300) agree under concurrent write.
        assert_eq!(page1.summary.verified_tokens, Some(300));
        assert_eq!(parent_nov.verified_tokens, Some(300));
        assert_eq!(drill1.summary.verified_tokens, Some(300));

        // Subsequent query sees 550 everywhere atomically.
        let page2 = query_with_tz_and_drill(
            &store,
            Granularity::Year,
            0,
            None,
            None,
            None,
            today,
            &tz,
            Some("2026-11"),
        )?;
        let parent_nov2 = page2.buckets.iter().find(|b| b.key == "2026-11").unwrap();
        let drill2 = page2.drill.as_ref().unwrap();
        assert_eq!(page2.summary.verified_tokens, Some(550));
        assert_eq!(parent_nov2.verified_tokens, Some(550));
        assert_eq!(drill2.summary.verified_tokens, Some(550));
        Ok(())
    }

    #[test]
    fn dashboard_stats_computes_1d_30d_total_and_heatmap_windows() -> Result<()> {
        let tz = FixedOffset::east_opt(8 * 3600).unwrap();
        let dir = tempdir()?;
        let store = Store::open(&dir.path().join("monitor.sqlite"))?;
        store.settings(false, || {
            vec![
                Agent {
                    id: "codex".into(),
                    name: "OpenAI Codex".into(),
                    status: "installed".into(),
                    binary: None,
                },
                Agent {
                    id: "antigravity".into(),
                    name: "Antigravity".into(),
                    status: "installed".into(),
                    binary: None,
                },
                Agent {
                    id: "claude".into(),
                    name: "Claude Code".into(),
                    status: "data".into(),
                    binary: None,
                },
            ]
        })?;
        // Only enable codex and antigravity; keep claude disabled.
        store.select(vec!["codex".into(), "antigravity".into()])?;

        let today = NaiveDate::from_ymd_opt(2026, 12, 5).unwrap();

        let ts_today =
            chrono::DateTime::parse_from_rfc3339("2026-12-05T10:00:00+08:00")?.timestamp();
        let ts_10d =
            chrono::DateTime::parse_from_rfc3339("2026-11-25T15:00:00+08:00")?.timestamp();
        let ts_old =
            chrono::DateTime::parse_from_rfc3339("2026-01-10T12:00:00+08:00")?.timestamp();

        let conn = store.connect()?;
        conn.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy)
             VALUES('codex','s1','r1',?1,1200,?2,1,0)",
            params![ts_today, ts_today * 1_000_000_000],
        )?;
        conn.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy)
             VALUES('codex','s1','r2',?1,3400,?2,1,0)",
            params![ts_10d, ts_10d * 1_000_000_000],
        )?;
        conn.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy)
             VALUES('codex','s1','r3',?1,5000,?2,1,0)",
            params![ts_old, ts_old * 1_000_000_000],
        )?;
        conn.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy)
             VALUES('antigravity','s2','r1',?1,800,?2,1,0)",
            params![ts_today, ts_today * 1_000_000_000],
        )?;
        // Disabled platform (claude) has historical records on today, 10d ago, and before heatmap.
        conn.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy)
             VALUES('claude','s3','c1',?1,999,?2,1,0)",
            params![ts_today, ts_today * 1_000_000_000],
        )?;
        conn.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy)
             VALUES('claude','s3','c2',?1,4000,?2,1,0)",
            params![ts_old, ts_old * 1_000_000_000],
        )?;

        let codex = dashboard_stats_with_tz(&store, Some("codex"), today, &tz)?;
        assert_eq!(codex.tokens_1d, Some(1200));
        assert_eq!(codex.tokens_30d, Some(4600));
        assert_eq!(codex.tokens_total, Some(9600));
        assert_eq!(codex.steps_total, 3);
        assert_eq!(codex.heatmap_prior_tokens, 5000);
        assert_eq!(codex.daily_30d.len(), 30);
        assert_eq!(codex.heatmap.len(), 32 * 7);
        assert_eq!(codex.daily_30d.last().unwrap().date, "2026-12-05");
        assert_eq!(codex.daily_30d.last().unwrap().tokens, 1200);

        // Overview MUST only include enabled platforms (codex + antigravity), excluding disabled claude!
        let overview = dashboard_stats_with_tz(&store, None, today, &tz)?;
        assert_eq!(overview.tokens_1d, Some(2000));
        assert_eq!(overview.steps_1d, 2);
        assert_eq!(overview.tokens_month, Some(2000));
        assert_eq!(overview.tokens_30d, Some(5400));
        assert_eq!(overview.steps_30d, 3);
        assert_eq!(overview.tokens_total, Some(10400));
        assert_eq!(overview.steps_total, 4);
        assert_eq!(overview.heatmap_prior_tokens, 5000);
        assert_eq!(overview.daily_30d.last().unwrap().tokens, 2000);

        // Dedicated History view MUST still include disabled claude!
        let hist = query_with_tz(&store, Granularity::Day, 0, None, None, None, today, &tz)?;
        assert_eq!(hist.summary.verified_tokens, Some(2999));

        // Re-enabling claude makes overview include claude again.
        store.select(vec!["codex".into(), "antigravity".into(), "claude".into()])?;
        let overview_with_claude = dashboard_stats_with_tz(&store, None, today, &tz)?;
        assert_eq!(overview_with_claude.tokens_1d, Some(2999));
        assert_eq!(overview_with_claude.steps_1d, 3);
        assert_eq!(overview_with_claude.tokens_total, Some(15399));
        assert_eq!(overview_with_claude.steps_total, 6);
        assert_eq!(overview_with_claude.heatmap_prior_tokens, 9000);

        // Disabling all platforms leaves overview empty (0 steps / None tokens).
        store.select(vec![])?;
        let overview_none = dashboard_stats_with_tz(&store, None, today, &tz)?;
        assert_eq!(overview_none.tokens_1d, None);
        assert_eq!(overview_none.steps_1d, 0);
        assert_eq!(overview_none.tokens_30d, None);
        assert_eq!(overview_none.tokens_total, None);
        assert_eq!(overview_none.steps_total, 0);
        assert_eq!(overview_none.heatmap_prior_tokens, 0);
        Ok(())
    }

    #[test]
    fn phase5_period_comparison_handles_leap_year_month_end_cross_year_and_zero_baseline() -> Result<()> {
        let dir = tempdir()?;
        let store = Store::open(&dir.path().join("cmp.sqlite"))?;
        store.settings(false, || {
            vec![Agent {
                id: "codex".into(),
                name: "OpenAI Codex".into(),
                status: "installed".into(),
                binary: None,
            }]
        })?;
        store.select(vec!["codex".into()])?;
        let tz = FixedOffset::east_opt(8 * 3600).unwrap();

        // 1) Leap-year month-end: 2024-03-31 compares against 2024-02-01..2024-02-29
        let (_, ps1, pe1) = previous_comparable_range(
            Granularity::Month,
            false,
            NaiveDate::from_ymd_opt(2024, 3, 1).unwrap(),
            NaiveDate::from_ymd_opt(2024, 3, 31).unwrap(),
        )
        .unwrap();
        assert_eq!(ps1, NaiveDate::from_ymd_opt(2024, 2, 1).unwrap());
        assert_eq!(pe1, NaiveDate::from_ymd_opt(2024, 2, 29).unwrap());

        // Non-leap-year month-end: 2026-03-31 compares against 2026-02-01..2026-02-28
        let (_, ps2, pe2) = previous_comparable_range(
            Granularity::Month,
            false,
            NaiveDate::from_ymd_opt(2026, 3, 1).unwrap(),
            NaiveDate::from_ymd_opt(2026, 3, 31).unwrap(),
        )
        .unwrap();
        assert_eq!(ps2, NaiveDate::from_ymd_opt(2026, 2, 1).unwrap());
        assert_eq!(pe2, NaiveDate::from_ymd_opt(2026, 2, 28).unwrap());

        // Cross-year month: 2026-01-15 compares against 2025-12-01..2025-12-15
        let (_, ps3, pe3) = previous_comparable_range(
            Granularity::Month,
            false,
            NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(2026, 1, 15).unwrap(),
        )
        .unwrap();
        assert_eq!(ps3, NaiveDate::from_ymd_opt(2025, 12, 1).unwrap());
        assert_eq!(pe3, NaiveDate::from_ymd_opt(2025, 12, 15).unwrap());

        // Leap day year comparison: 2024-02-29 compares against 2023-01-01..2023-02-28
        let (_, ps4, pe4) = previous_comparable_range(
            Granularity::Year,
            false,
            NaiveDate::from_ymd_opt(2024, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(2024, 2, 29).unwrap(),
        )
        .unwrap();
        assert_eq!(ps4, NaiveDate::from_ymd_opt(2023, 1, 1).unwrap());
        assert_eq!(pe4, NaiveDate::from_ymd_opt(2023, 2, 28).unwrap());

        // DB verification: zero baseline -> change_pct MUST be None (no fake %); positive baseline -> exact delta & %
        let conn = store.connect()?;
        let t_prev = tz.with_ymd_and_hms(2026, 1, 10, 12, 0, 0).single().unwrap().timestamp();
        let t_curr = tz.with_ymd_and_hms(2026, 1, 11, 12, 0, 0).single().unwrap().timestamp();
        conn.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy) VALUES('codex','s','r0',?1,0,1,0)",
            params![t_prev],
        )?;
        conn.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy) VALUES('codex','s','r1',?1,150,1,0)",
            params![t_curr],
        )?;
        let p_zero = query_with_tz(
            &store,
            Granularity::Day,
            0,
            None,
            None,
            None,
            NaiveDate::from_ymd_opt(2026, 1, 11).unwrap(),
            &tz,
        )?;
        let cmp0 = p_zero.comparison.expect("comparison present");
        assert_eq!(cmp0.previous_tokens, Some(0));
        assert_eq!(cmp0.delta_tokens, Some(150));
        assert_eq!(cmp0.change_pct, None, "baseline 0 must NEVER produce fake percentage");

        // Update previous day to 100 -> +50.0%
        conn.execute("UPDATE usage SET tokens=100 WHERE response='r0'", [])?;
        let p_pos = query_with_tz(
            &store,
            Granularity::Day,
            0,
            None,
            None,
            None,
            NaiveDate::from_ymd_opt(2026, 1, 11).unwrap(),
            &tz,
        )?;
        let cmp1 = p_pos.comparison.expect("comparison present");
        assert_eq!(cmp1.previous_tokens, Some(100));
        assert_eq!(cmp1.delta_tokens, Some(50));
        assert_eq!(cmp1.change_pct, Some(50.0));
        Ok(())
    }
}
