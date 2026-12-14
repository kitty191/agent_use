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
fn invalid_settings_must_not_replace_healthy_store() -> Result<()> {
    let a = tempdir()?;
    let b = tempdir()?;
    let live = store(a.path())?;
    let bak = store(b.path())?;
    live.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens) VALUES('codex','s','x',?1,777)",
        [chrono::Utc::now().timestamp()],
    )?;
    bak.connect()?
        .execute("UPDATE settings SET data='not-json' WHERE id=1", [])?;
    let r = dm::restore_database_backup(&live, bak.db_path(), &a.path().join("safety"));
    let n: i64 = live
        .connect()?
        .query_row("SELECT COUNT(*) FROM usage", [], |r| r.get(0))?;
    let settings_ok = live.settings(false, Vec::new).is_ok();
    assert!(
        r.is_err() && n == 1 && settings_ok,
        "accepted={} rows_after={n} settings_ok={settings_ok}",
        r.is_ok()
    );
    Ok(())
}
#[test]
fn no_preview_must_not_delete() -> Result<()> {
    let a = tempdir()?;
    let s = store(a.path())?;
    s.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens) VALUES('codex','s','x',?1,777)",
        [chrono::Utc::now().timestamp()],
    )?;
    let r = dm::delete_local_history(&s, "codex", None, None, false, false, None);
    let n: i64 = s
        .connect()?
        .query_row("SELECT COUNT(*) FROM usage", [], |r| r.get(0))?;
    assert!(
        r.is_err() && n == 1,
        "accepted={} rows_after={n}",
        r.is_ok()
    );
    Ok(())
}
#[test]
fn future_duplicate_should_not_erase_today() -> Result<()> {
    let a = tempdir()?;
    let s = store(a.path())?;
    let now = chrono::Utc::now().timestamp();
    s.connect()?.execute("INSERT INTO usage(provider,session,response,at,tokens) VALUES('codex','s1','X',?1,100),('deepseek','s2','X',?2,100)",[now,now+172800])?;
    let stats = history::dashboard_stats(&s, None)?;
    assert_eq!(
        stats.tokens_1d,
        Some(100),
        "future_steps={}",
        stats.future_steps
    );
    Ok(())
}
#[test]
fn same_size_same_mtime_replacement() -> Result<()> {
    let dir = tempdir()?;
    let s = store(dir.path())?;
    let root = dir.path().join("sessions");
    let f = root.join("project/session-a/session.jsonl.zstd");
    fs::create_dir_all(f.parent().unwrap())?;
    let frame = |tokens: i64| {
        let v = json!({"type":"assistant/message","time":1796000000000i64,"data":{"message":{"id":"X","source":{"model":"deepseek-chat"}},"usage":{"totalTokens":tokens}}});
        zstd::stream::encode_all(format!("{v}\n").as_bytes(), 1).unwrap()
    };
    let first = frame(21);
    let next = (22..100).find(|&n| frame(n).len() == first.len()).unwrap();
    fs::write(&f, first)?;
    let mtime = fs::metadata(&f)?.modified()?;
    let roots = [root];
    dsh::update(&s, &roots)?;
    let replacement = dir.path().join("other");
    fs::write(&replacement, frame(next))?;
    fs::File::options()
        .write(true)
        .open(&replacement)?
        .set_modified(mtime)?;
    fs::rename(&replacement, &f)?;
    dsh::update(&s, &roots)?;
    let clean = tempdir()?;
    let fresh = store(clean.path())?;
    dsh::update(&fresh, &roots)?;
    assert_eq!(
        history::dashboard_stats(&s, None)?.tokens_total,
        history::dashboard_stats(&fresh, None)?.tokens_total
    );
    Ok(())
}
#[test]
fn preview_must_not_survive_restore_with_equal_totals() -> Result<()> {
    let a = tempdir()?;
    let b = tempdir()?;
    let live = store(a.path())?;
    let bak = store(b.path())?;
    for (s, id) in [(&live, "original"), (&bak, "different")] {
        s.connect()?.execute(
            "INSERT INTO usage(provider,session,response,at,tokens) VALUES('codex','s',?1,?2,777)",
            (id, chrono::Utc::now().timestamp()),
        )?;
    }
    let old = dm::preview_delete_history(&live, "codex", None, None, false, false)?;
    dm::restore_database_backup(&live, bak.db_path(), &a.path().join("safety"))?;
    let result = dm::delete_local_history(
        &live,
        "codex",
        None,
        None,
        false,
        false,
        Some(&old.preview_token),
    );
    let n: i64 = live.connect()?.query_row(
        "SELECT COUNT(*) FROM usage WHERE response='different'",
        [],
        |r| r.get(0),
    )?;
    assert!(
        result.is_err() && n == 1,
        "accepted_old_preview={} rows_after={n}",
        result.is_ok()
    );
    Ok(())
}

