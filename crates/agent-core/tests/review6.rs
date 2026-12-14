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
fn v10_rescan_erased_unknown_candidate_must_explain_ambiguity() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path().join("sessions");
    let f = root.join("project/session-a/session.jsonl.zstd");
    fs::create_dir_all(f.parent().unwrap())?;
    let now = chrono::Local::now();
    let mk = |at: i64, acct: &str, n: i64| json!({"type":"assistant/message","time":at,"data":{"message":{"id":"X","source":{"model":"deepseek-chat","provider":"deepseek","account_id":acct}},"usage":{"totalTokens":n}}});
    let raw = format!(
        "{}\n{}\n",
        mk(
            (now - chrono::Duration::days(2)).timestamp_millis(),
            "A",
            12
        ),
        mk(now.timestamp_millis(), "", 10)
    );
    fs::write(&f, zstd::stream::encode_all(raw.as_bytes(), 1)?)?;
    let roots = [root.clone()];
    {
        let s = store(dir.path())?;
        dsh::update(&s, &roots)?;
        assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(22));
        // Recreate state observed after upgrading from v9 to v10 and running the v10 scanner.
        let db = s.connect()?;
        db.execute_batch(
            "DROP TABLE IF EXISTS dsh_repair_sessions;
         INSERT INTO deleted_tombstones(provider,session,response,deleted_at,reason,account_scope)
         VALUES('deepseek','session-a','X#acct:a',1796000000,'user_deleted','a'),
               ('deepseek','session-a','X',1796000000,'migrated_v9_scoped_empty','');
         DELETE FROM usage WHERE provider='deepseek';
         DELETE FROM dsh_candidates;
         PRAGMA user_version=10;",
        )?;
    }
    let s = Store::open(&dir.path().join("monitor.sqlite"))?;
    dsh::update(&s, &roots)?;
    assert_eq!(
        history::dashboard_stats(&s, None)?.tokens_total,
        None,
        "ambiguous records must stay excluded"
    );
    let diag = dm::diagnose_data_sources(
        &s,
        &std::collections::BTreeMap::from([("deepseek".into(), vec![root])]),
    )?;
    let ds = diag
        .platforms
        .iter()
        .find(|p| p.provider == "deepseek")
        .unwrap();
    assert!(
        ds.remediation_hints
            .iter()
            .any(|h| h.contains("历史证据不足")),
        "{:?}",
        ds.remediation_hints
    );
    Ok(())
}

