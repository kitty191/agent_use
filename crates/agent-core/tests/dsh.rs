use agent_core::{
    discovery::Agent,
    dsh,
    history::{self, Granularity},
    store::Store,
    usage::SourceStatus,
};
use anyhow::Result;
use serde_json::{json, Value};
use std::{fs, io::Write, path::Path};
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
fn event(id: &str, usage: Value) -> Value {
    json!({"type":"assistant/message","time":chrono::Utc::now().timestamp_millis(),"data":{"message":{"id":id,"source":{"model":"deepseek-flash"}},"usage":usage}})
}

#[test]
fn newest_session_and_multiple_frames_reconcile_after_restart() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path().join("sessions");
    let s = store(dir.path())?;
    let sub = root.join("p/session-one");
    fs::create_dir_all(&sub)?;
    fs::write(
        sub.join("session.v2.jsonl.zstd"),
        frame(event("old", json!({"totalTokens":999}))),
    )?;
    let f = sub.join("session.v10.jsonl.zstd");
    let mut record = event(
        "a",
        json!({"inputTokens":7,"outputTokens":4,"cacheReadTokens":9,"cacheWriteTokens":3,"reasoningTokens":2}),
    );
    record["data"]["message"]["source"] = json!({});
    let other = dir.path().join("other/p/session-one");
    fs::create_dir_all(&other)?;
    fs::write(
        other.join("session.v9.jsonl.zstd"),
        frame(event("other", json!({"totalTokens":777}))),
    )?;
    let mut non_ds = event("foreign", json!({"totalTokens":400}));
    non_ds["data"]["message"]["source"]["model"] = json!("other");
    fs::write(
        &f,
        [
            frame(json!({"type":"request/context","data":{"model":"deepseek-flash"}})),
            frame(record),
            frame(non_ds),
        ]
        .concat(),
    )?;
    let roots = [root, dir.path().join("other")];
    let usage = dsh::update(&s, &roots)?;
    assert_eq!(usage.today, Some(23));
    assert_eq!(usage.status, SourceStatus::Active);
    assert_eq!(usage.deepseek_sources.unwrap()[0].source, "dsh");
    let next = frame(event(
        "b",
        json!({"totalTokens":15,"inputTokens":10,"outputTokens":8}),
    ));
    let mut file = fs::OpenOptions::new().append(true).open(&f)?;
    file.write_all(&next[..7])?;
    let partial = dsh::update(&s, &roots)?;
    assert_eq!(partial.status, SourceStatus::Partial);
    assert_eq!(partial.today, Some(23));
    file.write_all(&next[7..])?;
    assert_eq!(dsh::update(&s, &roots)?.today, Some(38));
    let reopened = Store::open(&dir.path().join("test.sqlite"))?;
    assert_eq!(dsh::update(&reopened, &roots)?.today_complete_steps, 2);
    let stats = history::dashboard_stats(&reopened, Some("deepseek"))?;
    assert_eq!(
        (stats.tokens_1d, stats.tokens_30d, stats.tokens_total),
        (Some(38), Some(38), Some(38))
    );
    assert_eq!(stats.heatmap.iter().map(|p| p.tokens).sum::<i64>(), 38);
    fs::write(
        sub.join("session.v11.jsonl.zstd"),
        frame(event("b", json!({"totalTokens":18}))),
    )?;
    assert_eq!(dsh::update(&s, &roots)?.today, Some(18));
    Ok(())
}

#[test]
fn imports_and_other_clients_are_not_counted_twice() -> Result<()> {
    let dir = tempdir()?;
    let s = store(dir.path())?;
    let sub = dir.path().join("p/session-a");
    fs::create_dir_all(&sub)?;
    let path = sub.join("session.jsonl.zstd");
    let at = chrono::Utc::now().timestamp();
    s.connect()?.execute("INSERT INTO usage(provider,session,response,at,tokens) VALUES('codex','s','same',?1,99),('deepseek','manual','m',?1,3)",[at])?;
    fs::write(
        &path,
        [
            frame(event("same", json!({"totalTokens":99}))),
            frame(event("m", json!({"totalTokens":3}))),
            frame(event("bad", json!({"totalTokens":-1}))),
        ]
        .concat(),
    )?;
    let roots = [dir.path().to_owned()];
    let u = dsh::update(&s, &roots)?;
    assert_eq!(u.status, SourceStatus::Partial);
    assert_eq!(u.today, Some(102));
    assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(102));
    assert_eq!(
        history::query(&s, Granularity::Day, 0, None, None, None)?
            .summary
            .verified_steps,
        2
    );
    s.select(vec!["codex".into()])?;
    assert!(dsh::update(&s, &roots).is_err());
    assert_eq!(history::dashboard_stats(&s, None)?.tokens_total, Some(99));
    assert_eq!(
        history::dashboard_stats(&s, Some("deepseek"))?.tokens_total,
        Some(102)
    );
    Ok(())
}

