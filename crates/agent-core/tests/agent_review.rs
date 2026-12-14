use agent_core::{discovery::Agent, dsh, history, store::Store};
use anyhow::Result;
use serde_json::{json, Value};
use std::{fs, path::Path};
use tempfile::tempdir;

fn store(dir: &Path) -> Result<Store> {
    let s = Store::open(&dir.join("test.sqlite"))?;
    s.settings(false, || {
        ["deepseek", "codex"]
            .map(|id| Agent {
                id: id.into(),
                name: id.into(),
                status: "installed".into(),
                binary: None,
            })
            .to_vec()
    })?;
    s.select(vec!["deepseek".into(), "codex".into()])?;
    Ok(s)
}

fn frame(event: Value) -> Vec<u8> {
    zstd::stream::encode_all(format!("{event}\n").as_bytes(), 1).unwrap()
}

use agent_core::{analytics, data_mgmt as dm, economics as eco};
#[test]
fn compare_data() -> Result<()> {
    let dir = tempdir()?;
    let s = store(dir.path())?;
    s.connect()?.execute("INSERT INTO usage(provider,session,response,at,tokens) VALUES ('codex','c','shared',?1,99),('deepseek','d','shared',?1,100)",[chrono::Utc::now().timestamp()])?;
    let mut diffs = Vec::new();
    for both in [true, false] {
        if !both {
            s.select(vec!["deepseek".into()])?;
        }
        for p in [None, Some("deepseek")] {
            let dashboard = history::dashboard_stats(&s, p)?.tokens_total;
            let costs = eco::query_cost_report(&s, p, false, None, None)?.total_verified_tokens;
            let export =
                dm::export_usage_filtered(&s, p, false, None, None, "json")?.verified_tokens_sum;
            let analysis = analytics::query_analytics(&s, p, false, None, None, None, None, None)?
                .total_verified_tokens;
            if dashboard != Some(analysis) || costs != analysis || export != analysis {
                diffs.push((both, p, dashboard, analysis, costs, export));
            }
            println!("both={both} scope={p:?}, dash={dashboard:?} costs={costs} export={export} analysis={analysis}");
        }
    }
    assert!(diffs.is_empty(), "scope mismatch {diffs:?}");
    Ok(())
}
#[test]
fn costs() -> Result<()> {
    let dir = tempdir()?;
    let s = store(dir.path())?;
    s.connect()?.execute("INSERT INTO usage(provider,session,response,at,tokens,model,input_tokens,cache_read_tokens,output_tokens) VALUES('codex','c','r',?1,1000000,'ownmodel',1000000,600000,0)",[chrono::Utc::now().timestamp()])?;
    eco::upsert_pricing_rule(
        &s,
        &eco::PricingRule {
            id: "a".into(),
            provider: "codex".into(),
            model_pattern: "ownmodel".into(),
            effective_from: "2022-01-01".into(),
            currency: "USD".into(),
            input_micro_per_1m: 10000000,
            cache_read_micro_per_1m: 1000000,
            cache_write_micro_per_1m: 0,
            output_micro_per_1m: 0,
            source_label: "test".into(),
            is_custom: true,
        },
    )?;
    assert_eq!(
        eco::query_cost_report(&s, None, false, None, None)?.currencies[0].subscription_equiv_micro,
        4600000
    );
    Ok(())
}
#[test]
fn restore_failed() -> Result<()> {
    let dir = tempdir()?;
    let s = store(dir.path())?;
    s.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens) VALUES('codex','c','r',?1,90)",
        [chrono::Utc::now().timestamp()],
    )?;
    let b = dir.path().join("legacy.sqlite");
    rusqlite::Connection::open(&b)?.execute_batch("PRAGMA user_version=8; CREATE TABLE usage(at INTEGER,tokens INTEGER,complete INTEGER,legacy INTEGER);")?;

    let res = dm::restore_database_backup(&s, &b, &dir.path().join("safety"));
    assert!(res.is_err());
    assert_eq!(
        s.connect()?
            .query_row("select count(*) from usage", [], |r| r.get::<_, i64>(0))?,
        1
    );
    Ok(())
}