#[test]
fn review3_restore_allows_uninitialized_empty_db_rejects_corrupt_quota_and_replaced_fingerprint() -> Result<()> {
    let a = tempdir()?;
    let b = tempdir()?;
    let c = tempdir()?;
    let live = store(a.path())?;
    live.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens) VALUES('codex','s','live1',?1,555)",
        [chrono::Utc::now().timestamp()],
    )?;

    // 1) Corrupt quota_snapshots.data -> inspect reports compatible=false AND restore rejects without harming live DB!
    let bad_q = store(b.path())?;
    bad_q.connect()?.execute(
        "INSERT INTO quota_snapshots(provider,account_key,checked_at,updated_at,data) VALUES('codex','a',100,100,'{corrupt')",
        [],
    )?;
    let bad_info = dm::inspect_backup_file(bad_q.db_path())?;
    assert!(!bad_info.compatible, "inspect must reject corrupt quota_snapshots JSON");
    assert!(bad_info.incompatible_reason.is_some());
    assert!(dm::restore_database_backup(&live, bad_q.db_path(), &a.path().join("safety")).is_err());
    let live_cnt: i64 = live.connect()?.query_row("SELECT COUNT(*) FROM usage WHERE response='live1'", [], |r| r.get(0))?;
    assert_eq!(live_cnt, 1, "live DB must stay intact after rejecting corrupt quota backup");

    // 2) Legitimately uninitialized empty DB (no settings row yet) -> inspect compatible=true & restore succeeds!
    let empty_db_path = c.path().join("empty.sqlite");
    let _empty_store = Store::open(&empty_db_path)?;
    let empty_info = dm::inspect_backup_file(&empty_db_path)?;
    assert!(empty_info.compatible, "legitimate uninitialized empty DB must be accepted: {:?}", empty_info.incompatible_reason);

    // 3) Same-path file replacement AFTER inspect -> fingerprint mismatch MUST reject!
    let replaced_path = c.path().join("swap.sqlite");
    fs::copy(&empty_db_path, &replaced_path)?;
    let fp_before = dm::inspect_backup_file(&replaced_path)?.backup_fingerprint;
    {
        let s2 = Store::open(&replaced_path)?;
        s2.connect()?.execute(
            "INSERT INTO usage(provider,session,response,at,tokens) VALUES('codex','s','injected',?1,999)",
            [chrono::Utc::now().timestamp()],
        )?;
    }
    let mismatch = dm::restore_database_backup_checked(
        &live,
        &replaced_path,
        &a.path().join("safety"),
        Some(&fp_before),
    );
    assert!(mismatch.is_err(), "replacing backup file after preview must be rejected by fingerprint check");
    let live_still: i64 = live.connect()?.query_row("SELECT COUNT(*) FROM usage WHERE response='live1'", [], |r| r.get(0))?;
    assert_eq!(live_still, 1);

    // 4) Restoring the inspected empty DB with matching fingerprint succeeds cleanly!
    let (ok_info, safety) = dm::restore_database_backup_checked(
        &live,
        &empty_db_path,
        &a.path().join("safety"),
        Some(&empty_info.backup_fingerprint),
    )?;
    assert!(ok_info.compatible && safety.is_file());
    let after_cnt: i64 = live.connect()?.query_row("SELECT COUNT(*) FROM usage", [], |r| r.get(0))?;
    assert_eq!(after_cnt, 0);
    Ok(())
}