#[test]
fn review6_upgrade_paths_v9_direct_v10_unscanned_and_already_v11() -> Result<()> {
    let now = chrono::Local::now();
    let prev = now - chrono::Duration::days(2);
    let mk = |at: i64, acct: &str, n: i64| {
        json!({"type":"assistant/message","time":at,"data":{"message":{"id":"X","source":{"model":"deepseek-chat","provider":"deepseek","account_id":acct}},"usage":{"totalTokens":n}}})
    };
    let raw_bytes = zstd::stream::encode_all(
        format!(
            "{}\n{}\n",
            mk(prev.timestamp_millis(), "A", 12),
            mk(now.timestamp_millis(), "", 10)
        )
        .as_bytes(),
        1,
    )?;

    // Case A: v9 direct upgrade -> v11 (unknown record still alive in `usage`)
    {
        let dir = tempdir()?;
        let root = dir.path().join("sessions");
        let f = root.join("project/session-a/session.jsonl.zstd");
        fs::create_dir_all(f.parent().unwrap())?;
        fs::write(&f, &raw_bytes)?;
        let roots = [root.clone()];
        {
            let s = store(dir.path())?;
            dsh::update(&s, &roots)?;
            let db = s.connect()?;
            db.execute_batch(
                "DROP TABLE deleted_tombstones;
                 CREATE TABLE deleted_tombstones(provider TEXT NOT NULL,session TEXT NOT NULL,response TEXT NOT NULL,deleted_at INTEGER NOT NULL,reason TEXT NOT NULL DEFAULT 'user_deleted',PRIMARY KEY(provider,session,response));
                 INSERT INTO deleted_tombstones VALUES('deepseek','session-a','X#acct:a',1796000000,'user_deleted');
                 INSERT INTO deleted_tombstones VALUES('deepseek','session-a','X',1796000000,'user_deleted');
                 DELETE FROM usage WHERE provider='deepseek' AND response='X#acct:a';
                 DELETE FROM dsh_candidates WHERE account_scope='a';
                 DELETE FROM cursors WHERE provider='dsh';
                 PRAGMA user_version=9;",
            )?;
        }
        let s = Store::open(&dir.path().join("monitor.sqlite"))?;
        dsh::update(&s, &roots)?;
        assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(10));
        let diag = dm::diagnose_data_sources(
            &s,
            &std::collections::BTreeMap::from([("deepseek".into(), vec![root])]),
        )?;
        let ds = diag.platforms.iter().find(|p| p.provider == "deepseek").unwrap();
        assert_eq!(ds.tombstoned_rows, 1);
        assert_eq!(ds.user_deleted_tombstones, 1);
        assert_eq!(ds.ambiguous_tombstones, 0);
        assert!(ds.remediation_hints.iter().all(|h| !h.contains("历史证据不足")));
        assert!(ds.remediation_hints.iter().any(|h| h.contains("显式重新导入")));
        assert!(ds.remediation_hints.iter().all(|h| !h.contains("允许重新导入")));
    }

    // Case B: v9 -> v10 (unscanned, unknown still in `usage`) -> v11
    {
        let dir = tempdir()?;
        let root = dir.path().join("sessions");
        let f = root.join("project/session-a/session.jsonl.zstd");
        fs::create_dir_all(f.parent().unwrap())?;
        fs::write(&f, &raw_bytes)?;
        let roots = [root.clone()];
        {
            let s = store(dir.path())?;
            dsh::update(&s, &roots)?;
            let db = s.connect()?;
            db.execute_batch(
                "DROP TABLE IF EXISTS dsh_repair_sessions;
                 INSERT INTO deleted_tombstones(provider,session,response,deleted_at,reason,account_scope)
                 VALUES('deepseek','session-a','X#acct:a',1796000000,'user_deleted','a'),
                       ('deepseek','session-a','X',1796000000,'migrated_v9_scoped_empty','');
                 DELETE FROM usage WHERE provider='deepseek' AND response='X#acct:a';
                 DELETE FROM dsh_candidates WHERE account_scope='a';
                 DELETE FROM cursors WHERE provider='dsh';
                 PRAGMA user_version=10;",
            )?;
        }
        let s = Store::open(&dir.path().join("monitor.sqlite"))?;
        dsh::update(&s, &roots)?;
        assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(10));
        let diag = dm::diagnose_data_sources(
            &s,
            &std::collections::BTreeMap::from([("deepseek".into(), vec![root])]),
        )?;
        let ds = diag.platforms.iter().find(|p| p.provider == "deepseek").unwrap();
        assert_eq!(ds.tombstoned_rows, 1);
        assert_eq!(ds.user_deleted_tombstones, 1);
        assert_eq!(ds.ambiguous_tombstones, 0);
        assert!(ds.remediation_hints.iter().all(|h| !h.contains("历史证据不足")));
    }

    // Case C: Already-upgraded v11 DB (Round 5 already cleared `dsh_repair_sessions`, cursor intact,
    // `usage` & `dsh_candidates` empty, bare `X` still `migrated_v9_scoped_empty`)
    {
        let dir = tempdir()?;
        let db_path = dir.path().join("monitor.sqlite");
        let root = dir.path().join("sessions");
        let f = root.join("project/session-a/session.jsonl.zstd");
        fs::create_dir_all(f.parent().unwrap())?;
        fs::write(&f, &raw_bytes)?;
        let roots = [root.clone()];
        {
            let s = store(dir.path())?;
            dsh::update(&s, &roots)?;
            let db = s.connect()?;
            db.execute_batch(
                "DELETE FROM dsh_repair_sessions;
                 INSERT INTO deleted_tombstones(provider,session,response,deleted_at,reason,account_scope)
                 VALUES('deepseek','session-a','X#acct:a',1796000000,'user_deleted','a'),
                       ('deepseek','session-a','X',1796000000,'migrated_v9_scoped_empty','');
                 DELETE FROM usage WHERE provider='deepseek';
                 DELETE FROM dsh_candidates;
                 PRAGMA user_version=11;",
            )?;
        }

        let s = Store::open(&db_path)?;
        let (_, m1) = dsh::update_with_metrics(&s, &roots)?;
        assert_eq!(m1.sessions_decoded_full, 1, "already-v11 DB must verify unchecked session once");
        assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, None);

        let diag = dm::diagnose_data_sources(
            &s,
            &std::collections::BTreeMap::from([("deepseek".into(), vec![root.clone()])]),
        )?;
        let ds = diag.platforms.iter().find(|p| p.provider == "deepseek").unwrap();
        assert_eq!(ds.tombstoned_rows, 2);
        assert_eq!(ds.user_deleted_tombstones, 1);
        assert_eq!(ds.ambiguous_tombstones, 1);
        assert!(ds.remediation_hints.iter().any(|h| h.contains("历史证据不足")));
        assert!(ds.remediation_hints.iter().any(|h| h.contains("显式重新导入")));
        assert!(ds.remediation_hints.iter().all(|h| !h.contains("有 2 条您手动删除")));
        assert!(ds.remediation_hints.iter().all(|h| !h.contains("允许重新导入")));

        // Subsequent scan and app restart must NOT repeat full scans and MUST keep diagnostic stable
        let (_, m2) = dsh::update_with_metrics(&s, &roots)?;
        assert_eq!(m2.sessions_decoded_full, 0);
        assert_eq!(m2.sessions_decoded_incremental, 0);
        drop(s);

        let s2 = Store::open(&db_path)?;
        let (_, m3) = dsh::update_with_metrics(&s2, &roots)?;
        assert_eq!(m3.sessions_decoded_full, 0);
        assert_eq!(m3.sessions_decoded_incremental, 0);
        let diag2 = dm::diagnose_data_sources(
            &s2,
            &std::collections::BTreeMap::from([("deepseek".into(), vec![root])]),
        )?;
        let ds2 = diag2.platforms.iter().find(|p| p.provider == "deepseek").unwrap();
        assert_eq!(ds2.ambiguous_tombstones, 1);
        assert_eq!(ds2.remediation_hints, ds.remediation_hints);
    }

    Ok(())
}

