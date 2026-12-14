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
// Reproduce v9 states observed with the old core. Never open a real user database.
fn upgrade_case(other: &str, already_rescanned: bool, delete_both: bool) -> Result<()> {
    let dir = tempdir()?;
    let db_path = dir.path().join("monitor.sqlite");
    let root = dir.path().join("sessions");
    let f = root.join("project/session-a/session.jsonl.zstd");
    fs::create_dir_all(f.parent().unwrap())?;
    let mk = |at: i64, account: &str, n: i64| json!({"type":"assistant/message","time":at,"data":{"message":{"id":"X","source":{"model":"deepseek-chat","provider":"deepseek","account_id":account}},"usage":{"totalTokens":n}}});
    let now = chrono::Local::now();
    let prev = now - chrono::Duration::days(2);
    let raw = zstd::stream::encode_all(
        format!(
            "{}\n{}\n",
            mk(prev.timestamp_millis(), "A", 12),
            mk(now.timestamp_millis(), other, 10)
        )
        .as_bytes(),
        1,
    )?;
    fs::write(&f, &raw)?;
    let roots = [root];
    {
        let s = store(dir.path())?;
        dsh::update(&s, &roots)?;
        assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(22));
        let db = s.connect()?;
        db.execute_batch("DROP TABLE deleted_tombstones;
     CREATE TABLE deleted_tombstones(provider TEXT NOT NULL,session TEXT NOT NULL,response TEXT NOT NULL,deleted_at INTEGER NOT NULL,reason TEXT NOT NULL DEFAULT 'user_deleted',PRIMARY KEY(provider,session,response));
     INSERT INTO deleted_tombstones VALUES('deepseek','session-a','X#acct:a',1796000000,'user_deleted');
     INSERT INTO deleted_tombstones VALUES('deepseek','session-a','X',1796000000,'user_deleted');
     PRAGMA user_version=9;")?;
        if already_rescanned {
            // v9 rebuild persisted candidates and cursor, but incorrectly suppressed both winners.
            db.execute("DELETE FROM usage WHERE provider='deepseek'", [])?;
            let n: i64 = db.query_row(
                "SELECT count(*) FROM cursors WHERE provider='dsh'",
                [],
                |r| r.get(0),
            )?;
            assert!(n > 0);
        } else {
            db.execute_batch(
                "DELETE FROM usage WHERE provider='deepseek' AND response='X#acct:a';
     DELETE FROM dsh_candidates WHERE account_scope='a';
     DELETE FROM cursors WHERE provider='dsh';",
            )?;
            if delete_both {
                db.execute_batch("DELETE FROM usage; DELETE FROM dsh_candidates;")?;
            }
            assert_eq!(
                history::dashboard_stats(&s, None)?.tokens_total,
                if delete_both { None } else { Some(10) }
            );
        }
    }
    let expected = if delete_both { None } else { Some(10) };
    let s = Store::open(&db_path)?;
    dsh::update(&s, &roots)?;
    let normal = history::dashboard_stats(&s, None)?.tokens_total;
    dm::rescan_platform_only(&s, "deepseek")?;
    dsh::update(&s, &roots)?;
    let full = history::dashboard_stats(&s, None)?.tokens_total;
    drop(s);
    let reopened = Store::open(&db_path)?;
    dsh::update(&reopened, &roots)?;
    let again = history::dashboard_stats(&reopened, None)?.tokens_total;
    assert_eq!(fs::read(&f)?, raw);
    assert_eq!(
        (normal, full, again),
        (expected, expected, expected),
        "normal, full scan, restart"
    );
    Ok(())
}
#[test]
fn known_survives_upgrade_with_old_cursor() -> Result<()> {
    upgrade_case("B", true, false)
}
#[test]
fn unknown_already_in_usage_survives_upgrade() -> Result<()> {
    upgrade_case("", false, false)
}
#[test]
fn known_survives_upgrade_without_old_cursor() -> Result<()> {
    upgrade_case("B", false, false)
}
#[test]
fn actually_deleted_unknown_stays_deleted() -> Result<()> {
    upgrade_case("", false, true)
}