#[test]
fn middle_rewrite() -> Result<()> {
    let dir = tempdir()?;
    let s = store(dir.path())?;
    let root = dir.path().join("sessions");
    let f = root.join("project/session-x/session.jsonl.zstd");
    fs::create_dir_all(f.parent().unwrap())?;
    let r = |id: &str, t: i64| {
        frame(
            json!({"type":"assistant/message","time":1796000000000i64,"data":{"message":{"id":id,"source":{"model":"deepseek-chat"}},"usage":{"totalTokens":t}}}),
        )
    };
    let prefix: Vec<u8> = (0..40).flat_map(|k| r(&format!("x{k}"), 1)).collect();
    let tail: Vec<u8> = (0..8).flat_map(|k| r(&format!("y{k}"), 1)).collect();
    let first = r("id1", 21);
    let mut v = 22;
    while r("id1", v).len() != first.len() && v < 100 {
        v += 1;
    }
    assert_eq!(first.len(), r("id1", v).len());
    fs::write(&f, [prefix.clone(), first, tail.clone()].concat())?;
    let roots = [root];
    dsh::update(&s, &roots)?;
    fs::write(&f, [prefix, r("id1", v), tail, r("last", 5)].concat())?;
    dsh::update(&s, &roots)?;
    let clean = tempdir()?;
    let b = store(clean.path())?;
    dsh::update(&b, &roots)?;
    assert_eq!(
        history::dashboard_stats(&s, None)?.tokens_total,
        history::dashboard_stats(&b, None)?.tokens_total
    );
    Ok(())
}
#[test]
fn import_model() -> Result<()> {
    let dir = tempdir()?;
    let s = store(dir.path())?;
    let v = json!({"id":"id123","created":1796000000,"model":"deepseek-chat","usage":{"prompt_tokens":30,"completion_tokens":10,"total_tokens":40}});
    let got = agent_core::deepseek::import_usage_records(&s, &v.to_string(), "api")?;
    assert_eq!(got.imported, 1);
    assert_eq!(
        s.connect()?
            .query_row("SELECT model from usage limit 1", [], |r| r
                .get::<_, Option<String>>(0))?
            .as_deref(),
        Some("deepseek-chat")
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Extended review regression tests (preserving Codex's 5 tests above verbatim)
// ---------------------------------------------------------------------------

#[test]
fn review_restore_wal_backup_same_file_reject_and_auto_rollback_on_hook_failure() -> Result<()> {
    let dir = tempdir()?;
    let live_store = store(dir.path())?;
    let now = chrono::Utc::now().timestamp();
    live_store.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens) VALUES('codex','live','r-live',?1,777)",
        [now],
    )?;

    // 1) Reject restoring live DB onto itself
    let same_err = dm::restore_database_backup(&live_store, live_store.db_path(), &dir.path().join("safety"));
    assert!(same_err.is_err(), "restoring live DB onto itself must be rejected");

    // 2) Create a separate valid v8 backup WITH an active -wal sidecar
    let bak_dir = tempdir()?;
    let bak_path = bak_dir.path().join("wal_backup.sqlite");
    {
        let bs = Store::open(&bak_path)?;
        bs.settings(false, || {
            vec![Agent {
                id: "codex".into(),
                name: "codex".into(),
                status: "installed".into(),
                binary: None,
            }]
        })?;
        bs.select(vec!["codex".into()])?;
        bs.connect()?.execute(
            "INSERT INTO usage(provider,session,response,at,tokens) VALUES('codex','b','r-bak',?1,555)",
            [now],
        )?;
        // Keep WAL data active and inspect backup
        let info = dm::inspect_backup_file(&bak_path)?;
        assert!(info.compatible && info.usage_rows == 1 && info.verified_tokens == 555);
    }

    // 3) Simulate a failure AFTER swapping live DB -> MUST automatically roll back to live DB (777)!
    let fail_swap = dm::restore_database_backup_with_hook(
        &live_store,
        &bak_path,
        &dir.path().join("safety"),
        || anyhow::bail!("simulated disk I/O error after swap"),
    );
    assert!(fail_swap.is_err());
    let live_tok: i64 = live_store
        .connect()?
        .query_row("SELECT tokens FROM usage WHERE response='r-live'", [], |r| r.get(0))?;
    assert_eq!(live_tok, 777, "auto rollback must restore original live DB intact");

    // 4) Valid restore succeeds and cleanly replaces live DB with 555
    let (info, safety) = dm::restore_database_backup(&live_store, &bak_path, &dir.path().join("safety"))?;
    assert_eq!(info.verified_tokens, 555);
    assert!(safety.is_file());
    let after_tok: i64 = live_store
        .connect()?
        .query_row("SELECT SUM(tokens) FROM usage", [], |r| r.get(0))?;
    assert_eq!(after_tok, 555);
    Ok(())
}

#[test]
fn review_delete_preview_token_reverification_and_dsh_cursor_cleanup() -> Result<()> {
    let dir = tempdir()?;
    let s = store(dir.path())?;
    let now = chrono::Utc::now().timestamp();
    {
        let c = s.connect()?;
        c.execute(
            "INSERT INTO usage(provider,session,response,at,tokens) VALUES('deepseek','s1','r1',?1,100)",
            [now],
        )?;
        c.execute("INSERT INTO cursors VALUES('dsh','s1','meta',10)", [])?;
        c.execute("INSERT INTO cursors VALUES('deepseek','f1','fp',20)", [])?;
    }
    let pv = dm::preview_delete_history(&s, "deepseek", None, None, false, true)?;
    assert_eq!(pv.usage_rows, 1);
    assert_eq!(pv.cursor_rows, 2, "DeepSeek preview must count both deepseek and dsh cursors");

    // Mismatched options against locked preview token MUST be rejected!
    let mismatch = dm::delete_local_history(&s, "deepseek", None, None, true, true, Some(&pv.preview_token));
    assert!(mismatch.is_err(), "changing delete_quota_snapshots after preview must fail");

    // Underlying DB change between preview and confirm MUST also be rejected!
    s.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens) VALUES('deepseek','s1','r2',?1,50)",
        [now + 1],
    )?;
    let stale = dm::delete_local_history(&s, "deepseek", None, None, false, true, Some(&pv.preview_token));
    assert!(stale.is_err(), "stale preview token after concurrent insert must fail");

    // Fresh preview -> exact match succeeds and removes BOTH deepseek & dsh cursors!
    let pv2 = dm::preview_delete_history(&s, "deepseek", None, None, false, true)?;
    let res = dm::delete_local_history(&s, "deepseek", None, None, false, true, Some(&pv2.preview_token))?;
    assert_eq!(res.deleted_usage_rows, 2);
    assert_eq!(res.deleted_cursor_rows, 2);
    let rem_cursors: i64 = s.connect()?.query_row("SELECT COUNT(*) FROM cursors", [], |r| r.get(0))?;
    assert_eq!(rem_cursors, 0);
    Ok(())
}