#[test]
#[ignore = "reads local DSH logs into a temporary database; prints aggregates only"]
fn local_dsh_logs_in_isolated_store() -> Result<()> {
    let dir = tempdir()?;
    let s = store(dir.path())?;
    let roots = dsh::roots(Path::new(&std::env::var("HOME")?));
    let u = dsh::update(&s, &roots)?;
    let stats = history::dashboard_stats(&s, Some("deepseek"))?;
    let mut daily = std::collections::BTreeMap::<String, i64>::new();
    let db = s.connect()?;
    let mut stmt=db.prepare("SELECT date(at,'unixepoch','localtime'),sum(tokens) FROM usage WHERE provider='deepseek' GROUP BY 1")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
        let (day, tokens) = row?;
        daily.insert(day, tokens);
    }
    println!(
        "source={:?}, days={}, total={:?}, responses={}, month={:?}, last30={:?}, today={:?}",
        u.status,
        daily.len(),
        stats.tokens_total,
        stats.steps_total,
        stats.tokens_month,
        stats.tokens_30d,
        u.today
    );
    assert_eq!(stats.tokens_total.unwrap_or(0), daily.values().sum::<i64>());
    assert_eq!(u.status, SourceStatus::Active);
    assert_eq!(dsh::update(&s, &roots)?.dsh_revision, u.dsh_revision);
    assert_eq!(
        history::dashboard_stats(&s, None)?.tokens_total,
        stats.tokens_total
    );
    Ok(())
}

#[test]
fn raw_sessions_only_handle_bad_lines_and_recover() -> Result<()> {
    let dir = tempdir()?;
    let s = store(dir.path())?;
    let root = dir.path().join("sessions");
    let roots = std::slice::from_ref(&root);
    assert_eq!(dsh::update(&s, roots)?.status, SourceStatus::Waiting);
    let log = root.join("project/session-x/session.v4.jsonl.zstd");
    fs::create_dir_all(log.parent().unwrap())?;
    let first = frame(event("a", json!({"totalTokens":12})));
    let second = frame(event("b", json!({"totalTokens":24})));
    fs::write(&log, &first)?;
    assert_eq!(dsh::update(&s, roots)?.today, Some(12));
    let bad = zstd::stream::encode_all(&b"{bad json}\n"[..], 1)?;
    fs::write(&log, [first.clone(), bad, second.clone()].concat())?;
    let partial = dsh::update(&s, roots)?;
    assert_eq!(partial.status, SourceStatus::Partial);
    assert_eq!(partial.today, Some(36));
    assert_eq!(dsh::update(&s, roots)?.today, Some(36));
    fs::write(&log, [first, second].concat())?;
    let fixed = dsh::update(&s, roots)?;
    assert_eq!(fixed.status, SourceStatus::Active);
    assert_eq!(fixed.today_complete_steps, 2);
    Ok(())
}