#[test]
fn review5_already_upgraded_v10_dbs_recover_both_unknown_and_known_with_auto_backup() -> Result<()> {
    let now = chrono::Local::now();
    let prev = now - chrono::Duration::days(2);
    let mk = |at: i64, id: &str, account: &str, n: i64| {
        json!({"type":"assistant/message","time":at,"data":{"message":{"id":id,"source":{"model":"deepseek-chat","provider":"deepseek","account_id":account}},"usage":{"totalTokens":n}}})
    };

    // Subcase A: Already upgraded to v10 BEFORE rescanning (`usage` still holds unknown X=10,
    // v10 tagged bare X as `account_scope=''`, `reason='migrated_v9_scoped_empty'`).
    {
        let dir = tempdir()?;
        let db_path = dir.path().join("monitor.sqlite");
        let root = dir.path().join("sessions");
        let f = root.join("project/session-a/session.jsonl.zstd");
        fs::create_dir_all(f.parent().unwrap())?;
        fs::write(
            &f,
            zstd::stream::encode_all(
                format!("{}\n{}\n", mk(prev.timestamp_millis(), "X", "A", 12), mk(now.timestamp_millis(), "X", "", 10)).as_bytes(),
                1,
            )?,
        )?;
        let roots = [root];
        {
            let s = store(dir.path())?;
            dsh::update(&s, &roots)?;
            let db = s.connect()?;
            db.execute_batch(
                "DELETE FROM usage WHERE provider='deepseek' AND response='X#acct:a';
                 DELETE FROM dsh_candidates WHERE account_scope='a';
                 DELETE FROM cursors WHERE provider='dsh';
                 INSERT OR REPLACE INTO deleted_tombstones(provider,session,response,deleted_at,reason,account_scope)
                   VALUES('deepseek','session-a','X#acct:a',1796000000,'user_deleted','a'),
                         ('deepseek','session-a','X',1796000000,'migrated_v9_scoped_empty','');
                 PRAGMA user_version=10;",
            )?;
        }
        let s = Store::open(&db_path)?;
        assert_eq!(s.connect()?.query_row::<i32, _, _>("PRAGMA user_version", [], |r| r.get(0))?, 11);
        let baks: Vec<_> = fs::read_dir(dir.path().join("backups"))?
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("pre_migration_v10_to_v11_"))
            .collect();
        assert!(!baks.is_empty(), "v10->v11 upgrade must create automatic pre-migration backup");
        let bak_info = dm::inspect_backup_file(&baks[0].path())?;
        assert!(bak_info.integrity_ok && bak_info.compatible);

        dsh::update(&s, &roots)?;
        assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(10));
        dm::rescan_platform_only(&s, "deepseek")?;
        dsh::update(&s, &roots)?;
        assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(10));
    }

    // Subcase B: Already upgraded to v10 AFTER v9 rescan (Account B missing from `usage`, old
    // cursor present, PLUS an unrelated DSH session & a Codex cursor that MUST remain untouched!).
    {
        let dir = tempdir()?;
        let db_path = dir.path().join("monitor.sqlite");
        let root = dir.path().join("sessions");
        let fa = root.join("project/session-a/session.jsonl.zstd");
        let fb = root.join("project/session-untouched/session.jsonl.zstd");
        fs::create_dir_all(fa.parent().unwrap())?;
        fs::create_dir_all(fb.parent().unwrap())?;
        fs::write(
            &fa,
            zstd::stream::encode_all(
                format!("{}\n{}\n", mk(prev.timestamp_millis(), "X", "A", 12), mk(now.timestamp_millis(), "X", "B", 10)).as_bytes(),
                1,
            )?,
        )?;
        fs::write(
            &fb,
            zstd::stream::encode_all(format!("{}\n", mk(now.timestamp_millis(), "Z", "C", 50)).as_bytes(), 1)?,
        )?;
        let roots = [root];
        {
            let s = store(dir.path())?;
            dsh::update(&s, &roots)?;
            let db = s.connect()?;
            db.execute_batch(
                "DELETE FROM usage WHERE provider='deepseek' AND session='session-a';
                 INSERT INTO cursors(provider,path,fingerprint,pos) VALUES('codex','/tmp/codex.jsonl','1:1',999);
                 INSERT OR REPLACE INTO deleted_tombstones(provider,session,response,deleted_at,reason,account_scope)
                   VALUES('deepseek','session-a','X#acct:a',1796000000,'user_deleted','a'),
                         ('deepseek','session-a','X',1796000000,'migrated_v9_scoped_empty','');
                 PRAGMA user_version=10;",
            )?;
        }
        let s = Store::open(&db_path)?;
        // First normal update decodes ONLY `session-a` (1 full decode), skipping `session-untouched`!
        let (_, m1) = dsh::update_with_metrics(&s, &roots)?;
        assert_eq!(m1.sessions_decoded_full, 1, "only affected session-a should be re-decoded, not untouched sessions");
        assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(60), "B(10) + untouched C(50) = 60");
        // Codex cursor MUST remain 100% untouched!
        let codex_pos: i64 = s.connect()?.query_row("SELECT pos FROM cursors WHERE provider='codex'", [], |r| r.get(0))?;
        assert_eq!(codex_pos, 999);
        // Second normal update has 0 pending repairs -> 0 decoded sessions!
        let (_, m2) = dsh::update_with_metrics(&s, &roots)?;
        assert_eq!(m2.sessions_decoded_full, 0);
        assert_eq!(m2.sessions_decoded_incremental, 0);
    }
    Ok(())
}