#[test]
fn review_project_cost_budget_zero_price_missing_splits_and_project_collision() -> Result<()> {
    let dir = tempdir()?;
    let s = store(dir.path())?;
    let today = chrono::Local::now().date_naive();
    let now = chrono::Utc::now().timestamp();
    {
        let c = s.connect()?;
        // Project A: 1M input (600k cached) on Codex -> $4.60
        c.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,model,project,input_tokens,cache_read_tokens,output_tokens)
             VALUES('codex','sA','rA',?1,1000000,'ownmodel','/work/projA',1000000,600000,0)",
            [now],
        )?;
        // Project B: 1M input (0 cached) on Codex -> $10.00
        c.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,model,project,input_tokens,cache_read_tokens,output_tokens)
             VALUES('codex','sB','rB',?1,1000000,'ownmodel','/other/projB',1000000,0,0)",
            [now],
        )?;
        // Two colliding basenames `/work/app` vs `/hobby/app`
        c.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,model,project,input_tokens,output_tokens)
             VALUES('codex','sC1','rC1',?1,100,'free-model','/work/app',50,50)",
            [now],
        )?;
        c.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,model,project,input_tokens,output_tokens)
             VALUES('codex','sC2','rC2',?1,200,'free-model','/hobby/app',100,100)",
            [now],
        )?;
    }
    eco::upsert_pricing_rule(
        &s,
        &eco::PricingRule {
            id: "r-own".into(),
            provider: "codex".into(),
            model_pattern: "ownmodel".into(),
            effective_from: "2022-01-01".into(),
            currency: "USD".into(),
            input_micro_per_1m: 10_000_000,
            cache_read_micro_per_1m: 1_000_000,
            cache_write_micro_per_1m: 0,
            output_micro_per_1m: 0,
            source_label: "custom".into(),
            is_custom: true,
        },
    )?;
    eco::upsert_pricing_rule(
        &s,
        &eco::PricingRule {
            id: "r-free".into(),
            provider: "codex".into(),
            model_pattern: "free-model".into(),
            effective_from: "2022-01-01".into(),
            currency: "USD".into(),
            input_micro_per_1m: 0,
            cache_read_micro_per_1m: 0,
            cache_write_micro_per_1m: 0,
            output_micro_per_1m: 0,
            source_label: "free".into(),
            is_custom: true,
        },
    )?;
    // Project cost budget for projA ONLY -> must see $4.60 (4_600_000), NOT global $14.60!
    eco::upsert_budget(
        &s,
        &eco::BudgetRule {
            id: "b-projA".into(),
            name: "projA 月预算".into(),
            scope_kind: "project".into(),
            scope_value: "projA".into(),
            period_kind: "month".into(),
            metric_kind: "cost_micro".into(),
            currency: Some("USD".into()),
            target_value: 5_000_000,
            warn_pct: 80,
            enabled: true,
        },
    )?;
    let evals = eco::evaluate_budgets_on(&s, today, &chrono::Local)?;
    assert_eq!(evals.len(), 1);
    assert_eq!(evals[0].current_value, 4_600_000, "project budget must filter strictly by project, not global cost");
    assert_eq!(evals[0].status, "warning");

    // Project collision check: `/work/app` and `/hobby/app` must stay 2 distinct project rows!
    let ana = analytics::query_analytics(&s, None, false, None, None, None, None, None)?;
    let app_rows: Vec<_> = ana.projects.iter().filter(|p| p.project_key.starts_with("app#")).collect();
    assert_eq!(app_rows.len(), 2, "two distinct directories named 'app' must not silently merge");
    assert!(app_rows.iter().all(|p| !p.display_name.contains("/work") && !p.display_name.contains("/hobby")));
    Ok(())
}

