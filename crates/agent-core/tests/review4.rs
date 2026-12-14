use agent_core::{data_mgmt as dm, discovery::Agent, dsh, history, store::Store};
use anyhow::Result;
use serde_json::json;
use std::{fs, path::Path};
use tempfile::tempdir;

fn store(dir: &Path) -> Result<Store> {
    let s = Store::open(&dir.join("monitor.sqlite"))?;
    s.settings(false, || {
        ["deepseek", "codex"]
            .into_iter()
            .map(|id| Agent {
                id: id.into(),
                name: id.into(),
                status: "installed".into(),
                binary: None,
            })
            .collect()
    })?;
    s.select(vec!["deepseek".into(), "codex".into()])?;
    Ok(s)
}
#[test]
fn delete_one_day_keeps_other_account_after_dsh_rescan() -> Result<()> {
    let dir = tempdir()?;
    let s = store(dir.path())?;
    let root = dir.path().join("sessions");
    let f = root.join("project/session-a/session.jsonl.zstd");
    fs::create_dir_all(f.parent().unwrap())?;
    let row = |ms: i64, acct: &str, tokens: i64| {
        json!({
            "type":"assistant/message","time":ms,
            "data":{"message":{"id":"X","source":{"model":"deepseek-chat","provider":"deepseek","account_id":acct}},
                "usage":{"totalTokens":tokens}}
        })
    };
    let now = chrono::Local::now();
    let prev = now - chrono::Duration::days(2);
    let date = prev.format("%Y-%m-%d").to_string();
    let input = format!(
        "{}\n{}\n",
        row(prev.timestamp_millis(), "A", 12),
        row(now.timestamp_millis(), "B", 10)
    );
    fs::write(&f, zstd::stream::encode_all(input.as_bytes(), 1)?)?;
    let roots = [root];
    dsh::update(&s, &roots)?;
    let total = || -> Result<Option<i64>> { Ok(history::dashboard_stats(&s, None)?.tokens_total) };
    assert_eq!(total()?, Some(22), "both accounts count before deletion");
    let p = dm::preview_delete_history(&s, "deepseek", Some(&date), Some(&date), false, true)?;
    assert_eq!(p.usage_rows, 1);
    assert_eq!(p.verified_tokens, 12);
    dm::delete_local_history(
        &s,
        "deepseek",
        Some(&date),
        Some(&date),
        false,
        true,
        Some(&p.preview_token),
    )?;
    assert_eq!(total()?, Some(10), "today survives initial deletion");
    dsh::update(&s, &roots)?;
    assert_eq!(
        total()?,
        Some(10),
        "today's B must still count after rescan"
    );
    Ok(())
}

#[test]
fn review4_dsh_reverse_delete_swapped_accounts_restart_stability_and_raw_file_untouched() -> Result<()> {
    let dir = tempdir()?;
    let s = store(dir.path())?;
    let root = dir.path().join("sessions");
    let f = root.join("project/session-a/session.jsonl.zstd");
    fs::create_dir_all(f.parent().unwrap())?;
    let row = |ms: i64, acct: &str, tokens: i64| {
        json!({
            "type":"assistant/message","time":ms,
            "data":{"message":{"id":"X","source":{"model":"deepseek-chat","provider":"deepseek","account_id":acct}},
                "usage":{"totalTokens":tokens}}
        })
    };
    let now = chrono::Local::now();
    let prev = now - chrono::Duration::days(2);
    let today_str = now.format("%Y-%m-%d").to_string();
    // Reverse order: B on prev day (12), A on today (10) -> delete today (A) and verify B survives!
    let input = format!(
        "{}\n{}\n",
        row(prev.timestamp_millis(), "B", 12),
        row(now.timestamp_millis(), "A", 10)
    );
    let raw_bytes = zstd::stream::encode_all(input.as_bytes(), 1)?;
    let raw_sha_before = agent_core::updater::sha256_hex(&raw_bytes);
    fs::write(&f, &raw_bytes)?;
    let roots = [root];
    dsh::update(&s, &roots)?;
    assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(22));

    let p = dm::preview_delete_history(&s, "deepseek", Some(&today_str), Some(&today_str), false, true)?;
    assert_eq!(p.usage_rows, 1);
    assert_eq!(p.verified_tokens, 10);
    dm::delete_local_history(&s, "deepseek", Some(&today_str), Some(&today_str), false, true, Some(&p.preview_token))?;
    assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(12));

    // Simulate app exit + restart (fresh Store::open) and 3 consecutive rescans -> strictly stable at 12!
    let db_path = s.db_path().to_path_buf();
    drop(s);
    let reopened = Store::open(&db_path)?;
    for _ in 0..3 {
        dsh::update(&reopened, &roots)?;
        assert_eq!(history::dashboard_stats(&reopened, None)?.tokens_total, Some(12));
    }
    // Raw DSH log file MUST remain bit-for-bit unmodified!
    assert_eq!(agent_core::updater::sha256_hex(&fs::read(&f)?), raw_sha_before);
    Ok(())
}

