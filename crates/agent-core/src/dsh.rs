//! Local DeepSeek Harness logs, following kitty191/dsh_usage's scan and stats
//! conventions. No chat text, credentials or paths are saved with the usage.
use crate::{
    deepseek,
    store::{Settings, Store, DSH_REBUILD_V9_KEY},
    usage::{self, SourceStatus, Usage},
};
use anyhow::{ensure, Context, Result};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    hash::{DefaultHasher, Hash, Hasher},
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, UNIX_EPOCH},
};

pub const SOURCE: &str = "dsh";
const DSH_RECONCILE_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScanProgress {
    pub active: bool,
    pub paused: bool,
    pub total_files: usize,
    pub completed_files: usize,
    pub error_files: usize,
    pub provider: String,
    pub resumable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncMetrics {
    pub walked_dirs: usize,
    pub sessions_decoded_full: usize,
    pub sessions_decoded_incremental: usize,
    pub bytes_decoded: u64,
    pub cache_hit_idle: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct CursorMeta {
    tag: String,
    path_hash: u64,
    file_id: String,
    prefix_sha256: String,
    model: Option<String>,
    provider: Option<String>,
    partial: bool,
}

fn encode_cursor_meta(meta: &CursorMeta) -> String {
    format!("v4|{}", serde_json::to_string(meta).unwrap_or_default())
}

fn decode_cursor_meta(raw: &str) -> Option<CursorMeta> {
    let body = raw.strip_prefix("v4|")?;
    serde_json::from_str(body).ok()
}

fn path_hash_u64(path: &Path) -> u64 {
    let mut h = DefaultHasher::new();
    path.hash(&mut h);
    h.finish()
}

fn file_identity(meta: &std::fs::Metadata) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let dev = meta.dev();
        let ino = meta.ino();
        if ino == 0 {
            None
        } else {
            Some(format!("{dev}:{ino}"))
        }
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn stamp_from_meta(path: &Path, m: &std::fs::Metadata) -> Result<String> {
    let mut h = DefaultHasher::new();
    path.hash(&mut h);
    Ok(format!(
        "v2-{:x}-{}-{}",
        h.finish(),
        m.len(),
        m.modified()?.duration_since(UNIX_EPOCH)?.as_nanos()
    ))
}

/// Full streaming SHA-256 over ALL bytes `[0..boundary)` so any in-place head, middle,
/// or tail rewrite is detected with cryptographic certainty without decompressing the prefix.
fn full_prefix_sha256(path: &Path, boundary: u64) -> Result<String> {
    let mut f = File::open(path)?;
    let mut hasher = crate::updater::Sha256::new();
    let mut remaining = boundary;
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        let want = (remaining as usize).min(buf.len());
        f.read_exact(&mut buf[..want])?;
        hasher.update(&buf[..want]);
        remaining -= want as u64;
    }
    Ok(hasher.finalize_hex())
}

pub fn roots(home: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = std::env::var_os("DSH_HOME").filter(|s| !s.is_empty()) {
        dirs.push(PathBuf::from(dir).join("sessions"));
    }
    #[cfg(target_os = "macos")]
    dirs.push(home.join("Library/Application Support/dsh-desktop/harness/sessions"));
    dirs.push(home.join(".dsh/sessions"));
    dirs.dedup();
    dirs
}

fn version(name: &str) -> Option<u32> {
    if name == "session.jsonl.zstd" {
        return Some(0);
    }
    let n = name
        .strip_prefix("session.v")?
        .strip_suffix(".jsonl.zstd")?;
    n.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| n.parse().ok())
        .flatten()
}

#[derive(Default)]
struct Scan {
    logs: BTreeMap<String, (u32, PathBuf, Option<String>)>,
    found: bool,
    errors: usize,
}

fn discover(roots: &[PathBuf]) -> Scan {
    let mut scan = Scan::default();
    for root in roots {
        match root.try_exists() {
            Ok(false) => continue,
            Err(_) => {
                scan.errors += 1;
                continue;
            }
            Ok(true) => scan.found = true,
        }
        for item in walkdir::WalkDir::new(root)
            .min_depth(3)
            .max_depth(3)
            .into_iter()
            .filter_entry(|e| {
                e.depth() != 2 || e.file_name().to_string_lossy().starts_with("session-")
            })
        {
            let Ok(entry) = item else {
                scan.errors += 1;
                continue;
            };
            if !entry.file_type().is_file() {
                continue;
            }
            let Some(v) = entry.file_name().to_str().and_then(version) else {
                continue;
            };
            let path = entry.into_path();
            let Some(key) = path
                .parent()
                .and_then(Path::file_name)
                .and_then(|s| s.to_str())
                .map(str::to_owned)
            else {
                continue;
            };
            let project = path
                .parent()
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .and_then(|s| s.to_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if scan.logs.get(&key).is_none_or(|(old, _, _)| v > *old) {
                scan.logs.insert(key, (v, path, project));
            }
        }
    }
    scan
}

// serde skips message bodies, tool arguments and other potentially large fields.
#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    time: Option<i64>,
    seq: Option<u64>,
    #[serde(default)]
    data: Option<Data>,
}
#[derive(Deserialize)]
struct Data {
    model: Option<String>,
    provider: Option<String>,
    source: Option<Value>,
    status: Option<String>,
    finish_reason: Option<String>,
    is_final: Option<bool>,
    #[serde(rename = "final")]
    final_flag: Option<bool>,
    done: Option<bool>,
    partial: Option<bool>,
    in_progress: Option<bool>,
    seq: Option<u64>,
    account_id: Option<String>,
    message: Option<Message>,
    usage: Option<Value>,
}
#[derive(Deserialize)]
struct Message {
    id: Option<String>,
    status: Option<String>,
    finish_reason: Option<String>,
    is_final: Option<bool>,
    #[serde(rename = "final")]
    final_flag: Option<bool>,
    done: Option<bool>,
    partial: Option<bool>,
    in_progress: Option<bool>,
    source: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Candidate {
    session: String,
    response: String,
    account_scope: String,
    at: i64,
    at_ns: i64,
    seq: Option<i64>,
    is_final: Option<bool>,
    tokens: i64,
    complete: bool,
    input: Option<i64>,
    cache_read: Option<i64>,
    cache_write: Option<i64>,
    output: Option<i64>,
    reasoning: Option<i64>,
    model: Option<String>,
    provider_name: Option<String>,
    attribution: String,
    project: Option<String>,
    duplicate_copies: i64,
    conflict_detail: Option<(i64, String, String)>, // (conflicting_tokens, conflicting_source, reason)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Attribution {
    ProviderVerified,
    ModelInferred,
    Contradiction,
    OtherProvider,
    Unattributable,
}

fn is_deepseek_provider(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "deepseek" | "deepseek-api" | "deepseek_api" | "deepseek-official" | "deepseek-chat"
    ) || lower.starts_with("deepseek.")
        || lower.starts_with("deepseek/")
        || lower.contains("api.deepseek.com")
}