#[test]
fn review_store_open_creates_pre_migration_backup_for_old_schema() -> Result<()> {
    let dir = tempdir()?;
    let db_path = dir.path().join("old_v8.sqlite");
    {
        let con = rusqlite::Connection::open(&db_path)?;
        con.execute_batch(
            "PRAGMA user_version=8;
             CREATE TABLE usage(provider TEXT, session TEXT, response TEXT, at INTEGER NOT NULL, tokens INTEGER NOT NULL, PRIMARY KEY(provider,session,response));
             INSERT INTO usage VALUES('codex','s','r',1796000000,42);",
        )?;
    }
    let upgraded = Store::open(&db_path)?;
    let ver: i32 = upgraded.connect()?.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    assert_eq!(ver, agent_core::store::CURRENT_SCHEMA_VERSION);
    let backups: Vec<_> = fs::read_dir(dir.path().join("backups"))?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("pre_migration_v8_to_v"))
        .collect();
    assert!(!backups.is_empty(), "upgrading an existing old DB must automatically create a pre-migration backup");
    Ok(())
}

#[test]
fn review_dsh_monitor_cache_invalidates_on_db_version_bump_and_same_path_replace() -> Result<()> {
    let dir = tempdir()?;
    let s = store(dir.path())?;
    let root = dir.path().join("sessions");
    let f = root.join("proj/s1/session.jsonl.zstd");
    fs::create_dir_all(f.parent().unwrap())?;
    let today_ms = chrono::Utc::now().timestamp() * 1000;
    let ev = |id: &str, t: i64| {
        frame(json!({"type":"assistant/message","time":today_ms,"data":{"message":{"id":id,"source":{"model":"deepseek-chat"}},"usage":{"totalTokens":t}}}))
    };
    fs::write(&f, ev("m1", 50))?;
    let mut mon = dsh::DshMonitor::default();
    let u1 = mon.update(&s, std::slice::from_ref(&root), false)?;
    assert_eq!(u1.today, Some(50));

    // Manual DeepSeek import bumps usage_data_version -> DshMonitor MUST NOT return stale cached 50!
    let manual = json!({"id":"m2","created":today_ms/1000,"model":"deepseek-chat","usage":{"prompt_tokens":20,"completion_tokens":10,"total_tokens":30}});
    agent_core::deepseek::import_usage_records(&s, &manual.to_string(), "api")?;
    let u2 = mon.update(&s, std::slice::from_ref(&root), false)?;
    assert_eq!(u2.today, Some(80), "DshMonitor idle cache must refresh when usage_data_version changes");

    // Atomic same-path replacement via rename (new inode!) with longer file -> MUST full scan cleanly!
    let tmp_f = root.join("proj/s1/session.tmp");
    fs::write(&tmp_f, [ev("m1", 99), ev("m3", 11)].concat())?;
    fs::rename(&tmp_f, &f)?;
    let u3 = mon.update(&s, std::slice::from_ref(&root), true)?;
    assert_eq!(u3.today, Some(140), "same-path atomic replacement must rescan: 99 + 11 + 30 = 140");
    Ok(())
}