#[test]
fn case_a_cross_session_duplicate_rewrite_keeps_surviving_session() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path().join("sessions");
    let s = store(dir.path())?;
    let sa = root.join("p/session-a");
    let sb = root.join("p/session-b");
    fs::create_dir_all(&sa)?;
    fs::create_dir_all(&sb)?;
    let fa = sa.join("session.jsonl.zstd");
    let fb = sb.join("session.jsonl.zstd");

    let msg_x = json!({"type":"assistant/message","time":1796000000000i64,"seq":1,"data":{"message":{"id":"X","source":{"model":"deepseek-flash","provider":"deepseek"}},"usage":{"totalTokens":12}}});
    let msg_y = json!({"type":"assistant/message","time":1796000001000i64,"seq":2,"data":{"message":{"id":"Y","source":{"model":"deepseek-flash","provider":"deepseek"}},"usage":{"totalTokens":5}}});

    fs::write(&fa, frame(msg_x.clone()))?;
    fs::write(&fb, frame(msg_x.clone()))?;
    let roots = std::slice::from_ref(&root);
    dsh::update(&s, roots)?;
    let st1 = history::dashboard_stats(&s, Some("deepseek"))?;
    assert_eq!((st1.tokens_total, st1.steps_total), (Some(12), 1));

    // Rewrite only A -> Y while keeping B's file, content, and mtime untouched.
    fs::write(&fa, frame(msg_y.clone()))?;
    dsh::update(&s, roots)?;
    let st2 = history::dashboard_stats(&s, Some("deepseek"))?;
    assert_eq!(
        (st2.tokens_total, st2.steps_total),
        (Some(17), 2),
        "sync #1 after rewriting session-a must keep X from untouched session-b"
    );
    dsh::update(&s, roots)?;
    let st3 = history::dashboard_stats(&s, Some("deepseek"))?;
    assert_eq!((st3.tokens_total, st3.steps_total), (Some(17), 2));

    let reopened = Store::open(&dir.path().join("test.sqlite"))?;
    dsh::update(&reopened, roots)?;
    let st4 = history::dashboard_stats(&reopened, Some("deepseek"))?;
    assert_eq!((st4.tokens_total, st4.steps_total), (Some(17), 2));

    // Fresh DB full scan must match exact same 17 / 2.
    let fresh_dir = tempdir()?;
    let fresh = store(fresh_dir.path())?;
    dsh::update(&fresh, roots)?;
    let st_fresh = history::dashboard_stats(&fresh, Some("deepseek"))?;
    assert_eq!((st_fresh.tokens_total, st_fresh.steps_total), (Some(17), 2));

    // Swap A/B (rewrite B -> Y while A keeps X) -> must also yield 17 / 2.
    let dir_swap = tempdir()?;
    let root_swap = dir_swap.path().join("sessions");
    let s_swap = store(dir_swap.path())?;
    let sa2 = root_swap.join("p/session-a");
    let sb2 = root_swap.join("p/session-b");
    fs::create_dir_all(&sa2)?;
    fs::create_dir_all(&sb2)?;
    fs::write(sa2.join("session.jsonl.zstd"), frame(msg_x.clone()))?;
    fs::write(sb2.join("session.jsonl.zstd"), frame(msg_x.clone()))?;
    dsh::update(&s_swap, std::slice::from_ref(&root_swap))?;
    fs::write(sb2.join("session.jsonl.zstd"), frame(msg_y.clone()))?;
    dsh::update(&s_swap, std::slice::from_ref(&root_swap))?;
    let st_swap = history::dashboard_stats(&s_swap, Some("deepseek"))?;
    assert_eq!((st_swap.tokens_total, st_swap.steps_total), (Some(17), 2));

    // v8 DB upgrade path: v8 had session-a (X=12) + deleted session-gone (Z=99) in usage,
    // session-b cursor saved without dsh_candidates. Upgrade to v9 must recover X=12 from
    // session-b after session-a rewrites to Y=5 AND preserve deleted session-gone (Z=99) -> 116!
    let dir_v8 = tempdir()?;
    let db_v8 = dir_v8.path().join("v8.sqlite");
    let root_v8 = dir_v8.path().join("sessions");
    let sa3 = root_v8.join("p/session-a");
    let sb3 = root_v8.join("p/session-b");
    fs::create_dir_all(&sa3)?;
    fs::create_dir_all(&sb3)?;
    fs::write(sa3.join("session.jsonl.zstd"), frame(msg_y.clone()))?;
    fs::write(sb3.join("session.jsonl.zstd"), frame(msg_x.clone()))?;
    {
        let con = rusqlite::Connection::open(&db_v8)?;
        con.execute_batch(
            "PRAGMA user_version=8;
             CREATE TABLE settings(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
             CREATE TABLE last_quota(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
             CREATE TABLE quota_snapshots(provider TEXT NOT NULL, account_key TEXT NOT NULL, checked_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY(provider, account_key));
             CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE usage(provider TEXT, session TEXT, response TEXT, at INTEGER NOT NULL, tokens INTEGER NOT NULL, at_ns INTEGER, complete INTEGER NOT NULL DEFAULT 1, input_tokens INTEGER, cache_read_tokens INTEGER, output_tokens INTEGER, legacy INTEGER NOT NULL DEFAULT 0, input_at_ns INTEGER, cache_read_at_ns INTEGER, output_at_ns INTEGER, source_label TEXT, deepseek_checked INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(provider,session,response));
             CREATE TABLE cursors(provider TEXT, path TEXT, fingerprint TEXT, pos INTEGER NOT NULL, PRIMARY KEY(provider,path));
             CREATE TABLE antigravity_repair_tasks(kind TEXT NOT NULL, target TEXT PRIMARY KEY, fingerprint TEXT, max_pos INTEGER, done INTEGER NOT NULL DEFAULT 0);",
        )?;
        let settings = json!({
            "agents": [{"id": "deepseek", "name": "DeepSeek", "status": "installed", "binary": null}],
            "enabled": ["deepseek"],
            "confirmed": true
        });
        con.execute("INSERT INTO settings VALUES(1, ?1)", [settings.to_string()])?;
        con.execute(
            "INSERT INTO usage(provider,session,response,at,at_ns,tokens,complete,legacy,source_label,deepseek_checked)
             VALUES('deepseek','session-a','X',1796000000,1796000000000000000,12,1,0,'dsh',1),
                   ('deepseek','session-gone','Z',1796000002,1796000002000000000,99,1,0,'dsh',1)",
            [],
        )?;
        con.execute(
            "INSERT INTO cursors VALUES('dsh','session-a','v1-old-a',0),('dsh','session-b','v1-old-b',0)",
            [],
        )?;
    }
    let upgraded = Store::open(&db_v8)?;
    dsh::update(&upgraded, std::slice::from_ref(&root_v8))?;
    let st_v8 = history::dashboard_stats(&upgraded, Some("deepseek"))?;
    assert_eq!(
        (st_v8.tokens_total, st_v8.steps_total),
        (Some(116), 3),
        "v8 upgrade must recover X=12 from session-b, ingest Y=5, and keep deleted Z=99"
    );
    Ok(())
}

#[test]
fn case_b_same_id_final_update_and_out_of_order_replay() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path().join("sessions");
    let s = store(dir.path())?;
    let sub = root.join("p/session-upd");
    fs::create_dir_all(&sub)?;
    let f = sub.join("session.jsonl.zstd");
    let e1 = json!({"type":"assistant/message","time":1796000000000i64,"seq":1,"data":{"message":{"id":"R1","source":{"model":"deepseek-flash","provider":"deepseek"}},"usage":{"totalTokens":12}}});
    let e2 = json!({"type":"assistant/message","time":1796000001000i64,"seq":2,"data":{"message":{"id":"R1","source":{"model":"deepseek-flash","provider":"deepseek"}},"usage":{"totalTokens":34}}});
    // Out-of-order replay: seq=2 written BEFORE seq=1 must still pick 34.
    fs::write(&f, [frame(e2.clone()), frame(e1.clone())].concat())?;
    let roots = std::slice::from_ref(&root);
    dsh::update(&s, roots)?;
    let st = history::dashboard_stats(&s, Some("deepseek"))?;
    assert_eq!((st.tokens_total, st.steps_total), (Some(34), 1), "out-of-order seq=2 (34) must supersede seq=1 (12)");

    // Final value smaller than intermediate value: intermediate=50 (is_final=false), final=28 (is_final=true) -> picks 28!
    let inter = json!({"type":"assistant/message","time":1796000002000i64,"seq":1,"data":{"is_final":false,"message":{"id":"R2","source":{"model":"deepseek-flash","provider":"deepseek"}},"usage":{"totalTokens":50}}});
    let fin = json!({"type":"assistant/message","time":1796000002000i64,"seq":2,"data":{"is_final":true,"message":{"id":"R2","source":{"model":"deepseek-flash","provider":"deepseek"}},"usage":{"totalTokens":28}}});
    fs::write(&f, [frame(inter), frame(fin)].concat())?;
    dsh::update(&s, roots)?;
    let st2 = history::dashboard_stats(&s, Some("deepseek"))?;
    assert_eq!((st2.tokens_total, st2.steps_total), (Some(28), 1), "explicit final (28) must beat larger intermediate (50)");

    // No ordering evidence: same time, no seq, no finality, values 12 vs 34 -> NEVER sum (not 46!), mark conflict!
    let c1 = json!({"type":"assistant/message","time":1796000003000i64,"data":{"message":{"id":"R_CONF","source":{"model":"deepseek-flash","provider":"deepseek"}},"usage":{"totalTokens":12}}});
    let c2 = json!({"type":"assistant/message","time":1796000003000i64,"data":{"message":{"id":"R_CONF","source":{"model":"deepseek-flash","provider":"deepseek"}},"usage":{"totalTokens":34}}});
    fs::write(&f, [frame(c1), frame(c2)].concat())?;
    dsh::update(&s, roots)?;
    let rec = history::reconcile_usage(&s, Some("deepseek"), true, None, None, None)?;
    assert_eq!(rec.exact_verified_tokens, 0, "ambiguous conflicting pair must NOT be summed into verified total");
    assert_eq!(rec.conflict_steps, 1);
    assert_eq!(rec.conflicts.len(), 1);

    // Manual import (12) vs DSH auto-sync (34) at same timestamp -> NEVER sum to 46, log conflict!
    let mdir = tempdir()?;
    let ms = store(mdir.path())?;
    let mroot = mdir.path().join("sessions");
    let msub = mroot.join("p/session-m");
    fs::create_dir_all(&msub)?;
    ms.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,at_ns,tokens,complete,legacy,source_label,deepseek_checked)
         VALUES('deepseek','manual','M_CONF',1796000003,1796000003000000000,12,1,0,'open_platform_api',1)",
        [],
    )?;
    let dsh_m = json!({"type":"assistant/message","time":1796000003000i64,"data":{"message":{"id":"M_CONF","source":{"model":"deepseek-flash","provider":"deepseek"}},"usage":{"totalTokens":34}}});
    fs::write(msub.join("session.jsonl.zstd"), frame(dsh_m))?;
    dsh::update(&ms, std::slice::from_ref(&mroot))?;
    let mrec = history::reconcile_usage(&ms, Some("deepseek"), true, None, None, None)?;
    assert_eq!(mrec.exact_verified_tokens, 12, "manual vs DSH conflict must keep 12 and never sum 12+34=46");
    assert_eq!(mrec.conflicts.len(), 1);
    Ok(())
}