fn is_deepseek_model(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("deepseek")
        || lower.contains("/deepseek")
        || lower.contains(":deepseek")
}

fn is_competing_model_family(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    if is_deepseek_model(&lower) {
        return false;
    }
    const COMPETING: &[&str] = &[
        "gpt-", "gpt4", "gpt5", "o1-", "o1_", "o3-", "o3_", "o4-", "claude", "gemini", "qwen",
        "llama", "mistral", "mixtral", "kimi", "moonshot", "glm-", "doubao", "minimax", "grok",
        "command-r", "sonnet", "opus", "haiku",
    ];
    COMPETING.iter().any(|prefix| lower.contains(prefix))
}

/// Attribution matrix:
/// - Explicit `provider = deepseek` + non-competing model (including custom alias) -> ProviderVerified
/// - Explicit `provider = deepseek` + explicitly competing model family (e.g. claude/gpt) -> Contradiction
/// - Explicit non-deepseek provider (e.g. `other`, `openrouter`) + any model -> OtherProvider (excluded)
/// - No provider + DeepSeek model -> ModelInferred (accepted as local DSH usage, kept distinct from API key)
/// - No provider + non-DeepSeek/missing model -> Unattributable (excluded)
fn classify_attribution(provider: Option<&str>, model: Option<&str>) -> Attribution {
    let prov = provider.map(str::trim).filter(|s| !s.is_empty());
    let mdl = model.map(str::trim).filter(|s| !s.is_empty());
    match (prov, mdl) {
        (Some(p), Some(m)) if is_deepseek_provider(p) => {
            if is_competing_model_family(m) {
                Attribution::Contradiction
            } else {
                Attribution::ProviderVerified
            }
        }
        (Some(p), None) if is_deepseek_provider(p) => Attribution::ProviderVerified,
        (Some(_), _) => Attribution::OtherProvider,
        (None, Some(m)) if is_deepseek_model(m) => Attribution::ModelInferred,
        (None, _) => Attribution::Unattributable,
    }
}

fn detect_finality(data: &Data) -> Option<bool> {
    let msg = data.message.as_ref();
    for flag in [
        msg.and_then(|m| m.is_final),
        msg.and_then(|m| m.final_flag),
        msg.and_then(|m| m.done),
        data.is_final,
        data.final_flag,
        data.done,
    ] {
        if let Some(b) = flag {
            return Some(b);
        }
    }
    for partial in [
        msg.and_then(|m| m.partial),
        msg.and_then(|m| m.in_progress),
        data.partial,
        data.in_progress,
    ] {
        if partial == Some(true) {
            return Some(false);
        }
    }
    for st in [
        msg.and_then(|m| m.status.as_deref()),
        data.status.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        let lower = st.trim().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "done" | "completed" | "finished" | "succeeded" | "final"
        ) {
            return Some(true);
        }
        if matches!(
            lower.as_str(),
            "streaming" | "in_progress" | "partial" | "running" | "pending" | "incomplete" | "queued"
        ) {
            return Some(false);
        }
    }
    if msg
        .and_then(|m| m.finish_reason.as_deref())
        .or(data.finish_reason.as_deref())
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
    {
        return Some(true);
    }
    None
}

fn count(u: &Value, key: &str) -> Result<Option<i64>> {
    match u.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => Ok(Some(
            v.as_i64().filter(|n| *n >= 0).context("无效 Token 计数")?,
        )),
    }
}

#[derive(Deserialize)]
struct EventHeader {
    #[serde(rename = "type")]
    kind: String,
}

fn same_payload(a: &Candidate, b: &Candidate) -> bool {
    a.complete == b.complete
        && a.tokens == b.tokens
        && a.input == b.input
        && a.cache_read == b.cache_read
        && a.cache_write == b.cache_write
        && a.output == b.output
        && a.reasoning == b.reasoning
        && a.attribution == b.attribution
}

