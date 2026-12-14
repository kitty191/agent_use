use crate::history::{local_day_start_sec, provider_meta};
use crate::quota::{BalanceInfo, Window};
use crate::store::Store;
use anyhow::{anyhow, ensure, Context, Result};
use chrono::{Datelike, Local, NaiveDate, TimeZone};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const MICRO_UNIT: i128 = 1_000_000;

/// Exact decimal string to micro-units (1.00 = 1_000_000) without floating-point rounding drift.
pub fn parse_decimal_to_micro(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (false, s)
    };
    let mut parts = rest.split('.');
    let int_part = parts.next()?;
    let frac_part = parts.next().unwrap_or("");
    if parts.next().is_some() {
        return None;
    }
    if int_part.is_empty() && frac_part.is_empty() {
        return None;
    }
    if !int_part.chars().all(|c| c.is_ascii_digit()) || !frac_part.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let int_val: i128 = if int_part.is_empty() {
        0
    } else {
        int_part.parse().ok()?
    };
    let mut frac_digits = frac_part.as_bytes().to_vec();
    let round_up = frac_digits.get(6).copied().is_some_and(|b| b >= b'5');
    frac_digits.truncate(6);
    while frac_digits.len() < 6 {
        frac_digits.push(b'0');
    }
    let frac_str = std::str::from_utf8(&frac_digits).ok()?;
    let mut frac_val: i128 = frac_str.parse().ok()?;
    if round_up {
        frac_val += 1;
    }
    let abs_micro = int_val.checked_mul(MICRO_UNIT)?.checked_add(frac_val)?;
    let signed = if neg { -abs_micro } else { abs_micro };
    i64::try_from(signed).ok()
}