#[test]
fn review4_dsh_known_and_unknown_account_coexistence_both_directions() -> Result<()> {
    let now = chrono::Local::now();
    let prev = now - chrono::Duration::days(2);
    let prev_date = prev.format("%Y-%m-%d").to_string();

    // Direction 1: Unknown account on prev day (15) + Known account A today (20) -> delete prev day (unknown) -> A (20) MUST survive!
    {
        let dir = tempdir()?;
        let s = store(dir.path())?;
        let root = dir.path().join("sessions");
        let f = root.join("project/session-u/session.jsonl.zstd");
        fs::create_dir_all(f.parent().unwrap())?;
        let r_unknown = json!({
            "type":"assistant/message","time":prev.timestamp_millis(),
            "data":{"message":{"id":"X","source":{"model":"deepseek-chat","provider":"deepseek"}},
                "usage":{"totalTokens":15}}
        });
        let r_known = json!({
            "type":"assistant/message","time":now.timestamp_millis(),
            "data":{"message":{"id":"X","source":{"model":"deepseek-chat","provider":"deepseek","account_id":"A"}},
                "usage":{"totalTokens":20}}
        });
        let input = format!("{r_unknown}\n{r_known}\n");
        fs::write(&f, zstd::stream::encode_all(input.as_bytes(), 1)?)?;
        let roots = [root];
        dsh::update(&s, &roots)?;
        assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(35));

        let p = dm::preview_delete_history(&s, "deepseek", Some(&prev_date), Some(&prev_date), false, true)?;
        assert_eq!((p.usage_rows, p.verified_tokens), (1, 15));
        dm::delete_local_history(&s, "deepseek", Some(&prev_date), Some(&prev_date), false, true, Some(&p.preview_token))?;
        dsh::update(&s, &roots)?;
        assert_eq!(
            history::dashboard_stats(&s, None)?.tokens_total,
            Some(20),
            "unknown-account tombstone must NEVER act as wildcard for known account A"
        );
    }

    // Direction 2: Known account A on prev day (15) + Unknown account today (20) -> delete prev day (A) -> unknown (20) MUST survive!
    {
        let dir = tempdir()?;
        let s = store(dir.path())?;
        let root = dir.path().join("sessions");
        let f = root.join("project/session-u2/session.jsonl.zstd");
        fs::create_dir_all(f.parent().unwrap())?;
        let r_known = json!({
            "type":"assistant/message","time":prev.timestamp_millis(),
            "data":{"message":{"id":"X","source":{"model":"deepseek-chat","provider":"deepseek","account_id":"A"}},
                "usage":{"totalTokens":15}}
        });
        let r_unknown = json!({
            "type":"assistant/message","time":now.timestamp_millis(),
            "data":{"message":{"id":"X","source":{"model":"deepseek-chat","provider":"deepseek"}},
                "usage":{"totalTokens":20}}
        });
        let input = format!("{r_known}\n{r_unknown}\n");
        fs::write(&f, zstd::stream::encode_all(input.as_bytes(), 1)?)?;
        let roots = [root];
        dsh::update(&s, &roots)?;
        assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(35));

        let p = dm::preview_delete_history(&s, "deepseek", Some(&prev_date), Some(&prev_date), false, true)?;
        assert_eq!((p.usage_rows, p.verified_tokens), (1, 15));
        dm::delete_local_history(&s, "deepseek", Some(&prev_date), Some(&prev_date), false, true, Some(&p.preview_token))?;
        dsh::update(&s, &roots)?;
        assert_eq!(
            history::dashboard_stats(&s, None)?.tokens_total,
            Some(20),
            "known account A tombstone must NEVER hide unknown-account record"
        );
    }
    Ok(())
}

