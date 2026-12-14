use crate::discovery::Agent;
use anyhow::{ensure, Result};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub struct Store {
    path: PathBuf,
}
#[derive(Serialize, Deserialize, Clone)]
pub struct Settings {
    pub agents: Vec<Agent>,
    pub enabled: Vec<String>,
    pub confirmed: bool,
}
pub const CURRENT_SCHEMA_VERSION: i32 = 11;
pub const ANTIGRAVITY_REPAIR_VERSION: i32 = 5;
const ANTIGRAVITY_REPAIR_KEY: &str = "antigravity_repair_version";
pub const DSH_REBUILD_V9_KEY: &str = "dsh_rebuild_v9";
pub const USAGE_DATA_VERSION_KEY: &str = "usage_data_version";
pub const DB_INSTANCE_EPOCH_KEY: &str = "db_instance_epoch";

fn generate_unique_epoch() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let mut sha = crate::updater::Sha256::new();
    let now = chrono::Utc::now();
    sha.update(&now.timestamp().to_le_bytes());
    sha.update(&now.timestamp_subsec_nanos().to_le_bytes());
    sha.update(&std::process::id().to_le_bytes());
    sha.update(&seq.to_le_bytes());
    for _ in 0..4 {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(seq);
        sha.update(&h.finish().to_le_bytes());
    }
    #[cfg(unix)]
    {
        use std::io::Read;
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            let mut buf = [0u8; 32];
            if f.read_exact(&mut buf).is_ok() {
                sha.update(&buf);
            }
        }
    }
    sha.finalize_hex()
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let store = Self { path: path.into() };
        let existed_nonempty = std::fs::metadata(path).map(|m| m.len() > 0).unwrap_or(false);
        let mut db = store.connect()?;
        if existed_nonempty {
            let cur_ver: i32 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            let has_tables: i64 = db.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
                [],
                |r| r.get(0),
            )?;
            if has_tables > 0 && cur_ver < CURRENT_SCHEMA_VERSION {
                // Create a unique WAL-safe backup BEFORE altering any schema on an existing database.
                if let Some(parent) = path.parent() {
                    let backup_dir = parent.join("backups");
                    std::fs::create_dir_all(&backup_dir)?;
                    let now = chrono::Utc::now();
                    let nanos = now.timestamp_subsec_nanos();
                    let pid = std::process::id();
                    let backup_path = backup_dir.join(format!(
                        "pre_migration_v{cur_ver}_to_v{CURRENT_SCHEMA_VERSION}_{}_{nanos}_{pid}.sqlite",
                        now.timestamp()
                    ));
                    db.execute("VACUUM INTO ?1", [backup_path.to_string_lossy().as_ref()])?;
                }
            }
        }
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
            CREATE TABLE IF NOT EXISTS settings(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS last_quota(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS quota_snapshots(
                provider TEXT NOT NULL,
                account_key TEXT NOT NULL,
                checked_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                data TEXT NOT NULL,
                PRIMARY KEY(provider, account_key)
            );
            CREATE INDEX IF NOT EXISTS quota_snapshots_provider_recent
                ON quota_snapshots(provider, updated_at DESC, checked_at DESC);
            CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS usage(
                provider TEXT,
                session TEXT,
                response TEXT,
                at INTEGER NOT NULL,
                tokens INTEGER NOT NULL,
                at_ns INTEGER,
                complete INTEGER NOT NULL DEFAULT 1,
                input_tokens INTEGER,
                cache_read_tokens INTEGER,
                output_tokens INTEGER,
                legacy INTEGER NOT NULL DEFAULT 0,
                input_at_ns INTEGER,
                cache_read_at_ns INTEGER,
                output_at_ns INTEGER,
                source_label TEXT,
                deepseek_checked INTEGER NOT NULL DEFAULT 0,
                cache_write_tokens INTEGER,
                reasoning_tokens INTEGER,
                model TEXT,
                project TEXT,
                account_id TEXT,
                attribution TEXT,
                conflict INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY(provider,session,response)
            );
            CREATE INDEX IF NOT EXISTS usage_date ON usage(provider,at);
            CREATE INDEX IF NOT EXISTS usage_at_prov ON usage(at,provider);
            CREATE INDEX IF NOT EXISTS usage_response ON usage(provider,response);
            CREATE TABLE IF NOT EXISTS dsh_candidates(
                session TEXT NOT NULL,
                response TEXT NOT NULL,
                account_scope TEXT NOT NULL DEFAULT '',
                at INTEGER NOT NULL,
                at_ns INTEGER NOT NULL,
                seq INTEGER,
                is_final INTEGER,
                tokens INTEGER NOT NULL,
                complete INTEGER NOT NULL DEFAULT 1,
                input_tokens INTEGER,
                cache_read_tokens INTEGER,
                cache_write_tokens INTEGER,
                output_tokens INTEGER,
                reasoning_tokens INTEGER,
                model TEXT,
                provider_name TEXT,
                attribution TEXT NOT NULL DEFAULT 'verified',
                project TEXT,
                duplicate_copies INTEGER NOT NULL DEFAULT 0,
                conflict_detail TEXT,
                PRIMARY KEY(session, response, account_scope)
            );
            CREATE INDEX IF NOT EXISTS dsh_candidates_response ON dsh_candidates(response, account_scope);
            CREATE TABLE IF NOT EXISTS usage_conflicts(
                provider TEXT NOT NULL,
                response TEXT NOT NULL,
                chosen_tokens INTEGER NOT NULL,
                chosen_source TEXT NOT NULL,
                conflicting_tokens INTEGER NOT NULL,
                conflicting_source TEXT NOT NULL,
                reason TEXT NOT NULL,
                detected_at INTEGER NOT NULL,
                PRIMARY KEY(provider, response)
            );
            CREATE TABLE IF NOT EXISTS project_aliases(
                project_key TEXT PRIMARY KEY,
                nickname TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS pricing_rules(
                id TEXT PRIMARY KEY,
                provider TEXT NOT NULL,
                model_pattern TEXT NOT NULL,
                effective_from TEXT NOT NULL,
                currency TEXT NOT NULL,
                input_micro_per_1m INTEGER NOT NULL,
                cache_read_micro_per_1m INTEGER NOT NULL,
                cache_write_micro_per_1m INTEGER NOT NULL,
                output_micro_per_1m INTEGER NOT NULL,
                source_label TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS budgets(
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                scope_kind TEXT NOT NULL,
                scope_value TEXT NOT NULL,
                period_kind TEXT NOT NULL,
                metric_kind TEXT NOT NULL,
                currency TEXT,
                target_value INTEGER NOT NULL,
                warn_pct INTEGER NOT NULL DEFAULT 80,
                enabled INTEGER NOT NULL DEFAULT 1,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS balance_history(
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                account_key TEXT NOT NULL,
                currency TEXT NOT NULL,
                topped_up_micro INTEGER NOT NULL,
                granted_micro INTEGER NOT NULL,
                total_micro INTEGER NOT NULL,
                observed_at INTEGER NOT NULL,
                source TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS balance_history_acc_cur ON balance_history(account_key, currency, observed_at);
            CREATE TABLE IF NOT EXISTS quota_observations(
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                provider TEXT NOT NULL,
                account_key TEXT NOT NULL,
                pool_key TEXT NOT NULL,
                window_label TEXT NOT NULL,
                remaining_pct REAL NOT NULL,
                reset_at INTEGER,
                observed_at INTEGER NOT NULL,
                source_kind TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS quota_obs_key ON quota_observations(provider, account_key, pool_key, observed_at);
            CREATE TABLE IF NOT EXISTS alert_rules(
                id TEXT PRIMARY KEY,
                provider TEXT NOT NULL,
                window_key TEXT NOT NULL DEFAULT '',
                currency TEXT NOT NULL DEFAULT '',
                threshold_kind TEXT NOT NULL,
                threshold_value INTEGER NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 1
            );
            CREATE TABLE IF NOT EXISTS notification_log(
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                dedup_key TEXT NOT NULL,
                provider TEXT NOT NULL,
                account_key TEXT NOT NULL,
                rule_kind TEXT NOT NULL,
                title TEXT NOT NULL,
                body TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                delivered INTEGER NOT NULL DEFAULT 1,
                suppressed_reason TEXT
            );
            CREATE INDEX IF NOT EXISTS notification_log_dedup ON notification_log(dedup_key, account_key, delivered);
            CREATE TABLE IF NOT EXISTS custom_log_dirs(
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                provider TEXT NOT NULL,
                path TEXT NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 1,
                created_at INTEGER NOT NULL,
                UNIQUE(provider, path)
            );
            CREATE TABLE IF NOT EXISTS deleted_tombstones(
                provider TEXT NOT NULL,
                session TEXT NOT NULL,
                response TEXT NOT NULL,
                deleted_at INTEGER NOT NULL,
                reason TEXT NOT NULL DEFAULT 'user_deleted',
                account_scope TEXT,
                PRIMARY KEY(provider, session, response)
            );
            CREATE TABLE IF NOT EXISTS cursors(provider TEXT, path TEXT, fingerprint TEXT, pos INTEGER NOT NULL, PRIMARY KEY(provider,path));
            CREATE TABLE IF NOT EXISTS dsh_repair_sessions(
                session TEXT PRIMARY KEY,
                reason TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS antigravity_repair_tasks(
                kind TEXT NOT NULL,
                target TEXT PRIMARY KEY,
                fingerprint TEXT,
                max_pos INTEGER,
                done INTEGER NOT NULL DEFAULT 0
            );",
        )?;
        migrate_usage_schema(&mut db)?;
        ensure_dsh_ambiguity_recheck(&mut db)?;
        let has_epoch: Option<String> = db
            .query_row(
                "SELECT value FROM meta WHERE key=?1",
                [DB_INSTANCE_EPOCH_KEY],
                |r| r.get(0),
            )
            .optional()?;
        if has_epoch.as_deref().map(str::trim).unwrap_or("").is_empty() {
            db.execute(
                "INSERT OR IGNORE INTO meta(key,value) VALUES(?1,?2)",
                rusqlite::params![DB_INSTANCE_EPOCH_KEY, generate_unique_epoch()],
            )?;
        }
        Ok(store)
    }
    pub fn connect(&self) -> Result<Connection> {
        let conn = Connection::open(&self.path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(conn)
    }
    pub fn db_path(&self) -> &Path {
        &self.path
    }
    pub fn usage_data_version(&self) -> Result<i64> {
        let ver: Option<String> = self
            .connect()?
            .query_row(
                "SELECT value FROM meta WHERE key=?1",
                [USAGE_DATA_VERSION_KEY],
                |r| r.get(0),
            )
            .optional()?;
        Ok(ver.and_then(|s| s.parse::<i64>().ok()).unwrap_or(0))
    }
    pub fn db_instance_epoch(&self) -> Result<String> {
        let val: Option<String> = self
            .connect()?
            .query_row(
                "SELECT value FROM meta WHERE key=?1",
                [DB_INSTANCE_EPOCH_KEY],
                |r| r.get(0),
            )
            .optional()?;
        Ok(val.unwrap_or_default())
    }
    pub fn rotate_instance_epoch_tx(tx: &rusqlite::Transaction<'_>) -> Result<String> {
        let prev: Option<String> = tx
            .query_row(
                "SELECT value FROM meta WHERE key=?1",
                [DB_INSTANCE_EPOCH_KEY],
                |r| r.get(0),
            )
            .optional()?;
        let mut next = generate_unique_epoch();
        if prev.as_deref() == Some(next.as_str()) {
            next = generate_unique_epoch();
        }
        tx.execute(
            "INSERT OR REPLACE INTO meta(key,value) VALUES(?1,?2)",
            rusqlite::params![DB_INSTANCE_EPOCH_KEY, &next],
        )?;
        Ok(next)
    }
    /// Strict production-format validation of persisted tables and JSON payloads.
    /// Allows a legitimately uninitialized fresh database (no `settings` row yet),
    /// but rejects any corrupted `settings.data`, `quota_snapshots.data`, `last_quota.data`,
    /// or missing core tables/columns.
    pub(crate) fn verify_stored_json_integrity(&self) -> Result<()> {
        use anyhow::Context;
        let db = self.connect()?;
        let required_tables = [
            "settings",
            "meta",
            "usage",
            "quota_snapshots",
            "cursors",
            "dsh_candidates",
            "usage_conflicts",
            "deleted_tombstones",
            "custom_log_dirs",
            "project_aliases",
            "pricing_rules",
            "budgets",
            "balance_history",
            "quota_observations",
            "alert_rules",
            "notification_log",
            "dsh_repair_sessions",
            "antigravity_repair_tasks",
        ];
        for tbl in required_tables {
            let exists: Option<String> = db
                .query_row(
                    "SELECT name FROM sqlite_master WHERE type='table' AND name=?1",
                    [tbl],
                    |r| r.get(0),
                )
                .optional()?;
            ensure!(exists.is_some(), "缺少核心数据表: {tbl}");
        }
        if let Some(raw) = db
            .query_row("SELECT data FROM settings WHERE id=1", [], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
        {
            let _parsed: Settings = serde_json::from_str(&raw)
                .context("settings.data 配置 JSON 损坏，无法按生产格式反序列化")?;
        }
        {
            let mut stmt = db.prepare("SELECT provider, data FROM quota_snapshots")?;
            let rows = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (prov, raw) = row?;
                let _q = deserialize_stored_quota(&prov, &raw)
                    .with_context(|| format!("quota_snapshots ({prov}) JSON 损坏"))?;
            }
        }
        if let Some(raw) = db
            .query_row("SELECT data FROM last_quota WHERE id=1", [], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
        {
            let _q = normalize_legacy_codex_quota(&raw)
                .context("last_quota.data JSON 损坏")?;
        }
        Ok(())
    }
    pub fn bump_usage_data_version_tx(tx: &rusqlite::Transaction<'_>) -> Result<i64> {
        let cur: i64 = tx
            .query_row(
                "SELECT value FROM meta WHERE key=?1",
                [USAGE_DATA_VERSION_KEY],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        let next = cur.saturating_add(1);
        tx.execute(
            "INSERT OR REPLACE INTO meta(key,value) VALUES(?1,?2)",
            rusqlite::params![USAGE_DATA_VERSION_KEY, next.to_string()],
        )?;
        Ok(next)
    }
    pub fn antigravity_repair_version(&self) -> Result<i32> {
        let ver: Option<String> = self
            .connect()?
            .query_row(
                "SELECT value FROM meta WHERE key=?1",
                [ANTIGRAVITY_REPAIR_KEY],
                |r| r.get(0),
            )
            .optional()?;
        Ok(ver.and_then(|s| s.parse::<i32>().ok()).unwrap_or(0))
    }
    pub fn antigravity_repair_pending(&self) -> Result<bool> {
        Ok(self.antigravity_repair_version()? < ANTIGRAVITY_REPAIR_VERSION)
    }
    pub fn mark_antigravity_repaired(&self) -> Result<()> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR REPLACE INTO meta(key,value) VALUES(?1,?2)",
            rusqlite::params![ANTIGRAVITY_REPAIR_KEY, ANTIGRAVITY_REPAIR_VERSION.to_string()],
        )?;
        tx.execute("DELETE FROM antigravity_repair_tasks WHERE done=1", [])?;
        tx.commit()?;
        Ok(())
    }
    pub fn settings(
        &self,
        force_scan: bool,
        scan: impl FnOnce() -> Vec<Agent>,
    ) -> Result<Settings> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let raw: Option<String> = tx
            .query_row("SELECT data FROM settings WHERE id=1", [], |r| r.get(0))
            .optional()?;
        let mut state = match raw {
            Some(raw) => {
                let mut s: Settings = serde_json::from_str(&raw)?;
                if force_scan {
                    s.agents = scan()
                }
                s
            }
            None => Settings {
                agents: scan(),
                enabled: vec![],
                confirmed: false,
            },
        };
        state
            .enabled
            .retain(|id| state.agents.iter().any(|agent| &agent.id == id));
        // Surface platforms that were removed from disk (neither installed nor log dir)
        // when SQLite still retains historical usage rows for them.
        let mut db_providers = std::collections::HashSet::new();
        {
            let mut stmt = tx.prepare("SELECT DISTINCT provider FROM usage")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            for row in rows {
                db_providers.insert(row?);
            }
        }
        for agent in &mut state.agents {
            let fallback_status = if agent.id == "deepseek" {
                "data"
            } else {
                "history"
            };
            if agent.status == "missing" && db_providers.contains(&agent.id) {
                agent.status = fallback_status.into();
            } else if (agent.status == "history" || (agent.id == "deepseek" && agent.status == "data"))
                && !db_providers.contains(&agent.id)
            {
                agent.status = "missing".into();
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO settings VALUES (1,?1)",
            [serde_json::to_string(&state)?],
        )?;
        tx.commit()?;
        Ok(state)
    }
    pub fn select(&self, ids: Vec<String>) -> Result<Settings> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let data: String =
            tx.query_row("SELECT data FROM settings WHERE id=1", [], |r| r.get(0))?;
        let mut state: Settings = serde_json::from_str(&data)?;
        for id in &ids {
            ensure!(
                state.agents.iter().any(|a| {
                    a.id == *id
                        && ((a.status != "missing" && a.status != "history")
                            || state.enabled.contains(id))
                }),
                "请先重新扫描以发现该工具"
            )
        }
        state.enabled = ids;
        state.confirmed = true;
        tx.execute(
            "UPDATE settings SET data=?1 WHERE id=1",
            [serde_json::to_string(&state)?],
        )?;
        tx.commit()?;
        Ok(state)
    }
    pub fn enabled_agent(&self, id: &str) -> Result<Agent> {
        let raw: String =
            self.connect()?
                .query_row("SELECT data FROM settings WHERE id=1", [], |r| r.get(0))?;
        let state: Settings = serde_json::from_str(&raw)?;
        ensure!(
            state.confirmed && state.enabled.iter().any(|p| p == id),
            "平台未启用"
        );
        state
            .agents
            .into_iter()
            .find(|a| a.id == id)
            .ok_or_else(|| anyhow::anyhow!("未知平台"))
    }
    pub fn cached_quota(&self) -> Result<Option<crate::quota::Quota>> {
        self.cached_quota_for("codex", None)
    }
    pub fn cached_quota_for(
        &self,
        provider: &str,
        account: Option<&str>,
    ) -> Result<Option<crate::quota::Quota>> {
        self.enabled_agent(provider)?;
        let db = self.connect()?;
        match account {
            Some(acc) => {
                for key in quota_lookup_keys(acc) {
                    if let Some(raw) = db
                        .query_row(
                            "SELECT data FROM quota_snapshots WHERE provider=?1 AND account_key=?2",
                            rusqlite::params![provider, key],
                            |r| r.get::<_, String>(0),
                        )
                        .optional()?
                    {
                        let q = deserialize_stored_quota(provider, &raw)?;
                        if quota_has_effective_data(&q) {
                            return Ok(Some(q));
                        }
                    }
                }
                Ok(None)
            }
            None => {
                if let Some(active_key) = active_quota_account_key_conn(&db, provider)? {
                    if let Some(raw) = db
                        .query_row(
                            "SELECT data FROM quota_snapshots WHERE provider=?1 AND account_key=?2",
                            rusqlite::params![provider, active_key],
                            |r| r.get::<_, String>(0),
                        )
                        .optional()?
                    {
                        let q = deserialize_stored_quota(provider, &raw)?;
                        if quota_has_effective_data(&q) {
                            return Ok(Some(q));
                        }
                    }
                    return Ok(None);
                }
                let mut stmt = db.prepare(
                    "SELECT data FROM quota_snapshots
                     WHERE provider=?1
                     ORDER BY checked_at DESC, updated_at DESC",
                )?;
                let rows = stmt.query_map([provider], |r| r.get::<_, String>(0))?;
                for row in rows {
                    let q = deserialize_stored_quota(provider, &row?)?;
                    if quota_has_effective_data(&q) {
                        return Ok(Some(q));
                    }
                }
                if provider == "codex" {
                    let legacy: Option<String> = db
                        .query_row("SELECT data FROM last_quota WHERE id=1", [], |r| r.get(0))
                        .optional()?;
                    if let Some(raw) = legacy {
                        let q = normalize_legacy_codex_quota(&raw)?;
                        if quota_has_effective_data(&q) {
                            return Ok(Some(q));
                        }
                    }
                }
                Ok(None)
            }
        }
    }
    pub fn has_active_quota_account(&self, provider: &str) -> Result<bool> {
        let db = self.connect()?;
        Ok(active_quota_account_key_conn(&db, provider)?.is_some())
    }
    pub fn active_quota_account_key(&self, provider: &str) -> Result<Option<String>> {
        let db = self.connect()?;
        active_quota_account_key_conn(&db, provider)
    }
    pub fn active_quota_timestamp(&self, provider: &str) -> Result<Option<i64>> {
        let db = self.connect()?;
        active_quota_timestamp_conn(&db, provider)
    }
    pub fn list_quota_snapshots(&self, provider: &str) -> Result<Vec<crate::quota::Quota>> {
        self.enabled_agent(provider)?;
        let db = self.connect()?;
        let mut stmt = db.prepare(
            "SELECT data FROM quota_snapshots
             WHERE provider=?1
             ORDER BY checked_at DESC, updated_at DESC",
        )?;
        let rows = stmt.query_map([provider], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            let q = deserialize_stored_quota(provider, &row?)?;
            if quota_has_effective_data(&q) {
                out.push(q);
            }
        }
        Ok(out)
    }
    pub fn quota_generation(&self, provider: &str) -> Result<i64> {
        let db = self.connect()?;
        quota_generation_conn(&db, provider)
    }
    pub fn clear_quota_for(&self, provider: &str) -> Result<()> {
        let _ = self.clear_quota_and_bump_generation(provider)?;
        Ok(())
    }
    pub fn clear_quota_and_bump_generation(&self, provider: &str) -> Result<i64> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM quota_snapshots WHERE provider=?1",
            [provider],
        )?;
        let active_key = quota_active_account_meta_key(provider);
        let active_at_key = quota_active_account_at_meta_key(provider);
        tx.execute(
            "DELETE FROM meta WHERE key=?1 OR key=?2",
            [&active_key, &active_at_key],
        )?;
        if provider == "codex" {
            tx.execute("DELETE FROM last_quota", [])?;
        }
        let next_gen = quota_generation_conn(&tx, provider)?.saturating_add(1);
        let gen_key = quota_generation_meta_key(provider);
        tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES(?1, ?2)",
            rusqlite::params![gen_key, next_gen.to_string()],
        )?;
        tx.commit()?;
        Ok(next_gen)
    }
    pub fn sync_provider_availability(
        &self,
        provider: &str,
        available: bool,
    ) -> Result<Option<Settings>> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let raw: Option<String> = tx
            .query_row("SELECT data FROM settings WHERE id=1", [], |r| r.get(0))
            .optional()?;
        let Some(raw) = raw else {
            return Ok(None);
        };
        let mut state: Settings = serde_json::from_str(&raw)?;
        let has_usage: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM usage WHERE provider=?1)",
            [provider],
            |r| r.get(0),
        )?;
        let mut changed = false;
        if let Some(agent) = state.agents.iter_mut().find(|a| a.id == provider) {
            let next_status = if available {
                "installed"
            } else if has_usage {
                if provider == "deepseek" {
                    "data"
                } else {
                    "history"
                }
            } else {
                "missing"
            };
            if agent.status != next_status {
                agent.status = next_status.into();
                changed = true;
            }
        }
        if changed {
            tx.execute(
                "UPDATE settings SET data=?1 WHERE id=1",
                [serde_json::to_string(&state)?],
            )?;
            tx.commit()?;
        }
        Ok(Some(state))
    }
    pub fn save_quota(&self, snapshot: &crate::quota::Quota) -> Result<()> {
        let provider = if snapshot.provider.trim().is_empty() {
            "codex"
        } else {
            snapshot.provider.as_str()
        };
        self.save_quota_for(provider, snapshot)
    }
    pub fn save_quota_for(
        &self,
        provider: &str,
        snapshot: &crate::quota::Quota,
    ) -> Result<()> {
        let _ = self.merge_quota_for(provider, snapshot)?;
        Ok(())
    }
    /// Merges a quota snapshot into `quota_snapshots` keyed by `(provider, stable account key)`.
    /// Empty payloads (`windows` empty and `ai_credits` absent) are rejected BEFORE account keying
    /// so an anonymous `{}` snapshot never creates a phantom row or hides a prior valid snapshot.
    /// Returns `(effective_snapshot, updated, note)`.
    pub fn merge_quota_for(
        &self,
        provider: &str,
        snapshot: &crate::quota::Quota,
    ) -> Result<(Option<crate::quota::Quota>, bool, Option<String>)> {
        let (q, updated, note, _stale) = self.merge_quota(provider, snapshot, None, None)?;
        Ok((q, updated, note))
    }

    /// Atomically merges `snapshot` ONLY if the provider's credential generation still equals
    /// `expected_generation`. Returns `(effective_snapshot, updated, note, stale)`.
    pub fn merge_quota_for_generation(
        &self,
        provider: &str,
        expected_generation: i64,
        snapshot: &crate::quota::Quota,
    ) -> Result<(Option<crate::quota::Quota>, bool, Option<String>, bool)> {
        self.merge_quota(provider, snapshot, None, Some(expected_generation))
    }

    pub(crate) fn merge_statusline(
        &self,
        snapshot: &crate::quota::Quota,
        payload_without_timestamp: Option<&serde_json::Value>,
    ) -> Result<(Option<crate::quota::Quota>, bool, Option<String>)> {
        let (q, updated, note, _stale) =
            self.merge_quota("antigravity", snapshot, payload_without_timestamp, None)?;
        Ok((q, updated, note))
    }

    fn merge_quota(
        &self,
        provider: &str,
        snapshot: &crate::quota::Quota,
        payload_without_timestamp: Option<&serde_json::Value>,
        expected_generation: Option<i64>,
    ) -> Result<(Option<crate::quota::Quota>, bool, Option<String>, bool)> {
        self.enabled_agent(provider)?;
        let mut stored = snapshot.clone();
        stored.provider = provider.to_string();
        if stored.source.trim().is_empty() && provider == "codex" {
            stored.source = "Codex CLI app-server".into();
        }
        if stored.source_kind.trim().is_empty() {
            stored.source_kind = if provider == "codex" {
                "live_query".into()
            } else {
                "local_snapshot".into()
            };
        }
        let account_key = quota_snapshot_account_key(&stored);
        let explicit_identity = quota_has_explicit_identity(&stored);
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some(expected_gen) = expected_generation {
            let current_gen = quota_generation_conn(&tx, provider)?;
            if current_gen != expected_gen {
                return Ok((None, false, None, true));
            }
        }
        let active_key = active_quota_account_key_conn(&tx, provider)?;
        let effective_active_key = match active_key.clone() {
            Some(k) => Some(k),
            None => latest_effective_quota_conn(&tx, provider, None)?
                .map(|q| quota_snapshot_account_key(&q)),
        };

        if provider == "antigravity" && stored.source_kind == "local_snapshot" {
            if let Some(other) = effective_active_key.as_deref().filter(|key| *key != account_key) {
                if (!explicit_identity && quota_has_effective_data(&stored))
                    || (explicit_identity && payload_without_timestamp.is_some())
                {
                    let cached = latest_effective_quota_conn(&tx, provider, Some(other))?;
                    return Ok((
                        cached,
                        false,
                        Some("本地快照无法确认账号切换，已保留当前账号额度".into()),
                        false,
                    ));
                }
            }
            if explicit_identity && payload_without_timestamp.is_some() && !quota_has_effective_data(&stored) {
                let cached = latest_effective_quota_conn(&tx, provider, effective_active_key.as_deref())?;
                return Ok((cached, false, Some("本地快照暂无有效额度".into()), false));
            }
        }

        // Guard BEFORE any DB write or active-account switch: a snapshot belonging to a
        // different account must carry newer timestamp evidence than the current active
        // account (equal timestamps are only accepted for live CLI queries in the same second).
        if let Some(cur_active) = effective_active_key.as_deref() {
            if cur_active != account_key && (explicit_identity || quota_has_effective_data(&stored))
            {
                let active_ts = active_quota_timestamp_conn(&tx, provider)?;
                let is_newer_account_evidence = match active_ts {
                    Some(cur_ts) => {
                        if stored.source_kind == "live_query" {
                            stored.checked_at >= cur_ts
                        } else {
                            stored.checked_at > cur_ts
                        }
                    }
                    None => true,
                };
                if !is_newer_account_evidence {
                    let active_cached =
                        latest_effective_quota_conn(&tx, provider, Some(cur_active))?;
                    return Ok((
                        active_cached,
                        false,
                        Some("检测到更早时间的其他账号旧快照，已保留当前活跃账号快照".into()),
                        false,
                    ));
                }
            }
        }

        // Check payload effectiveness BEFORE per-account insert/merge so `{}` never crowds out valid data,
        // while an explicit-identity empty payload switches active account and never leaks another account's quota.
        if !quota_has_effective_data(&stored) {
            if explicit_identity {
                set_active_quota_account_key_tx(&tx, provider, &account_key, stored.checked_at)?;
                if let Some(prev) = latest_effective_quota_conn(&tx, provider, Some(&account_key))?
                {
                    tx.commit()?;
                    return Ok((
                        Some(prev),
                        false,
                        Some("新载荷未包含有效额度数据，已保留该账号上次有效快照".into()),
                        false,
                    ));
                }
                tx.commit()?;
                return Ok((None, false, Some("该账号暂无有效额度快照".into()), false));
            }
            let prev = match active_key.as_deref() {
                Some(k) => latest_effective_quota_conn(&tx, provider, Some(k))?,
                None => latest_effective_quota_conn(&tx, provider, None)?,
            };
            if let Some(prev) = prev {
                tx.commit()?;
                return Ok((
                    Some(prev),
                    false,
                    Some("新载荷未包含有效额度数据，已保留上次有效快照".into()),
                    false,
                ));
            }
            let msg = if active_key.is_some() {
                "该账号暂无有效额度快照"
            } else {
                "暂无有效额度快照"
            };
            tx.commit()?;
            return Ok((None, false, Some(msg.into()), false));
        }

        let existing_raw: Option<String> = tx
            .query_row(
                "SELECT data FROM quota_snapshots WHERE provider=?1 AND account_key=?2",
                rusqlite::params![provider, account_key],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(raw) = existing_raw {
            let existing = deserialize_stored_quota(provider, &raw)?;
            if quota_has_effective_data(&existing) {
                if let Some(payload) = payload_without_timestamp {
                    if existing.source_kind == "live_query" {
                        return Ok((Some(existing), false, Some("已保留上次官方额度".into()), false));
                    }
                    // Resolve relative reset times against the old observation before comparing.
                    // Rewriting the same file must not move either the quota time or its reset.
                    let at_previous_time =
                        crate::quota::parse_antigravity_statusline_value(payload, existing.checked_at)?;
                    if at_previous_time == existing || serde_json::to_string(&at_previous_time)? == raw {
                        return Ok((Some(existing), false, None, false));
                    }
                }
                if existing.source_kind == "live_query"
                    && stored.source_kind != "live_query"
                    && stored.checked_at <= existing.checked_at
                {
                    if explicit_identity {
                        set_active_quota_account_key_tx(
                            &tx,
                            provider,
                            &account_key,
                            existing.checked_at.max(stored.checked_at),
                        )?;
                    }
                    tx.commit()?;
                    return Ok((
                        Some(existing),
                        false,
                        Some("已有较新的官方查询结果，已保留官方额度".into()),
                        false,
                    ));
                }
                if stored.checked_at < existing.checked_at {
                    if explicit_identity {
                        set_active_quota_account_key_tx(
                            &tx,
                            provider,
                            &account_key,
                            existing.checked_at,
                        )?;
                    }
                    tx.commit()?;
                    return Ok((
                        Some(existing),
                        false,
                        Some("检测到更早时间的旧快照，已保留较新快照".into()),
                        false,
                    ));
                }
                if existing == stored {
                    if explicit_identity {
                        set_active_quota_account_key_tx(
                            &tx,
                            provider,
                            &account_key,
                            existing.checked_at,
                        )?;
                    }
                    tx.commit()?;
                    return Ok((
                        Some(existing),
                        false,
                        Some("未检测到更新的快照，以下为上次采集结果".into()),
                        false,
                    ));
                }
            }
        }
        let encoded = serde_json::to_string(&stored)?;
        let updated_at = chrono::Utc::now().timestamp();
        tx.execute(
            "INSERT OR REPLACE INTO quota_snapshots(provider, account_key, checked_at, updated_at, data)
             VALUES(?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![provider, account_key, stored.checked_at, updated_at, encoded],
        )?;
        set_active_quota_account_key_tx(&tx, provider, &account_key, stored.checked_at)?;
        if provider == "codex" {
            tx.execute("INSERT OR REPLACE INTO last_quota VALUES (1,?1)", [&encoded])?;
        }
        if stored.source_kind == "live_query" {
            if !stored.balances.is_empty() {
                let _ = crate::economics::record_balance_history_tx(
                    &tx,
                    &account_key,
                    &stored.balances,
                    stored.checked_at,
                    &stored.source,
                );
            }
            if !stored.windows.is_empty() {
                let _ = crate::economics::record_quota_observations_tx(
                    &tx,
                    provider,
                    &account_key,
                    &stored.windows,
                    stored.checked_at,
                    &stored.source_kind,
                );
            }
        }
        tx.commit()?;
        Ok((Some(stored), true, None, false))
    }
}

fn quota_has_effective_data(q: &crate::quota::Quota) -> bool {
    !q.windows.is_empty()
        || q.ai_credits.is_some()
        || !q.balances.is_empty()
        || q.balance_available.is_some()
}

fn quota_has_explicit_identity(q: &crate::quota::Quota) -> bool {
    crate::quota::has_explicit_identity(q)
}

fn quota_active_account_meta_key(provider: &str) -> String {
    format!("quota_active_account:{provider}")
}

fn quota_active_account_at_meta_key(provider: &str) -> String {
    format!("quota_active_account_at:{provider}")
}

fn active_quota_account_key_conn(db: &Connection, provider: &str) -> Result<Option<String>> {
    let key = quota_active_account_meta_key(provider);
    let raw: Option<String> = db
        .query_row("SELECT value FROM meta WHERE key=?1", [&key], |r| r.get(0))
        .optional()?;
    Ok(raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
}

fn active_quota_account_at_conn(db: &Connection, provider: &str) -> Result<Option<i64>> {
    let key = quota_active_account_at_meta_key(provider);
    let raw: Option<String> = db
        .query_row("SELECT value FROM meta WHERE key=?1", [&key], |r| r.get(0))
        .optional()?;
    Ok(raw.and_then(|s| s.trim().parse::<i64>().ok()))
}

fn active_quota_timestamp_conn(db: &Connection, provider: &str) -> Result<Option<i64>> {
    let meta_ts = active_quota_account_at_conn(db, provider)?;
    let cached_ts = match active_quota_account_key_conn(db, provider)? {
        Some(active_key) => {
            latest_effective_quota_conn(db, provider, Some(&active_key))?.map(|q| q.checked_at)
        }
        None => latest_effective_quota_conn(db, provider, None)?.map(|q| q.checked_at),
    };
    Ok(match (meta_ts, cached_ts) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    })
}

fn quota_generation_meta_key(provider: &str) -> String {
    format!("quota_generation:{provider}")
}

fn quota_generation_conn(db: &Connection, provider: &str) -> Result<i64> {
    let key = quota_generation_meta_key(provider);
    let raw: Option<String> = db
        .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0))
        .optional()?;
    Ok(raw.and_then(|s| s.parse::<i64>().ok()).unwrap_or(0))
}