#[test]
fn review3_delete_rejects_blank_mismatched_leaves_state_clean_and_allows_repreview_after_restore() -> Result<()> {
    let a = tempdir()?;
    let b = tempdir()?;
    let live = store(a.path())?;
    let bak = store(b.path())?;
    let now = chrono::Utc::now().timestamp();
    live.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens) VALUES('codex','s','orig',?1,777)",
        [now],
    )?;
    live.connect()?.execute(
        "INSERT INTO cursors(provider,path,fingerprint,pos) VALUES('codex','/tmp/a','1:1',10)",
        [],
    )?;
    bak.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens) VALUES('codex','s','diff',?1,777)",
        [now],
    )?;

    // Missing, empty, whitespace, and wrong tokens MUST all fail with ZERO side effects on usage/tombstones/cursors!
    for bad in [None, Some(""), Some("   \t"), Some("wrong-token")] {
        let res = dm::delete_local_history(&live, "codex", None, None, true, true, bad);
        assert!(res.is_err(), "bad token {bad:?} must be rejected");
    }
    let (u_cnt, t_cnt, c_cnt): (i64, i64, i64) = {
        let db = live.connect()?;
        (
            db.query_row("SELECT COUNT(*) FROM usage", [], |r| r.get(0))?,
            db.query_row("SELECT COUNT(*) FROM deleted_tombstones", [], |r| r.get(0))?,
            db.query_row("SELECT COUNT(*) FROM cursors", [], |r| r.get(0))?,
        )
    };
    assert_eq!((u_cnt, t_cnt, c_cnt), (1, 0, 1));

    // Preview -> restore -> old token rejected -> re-preview -> new token succeeds!
    let old_pv = dm::preview_delete_history(&live, "codex", None, None, false, false)?;
    dm::restore_database_backup(&live, bak.db_path(), &a.path().join("safety"))?;
    assert!(dm::delete_local_history(&live, "codex", None, None, false, false, Some(&old_pv.preview_token)).is_err());
    let new_pv = dm::preview_delete_history(&live, "codex", None, None, false, false)?;
    assert_ne!(new_pv.preview_token, old_pv.preview_token);
    let ok = dm::delete_local_history(&live, "codex", None, None, false, false, Some(&new_pv.preview_token))?;
    assert_eq!(ok.deleted_usage_rows, 1);
    Ok(())
}

#[test]
fn review3_future_duplicate_across_all_views_provider_toggle_and_clock_recovery() -> Result<()> {
    let dir = tempdir()?;
    let s = store(dir.path())?;
    let now = chrono::Utc::now().timestamp();
    s.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy,model,input_tokens,output_tokens)
         VALUES('codex','s1','X',?1,100,1,0,'gpt-5',60,40),
               ('deepseek','s2','X',?2,100,1,0,'deepseek-chat',60,40)",
        (now, now + 172800),
    )?;

    // ALL 6 pages must preserve today's valid Codex 100 and isolate the future DeepSeek row!
    let ds = history::dashboard_stats(&s, None)?;
    assert_eq!(ds.tokens_1d, Some(100));
    assert_eq!(ds.future_steps, 1);
    let hist_day = history::query_with_scope_and_drill(&s, history::Granularity::Day, 0, None, false, None, None, None)?;
    assert_eq!(hist_day.summary.verified_tokens, Some(100));
    let hist_mon = history::query_with_scope_and_drill(&s, history::Granularity::Month, 0, None, false, None, None, None)?;
    assert_eq!(hist_mon.summary.verified_tokens, Some(100));
    let rec = history::reconcile_usage(&s, None, false, None, None, None)?;
    assert_eq!(rec.exact_verified_tokens, 100);
    let ana = agent_core::analytics::query_analytics(&s, None, false, None, None, None, None, None)?;
    assert_eq!(ana.total_verified_tokens, 100);
    let cost = agent_core::economics::query_cost_report(&s, None, false, None, None)?;
    assert_eq!(cost.total_verified_tokens, 100);
    let exp = dm::export_usage_filtered(&s, None, false, None, None, "json")?;
    assert_eq!(exp.verified_tokens_sum, 100);

    // Disable DeepSeek -> Codex still 100; re-enable both -> still 100!
    s.select(vec!["codex".into()])?;
    assert_eq!(history::dashboard_stats(&s, None)?.tokens_1d, Some(100));
    s.select(vec!["deepseek".into(), "codex".into()])?;

    // Now future DeepSeek row recovers to valid today timestamp -> DeepSeek supersedes Codex, total stays 100 (no double count!)
    s.connect()?.execute("UPDATE usage SET at=?1 WHERE provider='deepseek' AND response='X'", [now + 1])?;
    assert_eq!(history::dashboard_stats(&s, None)?.tokens_1d, Some(100));
    assert_eq!(history::dashboard_stats(&s, None)?.future_steps, 0);
    assert_eq!(history::reconcile_usage(&s, None, false, None, None, None)?.exact_verified_tokens, 100);
    assert_eq!(agent_core::analytics::query_analytics(&s, None, false, None, None, None, None, None)?.total_verified_tokens, 100);
    assert_eq!(agent_core::economics::query_cost_report(&s, None, false, None, None)?.total_verified_tokens, 100);
    assert_eq!(dm::export_usage_filtered(&s, None, false, None, None, "json")?.verified_tokens_sum, 100);

    // Valid cross-day duplicate (Codex yesterday, DeepSeek today) -> total across days is 100 (not 200)
    s.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy)
         VALUES('codex','s3','Y',?1,50,1,0),('deepseek','s4','Y',?2,50,1,0)",
        (now - 86400, now),
    )?;
    assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(150));
    assert_eq!(dm::export_usage_filtered(&s, None, false, None, None, "json")?.verified_tokens_sum, 150);
    Ok(())
}