/// Deterministic precedence across multiple observations of the same `(response, account_scope)`:
/// 1. Explicit finality (`is_final == Some(true)` beats `Some(false)` / `None`, even when smaller).
/// 2. Completeness (`complete == true` beats partial/incomplete).
/// 3. Explicit ordering evidence (`seq` first, then strictly distinct millisecond timestamp `at_ns`).
/// 4. If equally credible candidates still disagree on `tokens` with no decisive ordering evidence,
///    NEVER sum them: mark `complete = false` and attach an explicit conflict explanation.
fn resolve_candidates(mut items: Vec<Candidate>) -> Option<Candidate> {
    if items.is_empty() {
        return None;
    }
    let total_copies = items.len() as i64;
    let extra_copies_from_children: i64 = items.iter().map(|c| c.duplicate_copies).sum();

    // Check if any candidate is a pure attribution contradiction without a verified alternative.
    let non_contradiction: Vec<Candidate> = items
        .iter()
        .filter(|c| c.attribution != "conflict")
        .cloned()
        .collect();
    if non_contradiction.is_empty() {
        let mut c = items.remove(0);
        c.complete = false;
        c.tokens = 0;
        c.duplicate_copies = (total_copies - 1).saturating_add(extra_copies_from_children);
        if c.conflict_detail.is_none() {
            c.conflict_detail = Some((
                0,
                c.provider_name.clone().unwrap_or_else(|| SOURCE.into()),
                "来源归属证据相互矛盾（服务商与模型家族冲突），已归入冲突未计入核验合计".into(),
            ));
        }
        return Some(c);
    }
    items = non_contradiction;

    // Tier 1: Explicit finality wins over non-final / unspecified (even if final < intermediate).
    let finals: Vec<Candidate> = items
        .iter()
        .filter(|c| c.is_final == Some(true))
        .cloned()
        .collect();
    let pool = if !finals.is_empty() {
        finals
    } else {
        // Prefer unspecified over explicit in-progress (`Some(false)`) when no explicit final exists.
        let non_partial: Vec<Candidate> = items
            .iter()
            .filter(|c| c.is_final != Some(false))
            .cloned()
            .collect();
        if !non_partial.is_empty() {
            non_partial
        } else {
            items
        }
    };

    // Tier 2: Prefer complete verified totals over incomplete partials.
    let completes: Vec<Candidate> = pool.iter().filter(|c| c.complete).cloned().collect();
    let mut pool = if !completes.is_empty() {
        completes
    } else {
        pool
    };

    // Collapse exact duplicates first (preferring strongest metadata & deterministic session order).
    pool.sort_by(|a, b| {
        b.is_final
            .cmp(&a.is_final)
            .then_with(|| b.seq.cmp(&a.seq))
            .then_with(|| b.at_ns.cmp(&a.at_ns))
            .then_with(|| a.session.cmp(&b.session))
            .then_with(|| a.tokens.cmp(&b.tokens))
    });
    let mut distinct: Vec<Candidate> = Vec::new();
    for item in pool {
        if !distinct.iter().any(|d| same_payload(d, &item)) {
            distinct.push(item);
        }
    }

    let merged_copies = (total_copies - 1).saturating_add(extra_copies_from_children);

    if distinct.len() == 1 {
        let mut winner = distinct.remove(0);
        winner.duplicate_copies = merged_copies;
        if winner.is_final == Some(false) {
            winner.complete = false;
        }
        return Some(winner);
    }

    // Check if all distinct candidates actually agree on `(complete, tokens)` (e.g. only differing in optional parts).
    let first_key = (distinct[0].complete, distinct[0].tokens);
    if distinct.iter().all(|c| (c.complete, c.tokens) == first_key) {
        let mut winner = distinct.remove(0);
        winner.duplicate_copies = merged_copies;
        if winner.is_final == Some(false) {
            winner.complete = false;
        }
        return Some(winner);
    }

    // Tier 3a: Explicit sequence numbers (`seq`). If every disagreeing candidate has a `seq`
    // and there is a unique maximum `seq`, that sequence unambiguously supersedes older ones.
    if distinct.iter().all(|c| c.seq.is_some()) {
        let max_seq = distinct.iter().filter_map(|c| c.seq).max().unwrap();
        let at_max: Vec<Candidate> = distinct
            .iter()
            .filter(|c| c.seq == Some(max_seq))
            .cloned()
            .collect();
        let all_agree_at_max = at_max
            .iter()
            .all(|c| (c.complete, c.tokens) == (at_max[0].complete, at_max[0].tokens));
        if all_agree_at_max {
            let mut winner = at_max.into_iter().next().unwrap();
            winner.duplicate_copies = merged_copies;
            if winner.is_final == Some(false) {
                winner.complete = false;
            }
            return Some(winner);
        }
    }

    // Tier 3b: Strictly distinct timestamps (`at_ns`) when `seq` is absent/not contradicting.
    let no_seq_conflict = distinct.iter().all(|c| c.seq.is_none());
    if no_seq_conflict {
        let max_at_ns = distinct.iter().map(|c| c.at_ns).max().unwrap();
        let at_max: Vec<Candidate> = distinct
            .iter()
            .filter(|c| c.at_ns == max_at_ns)
            .cloned()
            .collect();
        let all_agree_at_max = at_max
            .iter()
            .all(|c| (c.complete, c.tokens) == (at_max[0].complete, at_max[0].tokens));
        if all_agree_at_max {
            let mut winner = at_max.into_iter().next().unwrap();
            winner.duplicate_copies = merged_copies;
            if winner.is_final == Some(false) {
                winner.complete = false;
            }
            return Some(winner);
        }
    }

    // Tier 4: Equally credible contradictory values with no decisive ordering/finality evidence!
    // NEVER sum; mark complete = false and attach conflict detail.
    distinct.sort_by(|a, b| {
        a.session
            .cmp(&b.session)
            .then_with(|| a.tokens.cmp(&b.tokens))
    });
    let mut winner = distinct.remove(0);
    let other = distinct.remove(0);
    let reason = format!(
        "同一响应出现多个同等可信但数值矛盾的记录（{} vs {}），缺少终态或明确先后顺序，未相加且未计入核验合计",
        winner.tokens, other.tokens
    );
    winner.complete = false;
    winner.duplicate_copies = merged_copies;
    winner.conflict_detail = Some((
        other.tokens,
        format!("dsh:{}", other.session),
        reason,
    ));
    Some(winner)
}

struct ReadResult {
    candidates: Vec<Candidate>,
    bad: usize,
    end_model: Option<String>,
    end_provider: Option<String>,
    bytes_decoded: u64,
}