#[test]
fn review5_fresh_init_restore_legacy_v9_backup_and_preserve_all_tables() -> Result<()> {
    use agent_core::economics;
    let now = chrono::Local::now();
    let prev = now - chrono::Duration::days(2);
    let mk = |at: i64, account: &str, n: i64| {
        json!({"type":"assistant/message","time":at,"data":{"message":{"id":"X","source":{"model":"deepseek-chat","provider":"deepseek","account_id":account}},"usage":{"totalTokens":n}}})
    };

    // 1. Fresh DB initializes directly to v11 with 0 pending DSH repair sessions.
    let fresh_dir = tempdir()?;
    let fresh = store(fresh_dir.path())?;
    assert_eq!(fresh.connect()?.query_row::<i32, _, _>("PRAGMA user_version", [], |r| r.get(0))?, 11);
    let pending: i64 = fresh.connect()?.query_row("SELECT COUNT(*) FROM dsh_repair_sessions", [], |r| r.get(0))?;
    assert_eq!(pending, 0);

    // 2. Build a legacy v9 backup with Account B wiped + settings + budget + pricing + notification_log.
    let bak_dir = tempdir()?;
    let root = bak_dir.path().join("sessions");
    let f = root.join("project/session-a/session.jsonl.zstd");
    fs::create_dir_all(f.parent().unwrap())?;
    fs::write(
        &f,
        zstd::stream::encode_all(
            format!("{}\n{}\n", mk(prev.timestamp_millis(), "A", 12), mk(now.timestamp_millis(), "B", 10)).as_bytes(),
            1,
        )?,
    )?;
    let roots = [root];
    let bak_path = bak_dir.path().join("monitor.sqlite");
    {
        let b = store(bak_dir.path())?;
        dsh::update(&b, &roots)?;
        economics::upsert_budget(
            &b,
            &economics::BudgetRule {
                id: "b-keep".into(),
                name: "保留预算".into(),
                scope_kind: "all".into(),
                scope_value: "".into(),
                period_kind: "month".into(),
                metric_kind: "tokens".into(),
                currency: None,
                target_value: 1000,
                warn_pct: 80,
                enabled: true,
            },
        )?;
        economics::record_notification_log(&b, "k1", "budget", "all", "budget_alert", "t", "b", true, None)?;
        let db = b.connect()?;
        db.execute_batch(
            "DROP TABLE deleted_tombstones;
             CREATE TABLE deleted_tombstones(provider TEXT NOT NULL,session TEXT NOT NULL,response TEXT NOT NULL,deleted_at INTEGER NOT NULL,reason TEXT NOT NULL DEFAULT 'user_deleted',PRIMARY KEY(provider,session,response));
             INSERT INTO deleted_tombstones VALUES('deepseek','session-a','X#acct:a',1796000000,'user_deleted');
             INSERT INTO deleted_tombstones VALUES('deepseek','session-a','X',1796000000,'user_deleted');
             DELETE FROM usage WHERE provider='deepseek';
             PRAGMA user_version=9;",
        )?;
    }

    // 3. Restore that v9 backup into `fresh` -> MUST migrate to v11, preserve settings/budgets/notifs,
    //    AND auto-recover Account B (10) on the very next normal `dsh::update`!
    dm::restore_database_backup(&fresh, &bak_path, &fresh_dir.path().join("safety"))?;
    assert_eq!(economics::list_budgets(&fresh)?.len(), 1);
    assert_eq!(economics::list_notification_log(&fresh, Some(10))?.len(), 1);
    assert!(fresh.settings(false, Vec::new)?.confirmed);
    dsh::update(&fresh, &roots)?;
    assert_eq!(history::dashboard_stats(&fresh, None)?.tokens_total, Some(10));
    Ok(())
}