fn set_active_quota_account_key_tx(
    tx: &rusqlite::Transaction<'_>,
    provider: &str,
    account_key: &str,
    checked_at: i64,
) -> Result<()> {
    let prev_key = active_quota_account_key_conn(tx, provider)?;
    let prev_ts = active_quota_account_at_conn(tx, provider)?;
    let effective_ts = if prev_key.as_deref() == Some(account_key) {
        prev_ts.map_or(checked_at, |p| p.max(checked_at))
    } else {
        checked_at
    };
    let key = quota_active_account_meta_key(provider);
    tx.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES(?1, ?2)",
        rusqlite::params![key, account_key],
    )?;
    let ts_key = quota_active_account_at_meta_key(provider);
    tx.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES(?1, ?2)",
        rusqlite::params![ts_key, effective_ts.to_string()],
    )?;
    Ok(())
}

fn latest_effective_quota_conn(
    db: &Connection,
    provider: &str,
    account_key: Option<&str>,
) -> Result<Option<crate::quota::Quota>> {
    if let Some(key) = account_key {
        let raw: Option<String> = db
            .query_row(
                "SELECT data FROM quota_snapshots WHERE provider=?1 AND account_key=?2",
                rusqlite::params![provider, key],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(raw) = raw {
            let q = deserialize_stored_quota(provider, &raw)?;
            if quota_has_effective_data(&q) {
                return Ok(Some(q));
            }
        }
        return Ok(None);
    }
    let mut stmt = db.prepare(
        "SELECT data FROM quota_snapshots
         WHERE provider=?1
         ORDER BY checked_at DESC, updated_at DESC",
    )?;
    let rows = stmt.query_map([provider], |r| r.get::<_, String>(0))?;
    for row in rows {
        let q = deserialize_stored_quota(provider, &row?)?;
        if quota_has_effective_data(&q) {
            return Ok(Some(q));
        }
    }
    Ok(None)
}

fn quota_legacy_account_key(account: &str) -> String {
    let trimmed = account.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        "_default".into()
    } else {
        trimmed
    }
}