fn read_from_offset(
    path: &Path,
    session: &str,
    project: Option<&str>,
    start_offset: u64,
    init_model: Option<String>,
    init_provider: Option<String>,
) -> Result<ReadResult> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    if start_offset > file_len {
        anyhow::bail!("起始偏移超出文件长度");
    }
    if start_offset > 0 {
        file.seek(SeekFrom::Start(start_offset))?;
    }
    let bytes_decoded = file_len.saturating_sub(start_offset);
    let mut decoder = zstd::stream::read::Decoder::new(file)?;
    decoder.window_log_max(27)?;
    // Decoder reads concatenated frames by default. Bound a single JSON line,
    // not the whole session, and only retain usage metadata in memory.
    let mut reader = BufReader::new(decoder);
    let mut line = Vec::new();
    let mut grouped: BTreeMap<(String, String), Vec<Candidate>> = BTreeMap::new();
    let mut bad = 0;
    let mut current_model: Option<String> = init_model;
    let mut current_provider: Option<String> = init_provider;
    const LIMIT: u64 = 32 * 1024 * 1024;
    loop {
        line.clear();
        if reader.by_ref().take(LIMIT).read_until(b'\n', &mut line)? == 0 {
            break;
        }
        ensure!(line.len() < LIMIT as usize, "DSH 日志单行过长");
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(event) = serde_json::from_slice::<EventHeader>(&line) else {
            bad += 1;
            continue;
        };
        if !matches!(event.kind.as_str(), "assistant/message" | "request/context") {
            continue;
        }
        let Ok(event) = serde_json::from_slice::<Event>(&line) else {
            bad += 1;
            continue;
        };
        let Some(data) = event.data else {
            continue;
        };
        if event.kind == "request/context" {
            if let Some(m) = data
                .model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                current_model = Some(m.to_owned());
            }
            let ctx_prov = data
                .provider
                .as_deref()
                .or_else(|| data.source.as_ref().and_then(|s| s["provider"].as_str()))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(p) = ctx_prov {
                current_provider = Some(p.to_owned());
            } else if data.model.is_some() && data.provider.is_none() && data.source.is_none() {
                // Switching context model without provider keeps provider cleared if it was from a previous context.
                current_provider = None;
            }
            continue;
        }
        let Some(u) = data.usage.as_ref() else {
            continue;
        };
        let source = data.message.as_ref().and_then(|m| m.source.as_ref());
        let msg_model = source
            .and_then(|s| s["model"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let msg_provider = source
            .and_then(|s| s["provider"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let effective_model = msg_model.or(current_model.as_deref());
        let effective_provider = msg_provider.or(current_provider.as_deref());
        let attribution = classify_attribution(effective_provider, effective_model);
        match attribution {
            Attribution::OtherProvider | Attribution::Unattributable => continue,
            Attribution::ProviderVerified
            | Attribution::ModelInferred
            | Attribution::Contradiction => {}
        }

        let account_scope = source
            .and_then(|s| {
                s["account_id"]
                    .as_str()
                    .or_else(|| s["account"].as_str())
                    .or_else(|| s["api_key_id"].as_str())
                    .or_else(|| s["tenant_id"].as_str())
            })
            .or(data.account_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();

        let parse = || -> Result<Candidate> {
            let ms = event
                .time
                .filter(|n| *n > 0 && n.checked_mul(1_000_000).is_some())
                .context("缺少时间")?;
            let id = data
                .message
                .as_ref()
                .and_then(|m| m.id.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| event.seq.or(data.seq).map(|s| format!("dsh:{session}:{s}")))
                .context("缺少响应标识")?;
            let input = count(u, "inputTokens")?;
            let output = count(u, "outputTokens")?;
            let cache_read = count(u, "cacheReadTokens")?;
            let cache_write = count(u, "cacheWriteTokens")?;
            let reasoning = count(u, "reasoningTokens")?;
            let explicit_total = count(u, "totalTokens")?;

            let (tokens, mut complete) = match explicit_total {
                Some(n) => (n, true),
                None => {
                    ensure!(
                        input.is_some()
                            || output.is_some()
                            || cache_read.is_some()
                            || cache_write.is_some()
                            || reasoning.is_some(),
                        "缺少用量"
                    );
                    if let (Some(inp), Some(out)) = (input, output) {
                        // In DSH/DeepSeek usage protocol, reasoningTokens is included in outputTokens;
                        // cacheReadTokens & cacheWriteTokens are separate when provided and 0 when omitted.
                        let sum = inp
                            .checked_add(out)
                            .and_then(|s| s.checked_add(cache_read.unwrap_or(0)))
                            .and_then(|s| s.checked_add(cache_write.unwrap_or(0)))
                            .context("Token 溢出")?;
                        (sum, true)
                    } else {
                        // Missing totalTokens and at least one of input/output -> incomplete!
                        // Preserve all known component fields without inventing a verified total.
                        (0, false)
                    }
                }
            };

            let is_final = detect_finality(&data);
            if is_final == Some(false) {
                complete = false;
            }
            let attr_str = match attribution {
                Attribution::ProviderVerified => "verified",
                Attribution::ModelInferred => "model_inferred",
                Attribution::Contradiction => {
                    complete = false;
                    "conflict"
                }
                Attribution::OtherProvider | Attribution::Unattributable => unreachable!(),
            };
            let seq = event
                .seq
                .or(data.seq)
                .and_then(|v| i64::try_from(v).ok());
            let conflict_detail = (attribution == Attribution::Contradiction).then(|| {
                (
                    tokens,
                    effective_model.unwrap_or("unknown").to_string(),
                    format!(
                        "归属证据矛盾：provider={} 但 model={}",
                        effective_provider.unwrap_or("unknown"),
                        effective_model.unwrap_or("unknown")
                    ),
                )
            });

            Ok(Candidate {
                session: session.to_owned(),
                response: id,
                account_scope: account_scope.clone(),
                at: ms / 1000,
                at_ns: ms * 1_000_000,
                seq,
                is_final,
                tokens: if attribution == Attribution::Contradiction {
                    0
                } else {
                    tokens
                },
                complete,
                input,
                cache_read,
                cache_write,
                output,
                reasoning,
                model: effective_model.map(str::to_owned),
                provider_name: effective_provider.map(str::to_owned),
                attribution: attr_str.to_string(),
                project: project.map(str::to_owned),
                duplicate_copies: 0,
                conflict_detail,
            })
        };
        match parse() {
            Ok(cand) => {
                grouped
                    .entry((cand.response.clone(), cand.account_scope.clone()))
                    .or_default()
                    .push(cand);
            }
            Err(_) => bad += 1,
        }
    }

    let mut out = Vec::with_capacity(grouped.len());
    for (_, group) in grouped {
        if let Some(resolved) = resolve_candidates(group) {
            out.push(resolved);
        }
    }
    Ok(ReadResult {
        candidates: out,
        bad,
        end_model: current_model,
        end_provider: current_provider,
        bytes_decoded,
    })
}

pub(crate) fn usage_response_key(response: &str, account_scope: &str) -> String {
    if account_scope.is_empty() {
        response.to_owned()
    } else {
        format!("{response}#acct:{account_scope}")
    }
}

fn encode_conflict_detail(detail: &Option<(i64, String, String)>) -> Option<String> {
    detail.as_ref().map(|(toks, src, reason)| {
        serde_json::json!({"tokens": toks, "source": src, "reason": reason}).to_string()
    })
}

fn decode_conflict_detail(raw: Option<String>) -> Option<(i64, String, String)> {
    let text = raw?;
    let val: Value = serde_json::from_str(&text).ok()?;
    Some((
        val.get("tokens")?.as_i64()?,
        val.get("source")?.as_str()?.to_owned(),
        val.get("reason")?.as_str()?.to_owned(),
    ))
}

fn reconcile_response_tx(
    tx: &rusqlite::Transaction<'_>,
    response: &str,
    account_scope: &str,
) -> Result<()> {
    let usage_resp = usage_response_key(response, account_scope);
    let mut candidates = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT session, response, account_scope, at, at_ns, seq, is_final, tokens, complete,
                    input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, reasoning_tokens,
                    model, provider_name, attribution, project, duplicate_copies, conflict_detail
             FROM dsh_candidates
             WHERE response=?1 AND account_scope=?2
             ORDER BY session",
        )?;
        let rows = stmt.query_map(params![response, account_scope], |r| {
            let is_final_int: Option<i64> = r.get(6)?;
            Ok(Candidate {
                session: r.get(0)?,
                response: r.get(1)?,
                account_scope: r.get(2)?,
                at: r.get(3)?,
                at_ns: r.get(4)?,
                seq: r.get(5)?,
                is_final: is_final_int.map(|v| v != 0),
                tokens: r.get(7)?,
                complete: r.get::<_, i64>(8)? != 0,
                input: r.get(9)?,
                cache_read: r.get(10)?,
                cache_write: r.get(11)?,
                output: r.get(12)?,
                reasoning: r.get(13)?,
                model: r.get(14)?,
                provider_name: r.get(15)?,
                attribution: r.get(16)?,
                project: r.get(17)?,
                duplicate_copies: r.get(18)?,
                conflict_detail: decode_conflict_detail(r.get(19)?),
            })
        })?;
        for row in rows {
            candidates.push(row?);
        }
    }

    // Clear existing DSH-sourced row(s) for this canonical response before writing the reconciled winner.
    tx.execute(
        "DELETE FROM usage WHERE provider='deepseek' AND source_label='dsh' AND response=?1",
        [&usage_resp],
    )?;

    // Filter out tombstoned candidates using account-scoped matching BEFORE resolving winners,
    // so a deleted copy in one session or account NEVER hides another account's surviving record.
    let mut live_candidates = Vec::with_capacity(candidates.len());
    for cand in candidates {
        if !crate::data_mgmt::is_dsh_tombstoned_tx(tx, &cand.session, &cand.response, &cand.account_scope)? {
            live_candidates.push(cand);
        }
    }

    let Some(winner) = resolve_candidates(live_candidates) else {
        tx.execute(
            "DELETE FROM usage_conflicts WHERE provider='deepseek' AND response=?1",
            [&usage_resp],
        )?;
        return Ok(());
    };

    // Check whether a non-DSH DeepSeek row (e.g. manual API/JSONL/SSE import) already exists for this response.
    let manual: Option<(i64, bool, String, i64)> = tx
        .query_row(
            "SELECT tokens, complete, COALESCE(source_label, 'open_platform_api'),
                    COALESCE(at_ns, at * 1000000000)
             FROM usage
             WHERE provider='deepseek' AND response=?1 AND COALESCE(source_label, '') != 'dsh'
             ORDER BY complete DESC, tokens DESC LIMIT 1",
            [&usage_resp],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;

    let now_sec = chrono::Utc::now().timestamp();
    if let Some((manual_tokens, manual_complete, manual_src, manual_at_ns)) = manual {
        if manual_complete && winner.complete {
            if manual_tokens == winner.tokens {
                tx.execute(
                    "DELETE FROM usage_conflicts WHERE provider='deepseek' AND response=?1",
                    [&usage_resp],
                )?;
                return Ok(());
            }
            // Manual verified import vs DSH verified auto-sync with disagreeing values!
            // If DSH does not have strictly newer timestamp + finality proof, keep the single existing
            // manual record (NEVER sum) and log the conflict with an explicit explanation.
            let dsh_clearly_newer = winner.is_final == Some(true) && winner.at_ns > manual_at_ns;
            if !dsh_clearly_newer {
                tx.execute(
                    "INSERT OR REPLACE INTO usage_conflicts(
                        provider, response, chosen_tokens, chosen_source,
                        conflicting_tokens, conflicting_source, reason, detected_at
                     ) VALUES('deepseek',?1,?2,?3,?4,'dsh',?5,?6)",
                    params![
                        &usage_resp,
                        manual_tokens,
                        manual_src,
                        winner.tokens,
                        format!(
                            "手动导入（{}）与 DSH 自动同步（{}）对同一响应记录了不同数值，缺少终态或先后覆盖证据，已保留原记录未叠加",
                            manual_tokens, winner.tokens
                        ),
                        now_sec
                    ],
                )?;
                return Ok(());
            }
            // DSH has explicit newer final proof -> replace manual row cleanly.
            tx.execute(
                "DELETE FROM usage WHERE provider='deepseek' AND response=?1",
                [&usage_resp],
            )?;
        } else if !manual_complete && winner.complete {
            // Upgrade pending/incomplete manual record to complete DSH record.
            tx.execute(
                "DELETE FROM usage WHERE provider='deepseek' AND response=?1 AND complete=0 AND legacy=0",
                [&usage_resp],
            )?;
        } else if manual_complete && !winner.complete {
            // Keep existing complete manual row instead of overwriting with incomplete/conflicted DSH.
            if let Some((conf_toks, conf_src, reason)) = &winner.conflict_detail {
                tx.execute(
                    "INSERT OR REPLACE INTO usage_conflicts(
                        provider, response, chosen_tokens, chosen_source,
                        conflicting_tokens, conflicting_source, reason, detected_at
                     ) VALUES('deepseek',?1,?2,?3,?4,?5,?6,?7)",
                    params![
                        &usage_resp,
                        manual_tokens,
                        manual_src,
                        conf_toks,
                        conf_src,
                        reason,
                        now_sec
                    ],
                )?;
            }
            return Ok(());
        }
    }

    let has_conflict = winner.conflict_detail.is_some();
    if let Some((conf_toks, conf_src, reason)) = &winner.conflict_detail {
        tx.execute(
            "INSERT OR REPLACE INTO usage_conflicts(
                provider, response, chosen_tokens, chosen_source,
                conflicting_tokens, conflicting_source, reason, detected_at
             ) VALUES('deepseek',?1,?2,?3,?4,?5,?6,?7)",
            params![
                &usage_resp,
                winner.tokens,
                format!("dsh:{}", winner.session),
                conf_toks,
                conf_src,
                reason,
                now_sec
            ],
        )?;
    } else {
        tx.execute(
            "DELETE FROM usage_conflicts WHERE provider='deepseek' AND response=?1",
            [&usage_resp],
        )?;
    }

    let account_col = (!winner.account_scope.is_empty()).then_some(winner.account_scope.as_str());
    tx.execute(
        "INSERT OR REPLACE INTO usage(
            provider, session, response, at, at_ns, tokens, complete,
            input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, reasoning_tokens,
            legacy, source_label, deepseek_checked, model, project, account_id, attribution, conflict
         ) VALUES('deepseek',?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,0,'dsh',1,?12,?13,?14,?15,?16)",
        params![
            winner.session,
            usage_resp,
            winner.at,
            winner.at_ns,
            winner.tokens,
            i64::from(winner.complete),
            winner.input,
            winner.cache_read,
            winner.cache_write,
            winner.output,
            winner.reasoning,
            winner.model,
            winner.project,
            account_col,
            winner.attribution,
            i64::from(has_conflict),
        ],
    )?;
    Ok(())
}