#[test]
fn review5_multi_account_multi_session_swapped_order_and_delete_all() -> Result<()> {
    let now = chrono::Local::now();
    let prev = now - chrono::Duration::days(2);
    let mk = |at: i64, account: &str, n: i64| {
        json!({"type":"assistant/message","time":at,"data":{"message":{"id":"X","source":{"model":"deepseek-chat","provider":"deepseek","account_id":account}},"usage":{"totalTokens":n}}})
    };

    // 1. 3 accounts (A deleted, B & C both wiped by v9 rescan) across 2 sessions sharing response X ->
    //    both B(10) and C(25) recover automatically on first normal scan = 35!
    {
        let dir = tempdir()?;
        let db_path = dir.path().join("monitor.sqlite");
        let root = dir.path().join("sessions");
        let fa = root.join("project/session-a/session.jsonl.zstd");
        let fb = root.join("project/session-b/session.jsonl.zstd");
        fs::create_dir_all(fa.parent().unwrap())?;
        fs::create_dir_all(fb.parent().unwrap())?;
        fs::write(
            &fa,
            zstd::stream::encode_all(
                format!(
                    "{}\n{}\n{}\n",
                    mk(prev.timestamp_millis(), "A", 12),
                    mk(now.timestamp_millis(), "B", 10),
                    mk(now.timestamp_millis(), "C", 25)
                )
                .as_bytes(),
                1,
            )?,
        )?;
        // Different session-b also holds a copy of B(10) -> must dedup cleanly to 10, not 20!
        fs::write(
            &fb,
            zstd::stream::encode_all(format!("{}\n", mk(now.timestamp_millis(), "B", 10)).as_bytes(), 1)?,
        )?;
        let roots = [root];
        {
            let s = store(dir.path())?;
            dsh::update(&s, &roots)?;
            assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(47));
            let db = s.connect()?;
            db.execute_batch(
                "DROP TABLE deleted_tombstones;
                 CREATE TABLE deleted_tombstones(provider TEXT NOT NULL,session TEXT NOT NULL,response TEXT NOT NULL,deleted_at INTEGER NOT NULL,reason TEXT NOT NULL DEFAULT 'user_deleted',PRIMARY KEY(provider,session,response));
                 INSERT INTO deleted_tombstones VALUES('deepseek','session-a','X#acct:a',1796000000,'user_deleted');
                 INSERT INTO deleted_tombstones VALUES('deepseek','session-a','X',1796000000,'user_deleted');
                 DELETE FROM usage WHERE provider='deepseek';
                 PRAGMA user_version=9;",
            )?;
        }
        let s = Store::open(&db_path)?;
        dsh::update(&s, &roots)?;
        assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(35));
    }

    // 2. Swapped order (B deleted on prev day, A survives today) AND user deleting ALL records -> None!
    {
        let dir = tempdir()?;
        let db_path = dir.path().join("monitor.sqlite");
        let root = dir.path().join("sessions");
        let f = root.join("project/session-a/session.jsonl.zstd");
        fs::create_dir_all(f.parent().unwrap())?;
        fs::write(
            &f,
            zstd::stream::encode_all(
                format!("{}\n{}\n", mk(prev.timestamp_millis(), "B", 12), mk(now.timestamp_millis(), "A", 10)).as_bytes(),
                1,
            )?,
        )?;
        let roots = [root];
        {
            let s = store(dir.path())?;
            dsh::update(&s, &roots)?;
            let db = s.connect()?;
            db.execute_batch(
                "DROP TABLE deleted_tombstones;
                 CREATE TABLE deleted_tombstones(provider TEXT NOT NULL,session TEXT NOT NULL,response TEXT NOT NULL,deleted_at INTEGER NOT NULL,reason TEXT NOT NULL DEFAULT 'user_deleted',PRIMARY KEY(provider,session,response));
                 INSERT INTO deleted_tombstones VALUES('deepseek','session-a','X#acct:b',1796000000,'user_deleted');
                 INSERT INTO deleted_tombstones VALUES('deepseek','session-a','X',1796000000,'user_deleted');
                 DELETE FROM usage WHERE provider='deepseek';
                 PRAGMA user_version=9;",
            )?;
        }
        let s = Store::open(&db_path)?;
        dsh::update(&s, &roots)?;
        assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(10));

        // Now user deletes ALL remaining DeepSeek records -> stays None across scans & restart!
        let pv = dm::preview_delete_history(&s, "deepseek", None, None, false, true)?;
        dm::delete_local_history(&s, "deepseek", None, None, false, true, Some(&pv.preview_token))?;
        dsh::update(&s, &roots)?;
        assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, None);
    }
    Ok(())
}