#[test]
fn case_c_output_only_without_total_is_incomplete_not_verified() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path().join("sessions");
    let s = store(dir.path())?;
    let sub = root.join("p/session-inc");
    fs::create_dir_all(&sub)?;
    let f = sub.join("session.jsonl.zstd");
    let out_only = json!({"type":"assistant/message","time":1796000000000i64,"seq":1,"data":{"message":{"id":"OUT7","source":{"model":"deepseek-flash","provider":"deepseek"}},"usage":{"outputTokens":7}}});
    fs::write(&f, frame(out_only))?;
    let roots = std::slice::from_ref(&root);
    dsh::update(&s, roots)?;
    let st = history::dashboard_stats(&s, Some("deepseek"))?;
    assert_eq!(st.tokens_total, None, "outputTokens=7 alone must NOT be counted as verified total");
    assert_eq!(st.incomplete_steps_total, 1, "outputTokens=7 alone must be recorded as incomplete");

    // Full component protocol: input=7, output=4, cacheRead=9, cacheWrite=3, reasoning=2 (included in output) -> 23;
    // explicit 0 -> 0 (complete); malformed negative/type/overflow -> bad, never corrupts verified total.
    let parts_23 = json!({"type":"assistant/message","time":1796000001000i64,"seq":2,"data":{"message":{"id":"P23","source":{"model":"deepseek-reasoner","provider":"deepseek"}},"usage":{"inputTokens":7,"outputTokens":4,"cacheReadTokens":9,"cacheWriteTokens":3,"reasoningTokens":2}}});
    let zero_ev = json!({"type":"assistant/message","time":1796000002000i64,"seq":3,"data":{"message":{"id":"Z0","source":{"model":"deepseek-flash","provider":"deepseek"}},"usage":{"totalTokens":0}}});
    let neg_ev = json!({"type":"assistant/message","time":1796000003000i64,"seq":4,"data":{"message":{"id":"NEG","source":{"model":"deepseek-flash","provider":"deepseek"}},"usage":{"totalTokens":-5}}});
    let bad_type = json!({"type":"assistant/message","time":1796000004000i64,"seq":5,"data":{"message":{"id":"STR","source":{"model":"deepseek-flash","provider":"deepseek"}},"usage":{"totalTokens":"100"}}});
    let overflow_ev = json!({"type":"assistant/message","time":1796000005000i64,"seq":6,"data":{"message":{"id":"OVF","source":{"model":"deepseek-flash","provider":"deepseek"}},"usage":{"inputTokens":i64::MAX,"outputTokens":1}}});
    fs::write(
        &f,
        [frame(parts_23), frame(zero_ev), frame(neg_ev), frame(bad_type), frame(overflow_ev)].concat(),
    )?;
    let u = dsh::update(&s, roots)?;
    assert_eq!(u.status, SourceStatus::Partial);
    let st2 = history::dashboard_stats(&s, Some("deepseek"))?;
    assert_eq!((st2.tokens_total, st2.steps_total), (Some(23), 2), "23 + explicit 0 = 23 across 2 verified steps");
    Ok(())
}