/// Stateful event-driven monitor for DSH logs (Items 09, 10, 15).
/// Avoids per-second WalkDir/stat churn when idle, decodes appended zstd frames
/// incrementally from saved frame boundaries, and supports resumable pause/resume.
pub struct DshMonitor {
    watcher: Option<RecommendedWatcher>,
    watched_roots: Vec<PathBuf>,
    dirty: Arc<AtomicBool>,
    last_reconcile: Option<Instant>,
    last_repair_attempt: Option<Instant>,
    cached_day: String,
    cached_data_version: i64,
    cached_usage: Option<Usage>,
    paused: Arc<AtomicBool>,
    progress: Arc<Mutex<ScanProgress>>,
    pub last_metrics: SyncMetrics,
}

impl Default for DshMonitor {
    fn default() -> Self {
        Self {
            watcher: None,
            watched_roots: Vec::new(),
            dirty: Arc::new(AtomicBool::new(true)),
            last_reconcile: None,
            last_repair_attempt: None,
            cached_day: String::new(),
            cached_data_version: -1,
            cached_usage: None,
            paused: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Mutex::new(ScanProgress {
                provider: "deepseek".into(),
                ..ScanProgress::default()
            })),
            last_metrics: SyncMetrics::default(),
        }
    }
}

impl DshMonitor {
    pub fn progress_handle(&self) -> Arc<Mutex<ScanProgress>> {
        Arc::clone(&self.progress)
    }