pub fn format_micro_amount(micro: i64, currency: &str) -> String {
    let neg = micro < 0;
    let abs = (micro as i128).abs();
    let whole = abs / MICRO_UNIT;
    let cents = ((abs % MICRO_UNIT) + 500) / 1000; // 3 decimal places for API cost accuracy
    let (whole, milli) = if cents >= 1000 {
        (whole + 1, 0)
    } else {
        (whole, cents)
    };
    let sym = match currency {
        "CNY" => "¥",
        "USD" => "$",
        _ => "",
    };
    let suffix = if sym.is_empty() {
        format!(" {currency}")
    } else {
        String::new()
    };
    let sign = if neg { "-" } else { "" };
    if milli % 10 == 0 {
        format!("{sign}{sym}{whole}.{:02}{suffix}", milli / 10)
    } else {
        format!("{sign}{sym}{whole}.{:03}{suffix}", milli)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PricingRule {
    pub id: String,
    pub provider: String,
    pub model_pattern: String,
    pub effective_from: String, // YYYY-MM-DD
    pub currency: String,       // USD / CNY
    pub input_micro_per_1m: i64,
    pub cache_read_micro_per_1m: i64,
    pub cache_write_micro_per_1m: i64,
    pub output_micro_per_1m: i64,
    pub source_label: String,
    pub is_custom: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CurrencyCostSummary {
    pub currency: String,
    pub api_real_micro: i64,
    pub api_real_formatted: String,
    pub subscription_equiv_micro: i64,
    pub subscription_equiv_formatted: String,
    pub estimated_tokens: i64,
    pub estimated_calls: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelCostRow {
    pub provider: String,
    pub provider_name: String,
    pub billing_kind: String, // "api_real" | "subscription_equiv"
    pub model: String,
    pub currency: Option<String>,
    pub cost_micro: Option<i64>,
    pub cost_formatted: Option<String>,
    pub tokens: i64,
    pub calls: i64,
    pub pricing_source: String,
    pub unestimated_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyCostPoint {
    pub date: String,
    pub currency: String,
    pub api_real_micro: i64,
    pub subscription_equiv_micro: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostReport {
    pub range_start: Option<String>,
    pub range_end: Option<String>,
    pub total_verified_tokens: i64,
    pub estimated_tokens: i64,
    pub unestimated_tokens: i64,
    pub coverage_pct: f64,
    pub currencies: Vec<CurrencyCostSummary>,
    pub models: Vec<ModelCostRow>,
    pub daily_trend: Vec<DailyCostPoint>,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetRule {
    pub id: String,
    pub name: String,
    pub scope_kind: String,  // "all" | "provider" | "project"
    pub scope_value: String, // "" | provider_id | project_key
    pub period_kind: String, // "day" | "month"
    pub metric_kind: String, // "tokens" | "cost_micro"
    pub currency: Option<String>,
    pub target_value: i64,
    pub warn_pct: i64, // e.g. 80
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetEvaluation {
    pub rule: BudgetRule,
    pub period_label: String,
    pub current_value: i64,
    pub current_formatted: String,
    pub target_formatted: String,
    pub ratio_pct: f64,
    pub status: String, // "ok" | "warning" | "exceeded"
    pub alert_dedup_key: String,
    #[serde(default)]
    pub alert_account_key: String,
    #[serde(default)]
    pub alert_already_delivered: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BalanceHistoryPoint {
    pub account_key: String,
    pub currency: String,
    pub observed_at: i64,
    pub topped_up_micro: i64,
    pub granted_micro: i64,
    pub total_micro: i64,
    pub topped_up_formatted: String,
    pub granted_formatted: String,
    pub total_formatted: String,
    pub net_change_micro: Option<i64>,
    pub net_change_formatted: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BalanceHistorySeries {
    pub account_key: String,
    pub currency: String,
    pub points: Vec<BalanceHistoryPoint>,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaPoint {
    pub observed_at: i64,
    pub remaining_pct: f64,
    pub reset_at: Option<i64>,
    pub segment_index: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaForecast {
    pub status: String, // "forecast_ready" | "insufficient_samples" | "reset_detected" | "no_burn" | "already_exhausted"
    pub sample_count: usize,
    pub burn_pct_per_hour_min: Option<f64>,
    pub burn_pct_per_hour_median: Option<f64>,
    pub burn_pct_per_hour_max: Option<f64>,
    pub exhaust_earliest_at: Option<i64>,
    pub exhaust_median_at: Option<i64>,
    pub exhaust_latest_at: Option<i64>,
    pub will_last_until_reset: Option<bool>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaCurveSeries {
    pub provider: String,
    pub account_key: String,
    pub pool_key: String,
    pub window_label: String,
    pub current_remaining_pct: Option<f64>,
    pub current_reset_at: Option<i64>,
    pub points: Vec<QuotaPoint>,
    pub forecast: QuotaForecast,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlertRuleRecord {
    pub id: String,
    pub provider: String,
    pub window_key: String, // "" or specific pool/window
    pub currency: String,   // "" or USD/CNY
    pub threshold_kind: String, // "remaining_pct_below" | "balance_below_micro" | "reset_lead_minutes"
    pub threshold_value: i64,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationLogEntry {
    pub id: i64,
    pub dedup_key: String,
    pub provider: String,
    pub account_key: String,
    pub rule_kind: String,
    pub title: String,
    pub body: String,
    pub created_at: i64,
    pub delivered: bool,
    pub suppressed_reason: Option<String>,
}

/// Built-in versioned reference pricing catalog (micro-currency per 1,000,000 tokens).
/// Rates are clearly marked as built-in reference prices and can be overridden per user.
pub fn builtin_pricing_rules() -> Vec<PricingRule> {
    vec![
        // DeepSeek official API (CNY) - pre-2025-09 & post-2025-09 V3.1/V3.2 unified pricing
        PricingRule {
            id: "builtin:deepseek-chat:2025-01-01".into(),
            provider: "deepseek".into(),
            model_pattern: "deepseek-chat".into(),
            effective_from: "2025-01-01".into(),
            currency: "CNY".into(),
            input_micro_per_1m: 2_000_000,
            cache_read_micro_per_1m: 500_000,
            cache_write_micro_per_1m: 2_000_000,
            output_micro_per_1m: 8_000_000,
            source_label: "内置参考价 (DeepSeek CNY 2025-01)".into(),
            is_custom: false,
        },
        PricingRule {
            id: "builtin:deepseek-chat:2025-09-05".into(),
            provider: "deepseek".into(),
            model_pattern: "deepseek-chat".into(),
            effective_from: "2025-09-05".into(),
            currency: "CNY".into(),
            input_micro_per_1m: 2_000_000,
            cache_read_micro_per_1m: 200_000,
            cache_write_micro_per_1m: 2_000_000,
            output_micro_per_1m: 3_000_000,
            source_label: "内置参考价 (DeepSeek CNY 2025-09)".into(),
            is_custom: false,
        },
        PricingRule {
            id: "builtin:deepseek-reasoner:2025-01-01".into(),
            provider: "deepseek".into(),
            model_pattern: "deepseek-reasoner".into(),
            effective_from: "2025-01-01".into(),
            currency: "CNY".into(),
            input_micro_per_1m: 4_000_000,
            cache_read_micro_per_1m: 1_000_000,
            cache_write_micro_per_1m: 4_000_000,
            output_micro_per_1m: 16_000_000,
            source_label: "内置参考价 (DeepSeek R1 CNY 2025-01)".into(),
            is_custom: false,
        },
        PricingRule {
            id: "builtin:deepseek-reasoner:2025-09-05".into(),
            provider: "deepseek".into(),
            model_pattern: "deepseek-reasoner".into(),
            effective_from: "2025-09-05".into(),
            currency: "CNY".into(),
            input_micro_per_1m: 2_000_000,
            cache_read_micro_per_1m: 200_000,
            cache_write_micro_per_1m: 2_000_000,
            output_micro_per_1m: 3_000_000,
            source_label: "内置参考价 (DeepSeek CNY 2025-09)".into(),
            is_custom: false,
        },
        // Claude Sonnet / Opus / Haiku (USD, subscription equiv)
        PricingRule {
            id: "builtin:claude-sonnet:2025-01-01".into(),
            provider: "claude".into(),
            model_pattern: "claude-sonnet*".into(),
            effective_from: "2025-01-01".into(),
            currency: "USD".into(),
            input_micro_per_1m: 3_000_000,
            cache_read_micro_per_1m: 300_000,
            cache_write_micro_per_1m: 3_750_000,
            output_micro_per_1m: 15_000_000,
            source_label: "内置参考价 (Claude Sonnet USD)".into(),
            is_custom: false,
        },
        PricingRule {
            id: "builtin:claude-opus:2025-01-01".into(),
            provider: "claude".into(),
            model_pattern: "claude-opus*".into(),
            effective_from: "2025-01-01".into(),
            currency: "USD".into(),
            input_micro_per_1m: 15_000_000,
            cache_read_micro_per_1m: 1_500_000,
            cache_write_micro_per_1m: 18_750_000,
            output_micro_per_1m: 75_000_000,
            source_label: "内置参考价 (Claude Opus USD)".into(),
            is_custom: false,
        },
        PricingRule {
            id: "builtin:claude-haiku:2025-01-01".into(),
            provider: "claude".into(),
            model_pattern: "claude-haiku*".into(),
            effective_from: "2025-01-01".into(),
            currency: "USD".into(),
            input_micro_per_1m: 800_000,
            cache_read_micro_per_1m: 80_000,
            cache_write_micro_per_1m: 1_000_000,
            output_micro_per_1m: 4_000_000,
            source_label: "内置参考价 (Claude Haiku USD)".into(),
            is_custom: false,
        },
        // OpenAI Codex / GPT-5 / o3 / o4-mini (USD, subscription equiv)
        PricingRule {
            id: "builtin:codex-gpt5:2025-01-01".into(),
            provider: "codex".into(),
            model_pattern: "gpt-5*".into(),
            effective_from: "2025-01-01".into(),
            currency: "USD".into(),
            input_micro_per_1m: 1_250_000,
            cache_read_micro_per_1m: 125_000,
            cache_write_micro_per_1m: 1_250_000,
            output_micro_per_1m: 10_000_000,
            source_label: "内置参考价 (OpenAI GPT-5 USD)".into(),
            is_custom: false,
        },
        PricingRule {
            id: "builtin:codex-o3:2025-01-01".into(),
            provider: "codex".into(),
            model_pattern: "o3*".into(),
            effective_from: "2025-01-01".into(),
            currency: "USD".into(),
            input_micro_per_1m: 2_000_000,
            cache_read_micro_per_1m: 500_000,
            cache_write_micro_per_1m: 2_000_000,
            output_micro_per_1m: 8_000_000,
            source_label: "内置参考价 (OpenAI o3 USD)".into(),
            is_custom: false,
        },
        // Gemini / Antigravity (USD, subscription equiv)
        PricingRule {
            id: "builtin:gemini-pro:2025-01-01".into(),
            provider: "antigravity".into(),
            model_pattern: "gemini*pro*".into(),
            effective_from: "2025-01-01".into(),
            currency: "USD".into(),
            input_micro_per_1m: 1_250_000,
            cache_read_micro_per_1m: 310_000,
            cache_write_micro_per_1m: 1_250_000,
            output_micro_per_1m: 10_000_000,
            source_label: "内置参考价 (Gemini Pro USD)".into(),
            is_custom: false,
        },
        PricingRule {
            id: "builtin:gemini-flash:2025-01-01".into(),
            provider: "antigravity".into(),
            model_pattern: "gemini*flash*".into(),
            effective_from: "2025-01-01".into(),
            currency: "USD".into(),
            input_micro_per_1m: 300_000,
            cache_read_micro_per_1m: 75_000,
            cache_write_micro_per_1m: 300_000,
            output_micro_per_1m: 2_500_000,
            source_label: "内置参考价 (Gemini Flash USD)".into(),
            is_custom: false,
        },
    ]
}

fn wildcard_matches(pattern: &str, text: &str) -> bool {
    let p = pattern.trim().to_ascii_lowercase();
    let t = text.trim().to_ascii_lowercase();
    if p.is_empty() || t.is_empty() {
        return false;
    }
    if p == "*" {
        return true;
    }
    if !p.contains('*') {
        return p == t;
    }
    let parts: Vec<&str> = p.split('*').collect();
    let mut pos = 0usize;
    for (idx, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if idx == 0 {
            if !t.starts_with(part) {
                return false;
            }
            pos = part.len();
        } else if idx == parts.len() - 1 {
            if !t[pos..].ends_with(part) {
                return false;
            }
            pos = t.len();
        } else if let Some(found) = t[pos..].find(part) {
            pos += found + part.len();
        } else {
            return false;
        }
    }
    true
}

pub fn list_pricing_rules(store: &Store) -> Result<Vec<PricingRule>> {
    let mut rules = builtin_pricing_rules();
    let db = store.connect()?;
    let mut stmt = db.prepare(
        "SELECT id, provider, model_pattern, effective_from, currency,
                input_micro_per_1m, cache_read_micro_per_1m, cache_write_micro_per_1m, output_micro_per_1m,
                source_label
         FROM pricing_rules ORDER BY effective_from DESC, id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(PricingRule {
            id: r.get(0)?,
            provider: r.get(1)?,
            model_pattern: r.get(2)?,
            effective_from: r.get(3)?,
            currency: r.get(4)?,
            input_micro_per_1m: r.get(5)?,
            cache_read_micro_per_1m: r.get(6)?,
            cache_write_micro_per_1m: r.get(7)?,
            output_micro_per_1m: r.get(8)?,
            source_label: r.get(9)?,
            is_custom: true,
        })
    })?;
    for row in rows {
        rules.push(row?);
    }
    Ok(rules)
}

pub fn upsert_pricing_rule(store: &Store, rule: &PricingRule) -> Result<()> {
    ensure!(!rule.id.trim().is_empty(), "价格规则 ID 不能为空");
    ensure!(!rule.model_pattern.trim().is_empty(), "模型匹配规则不能为空");
    NaiveDate::parse_from_str(&rule.effective_from, "%Y-%m-%d").context("生效日期格式应为 YYYY-MM-DD")?;
    ensure!(
        rule.input_micro_per_1m >= 0
            && rule.cache_read_micro_per_1m >= 0
            && rule.cache_write_micro_per_1m >= 0
            && rule.output_micro_per_1m >= 0,
        "单价不能为负数"
    );
    let db = store.connect()?;
    db.execute(
        "INSERT OR REPLACE INTO pricing_rules(
            id, provider, model_pattern, effective_from, currency,
            input_micro_per_1m, cache_read_micro_per_1m, cache_write_micro_per_1m, output_micro_per_1m,
            source_label
         ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![
            rule.id.trim(),
            rule.provider.trim(),
            rule.model_pattern.trim(),
            rule.effective_from.trim(),
            rule.currency.trim().to_ascii_uppercase(),
            rule.input_micro_per_1m,
            rule.cache_read_micro_per_1m,
            rule.cache_write_micro_per_1m,
            rule.output_micro_per_1m,
            if rule.source_label.trim().is_empty() {
                "用户自定义单价"
            } else {
                rule.source_label.trim()
            }
        ],
    )?;
    Ok(())
}

pub fn delete_pricing_rule(store: &Store, id: &str) -> Result<()> {
    let db = store.connect()?;
    db.execute("DELETE FROM pricing_rules WHERE id=?1", [id.trim()])?;
    Ok(())
}

fn select_rule<'a>(rules: &'a [PricingRule], provider: &str, model: &str, day_str: &str) -> Option<&'a PricingRule> {
    let mut best: Option<&PricingRule> = None;
    for r in rules {
        if !r.provider.is_empty() && r.provider != "*" && r.provider != provider {
            continue;
        }
        if r.effective_from.as_str() > day_str {
            continue;
        }
        if !wildcard_matches(&r.model_pattern, model) {
            continue;
        }
        let better = match best {
            None => true,
            Some(cur) => {
                // Custom rule beats built-in; exact pattern beats wildcard; later effective_from beats earlier
                let r_exact = !r.model_pattern.contains('*');
                let c_exact = !cur.model_pattern.contains('*');
                (r.is_custom, r.effective_from.as_str(), r_exact, r.model_pattern.len())
                    > (cur.is_custom, cur.effective_from.as_str(), c_exact, cur.model_pattern.len())
            }
        };
        if better {
            best = Some(r);
        }
    }
    best
}

fn calc_part_micro(tokens: i64, rate_micro_per_1m: i64) -> Option<i128> {
    if tokens < 0 || rate_micro_per_1m < 0 {
        return None;
    }
    let prod = (tokens as i128).checked_mul(rate_micro_per_1m as i128)?;
    // Half-up integer rounding in micro-units (1e-6 currency unit)
    Some((prod + 500_000) / 1_000_000)
}

fn billing_kind_for(provider: &str) -> &'static str {
    match provider {
        "deepseek" => "api_real",
        _ => "subscription_equiv",
    }
}

/// Source-aware input split rule shared by cost estimation and analytics:
/// - `codex` (OpenAI Responses API): `input_tokens` ALREADY includes `cache_read_tokens` (`cached_input_tokens`),
///   so billable regular input is `input.saturating_sub(cache_read)`.
/// - `claude` / `antigravity` / `deepseek` from DSH: `input_tokens` is strictly non-cached input (`cache_read` is additive).
/// - `deepseek` from manual API import: OpenAI Chat Completions includes `prompt_cache_hit_tokens` in `prompt_tokens`
///   (`input + output == tokens`), whereas Anthropic-compatible endpoints report additive `input_tokens`.
pub fn effective_non_cached_input(
    provider: &str,
    source_label: Option<&str>,
    tokens: i64,
    input: i64,
    cache_read: i64,
    cache_write: i64,
    output: i64,
) -> i64 {
    if cache_read <= 0 {
        return input.max(0);
    }
    match provider {
        "codex" => input.saturating_sub(cache_read).max(0),
        "deepseek" if source_label != Some("dsh") => {
            if input.saturating_add(cache_read).saturating_add(cache_write).saturating_add(output) == tokens {
                input.max(0)
            } else if input >= cache_read {
                input.saturating_sub(cache_read).max(0)
            } else {
                input.max(0)
            }
        }
        _ => input.max(0),
    }
}

pub fn query_cost_report(
    store: &Store,
    provider: Option<&str>,
    include_disabled: bool,
    range_start: Option<&str>,
    range_end: Option<&str>,
) -> Result<CostReport> {
    let rs = range_start
        .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").context("无效起始日期"))
        .transpose()?;
    let re = range_end
        .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").context("无效结束日期"))
        .transpose()?;
    query_cost_report_filtered_with_tz(store, provider, include_disabled, rs, re, None, &Local)
}

pub fn query_cost_report_with_tz<Tz: TimeZone>(
    store: &Store,
    provider: Option<&str>,
    include_disabled: bool,
    range_start: Option<NaiveDate>,
    range_end: Option<NaiveDate>,
    tz: &Tz,
) -> Result<CostReport> {
    query_cost_report_filtered_with_tz(store, provider, include_disabled, range_start, range_end, None, tz)
}

#[allow(clippy::too_many_arguments)]
pub fn query_cost_report_filtered_with_tz<Tz: TimeZone>(
    store: &Store,
    provider: Option<&str>,
    include_disabled: bool,
    range_start: Option<NaiveDate>,
    range_end: Option<NaiveDate>,
    filter_project: Option<&str>,
    tz: &Tz,
) -> Result<CostReport> {
    let prov_filter = provider.map(str::trim).filter(|s| !s.is_empty() && *s != "all" && *s != "enabled");
    let proj_filter = filter_project.map(str::trim).filter(|s| !s.is_empty());
    let effective_inc = prov_filter.is_some() || include_disabled;
    let rules = list_pricing_rules(store)?;
    let db = store.connect()?;

    let enabled_set: std::collections::HashSet<String> = {
        let raw: Option<String> = db
            .query_row("SELECT data FROM settings WHERE id=1", [], |r| r.get(0))
            .optional()?;
        raw.and_then(|s| serde_json::from_str::<crate::store::Settings>(&s).ok())
            .map(|s| s.enabled.into_iter().collect())
            .unwrap_or_default()
    };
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

    let mut total_verified_tokens: i64 = 0;
    let mut estimated_tokens: i64 = 0;
    let mut unestimated_tokens: i64 = 0;

    #[derive(Default)]
    struct CurAcc {
        api_real: i128,
        sub_equiv: i128,
        tokens: i64,
        calls: i64,
    }
    struct ModCostAcc {
        provider: String,
        billing_kind: String,
        model: String,
        currency: Option<String>,
        cost_micro: Option<i128>,
        tokens: i64,
        calls: i64,
        pricing_source: String,
        unestimated_reason: Option<String>,
    }

    let mut by_cur: BTreeMap<String, CurAcc> = BTreeMap::new();
    let mut by_mod: BTreeMap<(String, String, Option<String>, Option<String>), ModCostAcc> = BTreeMap::new();
    let mut daily: BTreeMap<(String, String), (i128, i128)> = BTreeMap::new();

    // Match colliding project basename keys (`{base}#{6hex}`) identically to `analytics.rs`!
    let mut base_to_raws: std::collections::HashMap<String, std::collections::BTreeSet<String>> =
        std::collections::HashMap::new();
    if proj_filter.is_some() {
        let mut p_stmt = db.prepare(
            "SELECT DISTINCT project FROM usage WHERE project IS NOT NULL AND TRIM(project) != ''",
        )?;
        for r in p_stmt.query_map([], |r| r.get::<_, String>(0))? {
            let raw = r?;
            let (base, _) = crate::analytics::mask_project_label(Some(&raw));
            base_to_raws
                .entry(base)
                .or_default()
                .insert(raw.trim().to_string());
        }
    }

    {
        let mut stmt = db.prepare(
            "SELECT provider, response, at, tokens, input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, model, source_label, project
             FROM usage
             WHERE complete=1 AND legacy=0 AND conflict=0 AND at>=?1 AND at<?2",
        )?;
        let rows = stmt.query_map(params![start_sec, end_sec], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, Option<i64>>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<String>>(9)?,
                r.get::<_, Option<String>>(10)?,
            ))
        })?;

        for row in rows {
            let (prov, resp, at, tokens, inp, cr, cw, out, model_opt, source_label, proj_opt) = row?;
            if let Some(pf) = prov_filter {
                if prov != pf {
                    continue;
                }
            } else if !effective_inc && !enabled_set.contains(&prov) {
                continue;
            }
            if prov_filter.is_none()
                && crate::history::should_skip_cross_client_row(&prov, &resp, 1, 0, &dedup)
            {
                continue;
            }
            if let Some(proj_f) = proj_filter {
                let (base, _) = crate::analytics::mask_project_label(proj_opt.as_deref());
                let pk = if base != "unknown" {
                    if let Some(raw_str) = proj_opt.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        if base_to_raws.get(&base).is_some_and(|set| set.len() > 1) {
                            let short = &crate::updater::sha256_hex(raw_str.as_bytes())[..6];
                            format!("{base}#{short}")
                        } else {
                            base
                        }
                    } else {
                        base
                    }
                } else {
                    base
                };
                if pk != proj_f {
                    continue;
                }
            }
            total_verified_tokens = total_verified_tokens.saturating_add(tokens);
            let day_str = tz
                .timestamp_opt(at, 0)
                .single()
                .map(|dt| dt.date_naive().format("%Y-%m-%d").to_string())
                .unwrap_or_else(|| "1970-01-01".into());
            let model = model_opt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("未知模型")
                .to_string();
            let bkind = billing_kind_for(&prov).to_string();

            let rule_opt = if model == "未知模型" {
                None
            } else {
                select_rule(&rules, &prov, &model, &day_str)
            };

            let (cost_micro_opt, cur_opt, src_label, reason_opt) = match rule_opt {
                None => (
                    None,
                    None,
                    "无匹配价目表".into(),
                    Some(if model == "未知模型" {
                        "记录缺少模型名称，无法估算".into()
                    } else {
                        "该模型暂无对应价目表，可手动配置单价".into()
                    }),
                ),
                Some(rule) => {
                    // Require at least input & output split (unless total == 0) so we never guess split ratios!
                    if tokens == 0 {
                        (Some(0i128), Some(rule.currency.clone()), rule.source_label.clone(), None)
                    } else if inp.is_none() || out.is_none() {
                        (
                            None,
                            Some(rule.currency.clone()),
                            rule.source_label.clone(),
                            Some("缺少输入/输出分项，不猜测比例".into()),
                        )
                    } else {
                        let raw_in = inp.unwrap_or(0);
                        let cr_val = cr.unwrap_or(0);
                        let cw_val = cw.unwrap_or(0);
                        let o_val = out.unwrap_or(0);
                        let billable_in = effective_non_cached_input(
                            &prov,
                            source_label.as_deref(),
                            tokens,
                            raw_in,
                            cr_val,
                            cw_val,
                            o_val,
                        );
                        let c_i = calc_part_micro(billable_in, rule.input_micro_per_1m).unwrap_or(0);
                        let c_cr = calc_part_micro(cr_val, rule.cache_read_micro_per_1m).unwrap_or(0);
                        let c_cw = calc_part_micro(cw_val, rule.cache_write_micro_per_1m).unwrap_or(0);
                        let c_o = calc_part_micro(o_val, rule.output_micro_per_1m).unwrap_or(0);
                        let sum = c_i + c_cr + c_cw + c_o;
                        (Some(sum), Some(rule.currency.clone()), rule.source_label.clone(), None)
                    }
                }
            };

            if let (Some(c_micro), Some(cur)) = (cost_micro_opt, cur_opt.clone()) {
                estimated_tokens = estimated_tokens.saturating_add(tokens);
                let ca = by_cur.entry(cur.clone()).or_default();
                ca.tokens = ca.tokens.saturating_add(tokens);
                ca.calls += 1;
                let d_entry = daily.entry((day_str, cur)).or_insert((0, 0));
                if bkind == "api_real" {
                    ca.api_real += c_micro;
                    d_entry.0 += c_micro;
                } else {
                    ca.sub_equiv += c_micro;
                    d_entry.1 += c_micro;
                }
            } else {
                unestimated_tokens = unestimated_tokens.saturating_add(tokens);
            }

            let mkey = (prov.clone(), model.clone(), cur_opt.clone(), reason_opt.clone());
            by_mod
                .entry(mkey)
                .and_modify(|e| {
                    e.tokens = e.tokens.saturating_add(tokens);
                    e.calls += 1;
                    if let (Some(cur_m), Some(add_m)) = (e.cost_micro, cost_micro_opt) {
                        e.cost_micro = Some(cur_m + add_m);
                    }
                })
                .or_insert_with(|| ModCostAcc {
                    provider: prov,
                    billing_kind: bkind,
                    model,
                    currency: cur_opt,
                    cost_micro: cost_micro_opt,
                    tokens,
                    calls: 1,
                    pricing_source: src_label,
                    unestimated_reason: reason_opt,
                });
        }
    }

    let coverage_pct = if total_verified_tokens > 0 {
        ((estimated_tokens as f64 / total_verified_tokens as f64) * 10000.0).round() / 100.0
    } else {
        100.0
    };

    let currencies = by_cur
        .into_iter()
        .map(|(currency, a)| {
            let api = i64::try_from(a.api_real).unwrap_or(i64::MAX);
            let sub = i64::try_from(a.sub_equiv).unwrap_or(i64::MAX);
            CurrencyCostSummary {
                api_real_formatted: format_micro_amount(api, &currency),
                subscription_equiv_formatted: format_micro_amount(sub, &currency),
                currency,
                api_real_micro: api,
                subscription_equiv_micro: sub,
                estimated_tokens: a.tokens,
                estimated_calls: a.calls,
            }
        })
        .collect();

    let mut models: Vec<ModelCostRow> = by_mod
        .into_iter()
        .map(|(_, m)| {
            let (pname, _) = provider_meta(&m.provider);
            let cm = m.cost_micro.map(|v| i64::try_from(v).unwrap_or(i64::MAX));
            let fmt = match (cm, m.currency.as_deref()) {
                (Some(v), Some(cur)) => Some(format_micro_amount(v, cur)),
                _ => None,
            };
            ModelCostRow {
                provider: m.provider,
                provider_name: pname,
                billing_kind: m.billing_kind,
                model: m.model,
                currency: m.currency,
                cost_micro: cm,
                cost_formatted: fmt,
                tokens: m.tokens,
                calls: m.calls,
                pricing_source: m.pricing_source,
                unestimated_reason: m.unestimated_reason,
            }
        })
        .collect();
    models.sort_by(|a, b| {
        b.cost_micro
            .unwrap_or(-1)
            .cmp(&a.cost_micro.unwrap_or(-1))
            .then_with(|| b.tokens.cmp(&a.tokens))
    });

    let daily_trend = daily
        .into_iter()
        .map(|((date, currency), (api, sub))| DailyCostPoint {
            date,
            currency,
            api_real_micro: i64::try_from(api).unwrap_or(i64::MAX),
            subscription_equiv_micro: i64::try_from(sub).unwrap_or(i64::MAX),
        })
        .collect();

    Ok(CostReport {
        range_start: range_start.map(|d| d.format("%Y-%m-%d").to_string()),
        range_end: range_end.map(|d| d.format("%Y-%m-%d").to_string()),
        total_verified_tokens,
        estimated_tokens,
        unestimated_tokens,
        coverage_pct,
        currencies,
        models,
        daily_trend,
        note: "订阅平台（Codex / Claude / Antigravity）费用为「等效 API 估算」，与真实 API 账单分开展示且永不相加；未知模型或缺少分项的记录留空不猜测。".into(),
    })
}

// ---------------------------------------------------------------------------
// Item 25: Budgets CRUD & Evaluation
// ---------------------------------------------------------------------------

pub fn upsert_budget(store: &Store, rule: &BudgetRule) -> Result<()> {
    ensure!(!rule.id.trim().is_empty(), "预算 ID 不能为空");
    ensure!(!rule.name.trim().is_empty(), "预算名称不能为空");
    ensure!(rule.target_value > 0, "预算目标必须大于 0");
    ensure!(
        matches!(rule.scope_kind.as_str(), "all" | "provider" | "project"),
        "无效预算范围"
    );
    ensure!(matches!(rule.period_kind.as_str(), "day" | "month"), "无效预算周期");
    ensure!(
        matches!(rule.metric_kind.as_str(), "tokens" | "cost_micro"),
        "无效预算指标"
    );
    let now = chrono::Utc::now().timestamp();
    let db = store.connect()?;
    db.execute(
        "INSERT OR REPLACE INTO budgets(
            id, name, scope_kind, scope_value, period_kind, metric_kind, currency, target_value, warn_pct, enabled, created_at
         ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        params![
            rule.id.trim(),
            rule.name.trim(),
            rule.scope_kind,
            rule.scope_value.trim(),
            rule.period_kind,
            rule.metric_kind,
            rule.currency.as_deref().map(|s| s.trim().to_ascii_uppercase()),
            rule.target_value,
            rule.warn_pct.clamp(1, 100),
            i64::from(rule.enabled),
            now,
        ],
    )?;
    Ok(())
}

pub fn delete_budget(store: &Store, id: &str) -> Result<()> {
    let db = store.connect()?;
    db.execute("DELETE FROM budgets WHERE id=?1", [id.trim()])?;
    Ok(())
}

pub fn list_budgets(store: &Store) -> Result<Vec<BudgetRule>> {
    let db = store.connect()?;
    let mut stmt = db.prepare(
        "SELECT id, name, scope_kind, scope_value, period_kind, metric_kind, currency, target_value, warn_pct, enabled
         FROM budgets ORDER BY created_at ASC, id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(BudgetRule {
            id: r.get(0)?,
            name: r.get(1)?,
            scope_kind: r.get(2)?,
            scope_value: r.get(3)?,
            period_kind: r.get(4)?,
            metric_kind: r.get(5)?,
            currency: r.get(6)?,
            target_value: r.get(7)?,
            warn_pct: r.get(8)?,
            enabled: r.get::<_, i64>(9)? != 0,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn evaluate_budgets(store: &Store) -> Result<Vec<BudgetEvaluation>> {
    let today = Local::now().date_naive();
    evaluate_budgets_on(store, today, &Local)
}

pub fn evaluate_budgets_on<Tz: TimeZone>(
    store: &Store,
    today: NaiveDate,
    tz: &Tz,
) -> Result<Vec<BudgetEvaluation>> {
    let rules = list_budgets(store)?;
    let month_start = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap();
    let mut out = Vec::new();
    for rule in rules {
        let (rs, re, period_label, period_key) = if rule.period_kind == "day" {
            (
                today,
                today,
                format!("今日 ({})", today.format("%Y-%m-%d")),
                today.format("%Y-%m-%d").to_string(),
            )
        } else {
            (
                month_start,
                today,
                format!("本月 ({} 至 {})", month_start.format("%m-%d"), today.format("%m-%d")),
                today.format("%Y-%m").to_string(),
            )
        };
        let prov_filter = if rule.scope_kind == "provider" && !rule.scope_value.is_empty() {
            Some(rule.scope_value.as_str())
        } else {
            None
        };
        let proj_filter = if rule.scope_kind == "project" && !rule.scope_value.is_empty() {
            Some(rule.scope_value.as_str())
        } else {
            None
        };

        let (current_value, cur_fmt, tgt_fmt) = if rule.metric_kind == "tokens" {
            let rep = crate::analytics::query_analytics_with_tz(
                store,
                prov_filter,
                false,
                Some(rs),
                Some(re),
                None,
                proj_filter,
                tz,
                Some(1),
            )?;
            let v = rep.total_verified_tokens;
            (v, format!("{v} Token"), format!("{} Token", rule.target_value))
        } else {
            let cur = rule.currency.as_deref().unwrap_or("USD");
            let rep = query_cost_report_filtered_with_tz(
                store,
                prov_filter,
                false,
                Some(rs),
                Some(re),
                proj_filter,
                tz,
            )?;
            let sum = rep
                .currencies
                .iter()
                .find(|c| c.currency == cur)
                .map(|c| {
                    // API real budget compares against API real; subscription budget compares against subscription equiv.
                    if prov_filter == Some("deepseek") {
                        c.api_real_micro
                    } else if prov_filter.is_some() {
                        c.subscription_equiv_micro
                    } else if c.api_real_micro > 0 && c.subscription_equiv_micro == 0 {
                        c.api_real_micro
                    } else if c.subscription_equiv_micro > 0 && c.api_real_micro == 0 {
                        c.subscription_equiv_micro
                    } else {
                        // When both exist under the same currency, compare against API real first if CNY else equiv
                        if cur == "CNY" { c.api_real_micro } else { c.subscription_equiv_micro }
                    }
                })
                .unwrap_or(0);
            (
                sum,
                format_micro_amount(sum, cur),
                format_micro_amount(rule.target_value, cur),
            )
        };

        let ratio_pct = if rule.target_value > 0 {
            ((current_value as f64 / rule.target_value as f64) * 10000.0).round() / 100.0
        } else {
            0.0
        };
        let status = if current_value >= rule.target_value {
            "exceeded"
        } else if ratio_pct >= rule.warn_pct as f64 {
            "warning"
        } else {
            "ok"
        };
        let alert_dedup_key = format!("budget:{}:{}:{}", rule.id, period_key, status);
        let alert_account_key = if rule.scope_value.trim().is_empty() {
            "all".to_string()
        } else {
            rule.scope_value.trim().to_string()
        };
        out.push(BudgetEvaluation {
            rule,
            period_label,
            current_value,
            current_formatted: cur_fmt,
            target_formatted: tgt_fmt,
            ratio_pct,
            status: status.into(),
            alert_dedup_key,
            alert_account_key,
            alert_already_delivered: false,
        });
    }
    // Batch-resolve persistent delivered state directly against the FULL indexed `notification_log`
    // table (independent of any UI pagination limit). Propagates DB errors rather than assuming unsent.
    if !out.is_empty() {
        let db = store.connect()?;
        let mut stmt = db.prepare(
            "SELECT 1 FROM notification_log
             WHERE dedup_key=?1 AND account_key=?2 AND delivered=1
             LIMIT 1",
        )?;
        for ev in &mut out {
            if ev.rule.enabled && (ev.status == "warning" || ev.status == "exceeded") {
                let delivered: Option<i64> = stmt
                    .query_row(params![&ev.alert_dedup_key, &ev.alert_account_key], |r| {
                        r.get(0)
                    })
                    .optional()?;
                ev.alert_already_delivered = delivered.is_some();
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Item 26: DeepSeek Balance History
// ---------------------------------------------------------------------------

pub(crate) fn record_balance_history_tx(
    tx: &rusqlite::Transaction<'_>,
    account_key: &str,
    balances: &[BalanceInfo],
    observed_at: i64,
    source: &str,
) -> Result<()> {
    for b in balances {
        let Some(total) = parse_decimal_to_micro(&b.total_balance) else {
            continue;
        };
        let topped = parse_decimal_to_micro(&b.topped_up_balance).unwrap_or(0);
        let granted = parse_decimal_to_micro(&b.granted_balance).unwrap_or(0);
        let cur = b.currency.trim().to_ascii_uppercase();
        if cur.is_empty() {
            continue;
        }
        // Avoid duplicate identical consecutive observation at same timestamp
        let dup: Option<(i64, i64, i64, i64)> = tx
            .query_row(
                "SELECT observed_at, topped_up_micro, granted_micro, total_micro
                 FROM balance_history
                 WHERE account_key=?1 AND currency=?2
                 ORDER BY observed_at DESC, id DESC LIMIT 1",
                params![account_key, cur],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        if let Some((prev_at, pt, pg, ptot)) = dup {
            if prev_at == observed_at && pt == topped && pg == granted && ptot == total {
                continue;
            }
        }
        tx.execute(
            "INSERT INTO balance_history(account_key, currency, topped_up_micro, granted_micro, total_micro, observed_at, source)
             VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![account_key, cur, topped, granted, total, observed_at, source],
        )?;
    }
    Ok(())
}

pub fn query_balance_history(
    store: &Store,
    account_key: Option<&str>,
) -> Result<Vec<BalanceHistorySeries>> {
    let db = store.connect()?;
    let mut grouped: BTreeMap<(String, String), Vec<BalanceHistoryPoint>> = BTreeMap::new();
    let mut stmt = db.prepare(
        "SELECT account_key, currency, observed_at, topped_up_micro, granted_micro, total_micro, source
         FROM balance_history
         ORDER BY account_key ASC, currency ASC, observed_at ASC, id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, String>(6)?,
        ))
    })?;
    for row in rows {
        let (acc, cur, at, topped, granted, total, src) = row?;
        if let Some(filter) = account_key.filter(|s| !s.trim().is_empty()) {
            if acc != filter {
                continue;
            }
        }
        let entry = grouped.entry((acc.clone(), cur.clone())).or_default();
        let net_change = entry.last().map(|prev| total - prev.total_micro);
        entry.push(BalanceHistoryPoint {
            account_key: acc,
            currency: cur.clone(),
            observed_at: at,
            topped_up_micro: topped,
            granted_micro: granted,
            total_micro: total,
            topped_up_formatted: format_micro_amount(topped, &cur),
            granted_formatted: format_micro_amount(granted, &cur),
            total_formatted: format_micro_amount(total, &cur),
            net_change_micro: net_change,
            net_change_formatted: net_change.map(|d| {
                let s = format_micro_amount(d, &cur);
                if d > 0 { format!("+{s}") } else { s }
            }),
            source: src,
        });
    }
    Ok(grouped
        .into_iter()
        .map(|((account_key, currency), points)| BalanceHistorySeries {
            account_key,
            currency,
            points,
            note: "余额下降仅记作「净变化」（含充值/赠金变动），缺少账单明细时不认定为某一特定项目的消费。".into(),
        })
        .collect())
}

// ---------------------------------------------------------------------------
// Items 27 & 28: Quota Observations Curve & Honest Exhaustion Forecast
// ---------------------------------------------------------------------------

pub(crate) fn record_quota_observations_tx(
    tx: &rusqlite::Transaction<'_>,
    provider: &str,
    account_key: &str,
    windows: &[Window],
    observed_at: i64,
    source_kind: &str,
) -> Result<()> {
    // Only online/live observations create curve points; cached/fallback reads NEVER pollute curves!
    if source_kind != "live_query" {
        return Ok(());
    }
    for w in windows {
        let rem_pct = match w.remaining_percent {
            Some(p) if p.is_finite() => Some(p.clamp(0.0, 100.0)),
            _ if w.used.is_finite() && !w.disabled && w.remaining_amount.is_none() => {
                Some((100.0 - w.used).clamp(0.0, 100.0))
            }
            _ => None,
        };
        let Some(rem) = rem_pct else {
            continue;
        };
        let pool_key = if w.pool.trim().is_empty() {
            w.label.as_deref().unwrap_or("default").trim().to_string()
        } else {
            w.pool.trim().to_string()
        };
        let window_label = w
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| {
                w.minutes
                    .map(|m| {
                        if m >= 1440 {
                            format!("{} 天窗口", m / 1440)
                        } else if m >= 60 {
                            format!("{} 小时窗口", m / 60)
                        } else {
                            format!("{m} 分钟窗口")
                        }
                    })
                    .unwrap_or_else(|| pool_key.clone())
            });

        // Deduplicate identical timestamp observations for the same pool
        let exists: Option<i64> = tx
            .query_row(
                "SELECT id FROM quota_observations
                 WHERE provider=?1 AND account_key=?2 AND pool_key=?3 AND observed_at=?4 LIMIT 1",
                params![provider, account_key, pool_key, observed_at],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            continue;
        }
        tx.execute(
            "INSERT INTO quota_observations(provider, account_key, pool_key, window_label, remaining_pct, reset_at, observed_at, source_kind)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![provider, account_key, pool_key, window_label, rem, w.reset, observed_at, source_kind],
        )?;
    }
    Ok(())
}

pub fn query_quota_curves(
    store: &Store,
    provider: Option<&str>,
    account_key: Option<&str>,
) -> Result<Vec<QuotaCurveSeries>> {
    let db = store.connect()?;
    type Key = (String, String, String);
    let mut grouped: BTreeMap<Key, (String, Vec<(i64, f64, Option<i64>)>)> = BTreeMap::new();
    let mut stmt = db.prepare(
        "SELECT provider, account_key, pool_key, window_label, observed_at, remaining_pct, reset_at
         FROM quota_observations
         ORDER BY provider ASC, account_key ASC, pool_key ASC, observed_at ASC, id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, f64>(5)?,
            r.get::<_, Option<i64>>(6)?,
        ))
    })?;
    for row in rows {
        let (prov, acc, pool, label, at, rem, reset) = row?;
        if let Some(pf) = provider.filter(|s| !s.trim().is_empty()) {
            if prov != pf {
                continue;
            }
        }
        if let Some(af) = account_key.filter(|s| !s.trim().is_empty()) {
            if acc != af {
                continue;
            }
        }
        let entry = grouped.entry((prov, acc, pool)).or_insert_with(|| (label.clone(), Vec::new()));
        entry.0 = label;
        entry.1.push((at, rem, reset));
    }

    let mut result = Vec::new();
    for ((prov, acc, pool), (label, raw_pts)) in grouped {
        let mut points: Vec<QuotaPoint> = Vec::with_capacity(raw_pts.len());
        let mut seg: i64 = 0;
        let mut prev: Option<(i64, f64, Option<i64>)> = None;
        for (at, rem, reset) in raw_pts {
            if let Some((_, p_rem, p_reset)) = prev {
                let reset_jumped = match (p_reset, reset) {
                    (Some(a), Some(b)) => (b - a).abs() > 120,
                    _ => false,
                };
                let replenished = rem > p_rem + 1.0;
                if reset_jumped || replenished {
                    seg += 1;
                }
            }
            points.push(QuotaPoint {
                observed_at: at,
                remaining_pct: rem,
                reset_at: reset,
                segment_index: seg,
            });
            prev = Some((at, rem, reset));
        }

        let current_rem = points.last().map(|p| p.remaining_pct);
        let current_reset = points.last().and_then(|p| p.reset_at);
        let active_seg_pts: Vec<&QuotaPoint> = points.iter().filter(|p| p.segment_index == seg).collect();
        let forecast = compute_quota_forecast(&active_seg_pts, seg > 0);
        result.push(QuotaCurveSeries {
            provider: prov,
            account_key: acc,
            pool_key: pool,
            window_label: label,
            current_remaining_pct: current_rem,
            current_reset_at: current_reset,
            points,
            forecast,
        });
    }
    Ok(result)
}

fn compute_quota_forecast(seg_pts: &[&QuotaPoint], had_prior_reset: bool) -> QuotaForecast {
    let n = seg_pts.len();
    if let Some(last) = seg_pts.last() {
        if last.remaining_pct <= 0.01 {
            return QuotaForecast {
                status: "already_exhausted".into(),
                sample_count: n,
                burn_pct_per_hour_min: None,
                burn_pct_per_hour_median: None,
                burn_pct_per_hour_max: None,
                exhaust_earliest_at: Some(last.observed_at),
                exhaust_median_at: Some(last.observed_at),
                exhaust_latest_at: Some(last.observed_at),
                will_last_until_reset: Some(false),
                summary: "当前额度已耗尽，等待窗口重置".into(),
            };
        }
    }
    if n < 3 {
        let status = if had_prior_reset {
            "reset_detected"
        } else {
            "insufficient_samples"
        };
        return QuotaForecast {
            status: status.into(),
            sample_count: n,
            burn_pct_per_hour_min: None,
            burn_pct_per_hour_median: None,
            burn_pct_per_hour_max: None,
            exhaust_earliest_at: None,
            exhaust_median_at: None,
            exhaust_latest_at: None,
            will_last_until_reset: None,
            summary: if had_prior_reset {
                format!("检测到窗口重置，新周期已采集 {n}/3 个在线样本，暂不预测")
            } else {
                format!("当前窗口有效在线样本不足（{n}/3），暂不预测耗尽时间")
            },
        };
    }

    let first = seg_pts.first().unwrap();
    let last = seg_pts.last().unwrap();
    let total_dt_secs = last.observed_at - first.observed_at;
    let total_drop = first.remaining_pct - last.remaining_pct;
    if total_dt_secs < 60 || total_drop <= 0.05 {
        return QuotaForecast {
            status: "no_burn".into(),
            sample_count: n,
            burn_pct_per_hour_min: None,
            burn_pct_per_hour_median: None,
            burn_pct_per_hour_max: None,
            exhaust_earliest_at: None,
            exhaust_median_at: None,
            exhaust_latest_at: None,
            will_last_until_reset: Some(true),
            summary: "近期无明显消耗下降，当前无需担心提前耗尽".into(),
        };
    }

    let mut rates: Vec<f64> = Vec::new();
    for pair in seg_pts.windows(2) {
        let dt = (pair[1].observed_at - pair[0].observed_at) as f64;
        let drop = pair[0].remaining_pct - pair[1].remaining_pct;
        if dt >= 30.0 && drop > 0.0 {
            rates.push((drop / dt) * 3600.0);
        }
    }
    let overall_rate = (total_drop / total_dt_secs as f64) * 3600.0;
    if rates.is_empty() {
        rates.push(overall_rate);
    }
    rates.sort_by(|a, b| a.total_cmp(b));
    let min_rate = rates[0].min(overall_rate);
    let max_rate = rates[rates.len() - 1].max(overall_rate);
    let med_rate = rates[rates.len() / 2];

    let secs_for = |rate_per_hour: f64| -> i64 {
        if rate_per_hour <= 1e-6 {
            return i64::MAX / 4;
        }
        ((last.remaining_pct / rate_per_hour) * 3600.0).round() as i64
    };
    let earliest = last.observed_at.saturating_add(secs_for(max_rate));
    let median = last.observed_at.saturating_add(secs_for(med_rate));
    let latest = last.observed_at.saturating_add(secs_for(min_rate));
    let will_last = last.reset_at.map(|r| median >= r);
    let summary = match (will_last, last.reset_at) {
        (Some(true), _) => format!(
            "按当前速率 ({:.1}%–{:.1}%/小时)，预计可撑到重置（仅基于在线观测点）",
            min_rate, max_rate
        ),
        (Some(false), _) => format!(
            "按当前速率 ({:.1}%–{:.1}%/小时)，可能在重置前耗尽（参考区间）",
            min_rate, max_rate
        ),
        (None, _) => format!(
            "按当前速率 ({:.1}%–{:.1}%/小时) 估算参考耗尽区间（缺少重置时间）",
            min_rate, max_rate
        ),
    };

    QuotaForecast {
        status: "forecast_ready".into(),
        sample_count: n,
        burn_pct_per_hour_min: Some((min_rate * 100.0).round() / 100.0),
        burn_pct_per_hour_median: Some((med_rate * 100.0).round() / 100.0),
        burn_pct_per_hour_max: Some((max_rate * 100.0).round() / 100.0),
        exhaust_earliest_at: Some(earliest),
        exhaust_median_at: Some(median),
        exhaust_latest_at: Some(latest),
        will_last_until_reset: will_last,
        summary,
    }
}

// ---------------------------------------------------------------------------
// Item 31: Fine-Grained Alert Rules & Notification History Log
// ---------------------------------------------------------------------------

pub fn list_alert_rules(store: &Store) -> Result<Vec<AlertRuleRecord>> {
    let db = store.connect()?;
    let mut stmt = db.prepare(
        "SELECT id, provider, window_key, currency, threshold_kind, threshold_value, enabled
         FROM alert_rules ORDER BY provider ASC, id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(AlertRuleRecord {
            id: r.get(0)?,
            provider: r.get(1)?,
            window_key: r.get(2)?,
            currency: r.get(3)?,
            threshold_kind: r.get(4)?,
            threshold_value: r.get(5)?,
            enabled: r.get::<_, i64>(6)? != 0,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn upsert_alert_rule(store: &Store, rule: &AlertRuleRecord) -> Result<()> {
    ensure!(!rule.id.trim().is_empty(), "提醒规则 ID 不能为空");
    ensure!(rule.threshold_value >= 0, "阈值不能为负数");
    let db = store.connect()?;
    db.execute(
        "INSERT OR REPLACE INTO alert_rules(id, provider, window_key, currency, threshold_kind, threshold_value, enabled)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![
            rule.id.trim(),
            rule.provider.trim(),
            rule.window_key.trim(),
            rule.currency.trim().to_ascii_uppercase(),
            rule.threshold_kind.trim(),
            rule.threshold_value,
            i64::from(rule.enabled),
        ],
    )?;
    Ok(())
}

pub fn delete_alert_rule(store: &Store, id: &str) -> Result<()> {
    let db = store.connect()?;
    db.execute("DELETE FROM alert_rules WHERE id=?1", [id.trim()])?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn record_notification_log(
    store: &Store,
    dedup_key: &str,
    provider: &str,
    account_key: &str,
    rule_kind: &str,
    title: &str,
    body: &str,
    delivered: bool,
    suppressed_reason: Option<&str>,
) -> Result<bool> {
    let mut db = store.connect()?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let now = chrono::Utc::now().timestamp();
    // Atomically deduplicate identical (dedup_key, account_key, delivered=1) within the same window;
    // failed deliveries (`delivered=false`) are logged for audit without blocking future success!
    if !dedup_key.is_empty() && delivered {
        let already: Option<i64> = tx
            .query_row(
                "SELECT id FROM notification_log WHERE dedup_key=?1 AND account_key=?2 AND delivered=1 LIMIT 1",
                params![dedup_key, account_key],
                |r| r.get(0),
            )
            .optional()?;
        if already.is_some() {
            return Ok(false);
        }
    }
    tx.execute(
        "INSERT INTO notification_log(dedup_key, provider, account_key, rule_kind, title, body, created_at, delivered, suppressed_reason)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![
            dedup_key,
            provider,
            account_key,
            rule_kind,
            title,
            body,
            now,
            i64::from(delivered),
            suppressed_reason,
        ],
    )?;
    tx.commit()?;
    Ok(true)
}

/// Batch persistent lookup of `(dedup_key, account_key)` pairs that already have a
/// `delivered=1` record in SQLite `notification_log` (independent of any UI list pagination limit).
pub fn check_delivered_notifications(
    store: &Store,
    keys: &[(String, String)],
) -> Result<Vec<(String, String)>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let db = store.connect()?;
    let mut stmt = db.prepare(
        "SELECT 1 FROM notification_log
         WHERE dedup_key=?1 AND account_key=?2 AND delivered=1
         LIMIT 1",
    )?;
    let mut delivered = Vec::new();
    for (dk, ak) in keys {
        if dk.trim().is_empty() {
            continue;
        }
        let exists: Option<i64> = stmt
            .query_row(params![dk, ak], |r| r.get(0))
            .optional()?;
        if exists.is_some() {
            delivered.push((dk.clone(), ak.clone()));
        }
    }
    Ok(delivered)
}

pub fn list_notification_log(store: &Store, limit: Option<u32>) -> Result<Vec<NotificationLogEntry>> {
    let db = store.connect()?;
    let lim = i64::from(limit.unwrap_or(50).clamp(1, 200));
    let mut stmt = db.prepare(
        "SELECT id, dedup_key, provider, account_key, rule_kind, title, body, created_at, delivered, suppressed_reason
         FROM notification_log ORDER BY created_at DESC, id DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map([lim], |r| {
        Ok(NotificationLogEntry {
            id: r.get(0)?,
            dedup_key: r.get(1)?,
            provider: r.get(2)?,
            account_key: r.get(3)?,
            rule_kind: r.get(4)?,
            title: r.get(5)?,
            body: r.get(6)?,
            created_at: r.get(7)?,
            delivered: r.get::<_, i64>(8)? != 0,
            suppressed_reason: r.get(9)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::Agent;
    use crate::quota::Quota;
    use chrono::FixedOffset;
    use tempfile::tempdir;

    #[test]
    fn phase4_cost_pricing_versions_splits_budgets_balance_and_quota_forecast() -> Result<()> {
        let dir = tempdir()?;
        let store = Store::open(&dir.path().join("p4.sqlite"))?;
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

        let tz = FixedOffset::east_opt(8 * 3600).unwrap();
        let d_old = chrono::DateTime::parse_from_rfc3339("2025-08-10T10:00:00+08:00")?.timestamp();
        let d_new = chrono::DateTime::parse_from_rfc3339("2025-10-10T10:00:00+08:00")?.timestamp();
        {
            let con = store.connect()?;
            // 1) DeepSeek before 2025-09-05 price cut: 1M output = 8 CNY (8_000_000 micro)
            con.execute(
                "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy,input_tokens,cache_read_tokens,cache_write_tokens,output_tokens,model)
                 VALUES('deepseek','s1','r-old',?1,1000000,1,0,0,0,0,1000000,'deepseek-chat')",
                params![d_old],
            )?;
            // 2) DeepSeek after 2025-09-05 price cut: 1M output = 3 CNY (3_000_000 micro)
            con.execute(
                "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy,input_tokens,cache_read_tokens,cache_write_tokens,output_tokens,model)
                 VALUES('deepseek','s2','r-new',?1,1000000,1,0,0,0,0,1000000,'deepseek-chat')",
                params![d_new],
            )?;
            // 3) Claude subscription equiv (USD): 1M input ($3) + 1M output ($15) = $18 (18_000_000 micro USD)
            con.execute(
                "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy,input_tokens,cache_read_tokens,cache_write_tokens,output_tokens,model)
                 VALUES('claude','s3','c1',?1,2000000,1,0,1000000,0,0,1000000,'claude-sonnet-4')",
                params![d_new],
            )?;
            // 4) Unknown model -> must remain unestimated (NOT $0!)
            con.execute(
                "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy,input_tokens,output_tokens,model)
                 VALUES('codex','s4','u1',?1,500000,1,0,250000,250000,'mystery-model-x')",
                params![d_new],
            )?;
            // 5) Missing splits -> must remain unestimated (never guesses input/output ratio!)
            con.execute(
                "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy,model)
                 VALUES('deepseek','s5','ns1',?1,500000,1,0,'deepseek-chat')",
                params![d_new],
            )?;
        }

        let report = query_cost_report_with_tz(&store, None, false, None, None, &tz)?;
        assert_eq!(report.total_verified_tokens, 5_000_000);
        assert_eq!(report.estimated_tokens, 4_000_000);
        assert_eq!(report.unestimated_tokens, 1_000_000);
        assert_eq!(report.coverage_pct, 80.0);

        // Multi-currency strictly separated & subscription equiv NEVER summed with real API bills
        let cny = report.currencies.iter().find(|c| c.currency == "CNY").unwrap();
        assert_eq!(cny.api_real_micro, 11_000_000); // 8 + 3 = 11 CNY exact!
        assert_eq!(cny.subscription_equiv_micro, 0);
        let usd = report.currencies.iter().find(|c| c.currency == "USD").unwrap();
        assert_eq!(usd.api_real_micro, 0);
        assert_eq!(usd.subscription_equiv_micro, 18_000_000); // $18 exact!

        // Budget evaluation (Item 25)
        upsert_budget(
            &store,
            &BudgetRule {
                id: "b-ds-month".into(),
                name: "DeepSeek 月预算".into(),
                scope_kind: "provider".into(),
                scope_value: "deepseek".into(),
                period_kind: "month".into(),
                metric_kind: "cost_micro".into(),
                currency: Some("CNY".into()),
                target_value: 3_500_000, // 3.5 CNY
                warn_pct: 80,
                enabled: true,
            },
        )?;
        let evals = evaluate_budgets_on(&store, NaiveDate::from_ymd_opt(2025, 10, 15).unwrap(), &tz)?;
        assert_eq!(evals.len(), 1);
        assert_eq!(evals[0].current_value, 3_000_000);
        assert_eq!(evals[0].status, "warning"); // 3.0 / 3.5 = 85.71% >= 80%

        // DeepSeek Balance History (Item 26) via Store::merge_quota_for with key switch isolation
        let q1 = Quota {
            provider: "deepseek".into(),
            account_id: Some("key-A".into()),
            account: "DeepSeek A".into(),
            plan: None,
            checked_at: 1000,
            source: "DeepSeek API".into(),
            source_kind: "live_query".into(),
            ai_credits: None,
            balance_available: Some(true),
            balances: vec![BalanceInfo {
                currency: "CNY".into(),
                total_balance: "50.00".into(),
                granted_balance: "10.00".into(),
                topped_up_balance: "40.00".into(),
            }],
            windows: vec![],
        };
        let q2 = Quota {
            checked_at: 2000,
            balances: vec![BalanceInfo {
                currency: "CNY".into(),
                total_balance: "46.75".into(),
                granted_balance: "6.75".into(),
                topped_up_balance: "40.00".into(),
            }],
            ..q1.clone()
        };
        let q_other_key = Quota {
            account_id: Some("key-B".into()),
            account: "DeepSeek B".into(),
            checked_at: 3000,
            balances: vec![BalanceInfo {
                currency: "USD".into(),
                total_balance: "20.00".into(),
                granted_balance: "0.00".into(),
                topped_up_balance: "20.00".into(),
            }],
            ..q1.clone()
        };
        store.merge_quota_for("deepseek", &q1)?;
        store.merge_quota_for("deepseek", &q2)?;
        store.merge_quota_for("deepseek", &q_other_key)?;
        let bh = query_balance_history(&store, None)?;
        assert_eq!(bh.len(), 2, "key-A CNY and key-B USD must remain isolated");
        let a_cny = bh.iter().find(|s| s.currency == "CNY").unwrap();
        assert_eq!(a_cny.points.len(), 2);
        assert_eq!(a_cny.points[1].net_change_micro, Some(-3_250_000)); // -3.25 CNY exact!

        // Quota Consumption Curve & Forecast (Items 27 & 28):
        // 3 live decreasing points -> forecast_ready; then reset jump -> new segment -> reset_detected!
        let make_codex = |ts: i64, rem: f64, reset: i64, kind: &str| Quota {
            provider: "codex".into(),
            account_id: Some("alice@example.com".into()),
            account: "a***@example.com".into(),
            plan: Some("Plus".into()),
            checked_at: ts,
            source: "Codex CLI".into(),
            source_kind: kind.into(),
            ai_credits: None,
            balance_available: None,
            balances: vec![],
            windows: vec![Window {
                pool: "5h".into(),
                minutes: Some(300),
                used: 100.0 - rem,
                reset: Some(reset),
                label: Some("5 小时窗口".into()),
                models: vec![],
                remaining_percent: Some(rem),
                remaining_amount: None,
                unit: None,
                disabled: false,
            }],
        };
        // Cached/local read MUST NOT create an observation point!
        store.merge_quota_for("codex", &make_codex(900, 95.0, 20000, "local_snapshot"))?;
        assert!(query_quota_curves(&store, Some("codex"), None)?.is_empty());

        // 2 live points -> insufficient_samples
        store.merge_quota_for("codex", &make_codex(1000, 90.0, 20000, "live_query"))?;
        store.merge_quota_for("codex", &make_codex(4600, 70.0, 20000, "live_query"))?;
        let c2 = query_quota_curves(&store, Some("codex"), None)?;
        assert_eq!(c2[0].forecast.status, "insufficient_samples");

        // 3rd live point (20%/hr burn, 50% left -> ~2.5h = 9000s -> exhaust ~17200 < reset 20000 -> will_last = false!)
        store.merge_quota_for("codex", &make_codex(8200, 50.0, 20000, "live_query"))?;
        let c3 = query_quota_curves(&store, Some("codex"), None)?;
        assert_eq!(c3[0].forecast.status, "forecast_ready");
        assert_eq!(c3[0].forecast.will_last_until_reset, Some(false));

        // Reset jump -> segments curve & stops predicting
        store.merge_quota_for("codex", &make_codex(21000, 100.0, 39000, "live_query"))?;
        let c4 = query_quota_curves(&store, Some("codex"), None)?;
        assert_eq!(c4[0].forecast.status, "reset_detected");
        assert_eq!(c4[0].points.last().unwrap().segment_index, 1);

        // Notification log dedup & quiet-hours suppression (Item 31)
        assert!(record_notification_log(
            &store,
            "codex:5h:low:20000",
            "codex",
            "acc-a",
            "remaining_pct_below",
            "Codex 额度偏低",
            "剩余 15%",
            true,
            None,
        )?);
        // Same dedup key + same account -> deduplicated!
        assert!(!record_notification_log(
            &store,
            "codex:5h:low:20000",
            "codex",
            "acc-a",
            "remaining_pct_below",
            "Codex 额度偏低",
            "剩余 15%",
            true,
            None,
        )?);
        // Different account -> independent notification allowed!
        assert!(record_notification_log(
            &store,
            "codex:5h:low:20000",
            "codex",
            "acc-b",
            "remaining_pct_below",
            "Codex 额度偏低",
            "剩余 15%",
            true,
            None,
        )?);
        assert_eq!(list_notification_log(&store, Some(10))?.len(), 2);
        Ok(())
    }
}