#[test]
fn case_d_attribution_provider_deepseek_custom_model_vs_other_provider() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path().join("sessions");
    let s = store(dir.path())?;
    let sub = root.join("p/session-attr");
    fs::create_dir_all(&sub)?;
    let f = sub.join("session.jsonl.zstd");
    let ds_custom = json!({"type":"assistant/message","time":1796000000000i64,"seq":1,"data":{"message":{"id":"A1","source":{"provider":"deepseek","model":"custom"}},"usage":{"totalTokens":100}}});
    let other_ds = json!({"type":"assistant/message","time":1796000001000i64,"seq":2,"data":{"message":{"id":"A2","source":{"provider":"other","model":"deepseek-flash"}},"usage":{"totalTokens":200}}});
    let contradiction = json!({"type":"assistant/message","time":1796000002000i64,"seq":3,"data":{"message":{"id":"A3","source":{"provider":"deepseek","model":"claude-3.5-sonnet"}},"usage":{"totalTokens":300}}});
    // Context switch: deepseek-flash -> claude-3.5 -> deepseek-reasoner (no explicit provider)
    let ctx1 = json!({"type":"request/context","data":{"model":"deepseek-flash"}});
    let m_ctx1 = json!({"type":"assistant/message","time":1796000003000i64,"seq":4,"data":{"message":{"id":"C1","source":{}},"usage":{"totalTokens":40}}});
    let ctx2 = json!({"type":"request/context","data":{"model":"claude-3.5-sonnet"}});
    let m_ctx2 = json!({"type":"assistant/message","time":1796000004000i64,"seq":5,"data":{"message":{"id":"C2","source":{}},"usage":{"totalTokens":50}}});
    // Same response ID with two explicitly different account_ids must NOT be merged.
    let acct1 = json!({"type":"assistant/message","time":1796000005000i64,"seq":6,"data":{"message":{"id":"SHARED","source":{"provider":"deepseek","model":"deepseek-chat","account_id":"acct-1"}},"usage":{"totalTokens":11}}});
    let acct2 = json!({"type":"assistant/message","time":1796000006000i64,"seq":7,"data":{"message":{"id":"SHARED","source":{"provider":"deepseek","model":"deepseek-chat","account_id":"acct-2"}},"usage":{"totalTokens":22}}});

    fs::write(
        &f,
        [
            frame(ds_custom),
            frame(other_ds),
            frame(contradiction),
            frame(ctx1),
            frame(m_ctx1),
            frame(ctx2),
            frame(m_ctx2),
            frame(acct1),
            frame(acct2),
        ]
        .concat(),
    )?;
    let roots = std::slice::from_ref(&root);
    dsh::update(&s, roots)?;
    let st = history::dashboard_stats(&s, Some("deepseek"))?;
    assert_eq!(
        (st.tokens_total, st.steps_total),
        (Some(100 + 40 + 11 + 22), 4),
        "only provider=deepseek+custom(100), ctx deepseek(40), acct-1(11), acct-2(22) should be verified"
    );
    let rec = history::reconcile_usage(&s, Some("deepseek"), true, None, None, None)?;
    assert_eq!(rec.conflict_steps, 1, "provider=deepseek + model=claude must be logged as attribution conflict");
    Ok(())
}