#[test]
fn review4_dsh_delete_without_cursors_forced_rescan_and_explicit_reimport() -> Result<()> {
    let dir = tempdir()?;
    let s = store(dir.path())?;
    let root = dir.path().join("sessions");
    let f = root.join("project/session-a/session.jsonl.zstd");
    fs::create_dir_all(f.parent().unwrap())?;
    let now = chrono::Local::now();
    let prev = now - chrono::Duration::days(2);
    let prev_date = prev.format("%Y-%m-%d").to_string();
    let row = |ms: i64, acct: &str, tokens: i64| {
        json!({
            "type":"assistant/message","time":ms,
            "data":{"message":{"id":"X","source":{"model":"deepseek-chat","provider":"deepseek","account_id":acct}},
                "usage":{"totalTokens":tokens}}
        })
    };
    let input = format!("{}\n{}\n", row(prev.timestamp_millis(), "A", 12), row(now.timestamp_millis(), "B", 10));
    fs::write(&f, zstd::stream::encode_all(input.as_bytes(), 1)?)?;
    let roots = [root];
    let mut mon = dsh::DshMonitor::default();
    let _ = mon.update(&s, &roots, false)?;
    assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(22));

    // Delete WITHOUT checking `delete_cursors` (false!)
    let p = dm::preview_delete_history(&s, "deepseek", Some(&prev_date), Some(&prev_date), false, false)?;
    assert_eq!((p.usage_rows, p.verified_tokens, p.cursor_rows), (1, 12, 0));
    dm::delete_local_history(&s, "deepseek", Some(&prev_date), Some(&prev_date), false, false, Some(&p.preview_token))?;
    assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(10));

    // Forced monitor rescan AND localized platform rescan (resets cursors while keeping tombstones) -> STILL 10!
    let _ = mon.update(&s, &roots, true)?;
    assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(10));
    let _ = dm::rescan_platform_only(&s, "deepseek")?;
    let _ = mon.update(&s, &roots, true)?;
    assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(10));

    // Preview on already-deleted day reports 0 rows and 0 dsh_candidates (no phantom candidate left behind!)
    let p_after = dm::preview_delete_history(&s, "deepseek", Some(&prev_date), Some(&prev_date), false, false)?;
    assert_eq!((p_after.usage_rows, p_after.dsh_candidate_rows, p_after.verified_tokens), (0, 0, 0));

    // Explicit allow_reimport_deleted restores full 22 tokens cleanly!
    let reimport = dm::preview_reimport_deleted(&s, "deepseek")?;
    let (cleared_t, _) = dm::allow_reimport_deleted(&s, "deepseek", &reimport.preview_token)?;
    assert!(cleared_t >= 1);
    let _ = mon.update(&s, &roots, true)?;
    assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(22));
    Ok(())
}