#[test]
fn review_deepseek_custom_dir_diag_consistency_and_intraday_compare_label() -> Result<()> {
    let dir = tempdir()?;
    let s = store(dir.path())?;
    let default_root = dir.path().join("default_dsh");
    let custom_root = dir.path().join("custom_dsh_sessions");
    let child_overlap = custom_root.join("proj_a");
    fs::create_dir_all(&default_root)?;
    let f = child_overlap.join("s1/session.jsonl.zstd");
    fs::create_dir_all(f.parent().unwrap())?;
    let today_ms = chrono::Utc::now().timestamp() * 1000;
    fs::write(
        &f,
        frame(json!({"type":"assistant/message","time":today_ms,"data":{"message":{"id":"c1","source":{"model":"deepseek-chat"}},"usage":{"totalTokens":66}}})),
    )?;

    // Preview custom directory with real .zstd DSH file -> must match 1 file and detect overlap on child
    let prev = agent_core::data_mgmt::preview_log_directory(
        "deepseek",
        &custom_root.to_string_lossy(),
        &[default_root.clone()],
    );
    assert!(prev.readable);
    assert_eq!(prev.matching_files, 1, "preview must detect .zstd DSH files");
    assert!(prev.overlap_warnings.is_empty());

    let added =
        agent_core::data_mgmt::add_custom_log_dir(&s, "deepseek", &custom_root.to_string_lossy())?;
    let child_prev = agent_core::data_mgmt::preview_log_directory(
        "deepseek",
        &child_overlap.to_string_lossy(),
        &[default_root.clone(), std::path::PathBuf::from(&added.path)],
    );
    assert!(!child_prev.overlap_warnings.is_empty(), "child directory must trigger overlap warning");

    // Collect using merged default + custom roots & diagnose using identical roots -> both see 1 file & 66 tokens
    let mut roots = vec![default_root.clone()];
    for c in agent_core::data_mgmt::list_custom_log_dirs(&s, Some("deepseek"))?
        .into_iter()
        .filter(|d| d.enabled)
    {
        roots.push(std::path::PathBuf::from(c.path));
    }
    let mut mon = dsh::DshMonitor::default();
    let u1 = mon.update(&s, &roots, false)?;
    assert_eq!(u1.today, Some(66));

    let mut diag_roots = std::collections::BTreeMap::new();
    diag_roots.insert("deepseek".to_string(), roots.clone());
    let diag = agent_core::data_mgmt::diagnose_data_sources(&s, &diag_roots)?;
    let ds_diag = diag.platforms.iter().find(|p| p.provider == "deepseek").unwrap();
    assert_eq!(ds_diag.total_files, 1);
    assert_eq!(ds_diag.readable_files, 1);

    // Removing custom dir drops it from list cleanly and invalidates watcher roots on next update
    agent_core::data_mgmt::remove_custom_log_dir(&s, added.id)?;
    assert!(agent_core::data_mgmt::list_custom_log_dirs(&s, Some("deepseek"))?.is_empty());

    // Intraday Day comparison label must explicitly clarify "较昨日全天"
    let tz = chrono::FixedOffset::east_opt(8 * 3600).unwrap();
    let today_d = chrono::NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
    let hist = agent_core::history::query_with_tz_and_drill(
        &s,
        agent_core::history::Granularity::Day,
        0,
        None,
        None,
        None,
        today_d,
        &tz,
        None,
    )?;
    assert_eq!(
        hist.comparison.as_ref().map(|c| c.label.as_str()),
        Some("较昨日全天")
    );
    Ok(())
}