#[test]
fn review5_interrupt_pause_unreadable_log_recovery_mtime_and_cross_view_consistency() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir()?;
    let db_path = dir.path().join("monitor.sqlite");
    let root = dir.path().join("sessions");
    let f = root.join("project/session-a/session.jsonl.zstd");
    fs::create_dir_all(f.parent().unwrap())?;
    let now = chrono::Local::now();
    let prev = now - chrono::Duration::days(2);
    let mk = |at: i64, account: &str, n: i64| {
        json!({"type":"assistant/message","time":at,"data":{"message":{"id":"X","source":{"model":"deepseek-chat","provider":"deepseek","account_id":account}},"usage":{"inputTokens":n,"outputTokens":0,"totalTokens":n}}})
    };
    let raw = zstd::stream::encode_all(
        format!("{}\n{}\n", mk(prev.timestamp_millis(), "A", 12), mk(now.timestamp_millis(), "B", 10)).as_bytes(),
        1,
    )?;
    fs::write(&f, &raw)?;
    let orig_mtime = fs::metadata(&f)?.modified()?;
    let roots = [root];

    {
        let s = store(dir.path())?;
        dsh::update(&s, &roots)?;
        let db = s.connect()?;
        db.execute_batch(
            "DROP TABLE deleted_tombstones;
             CREATE TABLE deleted_tombstones(provider TEXT NOT NULL,session TEXT NOT NULL,response TEXT NOT NULL,deleted_at INTEGER NOT NULL,reason TEXT NOT NULL DEFAULT 'user_deleted',PRIMARY KEY(provider,session,response));
             INSERT INTO deleted_tombstones VALUES('deepseek','session-a','X#acct:a',1796000000,'user_deleted');
             INSERT INTO deleted_tombstones VALUES('deepseek','session-a','X',1796000000,'user_deleted');
             DELETE FROM usage WHERE provider='deepseek';
             PRAGMA user_version=9;",
        )?;
    }

    let s = Store::open(&db_path)?;
    let ver_before = s.usage_data_version()?;
    let mut mon = dsh::DshMonitor::default();

    // 1. Paused mid-repair -> repair task MUST remain queued in `dsh_repair_sessions`!
    mon.pause();
    let _ = mon.update(&s, &roots, false)?;
    assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, None);
    let pending_paused: i64 = s.connect()?.query_row("SELECT COUNT(*) FROM dsh_repair_sessions", [], |r| r.get(0))?;
    assert_eq!(pending_paused, 1);

    // 2. Resume while external log is temporarily unreadable (0o000) -> task MUST remain queued!
    mon.resume();
    let orig_perm = fs::metadata(&f)?.permissions();
    fs::set_permissions(&f, fs::Permissions::from_mode(0o000))?;
    let _ = mon.update(&s, &roots, false)?;
    assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, None);
    let pending_unreadable: i64 = s.connect()?.query_row("SELECT COUNT(*) FROM dsh_repair_sessions", [], |r| r.get(0))?;
    assert_eq!(pending_unreadable, 1);

    // 3. Simulate restart while still pending, restore read permissions -> normal update completes repair!
    drop(s);
    fs::set_permissions(&f, orig_perm)?;
    let s2 = Store::open(&db_path)?;
    let mut mon2 = dsh::DshMonitor::default();
    let _ = mon2.update(&s2, &roots, false)?;
    assert_eq!(history::dashboard_stats(&s2, None)?.tokens_total, Some(10));
    assert!(s2.usage_data_version()? > ver_before, "successful repair must bump usage_data_version");
    let pending_done: i64 = s2.connect()?.query_row("SELECT COUNT(*) FROM dsh_repair_sessions", [], |r| r.get(0))?;
    assert_eq!(pending_done, 0);

    // 4. Verify raw log bytes & mtime untouched, repeated rescans + restarts stay stable at 10!
    assert_eq!(fs::read(&f)?, raw);
    assert_eq!(fs::metadata(&f)?.modified()?, orig_mtime);
    for _ in 0..3 {
        let (_, m) = dsh::update_with_metrics(&s2, &roots)?;
        assert_eq!(m.sessions_decoded_full, 0);
        assert_eq!(history::dashboard_stats(&s2, None)?.tokens_total, Some(10));
    }

    // 5. Cross-view consistency: Dashboard, History, Analytics, Cost, and Account Usage all agree on 10!
    assert_eq!(history::dashboard_stats(&s2, None)?.tokens_total, Some(10));
    assert_eq!(
        history::query_with_scope_and_drill(&s2, history::Granularity::Month, 0, None, false, None, None, None)?
            .summary
            .verified_tokens,
        Some(10)
    );
    assert_eq!(
        agent_core::analytics::query_analytics(&s2, None, false, None, None, None, None, None)?
            .total_verified_tokens,
        10
    );
    assert_eq!(
        agent_core::economics::query_cost_report(&s2, None, false, None, None)?
            .total_verified_tokens,
        10
    );
    let accs = dm::query_account_usage(&s2, Some("deepseek"), None, None)?;
    assert_eq!(accs.len(), 1);
    assert_eq!(accs[0].account_key, "b");
    assert_eq!(accs[0].verified_tokens, 10);
    Ok(())
}