pub fn quota_snapshot_account_key(snapshot: &crate::quota::Quota) -> String {
    if let Some(id) = snapshot
        .account_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return format!("id:{}", id.to_ascii_lowercase());
    }
    quota_legacy_account_key(&snapshot.account)
}

fn quota_lookup_keys(account: &str) -> Vec<String> {
    let trimmed = account.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return vec!["_default".into()];
    }
    if trimmed.starts_with("id:") {
        vec![trimmed]
    } else if trimmed.starts_with("sha256:") {
        vec![format!("id:{trimmed}"), trimmed]
    } else {
        vec![format!("id:{trimmed}"), trimmed]
    }
}

fn deserialize_stored_quota(provider: &str, raw: &str) -> Result<crate::quota::Quota> {
    let mut q: crate::quota::Quota = serde_json::from_str(raw)?;
    if q.provider.trim().is_empty() {
        q.provider = provider.to_string();
    }
    if q.source.trim().is_empty() && provider == "codex" {
        q.source = "Codex CLI app-server".into();
    }
    if q.source_kind.trim().is_empty() {
        q.source_kind = if provider == "codex" {
            "live_query".into()
        } else {
            "local_snapshot".into()
        };
    }
    Ok(q)
}

/// Only used for migrating pre-v6 Codex `last_quota(id=1)` rows that predated `remaining_percent`.
fn normalize_legacy_codex_quota(raw: &str) -> Result<crate::quota::Quota> {
    let val: serde_json::Value = serde_json::from_str(raw)?;
    let mut q = deserialize_stored_quota("codex", raw)?;
    if let Some(arr) = val.get("windows").and_then(|v| v.as_array()) {
        for (w, raw_w) in q.windows.iter_mut().zip(arr.iter()) {
            let has_explicit_pct = raw_w.get("remaining_percent").is_some();
            let has_used = raw_w.get("used").and_then(|v| v.as_f64()).is_some();
            if !has_explicit_pct
                && w.remaining_percent.is_none()
                && w.remaining_amount.is_none()
                && !w.disabled
                && has_used
            {
                w.remaining_percent = Some((100.0 - w.used).clamp(0.0, 100.0));
            }
        }
    }
    Ok(q)
}