#[test]
fn case_e_four_platforms_benchmark_scope_dedup_and_reconciliation() -> Result<()> {
    use chrono::{FixedOffset, NaiveDate};
    let tz = FixedOffset::east_opt(8 * 3600).unwrap();
    let dir = tempdir()?;
    let s = Store::open(&dir.path().join("bench.sqlite"))?;
    s.settings(false, || {
        ["antigravity", "claude", "codex", "deepseek"]
            .map(|id| Agent {
                id: id.into(),
                name: id.into(),
                status: "installed".into(),
                binary: None,
            })
            .to_vec()
    })?;
    s.select(vec![
        "antigravity".into(),
        "claude".into(),
        "codex".into(),
        "deepseek".into(),
    ])?;

    let ts = chrono::DateTime::parse_from_rfc3339("2026-12-13T10:00:00+08:00")?.timestamp();
    let future_ts = chrono::DateTime::parse_from_rfc3339("2026-12-15T10:00:00+08:00")?.timestamp();
    let today = NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
    {
        let con = s.connect()?;
        con.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy,source_label)
             VALUES
             ('antigravity','s','ag1',?1,257343257,1,0,NULL),
             ('claude','s','cl1',?1,461956,1,0,NULL),
             ('codex','s','cx1',?1,191233669,1,0,NULL),
             ('deepseek','s','ds1',?1,690873316,1,0,'dsh'),
             ('codex','s','future1',?2,999999,1,0,NULL)",
            rusqlite::params![ts, future_ts],
        )?;
    }

    // All 4 enabled: exact total = 1,139,912,198; anomalous future record isolated in future_tokens!
    let ov_all = history::dashboard_stats_with_tz(&s, None, today, &tz)?;
    assert_eq!(ov_all.tokens_1d, Some(1_139_912_198));
    assert_eq!(ov_all.tokens_month, Some(1_139_912_198));
    assert_eq!(ov_all.tokens_total, Some(1_139_912_198));
    assert_eq!((ov_all.future_steps, ov_all.future_tokens), (1, 999_999));
    assert_eq!(ov_all.today_date, "2026-12-13");
    assert_eq!(ov_all.month_start, "2026-12-01");
    assert_eq!(ov_all.day30_start, "2026-11-14");

    // Disable Claude -> enabled total = 1,139,450,242; include_disabled = 1,139,912,198!
    s.select(vec!["antigravity".into(), "codex".into(), "deepseek".into()])?;
    let ov_enabled = history::dashboard_stats_with_tz(&s, None, today, &tz)?;
    assert_eq!(ov_enabled.tokens_1d, Some(1_139_450_242));
    assert_eq!(ov_enabled.tokens_month, Some(1_139_450_242));

    let hist_enabled = history::query_with_tz_scope_and_drill(
        &s,
        Granularity::Day,
        0,
        None,
        false,
        None,
        None,
        today,
        &tz,
        None,
    )?;
    assert_eq!(hist_enabled.summary.verified_tokens, Some(1_139_450_242));
    assert!(!hist_enabled.include_disabled);

    let hist_all = history::query_with_tz_scope_and_drill(
        &s,
        Granularity::Day,
        0,
        None,
        true,
        None,
        None,
        today,
        &tz,
        None,
    )?;
    assert_eq!(hist_all.summary.verified_tokens, Some(1_139_912_198));
    assert!(hist_all.include_disabled);

    // Cross-client dedup across Codex, Claude, and DeepSeek under different enabled sets!
    {
        let con = s.connect()?;
        con.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy,source_label)
             VALUES
             ('codex','s','SHARED_CC',?1,500,1,0,NULL),
             ('claude','s','SHARED_CC',?1,500,1,0,NULL),
             ('deepseek','s','SHARED_CC',?1,500,1,0,'dsh')",
            rusqlite::params![ts],
        )?;
    }
    // DeepSeek + Codex enabled (Claude disabled): SHARED_CC counted once (DeepSeek contributes, Codex suppressed).
    let rec_en = history::reconcile_usage_with_tz(&s, None, false, Some(today), Some(today), &tz, None)?;
    assert_eq!(rec_en.exact_verified_tokens, 1_139_450_242 + 500);
    assert_eq!(rec_en.cross_client_dedup_count, 1);

    // Disable DeepSeek (only Codex + Antigravity enabled): Codex's SHARED_CC must NOT be suppressed!
    s.select(vec!["antigravity".into(), "codex".into()])?;
    let hist_no_ds = history::query_with_tz_scope_and_drill(
        &s,
        Granularity::Day,
        0,
        None,
        false,
        None,
        None,
        today,
        &tz,
        None,
    )?;
    assert_eq!(hist_no_ds.summary.verified_tokens, Some(257_343_257 + 191_233_669 + 500));
    Ok(())
}