#[test]
fn review3_dsh_idle_skips_unchanged_and_forced_verify_catches_in_place_same_mtime() -> Result<()> {
    let dir = tempdir()?;
    let s = store(dir.path())?;
    let root = dir.path().join("sessions");
    let f = root.join("project/session-a/session.jsonl.zstd");
    fs::create_dir_all(f.parent().unwrap())?;
    let frame = |tokens: i64| {
        let v = json!({"type":"assistant/message","time":1796000000000i64,"data":{"message":{"id":"X","source":{"model":"deepseek-chat"}},"usage":{"totalTokens":tokens}}});
        zstd::stream::encode_all(format!("{v}\n").as_bytes(), 1).unwrap()
    };
    let first = frame(21);
    let next = (22..100).find(|&n| frame(n).len() == first.len()).unwrap();
    fs::write(&f, &first)?;
    let mtime = fs::metadata(&f)?.modified()?;
    let roots = [root];

    // 1st scan decodes once; 2nd normal scan MUST skip untouched file with 0 decompressed sessions!
    let (_, m1) = dsh::update_with_metrics(&s, &roots)?;
    assert_eq!(m1.sessions_decoded_full, 1);
    let (_, m2) = dsh::update_with_metrics(&s, &roots)?;
    assert_eq!(m2.sessions_decoded_full, 0, "untouched file must NOT be re-decoded on idle poll");
    assert_eq!(m2.sessions_decoded_incremental, 0);

    // In-place overwrite keeping SAME inode, SAME length, SAME mtime -> forced verify catches via SHA-256!
    {
        use std::io::Write;
        let mut fh = fs::OpenOptions::new().write(true).open(&f)?;
        fh.write_all(&frame(next))?;
        fh.set_modified(mtime)?;
    }
    let mut mon = dsh::DshMonitor::default();
    let _ = mon.update(&s, &roots, true)?;
    assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(next));
    Ok(())
}

#[test]
fn review3_notification_log_failure_does_not_block_later_success_and_dedups_success() -> Result<()> {
    let dir = tempdir()?;
    let s = store(dir.path())?;
    let k = "budget:b1:2026-12:warning";
    assert!(agent_core::economics::record_notification_log(
        &s, k, "budget", "all", "budget_alert", "t", "b", false, Some("permission denied")
    )?);
    // Subsequent success MUST NOT be blocked by earlier delivered=false failure!
    assert!(agent_core::economics::record_notification_log(
        &s, k, "budget", "all", "budget_alert", "t", "b", true, None
    )?);
    // Second success for same dedup key MUST be deduplicated (returns false)!
    assert!(!agent_core::economics::record_notification_log(
        &s, k, "budget", "all", "budget_alert", "t", "b", true, None
    )?);
    Ok(())
}