fn migrate_usage_schema(db: &mut Connection) -> Result<()> {
    let version: i32 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version >= CURRENT_SCHEMA_VERSION {
        return Ok(());
    }
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut existing = std::collections::HashSet::new();
    {
        let mut stmt = tx.prepare("PRAGMA table_info(usage)")?;
        let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for col in cols {
            existing.insert(col?);
        }
    }
    for required in ["provider", "session", "response", "at", "tokens"] {
        ensure!(
            existing.contains(required),
            "数据库 usage 表缺少必要列: {required}"
        );
    }
    for (col, ddl) in [
        ("at_ns", "ALTER TABLE usage ADD COLUMN at_ns INTEGER"),
        (
            "complete",
            "ALTER TABLE usage ADD COLUMN complete INTEGER NOT NULL DEFAULT 1",
        ),
        (
            "input_tokens",
            "ALTER TABLE usage ADD COLUMN input_tokens INTEGER",
        ),
        (
            "cache_read_tokens",
            "ALTER TABLE usage ADD COLUMN cache_read_tokens INTEGER",
        ),
        (
            "output_tokens",
            "ALTER TABLE usage ADD COLUMN output_tokens INTEGER",
        ),
        (
            "legacy",
            "ALTER TABLE usage ADD COLUMN legacy INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "input_at_ns",
            "ALTER TABLE usage ADD COLUMN input_at_ns INTEGER",
        ),
        (
            "cache_read_at_ns",
            "ALTER TABLE usage ADD COLUMN cache_read_at_ns INTEGER",
        ),
        (
            "output_at_ns",
            "ALTER TABLE usage ADD COLUMN output_at_ns INTEGER",
        ),
        (
            "source_label",
            "ALTER TABLE usage ADD COLUMN source_label TEXT",
        ),
        (
            "deepseek_checked",
            "ALTER TABLE usage ADD COLUMN deepseek_checked INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "cache_write_tokens",
            "ALTER TABLE usage ADD COLUMN cache_write_tokens INTEGER",
        ),
        (
            "reasoning_tokens",
            "ALTER TABLE usage ADD COLUMN reasoning_tokens INTEGER",
        ),
        ("model", "ALTER TABLE usage ADD COLUMN model TEXT"),
        ("project", "ALTER TABLE usage ADD COLUMN project TEXT"),
        ("account_id", "ALTER TABLE usage ADD COLUMN account_id TEXT"),
        ("attribution", "ALTER TABLE usage ADD COLUMN attribution TEXT"),
        (
            "conflict",
            "ALTER TABLE usage ADD COLUMN conflict INTEGER NOT NULL DEFAULT 0",
        ),
    ] {
        if !existing.contains(col) {
            tx.execute(ddl, [])?;
        }
    }

    if version < 3 {
        // Detect pre-v3 databases (v0, 7d76bf1 v2, 7b1ecd9 v2) that already hold Antigravity rows or cursors.
        let has_antigravity_data: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM usage WHERE provider='antigravity')
                 OR EXISTS(SELECT 1 FROM cursors WHERE provider='antigravity')",
            [],
            |r| r.get(0),
        )?;
        if has_antigravity_data {
            // Preserve Antigravity cursors so one-shot history repair only re-reads the proven
            // collected byte prefix [0..pos) even if Antigravity was disabled before upgrading.
            // Codex and Claude rows/cursors remain untouched.
            tx.execute(
                "UPDATE usage SET legacy=1 WHERE provider='antigravity'",
                [],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO antigravity_repair_tasks(kind, target, fingerprint, max_pos, done)
                 SELECT 'cursor', path, fingerprint, pos, 0
                 FROM cursors
                 WHERE provider='antigravity' AND pos >= 0",
                [],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO meta(key,value) VALUES(?1,?2)",
                rusqlite::params![ANTIGRAVITY_REPAIR_KEY, "4"],
            )?;
        } else {
            tx.execute(
                "INSERT OR REPLACE INTO meta(key,value) VALUES(?1,?2)",
                rusqlite::params![ANTIGRAVITY_REPAIR_KEY, ANTIGRAVITY_REPAIR_VERSION.to_string()],
            )?;
        }
    } else if version == 3 {
        // v3 DB from 969f12a / 9c9f61a: old cursors were already deleted by v3 migration.
        let rep: i32 = tx
            .query_row(
                "SELECT value FROM meta WHERE key=?1",
                [ANTIGRAVITY_REPAIR_KEY],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(0);
        if rep >= 3 {
            tx.execute(
                "INSERT OR REPLACE INTO meta(key,value) VALUES(?1,?2)",
                rusqlite::params![ANTIGRAVITY_REPAIR_KEY, ANTIGRAVITY_REPAIR_VERSION.to_string()],
            )?;
        } else {
            let has_legacy: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM usage WHERE provider='antigravity' AND legacy=1)",
                [],
                |r| r.get(0),
            )?;
            if has_legacy {
                tx.execute(
                    "INSERT OR REPLACE INTO antigravity_repair_tasks(kind, target, fingerprint, max_pos, done)
                     SELECT DISTINCT 'session', session, NULL, NULL, 0
                     FROM usage
                     WHERE provider='antigravity' AND legacy=1",
                    [],
                )?;
                tx.execute(
                    "INSERT OR REPLACE INTO meta(key,value) VALUES(?1,?2)",
                    rusqlite::params![ANTIGRAVITY_REPAIR_KEY, "4"],
                )?;
            } else {
                tx.execute(
                    "INSERT OR REPLACE INTO meta(key,value) VALUES(?1,?2)",
                    rusqlite::params![ANTIGRAVITY_REPAIR_KEY, ANTIGRAVITY_REPAIR_VERSION.to_string()],
                )?;
            }
        }
    } else if version == 4 {
        // v4 DB from 02c6166:
        // Keep any unfinished tasks intact, and re-queue sessions left purely `legacy=1`
        // (such as `7b1ecd9 -> 969f12a -> 02c6166` where 02c6166 only knew 7d76bf1 rules).
        // Sessions already containing `legacy=0` rows are left untouched to avoid deleting user history
        // without provenance.
        tx.execute(
            "INSERT OR IGNORE INTO antigravity_repair_tasks(kind, target, fingerprint, max_pos, done)
             SELECT DISTINCT 'session', u.session, NULL, NULL, 0
             FROM usage u
             WHERE u.provider='antigravity' AND u.legacy=1
               AND NOT EXISTS(
                   SELECT 1 FROM usage u2
                   WHERE u2.provider='antigravity' AND u2.session=u.session AND u2.legacy=0
               )
               AND NOT EXISTS(
                   SELECT 1 FROM antigravity_repair_tasks t
                   WHERE t.done=0
                     AND (
                         (t.kind='session' AND t.target=u.session)
                         OR (t.kind='cursor' AND (
                             t.target LIKE '%/' || u.session || '/.system_generated/logs/transcript.jsonl'
                             OR t.target LIKE '%\\' || u.session || '\\.system_generated\\logs\\transcript.jsonl'
                         ))
                     )
               )",
            [],
        )?;
        let has_pending_tasks: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM antigravity_repair_tasks WHERE done=0)",
            [],
            |r| r.get(0),
        )?;
        let target_ver = if has_pending_tasks {
            "4".to_string()
        } else {
            ANTIGRAVITY_REPAIR_VERSION.to_string()
        };
        tx.execute(
            "INSERT OR REPLACE INTO meta(key,value) VALUES(?1,?2)",
            rusqlite::params![ANTIGRAVITY_REPAIR_KEY, target_ver],
        )?;
    }
    if version < 6 {
        if let Some(legacy_codex) = tx
            .query_row("SELECT data FROM last_quota WHERE id=1", [], |r| r.get::<_, String>(0))
            .optional()?
        {
            if let Ok(q) = normalize_legacy_codex_quota(&legacy_codex) {
                let encoded = serde_json::to_string(&q)?;
                let acc_key = quota_snapshot_account_key(&q);
                tx.execute(
                    "INSERT OR IGNORE INTO quota_snapshots(provider, account_key, checked_at, updated_at, data)
                     VALUES('codex', ?1, ?2, ?2, ?3)",
                    rusqlite::params![acc_key, q.checked_at, encoded],
                )?;
            }
        }
    }
    // Exclude invalid pre-v8 counters from verified sums without discarding the
    // response key. A later valid log entry can still replace this record.
    tx.execute(
        "UPDATE usage SET complete=0, legacy=0,
            input_tokens=CASE WHEN input_tokens>=0 THEN input_tokens END,
            cache_read_tokens=CASE WHEN cache_read_tokens>=0 THEN cache_read_tokens END,
            output_tokens=CASE WHEN output_tokens>=0 THEN output_tokens END
         WHERE provider IN ('codex','claude')
           AND (tokens<0 OR input_tokens<0 OR cache_read_tokens<0 OR output_tokens<0)",
        [],
    )?;
    if version < 9 {
        // Seed dsh_candidates from existing v8 DSH usage rows so records whose source files
        // were already deleted stay safely preserved, then schedule one controlled re-scan of
        // remaining on-disk DSH sessions to restore cross-session duplicate references.
        tx.execute(
            "INSERT OR IGNORE INTO dsh_candidates(
                session, response, account_scope, at, at_ns, seq, is_final, tokens, complete,
                input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, reasoning_tokens,
                model, provider_name, attribution, project, duplicate_copies
             )
             SELECT session, response, COALESCE(account_id, ''), at, COALESCE(at_ns, at * 1000000000),
                    NULL, NULL, tokens, complete, input_tokens, cache_read_tokens, cache_write_tokens,
                    output_tokens, reasoning_tokens, model, 'deepseek', COALESCE(attribution, 'verified'),
                    project, 0
             FROM usage
             WHERE provider='deepseek' AND source_label='dsh'",
            [],
        )?;
        let has_dsh_state: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM cursors WHERE provider='dsh')
                 OR EXISTS(SELECT 1 FROM usage WHERE provider='deepseek' AND source_label='dsh')",
            [],
            |r| r.get(0),
        )?;
        if has_dsh_state {
            tx.execute(
                "INSERT OR REPLACE INTO meta(key,value) VALUES(?1,'pending')",
                [DSH_REBUILD_V9_KEY],
            )?;
        }
    }
    if version < 10 {
        // v10: Add explicit `account_scope` to `deleted_tombstones` without clearing any legacy rows!
        let has_tomb_scope: bool = tx
            .prepare("PRAGMA table_info(deleted_tombstones)")?
            .query_map([], |r| r.get::<_, String>(1))?
            .any(|c| c.ok().as_deref() == Some("account_scope"));
        if !has_tomb_scope {
            tx.execute("ALTER TABLE deleted_tombstones ADD COLUMN account_scope TEXT", [])?;
        }
        // 1) Any tombstone whose canonical response already carries `#acct:<scope>` has exact proven scope.
        tx.execute(
            "UPDATE deleted_tombstones
             SET account_scope = substr(response, instr(response, '#acct:') + 6)
             WHERE account_scope IS NULL AND instr(response, '#acct:') > 0",
            [],
        )?;
        // 2) Non-DeepSeek providers do not use DSH `#acct:` response multiplexing; scope them to ''.
        tx.execute(
            "UPDATE deleted_tombstones
             SET account_scope = ''
             WHERE account_scope IS NULL AND provider != 'deepseek'",
            [],
        )?;
        // 3) For legacy v9 DeepSeek bare tombstones (`response` without `#acct:`):
        //    - If the SAME `(session, deleted_at)` ALREADY has a sibling `#acct:` tombstone for the
        //      same base response, that bare row came from the pre-v10 dsh_candidates bug; narrow it
        //      to unknown-account scope `''` so deleted Account A & unknown stay excluded while
        //      innocent Account B is NOT wiped out.
        //    - Otherwise (genuinely ambiguous legacy bare tombstone with no `#acct:` sibling), keep
        //      `account_scope = NULL` and mark `reason = 'legacy_unscoped'` for conservative handling
        //      (never silently resurrects user-deleted data; user can explicitly restore via allow_reimport).
        tx.execute(
            "UPDATE deleted_tombstones
             SET account_scope = '',
                 reason = CASE WHEN reason = 'user_deleted' THEN 'migrated_v9_scoped_empty' ELSE reason END
             WHERE provider = 'deepseek'
               AND account_scope IS NULL
               AND instr(response, '#acct:') = 0
               AND EXISTS (
                   SELECT 1 FROM deleted_tombstones sib
                   WHERE sib.provider = 'deepseek'
                     AND sib.session = deleted_tombstones.session
                     AND sib.deleted_at = deleted_tombstones.deleted_at
                     AND instr(sib.response, '#acct:') > 0
                     AND substr(sib.response, 1, instr(sib.response, '#acct:') - 1) = deleted_tombstones.response
               )",
            [],
        )?;
        tx.execute(
            "UPDATE deleted_tombstones
             SET reason = 'legacy_unscoped'
             WHERE provider = 'deepseek'
               AND account_scope IS NULL
               AND instr(response, '#acct:') = 0
               AND reason = 'user_deleted'",
            [],
        )?;
    }
    if version < 11 {
        // v11: Comprehensive, idempotent disambiguation & durable repair for BOTH v9->v11
        // AND already-upgraded v10->v11 databases (never touches other providers' cursors!).
        //
        // Step 1: Identify v9 redundant bare tombstones where a sibling `#acct:` tombstone was
        // written in the EXACT same `(session, deleted_at)` transaction AND `usage` STILL preserves
        // a live DSH unknown-account record (`provider='deepseek', source_label='dsh', response=X,
        // COALESCE(account_id,'')=''`). That live `usage` row is positive proof the user did NOT
        // delete the unknown-account record — remove ONLY that proven-redundant bare artifact
        // while keeping the `#acct:` tombstone intact!
        tx.execute(
            "DELETE FROM deleted_tombstones
             WHERE provider = 'deepseek'
               AND instr(response, '#acct:') = 0
               AND reason IN ('user_deleted', 'migrated_v9_scoped_empty', 'v9_ambiguous_empty_scope')
               AND EXISTS (
                   SELECT 1 FROM deleted_tombstones sib
                   WHERE sib.provider = 'deepseek'
                     AND sib.session = deleted_tombstones.session
                     AND sib.deleted_at = deleted_tombstones.deleted_at
                     AND instr(sib.response, '#acct:') > 0
                     AND substr(sib.response, 1, instr(sib.response, '#acct:') - 1) = deleted_tombstones.response
               )
               AND EXISTS (
                   SELECT 1 FROM usage u
                   WHERE u.provider = 'deepseek'
                     AND u.source_label = 'dsh'
                     AND u.response = deleted_tombstones.response
                     AND COALESCE(u.account_id, '') = ''
                     AND (
                         u.session = deleted_tombstones.session
                         OR EXISTS (
                             SELECT 1 FROM dsh_candidates c
                             WHERE c.session = deleted_tombstones.session
                               AND c.response = deleted_tombstones.response
                               AND c.account_scope = ''
                         )
                     )
               )",
            [],
        )?;

        // Step 2: If a v9/v10 paired bare tombstone has NO live unknown-account row in `usage`,
        // NEVER trust `dsh_candidates` alone to resurrect it (v9 rescans rewrote candidates!).
        // Keep `account_scope = ''` conservatively so deleted unknown records stay deleted;
        // if an unknown-account candidate exists in `dsh_candidates`, tag reason as
        // `v9_ambiguous_empty_scope` so Diagnostics explains the conservative exclusion & recovery.
        tx.execute(
            "UPDATE deleted_tombstones
             SET reason = 'v9_ambiguous_empty_scope'
             WHERE provider = 'deepseek'
               AND account_scope = ''
               AND reason = 'migrated_v9_scoped_empty'
               AND EXISTS (
                   SELECT 1 FROM dsh_candidates c
                   WHERE c.session = deleted_tombstones.session
                     AND c.response = deleted_tombstones.response
                     AND c.account_scope = ''
               )",
            [],
        )?;

        // Step 3: Enqueue ONLY affected DSH sessions into durable `dsh_repair_sessions` so the
        // next normal `dsh::update` recovers known-account records wrongly suppressed by v9 even
        // when the external log file is untouched and an old v9/v10 cursor already exists!
        // Never touches Codex, Claude Code, Antigravity, or unrelated DSH sessions.
        let now_ts = chrono::Utc::now().timestamp();
        // 3a) Any session with a non-tombstoned `dsh_candidates` row whose canonical `usage` row
        //     is missing (handles v9 already-rescanned AND already-upgraded v10 databases!).
        tx.execute(
            "INSERT OR IGNORE INTO dsh_repair_sessions(session, reason, created_at)
             SELECT DISTINCT c.session, 'v11_missing_usage_reconcile', ?1
             FROM dsh_candidates c
             WHERE NOT EXISTS (
                 SELECT 1 FROM usage u
                 WHERE u.provider = 'deepseek'
                   AND u.response = CASE
                       WHEN c.account_scope = '' THEN c.response
                       ELSE c.response || '#acct:' || c.account_scope
                   END
             )
               AND NOT EXISTS (
                   SELECT 1 FROM deleted_tombstones t
                   WHERE t.provider = 'deepseek'
                     AND t.session = c.session
                     AND (
                         t.response = CASE
                             WHEN c.account_scope = '' THEN c.response
                             ELSE c.response || '#acct:' || c.account_scope
                         END
                         OR (c.account_scope != '' AND t.response = c.response AND t.account_scope IS NULL)
                     )
               )",
            rusqlite::params![now_ts],
        )?;
        // 3b) Also enqueue any session carrying a migrated v9 paired tombstone AND an existing
        //     DSH cursor, so even if v9 suppressed a known account without retaining its candidate,
        //     a single targeted re-read recovers all non-tombstoned accounts while keeping deleted
        //     accounts excluded.
        tx.execute(
            "INSERT OR IGNORE INTO dsh_repair_sessions(session, reason, created_at)
             SELECT DISTINCT t.session, 'v11_paired_tombstone_cursor_recheck', ?1
             FROM deleted_tombstones t
             WHERE t.provider = 'deepseek'
               AND t.reason IN ('migrated_v9_scoped_empty', 'v9_ambiguous_empty_scope')
               AND EXISTS (
                   SELECT 1 FROM cursors cur
                   WHERE cur.provider = 'dsh' AND cur.path = t.session
               )",
            rusqlite::params![now_ts],
        )?;
    }
    tx.execute_batch(&format!("PRAGMA user_version={CURRENT_SCHEMA_VERSION};"))?;
    tx.commit()?;
    Ok(())
}