#[test]
fn phase2_dsh_monitor_idle_cache_frame_boundary_incremental_and_fallback() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path().join("sessions");
    let s = store(dir.path())?;
    let sub = root.join("proj-alpha/session-long");
    fs::create_dir_all(&sub)?;
    let f = sub.join("session.jsonl.zstd");

    // Frame 1 sets context model, Frames 2..=10 write 9 responses (total 90).
    let mut initial_bytes = frame(json!({"type":"request/context","data":{"model":"deepseek-chat","provider":"deepseek"}}));
    let base_ms = 1796000000000i64;
    for i in 1..=9 {
        initial_bytes.extend(frame(json!({
            "type":"assistant/message",
            "time": base_ms + i * 1000,
            "seq": i,
            "data":{"message":{"id": format!("M{i}"), "source":{}}, "usage":{"totalTokens": 10}}
        })));
    }
    fs::write(&f, &initial_bytes)?;
    let roots = std::slice::from_ref(&root);

    let mut mon = dsh::DshMonitor::default();
    let u1 = mon.update(&s, roots, false)?;
    assert_eq!(u1.status, SourceStatus::Active);
    assert_eq!(mon.last_metrics.sessions_decoded_full, 1);
    assert_eq!(mon.last_metrics.bytes_decoded, initial_bytes.len() as u64);
    assert_eq!(history::dashboard_stats(&s, Some("deepseek"))?.tokens_total, Some(90));

    // Item 09: Second poll with no changes must hit idle cache without walking directories.
    let _u_idle = mon.update(&s, roots, false)?;
    assert!(mon.last_metrics.cache_hit_idle, "idle poll must hit cache without directory walk");
    assert_eq!(mon.last_metrics.walked_dirs, 0);

    // Item 10: Append 1 new frame (no explicit source, relies on carried-over context model/provider!).
    let delta = frame(json!({
        "type":"assistant/message",
        "time": base_ms + 10_000,
        "seq": 10,
        "data":{"message":{"id":"M10","source":{}}, "usage":{"totalTokens": 25}}
    }));
    {
        let mut fh = fs::OpenOptions::new().append(true).open(&f)?;
        fh.write_all(&delta)?;
    }
    let _u2 = mon.update(&s, roots, true)?;
    assert_eq!(mon.last_metrics.sessions_decoded_incremental, 1, "append must decode incrementally");
    assert_eq!(mon.last_metrics.sessions_decoded_full, 0);
    assert_eq!(
        mon.last_metrics.bytes_decoded,
        delta.len() as u64,
        "must only decode appended frame bytes, not prior frames"
    );
    assert_eq!(history::dashboard_stats(&s, Some("deepseek"))?.tokens_total, Some(115));

    // Rewrite/truncate in place -> boundary hash changes -> safe fallback to full decode!
    let rewritten = frame(json!({
        "type":"assistant/message",
        "time": base_ms + 20_000,
        "seq": 1,
        "data":{"message":{"id":"RW1","source":{"provider":"deepseek","model":"deepseek-chat"}},"usage":{"totalTokens": 42}}
    }));
    fs::write(&f, &rewritten)?;
    let _u3 = mon.update(&s, roots, true)?;
    assert_eq!(mon.last_metrics.sessions_decoded_full, 1, "rewrite/truncation must fall back to full decode");
    assert_eq!(history::dashboard_stats(&s, Some("deepseek"))?.tokens_total, Some(42));
    Ok(())
}