#[test]
fn review4_legacy_v9_tombstones_migration_conservative_and_bug_disambiguation() -> Result<()> {
    let now = chrono::Local::now();
    let prev = now - chrono::Duration::days(2);
    let row = |ms: i64, acct: &str, tokens: i64| {
        json!({
            "type":"assistant/message","time":ms,
            "data":{"message":{"id":"X","source":{"model":"deepseek-chat","provider":"deepseek","account_id":acct}},
                "usage":{"totalTokens":tokens}}
        })
    };

    // Case L1: Truly ambiguous legacy v9 bare tombstone (no `#acct:` sibling) -> preserved conservatively (NOT cleared,
    // NOT silently resurrected), surfaced in diagnostics, and user-recoverable via explicit `allow_reimport_deleted`.
    {
        let dir = tempdir()?;
        let db_path = dir.path().join("legacy_l1.sqlite");
        {
            let s = Store::open(&db_path)?;
            s.settings(false, || vec![Agent { id: "deepseek".into(), name: "DeepSeek".into(), status: "installed".into(), binary: None }])?;
            s.select(vec!["deepseek".into()])?;
            let db = s.connect()?;
            // Simulate a genuine pre-v10 schema v9 table without `account_scope` column and one bare tombstone!
            db.execute_batch(
                "DROP TABLE deleted_tombstones;
                 CREATE TABLE deleted_tombstones(
                    provider TEXT NOT NULL,
                    session TEXT NOT NULL,
                    response TEXT NOT NULL,
                    deleted_at INTEGER NOT NULL,
                    reason TEXT NOT NULL DEFAULT 'user_deleted',
                    PRIMARY KEY(provider, session, response)
                 );
                 INSERT INTO deleted_tombstones VALUES('deepseek','session-a','X',1796000000,'user_deleted');
                 PRAGMA user_version=9;",
            )?;
        }
        let upgraded = Store::open(&db_path)?;
        let ver: i32 = upgraded.connect()?.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        assert_eq!(ver, agent_core::store::CURRENT_SCHEMA_VERSION);
        let (cnt, scope, reason): (i64, Option<String>, String) = upgraded.connect()?.query_row(
            "SELECT COUNT(*), account_scope, reason FROM deleted_tombstones WHERE response='X'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!(cnt, 1, "legacy tombstones must NEVER be cleared on migration");
        assert_eq!(scope, None, "genuinely ambiguous legacy bare tombstone must keep NULL scope");
        assert_eq!(reason, "legacy_unscoped");

        let root = dir.path().join("sessions");
        let f = root.join("project/session-a/session.jsonl.zstd");
        fs::create_dir_all(f.parent().unwrap())?;
        fs::write(&f, zstd::stream::encode_all(format!("{}\n", row(now.timestamp_millis(), "A", 12)).as_bytes(), 1)?)?;
        dsh::update(&upgraded, std::slice::from_ref(&root))?;
        assert_eq!(
            history::dashboard_stats(&upgraded, None)?.tokens_total,
            None,
            "ambiguous legacy tombstone must conservatively prevent silent resurrection"
        );
        let mut diag_roots = std::collections::BTreeMap::new();
        diag_roots.insert("deepseek".into(), vec![root.clone()]);
        let diag = dm::diagnose_data_sources(&upgraded, &diag_roots)?;
        let ds_diag = diag.platforms.iter().find(|p| p.provider == "deepseek").unwrap();
        assert!(ds_diag.remediation_hints.iter().any(|h| h.contains("旧版无账号归属")));

        // User explicitly chooses allow_reimport -> recovers cleanly!
        let reimport = dm::preview_reimport_deleted(&upgraded, "deepseek")?;
        dm::allow_reimport_deleted(&upgraded, "deepseek", &reimport.preview_token)?;
        dsh::update(&upgraded, std::slice::from_ref(&root))?;
        assert_eq!(history::dashboard_stats(&upgraded, None)?.tokens_total, Some(12));
    }

    // Case L2: Pre-v10 v9 DB affected by the v9 bug (same deleted_at wrote BOTH `X#acct:A` and bare `X`):
    // Migration keeps both rows (never clears!), tags `X#acct:A` -> 'A', narrows bare `X` -> '' (unknown only),
    // so Account A stays deleted while innocent Account B (10) survives rescan!
    {
        let dir = tempdir()?;
        let db_path = dir.path().join("legacy_l2.sqlite");
        {
            let s = Store::open(&db_path)?;
            s.settings(false, || vec![Agent { id: "deepseek".into(), name: "DeepSeek".into(), status: "installed".into(), binary: None }])?;
            s.select(vec!["deepseek".into()])?;
            let db = s.connect()?;
            db.execute_batch(
                "DROP TABLE deleted_tombstones;
                 CREATE TABLE deleted_tombstones(
                    provider TEXT NOT NULL,
                    session TEXT NOT NULL,
                    response TEXT NOT NULL,
                    deleted_at INTEGER NOT NULL,
                    reason TEXT NOT NULL DEFAULT 'user_deleted',
                    PRIMARY KEY(provider, session, response)
                 );
                 INSERT INTO deleted_tombstones VALUES('deepseek','session-a','X#acct:a',1796000000,'user_deleted');
                 INSERT INTO deleted_tombstones VALUES('deepseek','session-a','X',1796000000,'user_deleted');
                 PRAGMA user_version=9;",
            )?;
        }
        let upgraded = Store::open(&db_path)?;
        let root = dir.path().join("sessions");
        let f = root.join("project/session-a/session.jsonl.zstd");
        fs::create_dir_all(f.parent().unwrap())?;
        let input = format!("{}\n{}\n", row(prev.timestamp_millis(), "A", 12), row(now.timestamp_millis(), "B", 10));
        fs::write(&f, zstd::stream::encode_all(input.as_bytes(), 1)?)?;
        dsh::update(&upgraded, std::slice::from_ref(&root))?;
        assert_eq!(
            history::dashboard_stats(&upgraded, None)?.tokens_total,
            Some(10),
            "migrated v9 bug DB must keep Account A deleted while preserving Account B"
        );
    }
    Ok(())
}

#[test]
fn review4_budget_persistent_dedup_beyond_200_and_1000_logs_restart_escalation_periods_and_restore() -> Result<()> {
    use agent_core::economics;
    use chrono::{FixedOffset, NaiveDate};

    let dir = tempdir()?;
    let s = store(dir.path())?;
    let tz = FixedOffset::east_opt(8 * 3600).unwrap();
    let day = NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
    let ts = chrono::DateTime::parse_from_rfc3339("2026-12-13T10:00:00+08:00")?.timestamp();

    economics::upsert_budget(
        &s,
        &economics::BudgetRule {
            id: "b1".into(),
            name: "月度预算".into(),
            scope_kind: "all".into(),
            scope_value: "".into(),
            period_kind: "month".into(),
            metric_kind: "tokens".into(),
            currency: None,
            target_value: 100,
            warn_pct: 80,
            enabled: true,
        },
    )?;
    s.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy) VALUES('codex','s1','r1',?1,85,1,0)",
        [ts],
    )?;

    // Save a pre-delivery backup so we can verify DB restore resets delivered state!
    let pre_bak = dm::create_database_backup(&s, &dir.path().join("bak"))?;

    // 1. Before any delivery: alert_already_delivered == false
    let ev0 = economics::evaluate_budgets_on(&s, day, &tz)?;
    assert_eq!(ev0.len(), 1);
    assert_eq!(ev0[0].status, "warning");
    assert_eq!(ev0[0].alert_dedup_key, "budget:b1:2026-12:warning");
    assert_eq!(ev0[0].alert_account_key, "all");
    assert!(!ev0[0].alert_already_delivered);

    // 2. Delivery failure (permission denied) MUST NOT mark delivered!
    economics::record_notification_log(
        &s,
        &ev0[0].alert_dedup_key,
        "budget",
        &ev0[0].alert_account_key,
        "budget_alert",
        "t",
        "b",
        false,
        Some("permission denied"),
    )?;
    let ev_after_fail = economics::evaluate_budgets_on(&s, day, &tz)?;
    assert!(!ev_after_fail[0].alert_already_delivered, "failed attempt must NOT consume delivered state");

    // 3. Real delivery succeeds -> alert_already_delivered == true!
    assert!(economics::record_notification_log(
        &s,
        &ev0[0].alert_dedup_key,
        "budget",
        &ev0[0].alert_account_key,
        "budget_alert",
        "t",
        "b",
        true,
        None,
    )?);

    // 4. Push 1,050 NEWER unrelated notifications into notification_log (well past 199, 200, and 1000!)
    {
        let now_sec = chrono::Utc::now().timestamp();
        let mut db = s.connect()?;
        let tx = db.transaction()?;
        for i in 0..1050i64 {
            tx.execute(
                "INSERT INTO notification_log(dedup_key,provider,account_key,rule_kind,title,body,created_at,delivered)
                 VALUES(?1,'codex','other','quota_alert','q','b',?2,1)",
                rusqlite::params![format!("q-{i}"), now_sec + 10 + i],
            )?;
        }
        tx.commit()?;
    }

    // Confirm paginated UI list (limit=200) does NOT contain the old budget alert anymore!
    let page = economics::list_notification_log(&s, Some(200))?;
    assert_eq!(page.len(), 200);
    assert!(
        !page.iter().any(|e| e.dedup_key == ev0[0].alert_dedup_key),
        "paginated UI list of 200 must have evicted the older budget alert"
    );

    // Simulate app exit + restart (fresh Store::open): backend STILL sees alert_already_delivered == true!
    let db_path = s.db_path().to_path_buf();
    drop(s);
    let restarted = Store::open(&db_path)?;
    let ev_restarted = economics::evaluate_budgets_on(&restarted, day, &tz)?;
    assert!(
        ev_restarted[0].alert_already_delivered,
        "evaluate_budgets must hit full SQLite notification_log beyond 1000+ rows after restart"
    );
    let batch = economics::check_delivered_notifications(
        &restarted,
        &[(ev0[0].alert_dedup_key.clone(), ev0[0].alert_account_key.clone())],
    )?;
    assert_eq!(batch.len(), 1);

    // 5. Same period escalation from warning -> exceeded MUST allow a NEW alert!
    restarted.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy) VALUES('codex','s1','r2',?1,20,1,0)",
        [ts + 60],
    )?;
    let ev_exceeded = economics::evaluate_budgets_on(&restarted, day, &tz)?;
    assert_eq!(ev_exceeded[0].status, "exceeded");
    assert_eq!(ev_exceeded[0].alert_dedup_key, "budget:b1:2026-12:exceeded");
    assert!(!ev_exceeded[0].alert_already_delivered, "escalating warning->exceeded must allow new alert");

    // 6. New period (next month 2027-01) with 85 tokens -> new period_key -> alert_already_delivered == false!
    let next_month_day = NaiveDate::from_ymd_opt(2027, 1, 5).unwrap();
    let next_ts = chrono::DateTime::parse_from_rfc3339("2027-01-05T10:00:00+08:00")?.timestamp();
    restarted.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy) VALUES('codex','s2','r3',?1,85,1,0)",
        [next_ts],
    )?;
    let ev_next_period = economics::evaluate_budgets_on(&restarted, next_month_day, &tz)?;
    assert_eq!(ev_next_period[0].alert_dedup_key, "budget:b1:2027-01:warning");
    assert!(!ev_next_period[0].alert_already_delivered, "new period must allow new alert");

    // 7. Restore pre-delivery backup -> restarted store now reflects restored DB's unsent state!
    dm::restore_database_backup(&restarted, Path::new(&pre_bak.path), &dir.path().join("safety"))?;
    let ev_restored = economics::evaluate_budgets_on(&restarted, day, &tz)?;
    assert!(!ev_restored[0].alert_already_delivered, "restored pre-delivery DB must re-evaluate as unsent");
    Ok(())
}