    pub fn pause_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.paused)
    }

    pub fn dirty_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.dirty)
    }

    pub fn invalidate_cache(&mut self) {
        self.cached_usage = None;
        self.cached_data_version = -1;
        self.last_reconcile = None;
        self.last_repair_attempt = None;
        self.dirty.store(true, Ordering::SeqCst);
    }

    pub fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
        if let Ok(mut p) = self.progress.lock() {
            p.paused = true;
            if p.active {
                p.resumable = true;
            }
        }
    }

    pub fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
        self.dirty.store(true, Ordering::SeqCst);
        if let Ok(mut p) = self.progress.lock() {
            p.paused = false;
        }
    }

    pub fn invalidate(&self) {
        self.dirty.store(true, Ordering::SeqCst);
    }

    fn ensure_watcher(&mut self, roots: &[PathBuf]) {
        let existing_roots: Vec<PathBuf> = roots
            .iter()
            .filter(|r| r.is_dir())
            .cloned()
            .collect();
        if self.watcher.is_some() && self.watched_roots == existing_roots {
            return;
        }
        // Root set changed (e.g. custom log directory added/removed) — force next update to rescan.
        self.dirty.store(true, Ordering::SeqCst);
        self.watcher = None;
        self.watched_roots.clear();
        if existing_roots.is_empty() {
            return;
        }
        let dirty = Arc::clone(&self.dirty);
        if let Ok(mut w) = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if res.is_ok() {
                dirty.store(true, Ordering::SeqCst);
            }
        }) {
            let mut watched_any = false;
            for root in &existing_roots {
                if w.watch(root, RecursiveMode::Recursive).is_ok() {
                    watched_any = true;
                }
            }
            if watched_any {
                self.watcher = Some(w);
                self.watched_roots = existing_roots;
            }
        }
    }

    pub fn update(&mut self, store: &Store, roots: &[PathBuf], force: bool) -> Result<Usage> {
        store.enabled_agent("deepseek")?;
        self.ensure_watcher(roots);
        let today_key = chrono::Local::now().format("%Y-%m-%d").to_string();
        let day_changed = self.cached_day != today_key;
        let reconcile_due = self
            .last_reconcile
            .is_none_or(|t| t.elapsed() >= DSH_RECONCILE_INTERVAL);
        let is_dirty = self.dirty.swap(false, Ordering::SeqCst);

        let db_ver = store.usage_data_version().unwrap_or(-1);
        let db_changed = db_ver != self.cached_data_version;
        let has_pending_repair = has_pending_repair_sessions(store).unwrap_or(false);
        let repair_due = has_pending_repair
            && self
                .last_repair_attempt
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(15));

        if !force
            && !is_dirty
            && !reconcile_due
            && !day_changed
            && !db_changed
            && !repair_due
            && self.watcher.is_some()
            && !self.paused.load(Ordering::SeqCst)
        {
            if let Some(cached) = &self.cached_usage {
                self.last_metrics = SyncMetrics {
                    cache_hit_idle: true,
                    ..SyncMetrics::default()
                };
                return Ok(cached.clone());
            }
        }

        let (usage, metrics) = update_internal(
            store,
            roots,
            force,
            Some(&self.paused),
            Some(&self.progress),
        )?;
        self.last_reconcile = Some(Instant::now());
        self.last_repair_attempt = if has_pending_repair_sessions(store).unwrap_or(false) {
            Some(Instant::now())
        } else {
            None
        };
        self.cached_day = today_key;
        self.cached_data_version = store.usage_data_version().unwrap_or(db_ver);
        self.cached_usage = Some(usage.clone());
        self.last_metrics = metrics;
        Ok(usage)
    }
}

// Only changed sessions are decoded (plus a one-shot controlled rebuild after upgrading from v8).
// Appended complete zstd frames are decoded incrementally from the saved byte offset when the
// prior prefix boundary hash matches; rewrites/truncations/corruptions fall back to a safe full scan.
pub fn update(store: &Store, roots: &[PathBuf]) -> Result<Usage> {
    let (usage, _) = update_internal(store, roots, false, None, None)?;
    Ok(usage)
}

pub fn update_with_metrics(store: &Store, roots: &[PathBuf]) -> Result<(Usage, SyncMetrics)> {
    update_internal(store, roots, false, None, None)
}

fn has_pending_repair_sessions(store: &Store) -> Result<bool> {
    let db = store.connect()?;
    let pending: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM dsh_repair_sessions)",
        [],
        |r| r.get(0),
    )?;
    Ok(pending)
}