#[test]
fn phase2_scan_pause_resume_and_perf_baseline_metrics() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path().join("sessions");
    let s = store(dir.path())?;
    let base_ms = 1796000000000i64;
    for i in 1..=20 {
        let sub = root.join(format!("proj/session-{i:02}"));
        fs::create_dir_all(&sub)?;
        let mut buf = Vec::new();
        for j in 1..=15 {
            buf.extend(frame(json!({
                "type":"assistant/message",
                "time": base_ms + (i * 100 + j) * 1000,
                "seq": j,
                "data":{"message":{"id": format!("S{i}_R{j}"), "source":{"provider":"deepseek","model":"deepseek-chat"}},"usage":{"totalTokens": 100}}
            })));
        }
        fs::write(sub.join("session.jsonl.zstd"), &buf)?;
    }
    let roots = std::slice::from_ref(&root);
    let mut mon = dsh::DshMonitor::default();
    let v_before = s.usage_data_version()?;

    // Pause before scan -> 0 completed, resumable=true; resume -> completes all 20 sessions!
    mon.pause();
    let _ = mon.update(&s, roots, true)?;
    let p_paused = mon.progress_handle().lock().unwrap().clone();
    assert!(p_paused.paused && p_paused.resumable);
    assert_eq!(p_paused.completed_files, 0);

    mon.resume();
    let t0 = std::time::Instant::now();
    let _ = mon.update(&s, roots, true)?;
    let import_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let p_done = mon.progress_handle().lock().unwrap().clone();
    assert!(!p_done.active && !p_done.paused && p_done.completed_files == 20);
    assert!(s.usage_data_version()? > v_before, "data version must advance on writes");
    assert_eq!(history::dashboard_stats(&s, Some("deepseek"))?.tokens_total, Some(20 * 15 * 100));

    // Measure 20 idle polls + 10 incremental appends latency (median & P95).
    let mut idle_us = Vec::new();
    for _ in 0..20 {
        let ts = std::time::Instant::now();
        let _ = mon.update(&s, roots, false)?;
        assert!(mon.last_metrics.cache_hit_idle);
        idle_us.push(ts.elapsed().as_micros());
    }
    let mut append_ms = Vec::new();
    let target_file = root.join("proj/session-01/session.jsonl.zstd");
    for k in 1..=10 {
        let delta = frame(json!({
            "type":"assistant/message",
            "time": base_ms + 900_000 + k * 1000,
            "seq": 100 + k,
            "data":{"message":{"id": format!("INC_{k}"), "source":{"provider":"deepseek","model":"deepseek-chat"}},"usage":{"totalTokens": 50}}
        }));
        {
            let mut fh = fs::OpenOptions::new().append(true).open(&target_file)?;
            fh.write_all(&delta)?;
        }
        let ts = std::time::Instant::now();
        let _ = mon.update(&s, roots, true)?;
        assert_eq!(mon.last_metrics.sessions_decoded_incremental, 1);
        append_ms.push(ts.elapsed().as_secs_f64() * 1000.0);
    }
    idle_us.sort_unstable();
    append_ms.sort_by(|a, b| a.total_cmp(b));
    let idle_med = idle_us[idle_us.len() / 2];
    let inc_med = append_ms[append_ms.len() / 2];
    let inc_p95 = append_ms[(append_ms.len() * 95 / 100).min(append_ms.len() - 1)];
    eprintln!(
        "PERF_BASELINE: import_20x15={import_ms:.2}ms idle_median={idle_med}us inc_median={inc_med:.2}ms inc_p95={inc_p95:.2}ms"
    );
    assert!(inc_p95 < 2000.0, "incremental update latency must stay well below 2000ms");
    Ok(())
}