/// Idempotently schedules a one-shot raw-log verification for any remaining unchecked
/// `migrated_v9_scoped_empty` DeepSeek tombstone — covering BOTH freshly migrated databases
/// AND already-upgraded v11 databases without bumping the schema version or incurring repeat
/// scans once resolved.
fn ensure_dsh_ambiguity_recheck(db: &mut Connection) -> Result<()> {
    let has_unchecked: bool = db.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM deleted_tombstones
            WHERE provider = 'deepseek'
              AND account_scope = ''
              AND reason = 'migrated_v9_scoped_empty'
        )",
        [],
        |r| r.get(0),
    )?;
    if !has_unchecked {
        return Ok(());
    }
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    // If an unknown-account candidate already exists in `dsh_candidates` (without a live usage row),
    // persist `v9_ambiguous_empty_scope` immediately.
    tx.execute(
        "UPDATE deleted_tombstones
         SET reason = 'v9_ambiguous_empty_scope'
         WHERE provider = 'deepseek'
           AND account_scope = ''
           AND reason = 'migrated_v9_scoped_empty'
           AND EXISTS (
               SELECT 1 FROM dsh_candidates c
               WHERE c.session = deleted_tombstones.session
                 AND c.response = deleted_tombstones.response
                 AND c.account_scope = ''
           )
           AND NOT EXISTS (
               SELECT 1 FROM usage u
               WHERE u.provider = 'deepseek'
                 AND u.source_label = 'dsh'
                 AND u.response = deleted_tombstones.response
                 AND COALESCE(u.account_id, '') = ''
           )",
        [],
    )?;
    // Enqueue ONLY sessions that still carry an unchecked `migrated_v9_scoped_empty` tombstone so
    // the next normal `dsh::update` inspects the local raw log once and persists either
    // `v9_ambiguous_empty_scope` (real unknown candidate collided) or `migrated_v9_empty_unmatched`
    // (no unknown-account record existed in that session). Never touches other providers' cursors.
    let now_ts = chrono::Utc::now().timestamp();
    tx.execute(
        "INSERT OR IGNORE INTO dsh_repair_sessions(session, reason, created_at)
         SELECT DISTINCT t.session, 'v11_tombstone_ambiguity_check', ?1
         FROM deleted_tombstones t
         WHERE t.provider = 'deepseek'
           AND t.account_scope = ''
           AND t.reason = 'migrated_v9_scoped_empty'",
        rusqlite::params![now_ts],
    )?;
    tx.commit()?;
    Ok(())
}