#[test]
fn review6_unreadable_log_recovery_stability_and_other_platform_isolation() -> Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir()?;
    let db_path = dir.path().join("monitor.sqlite");
    let root = dir.path().join("sessions");
    let f = root.join("project/session-a/session.jsonl.zstd");
    fs::create_dir_all(f.parent().unwrap())?;
    let now = chrono::Local::now();
    let prev = now - chrono::Duration::days(2);
    let mk = |at: i64, acct: &str, n: i64| {
        json!({"type":"assistant/message","time":at,"data":{"message":{"id":"X","source":{"model":"deepseek-chat","provider":"deepseek","account_id":acct}},"usage":{"totalTokens":n}}})
    };
    let raw_bytes = zstd::stream::encode_all(
        format!(
            "{}\n{}\n",
            mk(prev.timestamp_millis(), "A", 12),
            mk(now.timestamp_millis(), "", 10)
        )
        .as_bytes(),
        1,
    )?;
    fs::write(&f, &raw_bytes)?;
    let orig_mtime = fs::metadata(&f)?.modified()?;
    let roots = [root.clone()];

    {
        let s = store(dir.path())?;
        dsh::update(&s, &roots)?;
        let db = s.connect()?;
        // Seed Codex usage, cursor, and tombstone to verify complete cross-platform isolation!
        db.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy,source_label)
             VALUES('codex','codex-s1','codex-r1',?1,50,1,0,'codex')",
            rusqlite::params![now.timestamp()],
        )?;
        db.execute(
            "INSERT INTO cursors(provider,path,fingerprint,pos) VALUES('codex','/tmp/codex.jsonl','fp-codex',123)",
            [],
        )?;
        db.execute(
            "INSERT INTO deleted_tombstones(provider,session,response,deleted_at,reason,account_scope)
             VALUES('codex','codex-s1','codex-del',1796000000,'user_deleted','')",
            [],
        )?;
        // Recreate v10-rescanned DeepSeek state (both usage & dsh_candidates erased)
        db.execute_batch(
            "DROP TABLE IF EXISTS dsh_repair_sessions;
             INSERT INTO deleted_tombstones(provider,session,response,deleted_at,reason,account_scope)
             VALUES('deepseek','session-a','X#acct:a',1796000000,'user_deleted','a'),
                   ('deepseek','session-a','X',1796000000,'migrated_v9_scoped_empty','');
             DELETE FROM usage WHERE provider='deepseek';
             DELETE FROM dsh_candidates;
             PRAGMA user_version=10;",
        )?;
    }

    // Revoke read permission BEFORE upgrading/scanning!
    #[cfg(unix)]
    fs::set_permissions(&f, fs::Permissions::from_mode(0o000))?;

    let s = Store::open(&db_path)?;
    let u_unreadable = dsh::update(&s, &roots)?;
    assert!(u_unreadable.unreadable_files > 0);
    assert_eq!(history::dashboard_stats(&s, Some("deepseek"))?.tokens_total, None);
    let pending_before: i64 = s.connect()?.query_row(
        "SELECT COUNT(*) FROM dsh_repair_sessions WHERE session='session-a'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(pending_before, 1, "unreadable log must keep verification pending");

    let diag_unreadable = dm::diagnose_data_sources(
        &s,
        &std::collections::BTreeMap::from([("deepseek".into(), vec![root.clone()])]),
    )?;
    let ds_unreadable = diag_unreadable.platforms.iter().find(|p| p.provider == "deepseek").unwrap();
    assert!(ds_unreadable.unreadable_files > 0);
    assert!(ds_unreadable.remediation_hints.iter().all(|h| !h.contains("有 2 条您手动删除")));

    // Restore read permission -> automatic verification completes & persists ambiguity!
    #[cfg(unix)]
    fs::set_permissions(&f, fs::Permissions::from_mode(0o644))?;

    let (u_after, m_recover) = dsh::update_with_metrics(&s, &roots)?;
    assert_eq!(u_after.unreadable_files, 0);
    assert_eq!(m_recover.sessions_decoded_full, 1);
    assert_eq!(history::dashboard_stats(&s, Some("deepseek"))?.tokens_total, None);
    assert_eq!(history::dashboard_stats(&s, Some("codex"))?.tokens_total, Some(50));

    let pending_after: i64 = s.connect()?.query_row(
        "SELECT COUNT(*) FROM dsh_repair_sessions",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(pending_after, 0);

    // Multiple scans + restart preserve ambiguity hint with 0 decodes
    for _ in 0..3 {
        let (_, m_idle) = dsh::update_with_metrics(&s, &roots)?;
        assert_eq!(m_idle.sessions_decoded_full, 0);
        assert_eq!(m_idle.sessions_decoded_incremental, 0);
    }
    drop(s);

    let s2 = Store::open(&db_path)?;
    let (_, m_reopen) = dsh::update_with_metrics(&s2, &roots)?;
    assert_eq!(m_reopen.sessions_decoded_full, 0);
    let diag_before_reimport = dm::diagnose_data_sources(
        &s2,
        &std::collections::BTreeMap::from([("deepseek".into(), vec![root.clone()])]),
    )?;
    let ds_before = diag_before_reimport.platforms.iter().find(|p| p.provider == "deepseek").unwrap();
    assert_eq!(ds_before.tombstoned_rows, 2);
    assert_eq!(ds_before.user_deleted_tombstones, 1);
    assert_eq!(ds_before.ambiguous_tombstones, 1);
    assert!(ds_before.remediation_hints.iter().any(|h| h.contains("历史证据不足")));

    // Explicit reimport for DeepSeek ONLY -> clears DeepSeek ambiguity/tombstones, keeps Codex untouched!
    let reimport = dm::preview_reimport_deleted(&s2, "deepseek")?;
    let (cleared_t, cleared_c) = dm::allow_reimport_deleted(&s2, "deepseek", &reimport.preview_token)?;
    assert_eq!(cleared_t, 2);
    assert!(cleared_c >= 1, "DSH cursor must be counted and reset");
    dsh::update(&s2, &roots)?;
    assert_eq!(history::dashboard_stats(&s2, Some("deepseek"))?.tokens_total, Some(22));
    assert_eq!(history::dashboard_stats(&s2, Some("codex"))?.tokens_total, Some(50));

    let diag_after = dm::diagnose_data_sources(
        &s2,
        &std::collections::BTreeMap::from([("deepseek".into(), vec![root])]),
    )?;
    let ds_after = diag_after.platforms.iter().find(|p| p.provider == "deepseek").unwrap();
    assert_eq!(ds_after.tombstoned_rows, 0);
    assert_eq!(ds_after.ambiguous_tombstones, 0);
    assert!(ds_after.remediation_hints.iter().all(|h| !h.contains("历史证据不足")));
    assert!(ds_after.remediation_hints.iter().any(|h| h.contains("数据源状态正常")));

    // Verify Codex tombstone & cursor completely untouched!
    let codex_tomb: i64 = s2.connect()?.query_row(
        "SELECT COUNT(*) FROM deleted_tombstones WHERE provider='codex'",
        [],
        |r| r.get(0),
    )?;
    let codex_cur: i64 = s2.connect()?.query_row(
        "SELECT COUNT(*) FROM cursors WHERE provider='codex'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(codex_tomb, 1);
    assert_eq!(codex_cur, 1);

    // Raw log content & mtime remain untouched!
    assert_eq!(fs::read(&f)?, raw_bytes);
    assert_eq!(fs::metadata(&f)?.modified()?, orig_mtime);
    Ok(())
}

#[test]
fn review6_normal_known_accounts_no_false_positive_and_true_deletion_stays_deleted() -> Result<()> {
    let now = chrono::Local::now();
    let prev = now - chrono::Duration::days(2);
    let mk = |at: i64, acct: &str, n: i64| {
        json!({"type":"assistant/message","time":at,"data":{"message":{"id":"X","source":{"model":"deepseek-chat","provider":"deepseek","account_id":acct}},"usage":{"totalTokens":n}}})
    };

    // Sub-case A: Normal known-account-only session (A + B, NO unknown account) after v9 deletion of A
    {
        let dir = tempdir()?;
        let db_path = dir.path().join("monitor.sqlite");
        let root = dir.path().join("sessions");
        let f = root.join("project/session-ab/session.jsonl.zstd");
        fs::create_dir_all(f.parent().unwrap())?;
        fs::write(
            &f,
            zstd::stream::encode_all(
                format!(
                    "{}\n{}\n",
                    mk(prev.timestamp_millis(), "A", 12),
                    mk(now.timestamp_millis(), "B", 10)
                )
                .as_bytes(),
                1,
            )?,
        )?;
        let roots = [root.clone()];
        {
            let s = store(dir.path())?;
            dsh::update(&s, &roots)?;
            let db = s.connect()?;
            db.execute_batch(
                "DROP TABLE deleted_tombstones;
                 CREATE TABLE deleted_tombstones(provider TEXT NOT NULL,session TEXT NOT NULL,response TEXT NOT NULL,deleted_at INTEGER NOT NULL,reason TEXT NOT NULL DEFAULT 'user_deleted',PRIMARY KEY(provider,session,response));
                 INSERT INTO deleted_tombstones VALUES('deepseek','session-ab','X#acct:a',1796000000,'user_deleted');
                 INSERT INTO deleted_tombstones VALUES('deepseek','session-ab','X',1796000000,'user_deleted');
                 DELETE FROM usage WHERE provider='deepseek';
                 PRAGMA user_version=9;",
            )?;
        }

        let s = Store::open(&db_path)?;
        dsh::update(&s, &roots)?;
        assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(10));

        let bare_reason: String = s.connect()?.query_row(
            "SELECT reason FROM deleted_tombstones WHERE provider='deepseek' AND response='X'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(bare_reason, "migrated_v9_empty_unmatched");

        let diag = dm::diagnose_data_sources(
            &s,
            &std::collections::BTreeMap::from([("deepseek".into(), vec![root.clone()])]),
        )?;
        let ds = diag.platforms.iter().find(|p| p.provider == "deepseek").unwrap();
        assert_eq!(ds.tombstoned_rows, 2);
        assert_eq!(ds.user_deleted_tombstones, 1);
        assert_eq!(ds.ambiguous_tombstones, 0);
        assert!(
            ds.remediation_hints.iter().all(|h| !h.contains("历史证据不足")),
            "Normal known-account session must NOT be flagged as ambiguous: {:?}",
            ds.remediation_hints
        );
        assert!(
            ds.remediation_hints.iter().all(|h| !h.contains("有 2 条您手动删除")),
            "Must NOT claim user manually deleted 2 records when 1 is a v9 artifact: {:?}",
            ds.remediation_hints
        );
        assert!(ds.remediation_hints.iter().any(|h| h.contains("显式重新导入")));

        // Restart & rescan: 0 files decoded, stays 10 & clean diagnostics
        drop(s);
        let s2 = Store::open(&db_path)?;
        let (_, m_reopen) = dsh::update_with_metrics(&s2, &roots)?;
        assert_eq!(m_reopen.sessions_decoded_full, 0);
        assert_eq!(history::dashboard_stats(&s2, None)?.tokens_total, Some(10));
    }

    // Sub-case B: Modern v11 genuine deletion of Account A only -> 1 confirmed tombstone, never auto-restores
    {
        let dir = tempdir()?;
        let root = dir.path().join("sessions");
        let f = root.join("project/session-mod/session.jsonl.zstd");
        fs::create_dir_all(f.parent().unwrap())?;
        fs::write(
            &f,
            zstd::stream::encode_all(
                format!(
                    "{}\n{}\n",
                    mk(prev.timestamp_millis(), "A", 12),
                    mk(now.timestamp_millis(), "B", 10)
                )
                .as_bytes(),
                1,
            )?,
        )?;
        let roots = [root.clone()];
        let s = store(dir.path())?;
        dsh::update(&s, &roots)?;
        let prev_str = prev.format("%Y-%m-%d").to_string();
        let pv = dm::preview_delete_history(&s, "deepseek", Some(&prev_str), Some(&prev_str), false, true)?;
        dm::delete_local_history(&s, "deepseek", Some(&prev_str), Some(&prev_str), false, true, Some(&pv.preview_token))?;
        dsh::update(&s, &roots)?;
        assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(10));

        let diag = dm::diagnose_data_sources(
            &s,
            &std::collections::BTreeMap::from([("deepseek".into(), vec![root])]),
        )?;
        let ds = diag.platforms.iter().find(|p| p.provider == "deepseek").unwrap();
        assert_eq!(ds.tombstoned_rows, 1);
        assert_eq!(ds.user_deleted_tombstones, 1);
        assert_eq!(ds.ambiguous_tombstones, 0);
        assert_eq!(ds.legacy_tombstones, 0);
        assert!(ds.remediation_hints.iter().all(|h| !h.contains("历史证据不足")));
        assert!(ds.remediation_hints.iter().any(|h| h.contains("已确认手动删除") && h.contains("显式重新导入")));
    }

    Ok(())
}