#[test]
fn review5_ambiguous_v9_rescanned_unknown_stays_conservative_with_diag_hint() -> Result<()> {
    let dir = tempdir()?;
    let db_path = dir.path().join("monitor.sqlite");
    let root = dir.path().join("sessions");
    let f = root.join("project/session-a/session.jsonl.zstd");
    fs::create_dir_all(f.parent().unwrap())?;
    let now = chrono::Local::now();
    let prev = now - chrono::Duration::days(2);
    let mk = |at: i64, account: &str, n: i64| {
        json!({"type":"assistant/message","time":at,"data":{"message":{"id":"X","source":{"model":"deepseek-chat","provider":"deepseek","account_id":account}},"usage":{"totalTokens":n}}})
    };
    fs::write(
        &f,
        zstd::stream::encode_all(
            format!("{}\n{}\n", mk(prev.timestamp_millis(), "A", 12), mk(now.timestamp_millis(), "", 10)).as_bytes(),
            1,
        )?,
    )?;
    let roots = [root.clone()];
    {
        let s = store(dir.path())?;
        dsh::update(&s, &roots)?;
        let db = s.connect()?;
        // v9 ALREADY rescanned after deleting A: `usage` is empty, BOTH `a` and `''` are in `dsh_candidates`,
        // so evidence is insufficient to prove whether the user deleted unknown `''` or v9 wiped it!
        db.execute_batch(
            "DROP TABLE deleted_tombstones;
             CREATE TABLE deleted_tombstones(provider TEXT NOT NULL,session TEXT NOT NULL,response TEXT NOT NULL,deleted_at INTEGER NOT NULL,reason TEXT NOT NULL DEFAULT 'user_deleted',PRIMARY KEY(provider,session,response));
             INSERT INTO deleted_tombstones VALUES('deepseek','session-a','X#acct:a',1796000000,'user_deleted');
             INSERT INTO deleted_tombstones VALUES('deepseek','session-a','X',1796000000,'user_deleted');
             DELETE FROM usage WHERE provider='deepseek';
             PRAGMA user_version=9;",
        )?;
    }

    let s = Store::open(&db_path)?;
    let reason: String = s.connect()?.query_row(
        "SELECT reason FROM deleted_tombstones WHERE response='X'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(reason, "v9_ambiguous_empty_scope");

    // Must NOT trust `dsh_candidates` alone to silently resurrect unknown account!
    dsh::update(&s, &roots)?;
    assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, None);

    // Diagnostics MUST explain conservative exclusion & user recovery path!
    let mut diag_roots = std::collections::BTreeMap::new();
    diag_roots.insert("deepseek".into(), vec![root.clone()]);
    let diag = dm::diagnose_data_sources(&s, &diag_roots)?;
    let ds = diag.platforms.iter().find(|p| p.provider == "deepseek").unwrap();
    assert!(ds.remediation_hints.iter().any(|h| h.contains("历史证据不足")));
    assert!(ds.remediation_hints.iter().any(|h| h.contains("显式重新导入")));
    assert!(ds.remediation_hints.iter().all(|h| !h.contains("允许重新导入")));

    // Explicit user recovery restores cleanly!
    let reimport = dm::preview_reimport_deleted(&s, "deepseek")?;
    dm::allow_reimport_deleted(&s, "deepseek", &reimport.preview_token)?;
    dsh::update(&s, &roots)?;
    assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(22));
    Ok(())
}