fn update_internal(
    store: &Store,
    roots: &[PathBuf],
    force_verify: bool,
    paused_flag: Option<&AtomicBool>,
    progress_slot: Option<&Mutex<ScanProgress>>,
) -> Result<(Usage, SyncMetrics)> {
    store.enabled_agent("deepseek")?;
    let mut metrics = SyncMetrics {
        walked_dirs: roots.len(),
        ..SyncMetrics::default()
    };
    let mut scan = discover(roots);
    let mut db = store.connect()?;
    let needs_v9_rebuild = db
        .query_row(
            "SELECT value FROM meta WHERE key=?1",
            [DSH_REBUILD_V9_KEY],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .as_deref()
        == Some("pending");
    let mut repair_sessions: std::collections::HashSet<String> = std::collections::HashSet::new();
    {
        let mut stmt = db.prepare("SELECT session FROM dsh_repair_sessions")?;
        for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
            repair_sessions.insert(row?);
        }
    }

    let mut saved: BTreeMap<String, (String, u64)> = BTreeMap::new();
    {
        let mut stmt = db.prepare("SELECT path,fingerprint,pos FROM cursors WHERE provider='dsh'")?;
        for item in stmt.query_map([], |row| {
            let pos = row.get::<_, i64>(2)?.max(0) as u64;
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, pos))
        })? {
            let (key, tag, pos) = item?;
            saved.insert(key, (tag, pos));
        }
    }

    let total_files = scan.logs.len();
    if let Some(slot) = progress_slot {
        if let Ok(mut p) = slot.lock() {
            p.active = true;
            p.total_files = total_files;
            p.completed_files = 0;
            p.error_files = scan.errors;
            p.provider = "deepseek".into();
        }
    }

    let mut completed_files = 0usize;
    let mut interrupted_by_pause = false;

    for (session, (_, path, project)) in &scan.logs {
        if paused_flag.is_some_and(|f| f.load(Ordering::SeqCst)) {
            interrupted_by_pause = true;
            break;
        }
        let Ok(meta_fs) = fs::metadata(path) else {
            scan.errors += 1;
            continue;
        };
        let file_len = meta_fs.len();
        let cur_file_id_opt = file_identity(&meta_fs);
        let cur_file_id = cur_file_id_opt.clone().unwrap_or_default();
        let Ok(tag) = stamp_from_meta(path, &meta_fs) else {
            scan.errors += 1;
            continue;
        };
        if file_len == 0 {
            scan.errors += 1;
            continue;
        }
        let p_hash = path_hash_u64(path);
        let prev_entry = saved.get(session);
        let prev_meta = prev_entry.and_then(|(raw, _)| decode_cursor_meta(raw));
        let prev_pos = prev_entry.map(|(_, pos)| *pos).unwrap_or(0);
        let needs_session_repair = repair_sessions.contains(session);

        // Verify file identity (dev:ino) BEFORE skipping on `(len, mtime)` so an atomic
        // replacement with identical size and identical mtime is NEVER skipped!
        // When platform identity is unavailable or `force_verify` is set, also check SHA-256.
        // Sessions queued in `dsh_repair_sessions` bypass skip once until successfully repaired.
        if !needs_v9_rebuild && !needs_session_repair {
            if let Some(pm) = &prev_meta {
                let tag_and_size_match =
                    pm.tag == tag && pm.path_hash == p_hash && prev_pos == file_len;
                let identity_matches = match cur_file_id_opt.as_deref() {
                    Some(cid) => !pm.file_id.is_empty() && pm.file_id == cid,
                    None => false,
                };
                let safe_to_skip = if !tag_and_size_match || pm.prefix_sha256.is_empty() {
                    false
                } else if identity_matches && !force_verify {
                    true
                } else {
                    // Identity unavailable (e.g. non-Unix) or explicit forced check: verify SHA-256
                    // without decompressing zstd frames.
                    full_prefix_sha256(path, file_len).ok().as_deref()
                        == Some(pm.prefix_sha256.as_str())
                };
                if safe_to_skip {
                    if pm.partial {
                        scan.errors += 1;
                    }
                    completed_files += 1;
                    continue;
                }
            }
        }

        // Item 10: Try safe frame-boundary incremental decode ONLY when file grew monotonically
        // with matching path hash, unchanged file identity (dev:ino), and exact full-prefix SHA-256!
        let mut used_incremental = false;
        let read_res = if !needs_v9_rebuild
            && !needs_session_repair
            && prev_pos > 0
            && file_len > prev_pos
            && prev_meta.as_ref().is_some_and(|pm| {
                !pm.partial
                    && pm.path_hash == p_hash
                    && cur_file_id_opt
                        .as_deref()
                        .is_some_and(|cid| !pm.file_id.is_empty() && pm.file_id == cid)
            })
            && full_prefix_sha256(path, prev_pos).ok().as_deref()
                == prev_meta.as_ref().map(|pm| pm.prefix_sha256.as_str())
        {
            let pm = prev_meta.as_ref().unwrap();
            match read_from_offset(
                path,
                session,
                project.as_deref(),
                prev_pos,
                pm.model.clone(),
                pm.provider.clone(),
            ) {
                Ok(r) if r.bad == 0 => {
                    used_incremental = true;
                    metrics.sessions_decoded_incremental += 1;
                    metrics.bytes_decoded = metrics.bytes_decoded.saturating_add(r.bytes_decoded);
                    Ok(r)
                }
                _ => {
                    // Half-written trailing frame or non-frame append -> fall back to full session scan.
                    let full = read_from_offset(path, session, project.as_deref(), 0, None, None);
                    if let Ok(ref r) = full {
                        metrics.sessions_decoded_full += 1;
                        metrics.bytes_decoded =
                            metrics.bytes_decoded.saturating_add(r.bytes_decoded);
                    }
                    full
                }
            }
        } else {
            let full = read_from_offset(path, session, project.as_deref(), 0, None, None);
            if let Ok(ref r) = full {
                metrics.sessions_decoded_full += 1;
                metrics.bytes_decoded = metrics.bytes_decoded.saturating_add(r.bytes_decoded);
            }
            full
        };

        let Ok(read_out) = read_res else {
            scan.errors += 1;
            continue;
        };
        let post_meta = fs::metadata(path).ok();
        let post_tag_ok = post_meta
            .as_ref()
            .and_then(|m| stamp_from_meta(path, m).ok())
            .as_ref()
            == Some(&tag);
        let post_id_ok = post_meta
            .as_ref()
            .and_then(file_identity)
            == cur_file_id_opt;
        if !post_tag_ok || !post_id_ok {
            scan.errors += 1;
            continue;
        }
        if read_out.bad > 0 {
            scan.errors += 1;
        }
        let prefix_sha256 = full_prefix_sha256(path, file_len).unwrap_or_default();

        // Commit each changed session progressively so pause/interrupt resumes right from here!
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let raw: String = tx.query_row("SELECT data FROM settings WHERE id=1", [], |r| r.get(0))?;
        let settings: Settings = serde_json::from_str(&raw)?;
        ensure!(
            settings.confirmed && settings.enabled.iter().any(|id| id == "deepseek"),
            "平台未启用"
        );
        let mut affected: BTreeSet<(String, String)> = BTreeSet::new();
        let mut tombstone_diag_updated = false;
        {
            if !used_incremental && read_out.bad == 0 {
                let mut old_stmt = tx.prepare(
                    "SELECT response, account_scope FROM dsh_candidates WHERE session=?1",
                )?;
                for item in old_stmt.query_map([session], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })? {
                    affected.insert(item?);
                }
                tx.execute("DELETE FROM dsh_candidates WHERE session=?1", [session])?;
            }
            let mut upsert_cand = tx.prepare(
                "INSERT OR REPLACE INTO dsh_candidates(
                    session, response, account_scope, at, at_ns, seq, is_final, tokens, complete,
                    input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, reasoning_tokens,
                    model, provider_name, attribution, project, duplicate_copies, conflict_detail
                 ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20)",
            )?;
            for cand in read_out.candidates {
                if crate::data_mgmt::is_dsh_tombstoned_tx(
                    &tx,
                    &cand.session,
                    &cand.response,
                    &cand.account_scope,
                )? {
                    if cand.account_scope.is_empty() {
                        // A real unknown-account record in the raw log collided with a v9 migrated
                        // paired empty-scope tombstone whose original deletion intent can no longer
                        // be proven: keep it conservatively excluded AND persist the ambiguity!
                        let marked = tx.execute(
                            "UPDATE deleted_tombstones
                             SET reason = 'v9_ambiguous_empty_scope'
                             WHERE provider = 'deepseek'
                               AND session = ?1
                               AND response = ?2
                               AND account_scope = ''
                               AND reason IN ('migrated_v9_scoped_empty', 'migrated_v9_empty_unmatched')",
                            params![&cand.session, &cand.response],
                        )?;
                        if marked > 0 {
                            tombstone_diag_updated = true;
                        }
                    }
                    affected.insert((cand.response.clone(), cand.account_scope.clone()));
                    continue;
                }
                affected.insert((cand.response.clone(), cand.account_scope.clone()));
                // If incremental append sees an update to a response already in this session,
                // resolve it with the existing candidate of this session before persisting!
                let merged_cand = if used_incremental {
                    let prev_cand: Option<Candidate> = tx
                        .query_row(
                            "SELECT session, response, account_scope, at, at_ns, seq, is_final, tokens, complete,
                                    input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, reasoning_tokens,
                                    model, provider_name, attribution, project, duplicate_copies, conflict_detail
                             FROM dsh_candidates
                             WHERE session=?1 AND response=?2 AND account_scope=?3",
                            params![&cand.session, &cand.response, &cand.account_scope],
                            |r| {
                                let is_final_int: Option<i64> = r.get(6)?;
                                Ok(Candidate {
                                    session: r.get(0)?,
                                    response: r.get(1)?,
                                    account_scope: r.get(2)?,
                                    at: r.get(3)?,
                                    at_ns: r.get(4)?,
                                    seq: r.get(5)?,
                                    is_final: is_final_int.map(|v| v != 0),
                                    tokens: r.get(7)?,
                                    complete: r.get::<_, i64>(8)? != 0,
                                    input: r.get(9)?,
                                    cache_read: r.get(10)?,
                                    cache_write: r.get(11)?,
                                    output: r.get(12)?,
                                    reasoning: r.get(13)?,
                                    model: r.get(14)?,
                                    provider_name: r.get(15)?,
                                    attribution: r.get(16)?,
                                    project: r.get(17)?,
                                    duplicate_copies: r.get(18)?,
                                    conflict_detail: decode_conflict_detail(r.get(19)?),
                                })
                            },
                        )
                        .optional()?;
                    if let Some(prev) = prev_cand {
                        resolve_candidates(vec![prev, cand]).unwrap()
                    } else {
                        cand
                    }
                } else {
                    cand
                };
                upsert_cand.execute(params![
                    merged_cand.session,
                    merged_cand.response,
                    merged_cand.account_scope,
                    merged_cand.at,
                    merged_cand.at_ns,
                    merged_cand.seq,
                    merged_cand.is_final.map(i64::from),
                    merged_cand.tokens,
                    i64::from(merged_cand.complete),
                    merged_cand.input,
                    merged_cand.cache_read,
                    merged_cand.cache_write,
                    merged_cand.output,
                    merged_cand.reasoning,
                    merged_cand.model,
                    merged_cand.provider_name,
                    merged_cand.attribution,
                    merged_cand.project,
                    merged_cand.duplicate_copies,
                    encode_conflict_detail(&merged_cand.conflict_detail),
                ])?;
            }
            // After a clean full decode of this session, any remaining `migrated_v9_scoped_empty`
            // tombstone in this session had NO colliding unknown-account record in the raw log;
            // mark it as verified-unmatched (retaining conservative protection without false
            // ambiguity warnings or repeated re-checks on future launches).
            if !used_incremental && read_out.bad == 0 {
                let verified_unmatched = tx.execute(
                    "UPDATE deleted_tombstones
                     SET reason = 'migrated_v9_empty_unmatched'
                     WHERE provider = 'deepseek'
                       AND session = ?1
                       AND account_scope = ''
                       AND reason = 'migrated_v9_scoped_empty'",
                    [session],
                )?;
                if verified_unmatched > 0 {
                    tombstone_diag_updated = true;
                }
            }
        }
        for (resp, scope) in &affected {
            reconcile_response_tx(&tx, resp, scope)?;
        }
        let cursor_meta = CursorMeta {
            tag,
            path_hash: p_hash,
            file_id: cur_file_id,
            prefix_sha256,
            model: read_out.end_model,
            provider: read_out.end_provider,
            partial: read_out.bad > 0,
        };
        let encoded_meta = encode_cursor_meta(&cursor_meta);
        let next_pos = if read_out.bad == 0 {
            i64::try_from(file_len).unwrap_or(0)
        } else {
            0
        };
        tx.execute(
            "INSERT OR REPLACE INTO cursors VALUES('dsh',?1,?2,?3)",
            params![session, encoded_meta, next_pos],
        )?;
        saved.insert(session.clone(), (encoded_meta, next_pos.max(0) as u64));
        // Clear durable repair task ONLY inside this committed transaction when decoding had zero errors!
        let cleared_repair = if needs_session_repair && read_out.bad == 0 {
            tx.execute("DELETE FROM dsh_repair_sessions WHERE session=?1", [session])? > 0
        } else {
            false
        };
        if !affected.is_empty() || cleared_repair || tombstone_diag_updated {
            Store::bump_usage_data_version_tx(&tx)?;
        }
        tx.commit()?;
        if cleared_repair {
            repair_sessions.remove(session);
        }

        completed_files += 1;
        if let Some(slot) = progress_slot {
            if let Ok(mut p) = slot.lock() {
                p.completed_files = completed_files;
                p.error_files = scan.errors;
            }
        }
    }

    if needs_v9_rebuild && !interrupted_by_pause && scan.errors == 0 {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR REPLACE INTO meta(key,value) VALUES(?1,'done')",
            [DSH_REBUILD_V9_KEY],
        )?;
        tx.commit()?;
    }

    if let Some(slot) = progress_slot {
        if let Ok(mut p) = slot.lock() {
            p.active = false;
            p.completed_files = completed_files;
            p.error_files = scan.errors;
            p.paused = interrupted_by_pause;
            p.resumable = interrupted_by_pause;
        }
    }

    let mut usage = usage::saved_totals(store, "deepseek")?;
    let mut hasher = DefaultHasher::new();
    saved.hash(&mut hasher);
    usage.dsh_revision = Some(format!("{:x}", hasher.finish()));
    usage.deepseek_sources = Some(deepseek::usage_source_summaries(store)?);
    if scan.errors > 0 {
        usage.status = SourceStatus::Partial;
        usage.unreadable_files = scan.errors;
        usage.warning =
            Some("部分 DSH 日志正在写入或无法读取，已保留可用记录，将自动重试。".into());
    } else if scan.found {
        usage.status = SourceStatus::Active;
    }
    Ok((usage, metrics))
}
