use agent_core::{
    deepseek,
    discovery::{self, Agent},
    history::{self, Granularity},
    quota,
    store::Store,
    usage::{self, Monitor, SourceStatus},
};
use serde_json::json;
use std::{
    fs,
    io::Write,
    time::{Duration, Instant},
};
use tempfile::tempdir;

fn test_file_id(path: &std::path::Path) -> anyhow::Result<String> {
    let meta = fs::metadata(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(format!("{}:{}", meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        Ok(format!("{:?}", meta.created().ok()))
    }
}

fn agent(id: &str, status: &str) -> Agent {
    Agent {
        id: id.into(),
        name: id.into(),
        status: status.into(),
        binary: None,
    }
}

#[test]
fn empty_scan_restart_rescan_and_opt_in() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("state.db");
    let store = Store::open(&path)?;
    assert!(store.settings(false, Vec::new)?.agents.is_empty());
    let reopened = Store::open(&path)?;
    reopened.settings(false, || panic!("second launch scanned again"))?;
    reopened.settings(true, || vec![agent("codex", "installed")])?;
    assert!(reopened.enabled_agent("codex").is_err());
    reopened.select(vec!["codex".into()])?;
    let s = reopened.settings(true, || {
        vec![agent("codex", "missing"), agent("claude", "data")]
    })?;
    assert_eq!(s.enabled, ["codex"]);
    assert!(s.confirmed);
    assert!(reopened.enabled_agent("claude").is_err());
    reopened.select(vec![])?;
    assert!(reopened.cached_quota().is_err());
    Ok(())
}

#[test]
fn watcher_handles_new_file_partial_line_replay_and_restart() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("state.db"))?;
    store.settings(false, || vec![agent("codex", "installed")])?;
    store.select(vec!["codex".into()])?;
    let root = dir.path().join("sessions");
    fs::create_dir_all(&root)?;
    let mut mon = Monitor::default();
    assert_eq!(mon.update(&store, "codex", &root)?.today, None);
    let path = root.join("new.jsonl");
    let event=json!({"type":"token_usage_record","timestamp":chrono::Utc::now().to_rfc3339(),"payload":{"session_id":"s1","response_id":"r1","usage":{"total_tokens":27,"cached_input_tokens":5}}}).to_string();
    fs::write(&path, &event)?;
    assert_eq!(mon.update(&store, "codex", &root)?.latest, None);
    let mut f = fs::OpenOptions::new().append(true).open(&path)?;
    writeln!(f)?;
    writeln!(f, "{event}")?;
    writeln!(
        f,
        "{}",
        json!({"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":27}}}})
    )?;
    let start = Instant::now();
    while mon.update(&store, "codex", &root)?.today != Some(27) {
        anyhow::ensure!(start.elapsed() < Duration::from_secs(5), "new usage missed");
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(mon);
    assert_eq!(
        Monitor::default().update(&store, "codex", &root)?.today,
        Some(27)
    );
    Ok(())
}

#[test]
fn claude_updates_message_and_includes_cache() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("usage.db"))?;
    store.settings(false, || vec![agent("claude", "data")])?;
    store.select(vec!["claude".into()])?;
    let at = chrono::Utc::now().to_rfc3339();
    let rows=[1,8].map(|out|json!({"type":"assistant","timestamp":at,"sessionId":"s","message":{"id":"m","usage":{"input_tokens":2,"output_tokens":out,"cache_read_input_tokens":5,"cache_creation_input_tokens":1}}}).to_string());
    fs::write(dir.path().join("claude.jsonl"), rows.join("\n") + "\n")?;
    assert_eq!(
        Monitor::default()
            .update(&store, "claude", dir.path())?
            .today,
        Some(16)
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn quota_reads_only_status_methods_and_returns_one_real_window() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir()?;
    let bin = dir.path().join("codex");
    fs::write(
        &bin,
        r#"#!/usr/bin/env python3
import json,sys
for line in sys.stdin:
    msg=json.loads(line)
    if msg['method']=='initialized':continue
    if msg['method']=='initialize':result={}
    elif msg['method']=='account/read':
        assert msg['params']=={'refreshToken':False}
        result={'account':{'type':'chatgpt','email':'test@example.org','planType':'plus'}}
    elif msg['method']=='account/rateLimits/read':
        result={'rateLimitsByLimitId':{'codex':{'primary':{'windowDurationMins':10080,'usedPercent':16,'resetsAt':1795935437},'secondary':None}}}
    else: sys.exit(1)
    print(json.dumps({'id':msg['id'],'result':result}),flush=True)
"#,
    )?;
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700))?;
    let q = quota::query(&bin).await?;
    assert_eq!(q.account, "t***@example.org");
    assert_eq!(q.windows.len(), 1);
    assert_eq!(q.windows[0].minutes, Some(10080));
    assert_eq!(100.0 - q.windows[0].used, 84.0);
    Ok(())
}

#[test]
fn codex_live_rollout_in_new_date_directory_counts_each_response_once() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("monitor.sqlite"))?;
    store.settings(false, || vec![agent("codex", "installed")])?;
    store.select(vec!["codex".into()])?;

    let sessions = dir.path().join("sessions");
    fs::create_dir(&sessions)?;
    let mut mon = Monitor::default();
    assert_eq!(mon.update(&store, "codex", &sessions)?.today, None);
    let date_dir = sessions.join(chrono::Local::now().format("%Y/%m/%d").to_string());
    fs::create_dir_all(&date_dir)?;
    let rollout = date_dir.join("rollout-example.jsonl");
    let mut writer = fs::File::create(&rollout)?;
    writeln!(
        writer,
        "{}",
        json!({"type":"session_meta","payload":{"id":"sample-session"}})
    )?;
    let mut total = 0;
    for (n, tokens) in [19895, 19908, 19926].into_iter().enumerate() {
        let timestamp = chrono::Utc::now().to_rfc3339();
        let counters = json!({"input_tokens":tokens-5,"cached_input_tokens":0,"output_tokens":5,
                              "reasoning_output_tokens":0,"total_tokens":tokens});
        total += tokens;
        let response = format!("sample-response-{n}");
        let record = json!({"type":"token_usage_record","timestamp":timestamp,"payload":{
            "session_id":"sample-session","thread_id":"sample-thread","response_id":response,
            "turn_id":format!("turn-{n}"),"root_turn_id":format!("turn-{n}"),
            "usage":counters,"turn_token_usage":counters,"thread_token_usage":{"total_tokens":total}
        }});
        let summary = json!({"type":"event_msg","timestamp":timestamp,"payload":{"type":"token_count",
            "info":{"last_token_usage":counters,"total_token_usage":{"total_tokens":total},
                    "model_context_window":128000},"rate_limits":null}});
        // While a JSONL line is incomplete, the cursor must stop before the line.
        write!(writer, "{record}")?;
        writer.flush()?;
        assert_eq!(
            mon.update(&store, "codex", &sessions)?.today,
            (n > 0).then_some(total - tokens)
        );
        writeln!(writer)?;
        writeln!(writer, "{summary}")?;
        writeln!(writer, "{record}")?;
        writer.flush()?;
        let start = Instant::now();
        loop {
            let state = mon.update(&store, "codex", &sessions)?;
            anyhow::ensure!(
                start.elapsed() < Duration::from_secs(2),
                "complete line missed the two-second backend budget"
            );
            if state.today == Some(total) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let db = store.connect()?;
        let (rows,stored):(i64,i64)=db.query_row(
            "SELECT COUNT(*), SUM(tokens) FROM usage WHERE provider='codex' AND session='sample-session' AND response=?1",
            [&response],|r|Ok((r.get(0)?,r.get(1)?)))?;
        assert_eq!((rows, stored), (1, tokens));
        let cursor: i64 = db.query_row(
            "SELECT pos FROM cursors WHERE provider='codex' AND path=?1",
            [rollout.to_str().unwrap()],
            |r| r.get(0),
        )?;
        assert_eq!(cursor as u64, writer.metadata()?.len());
    }
    assert_eq!(total, 59729);
    assert_eq!(
        Monitor::default().update(&store, "codex", &sessions)?.today,
        Some(59729)
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn quota_tolerates_null_error_and_distinguishes_failure_stages() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir()?;

    // 1. CLI missing
    let missing = dir.path().join("missing-codex");
    let err = quota::query(&missing).await.unwrap_err().to_string();
    assert!(err.contains("未找到可执行的 Codex CLI"), "got: {err}");

    // 2. Tolerates non-JSON stdout lines and explicit `"error": null`
    let ok_bin = dir.path().join("codex-ok");
    fs::write(
        &ok_bin,
        r#"#!/usr/bin/env python3
import json,sys
print("startup diagnostic banner", flush=True)
for line in sys.stdin:
    msg=json.loads(line)
    if msg['method']=='initialized': continue
    if msg['method']=='initialize': result={}
    elif msg['method']=='account/read':
        result={'account':{'type':'chatgpt','email':'alice@example.org','planType':'plus'}}
    elif msg['method']=='account/rateLimits/read':
        result={'rateLimitsByLimitId':{'codex':{'primary':{'windowDurationMins':10080,'usedPercent':20,'resetsAt':1795935437},'secondary':None}}}
    print(json.dumps({'id':msg['id'],'error':None,'result':result}),flush=True)
"#,
    )?;
    fs::set_permissions(&ok_bin, fs::Permissions::from_mode(0o700))?;
    let q = quota::query(&ok_bin).await?;
    assert_eq!(q.account, "a***@example.org");
    assert_eq!(q.windows.len(), 1);

    // 3. Not logged in
    let unauth_bin = dir.path().join("codex-unauth");
    fs::write(
        &unauth_bin,
        r#"#!/usr/bin/env python3
import json,sys
for line in sys.stdin:
    msg=json.loads(line)
    if msg['method']=='initialized': continue
    result={} if msg['method']=='initialize' else {'account':None}
    print(json.dumps({'id':msg['id'],'result':result}),flush=True)
"#,
    )?;
    fs::set_permissions(&unauth_bin, fs::Permissions::from_mode(0o700))?;
    let err = quota::query(&unauth_bin).await.unwrap_err().to_string();
    assert!(err.contains("尚未登录"), "got: {err}");

    // 4. Network error during rateLimits/read
    let net_bin = dir.path().join("codex-net");
    fs::write(
        &net_bin,
        r#"#!/usr/bin/env python3
import json,sys
for line in sys.stdin:
    msg=json.loads(line)
    if msg['method']=='initialized': continue
    if msg['method']=='initialize':
        print(json.dumps({'id':msg['id'],'result':{}}),flush=True)
    elif msg['method']=='account/read':
        print(json.dumps({'id':msg['id'],'result':{'account':{'type':'chatgpt','email':'a@b.com','planType':'plus'}}}),flush=True)
    elif msg['method']=='account/rateLimits/read':
        print(json.dumps({'id':msg['id'],'error':{'code':-32000,'message':'dns lookup failed'}}),flush=True)
"#,
    )?;
    fs::set_permissions(&net_bin, fs::Permissions::from_mode(0o700))?;
    let err = quota::query(&net_bin).await.unwrap_err().to_string();
    assert!(err.contains("网络查询失败"), "got: {err}");

    // 5. Rate limit (429)
    let rl_bin = dir.path().join("codex-429");
    fs::write(
        &rl_bin,
        r#"#!/usr/bin/env python3
import json,sys
for line in sys.stdin:
    msg=json.loads(line)
    if msg['method']=='initialized': continue
    if msg['method']=='initialize':
        print(json.dumps({'id':msg['id'],'result':{}}),flush=True)
    elif msg['method']=='account/read':
        print(json.dumps({'id':msg['id'],'result':{'account':{'type':'chatgpt','email':'a@b.com','planType':'plus'}}}),flush=True)
    elif msg['method']=='account/rateLimits/read':
        print(json.dumps({'id':msg['id'],'error':{'code':429,'message':'HTTP 429 Too Many Requests'}}),flush=True)
"#,
    )?;
    fs::set_permissions(&rl_bin, fs::Permissions::from_mode(0o700))?;
    let err = quota::query(&rl_bin).await.unwrap_err().to_string();
    assert!(err.contains("限流"), "got: {err}");

    // 6. Method not supported (e.g., older Codex CLI) must not blame network
    let unsupported_bin = dir.path().join("codex-unsupported");
    fs::write(
        &unsupported_bin,
        r#"#!/usr/bin/env python3
import json,sys
for line in sys.stdin:
    msg=json.loads(line)
    if msg['method']=='initialized': continue
    if msg['method']=='initialize':
        print(json.dumps({'id':msg['id'],'result':{}}),flush=True)
    elif msg['method']=='account/read':
        print(json.dumps({'id':msg['id'],'result':{'account':{'type':'chatgpt','email':'a@b.com','planType':'plus'}}}),flush=True)
    elif msg['method']=='account/rateLimits/read':
        print(json.dumps({'id':msg['id'],'error':{'code':-32601,'message':'Method not found'}}),flush=True)
"#,
    )?;
    fs::set_permissions(&unsupported_bin, fs::Permissions::from_mode(0o700))?;
    let err = quota::query(&unsupported_bin)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("不支持"), "got: {err}");
    assert!(!err.contains("网络"), "got: {err}");

    // 7. Unknown RPC error on rateLimits/read must not blame network either
    let unknown_bin = dir.path().join("codex-unknown");
    fs::write(
        &unknown_bin,
        r#"#!/usr/bin/env python3
import json,sys
for line in sys.stdin:
    msg=json.loads(line)
    if msg['method']=='initialized': continue
    if msg['method']=='initialize':
        print(json.dumps({'id':msg['id'],'result':{}}),flush=True)
    elif msg['method']=='account/read':
        print(json.dumps({'id':msg['id'],'result':{'account':{'type':'chatgpt','email':'a@b.com','planType':'plus'}}}),flush=True)
    elif msg['method']=='account/rateLimits/read':
        print(json.dumps({'id':msg['id'],'error':{'code':-32099,'message':'unexpected internal state'}}),flush=True)
"#,
    )?;
    fs::set_permissions(&unknown_bin, fs::Permissions::from_mode(0o700))?;
    let err = quota::query(&unknown_bin).await.unwrap_err().to_string();
    assert!(err.contains("未知错误"), "got: {err}");
    assert!(!err.contains("网络"), "got: {err}");

    // 8. Overall timeout when CLI hangs on initialize must not blame network
    let hang_bin = dir.path().join("codex-hang");
    fs::write(
        &hang_bin,
        r#"#!/usr/bin/env python3
import sys, time
sys.stdin.readline()
time.sleep(30)
"#,
    )?;
    fs::set_permissions(&hang_bin, fs::Permissions::from_mode(0o700))?;
    let err = quota::query_with_timeout(&hang_bin, Duration::from_millis(250))
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(err, "Codex 查询超时，请稍后重试");
    assert!(!err.contains("网络"), "got: {err}");

    Ok(())
}

#[test]
fn antigravity_hidden_transcript_dedup_partial_line_restart_and_waiting_recovery()
-> anyhow::Result<()> {
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("monitor.sqlite"))?;
    store.settings(false, || {
        vec![
            agent("codex", "installed"),
            agent("antigravity", "installed"),
        ]
    })?;

    // Only Codex enabled: Antigravity must not be readable.
    store.select(vec!["codex".into()])?;
    let brain = dir.path().join("brain");
    assert!(Monitor::default().update(&store, "antigravity", &brain).is_err());

    // Enable Antigravity before brain directory exists -> Waiting (not Active, not error).
    store.select(vec!["codex".into(), "antigravity".into()])?;
    let mut mon = Monitor::default();
    let waiting = mon.update(&store, "antigravity", &brain)?;
    assert_eq!(waiting.status, SourceStatus::Waiting);
    assert_eq!(waiting.today, None);
    assert_eq!(waiting.latest, None);

    // Brain directory appears without logs yet -> stays Waiting; empty state has None (not fake 0).
    fs::create_dir_all(&brain)?;
    let empty_waiting = mon.update(&store, "antigravity", &brain)?;
    assert_eq!(empty_waiting.status, SourceStatus::Waiting);
    assert_eq!(empty_waiting.today, None);

    // Create a new conversation under hidden `.system_generated/logs/transcript.jsonl`,
    // plus duplicate `transcript_full.jsonl` and `chunks/transcript/00000000.jsonl` which must be ignored.
    let conv_logs = brain.join("conv-alpha/.system_generated/logs");
    let chunks_dir = conv_logs.join("chunks/transcript");
    fs::create_dir_all(&chunks_dir)?;

    let today = chrono::Local::now().date_naive();
    let ts = |sec: u32| {
        today
            .and_hms_opt(0, 5, sec)
            .unwrap()
            .and_local_timezone(chrono::Local)
            .earliest()
            .unwrap()
            .to_rfc3339()
    };
    let step1_running = json!({
        "step_index": 1,
        "type": "PLANNER_RESPONSE",
        "status": "RUNNING",
        "created_at": ts(1),
        "input_tokens": 1000,
        "cache_read_tokens": 0,
        "output_tokens": 50
    });
    let step1_done = json!({
        "step_index": 1,
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": ts(2),
        "model": "gemini-4-neon-high",
        "input_tokens": 14688,
        "cache_read_tokens": 0,
        "output_tokens": 558
    });
    let step3_done = json!({
        "step_index": 3,
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": ts(3),
        "input_tokens": 3239,
        "cache_read_tokens": 12631,
        "output_tokens": 394
    });

    let transcript = conv_logs.join("transcript.jsonl");
    // Write duplicate copies into transcript_full.jsonl and chunks/ to verify they are NOT read.
    let dup_payload = format!("{step1_done}\n{step3_done}\n");
    fs::write(conv_logs.join("transcript_full.jsonl"), &dup_payload)?;
    fs::write(chunks_dir.join("00000000.jsonl"), &dup_payload)?;

    // Write RUNNING + DONE + duplicate DONE + incomplete trailing line (no newline yet).
    let mut f = fs::File::create(&transcript)?;
    writeln!(f, "{step1_running}")?;
    writeln!(f, "{step1_done}")?;
    writeln!(f, "{step1_done}")?;
    write!(f, "{step3_done}")?;
    f.flush()?;

    // Only step 1 DONE should be counted (14688 + 0 + 558 = 15246); incomplete step 3 waits.
    let u1 = mon.update(&store, "antigravity", &brain)?;
    assert_eq!(u1.status, SourceStatus::Active);
    assert_eq!(u1.today, Some(15246));
    assert_eq!(u1.latest, Some(15246));

    // Finish line for step 3 (3239 + 12631 + 394 = 16264); total = 31510.
    writeln!(f)?;
    f.flush()?;
    let start = Instant::now();
    loop {
        let u2 = mon.update(&store, "antigravity", &brain)?;
        anyhow::ensure!(start.elapsed() < Duration::from_secs(2), "missed step 3");
        if u2.today == Some(31510) {
            assert_eq!(u2.latest, Some(16264));
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    // Simulate app closed: drop monitor, create a second conversation with a real-zero step + normal step.
    drop(mon);
    let conv2_logs = brain.join("conv-beta/.system_generated/logs");
    fs::create_dir_all(&conv2_logs)?;
    let step_zero = json!({
        "step_index": 0,
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": ts(4),
        "input_tokens": 0,
        "cache_read_tokens": 0,
        "output_tokens": 0
    });
    let step_next = json!({
        "step_index": 2,
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": ts(5),
        "input_tokens": 2062,
        "cache_read_tokens": 15247,
        "output_tokens": 341
    });
    fs::write(
        conv2_logs.join("transcript.jsonl"),
        format!("{step_zero}\n{step_next}\n"),
    )?;

    // Reopen twice: catches up once (31510 + 0 + 17650 = 49160), second reopen does not duplicate.
    for _ in 0..2 {
        let u3 = Monitor::default().update(&store, "antigravity", &brain)?;
        assert_eq!(u3.status, SourceStatus::Active);
        assert_eq!(u3.today, Some(49160));
        assert_eq!(u3.latest, Some(17650));
    }

    // Separate provider isolation: Codex has no rows in this store.
    let codex_dir = dir.path().join("codex-sessions");
    fs::create_dir_all(&codex_dir)?;
    let codex_u = Monitor::default().update(&store, "codex", &codex_dir)?;
    assert_eq!(codex_u.today, None);

    // If brain directory disappears later, returns Waiting while preserving historical totals.
    fs::remove_dir_all(&brain)?;
    let preserved = Monitor::default().update(&store, "antigravity", &brain)?;
    assert_eq!(preserved.status, SourceStatus::Waiting);
    assert_eq!(preserved.today, Some(49160));
    assert_eq!(preserved.latest, Some(17650));

    // If path is a regular file (unreadable as directory), returns an error.
    fs::write(&brain, "not-a-dir")?;
    assert!(Monitor::default().update(&store, "antigravity", &brain).is_err());

    Ok(())
}

#[test]
fn antigravity_cache_zero_vs_missing_and_complete_backfill() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("monitor.sqlite"))?;
    store.settings(false, || vec![agent("antigravity", "installed")])?;
    store.select(vec!["antigravity".into()])?;

    let brain = dir.path().join("brain");
    let logs = brain.join("conv-cache/.system_generated/logs");
    fs::create_dir_all(&logs)?;
    let transcript = logs.join("transcript.jsonl");

    let today = chrono::Local::now().date_naive();
    let ts = |sec: u32, ms: u32| {
        today
            .and_hms_milli_opt(10, 0, sec, ms)
            .unwrap()
            .and_local_timezone(chrono::Local)
            .earliest()
            .unwrap()
            .to_rfc3339()
    };

    // Case 1: explicit cache_read_tokens = 0 -> complete total = 320.
    let explicit_zero = json!({
        "step_index": 1,
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": ts(1, 100),
        "input_tokens": 300,
        "cache_read_tokens": 0,
        "output_tokens": 20
    });
    fs::write(&transcript, format!("{explicit_zero}\n"))?;
    let mut mon = Monitor::default();
    let u1 = mon.update(&store, "antigravity", &brain)?;
    assert_eq!(u1.today, Some(320));
    assert_eq!(u1.today_complete_steps, 1);
    assert_eq!(u1.today_incomplete_steps, 0);
    assert_eq!(u1.latest, Some(320));
    assert!(!u1.latest_incomplete);

    // Case 2: missing cache_read_tokens in a separate fresh store -> incomplete (not 320!).
    let dir2 = tempdir()?;
    let store2 = Store::open(&dir2.path().join("monitor.sqlite"))?;
    store2.settings(false, || vec![agent("antigravity", "installed")])?;
    store2.select(vec!["antigravity".into()])?;
    let brain2 = dir2.path().join("brain");
    let logs2 = brain2.join("conv-missing/.system_generated/logs");
    fs::create_dir_all(&logs2)?;
    let transcript2 = logs2.join("transcript.jsonl");

    let missing_cache = json!({
        "step_index": 5,
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": ts(2, 100),
        "input_tokens": 300,
        "output_tokens": 20
    });
    let mut f2 = fs::File::create(&transcript2)?;
    writeln!(f2, "{missing_cache}")?;
    f2.flush()?;

    let mut mon2 = Monitor::default();
    let u_missing = mon2.update(&store2, "antigravity", &brain2)?;
    assert_eq!(u_missing.today, None);
    assert_eq!(u_missing.today_complete_steps, 0);
    assert_eq!(u_missing.today_incomplete_steps, 1);
    assert_eq!(u_missing.latest, None);
    assert!(u_missing.latest_incomplete);
    let parts = u_missing.latest_parts.expect("expected known parts");
    assert_eq!((parts.input, parts.cache_read, parts.output), (Some(300), None, Some(20)));

    // Explicit null cache_read_tokens on same step keeps incomplete state.
    let null_cache = json!({
        "step_index": 5,
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": ts(2, 200),
        "input_tokens": 300,
        "cache_read_tokens": null,
        "output_tokens": 20
    });
    writeln!(f2, "{null_cache}")?;
    f2.flush()?;
    let u_null = mon2.update(&store2, "antigravity", &brain2)?;
    assert_eq!(u_null.today, None);
    assert_eq!(u_null.today_incomplete_steps, 1);
    assert!(u_null.latest_incomplete);

    // Same (conv, step) later reports cache_read_tokens = 100 -> upgrades to 420, still 1 row.
    let backfilled = json!({
        "step_index": 5,
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": ts(2, 500),
        "input_tokens": 300,
        "cache_read_tokens": 100,
        "output_tokens": 20
    });
    writeln!(f2, "{backfilled}")?;
    f2.flush()?;
    let u_full = mon2.update(&store2, "antigravity", &brain2)?;
    assert_eq!(u_full.today, Some(420));
    assert_eq!(u_full.today_complete_steps, 1);
    assert_eq!(u_full.today_incomplete_steps, 0);
    assert_eq!(u_full.latest, Some(420));
    assert!(!u_full.latest_incomplete);
    let count: i64 = store2
        .connect()?
        .query_row("SELECT COUNT(*) FROM usage WHERE provider='antigravity'", [], |r| r.get(0))?;
    assert_eq!(count, 1);

    // Replaying an earlier incomplete record must NOT overwrite the confirmed complete value.
    writeln!(f2, "{missing_cache}")?;
    f2.flush()?;
    let u_replay = mon2.update(&store2, "antigravity", &brain2)?;
    assert_eq!(u_replay.today, Some(420));
    assert_eq!(u_replay.latest, Some(420));
    assert!(!u_replay.latest_incomplete);
    let count_after: i64 = store2
        .connect()?
        .query_row("SELECT COUNT(*) FROM usage WHERE provider='antigravity'", [], |r| r.get(0))?;
    assert_eq!(count_after, 1);

    // Mixed day: adding a second incomplete step leaves today = Some(420) (complete steps only)
    // while flagging today_incomplete_steps = 1 and latest_incomplete = true.
    let step6_incomplete = json!({
        "step_index": 6,
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": ts(3, 0),
        "input_tokens": 150,
        "output_tokens": 10
    });
    writeln!(f2, "{step6_incomplete}")?;
    f2.flush()?;
    let u_mixed = mon2.update(&store2, "antigravity", &brain2)?;
    assert_eq!(u_mixed.today, Some(420));
    assert_eq!(u_mixed.today_complete_steps, 1);
    assert_eq!(u_mixed.today_incomplete_steps, 1);
    assert_eq!(u_mixed.latest, None);
    assert!(u_mixed.latest_incomplete);
    Ok(())
}

#[test]
fn antigravity_subsecond_latest_and_deterministic_tie_breaker() -> anyhow::Result<()> {
    let today = chrono::Local::now().date_naive();
    let ts = |sec: u32, ms: u32| {
        today
            .and_hms_milli_opt(10, 0, sec, ms)
            .unwrap()
            .and_local_timezone(chrono::Local)
            .earliest()
            .unwrap()
            .to_rfc3339()
    };

    let conv_a_event = json!({
        "step_index": 90,
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": ts(1, 100),
        "input_tokens": 80,
        "cache_read_tokens": 10,
        "output_tokens": 10
    });
    let conv_b_event = json!({
        "step_index": 1,
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": ts(1, 900),
        "input_tokens": 150,
        "cache_read_tokens": 30,
        "output_tokens": 20
    });

    // Verify both import orders (A then B, and B then A) yield latest = 200 and today = 300.
    for order in [["conv-a", "conv-b"], ["conv-b", "conv-a"]] {
        let dir = tempdir()?;
        let store = Store::open(&dir.path().join("monitor.sqlite"))?;
        store.settings(false, || vec![agent("antigravity", "installed")])?;
        store.select(vec!["antigravity".into()])?;
        let brain = dir.path().join("brain");
        fs::create_dir_all(&brain)?;
        let mut mon = Monitor::default();

        for conv in order {
            let logs = brain.join(conv).join(".system_generated/logs");
            fs::create_dir_all(&logs)?;
            let ev = if conv == "conv-a" { &conv_a_event } else { &conv_b_event };
            fs::write(logs.join("transcript.jsonl"), format!("{ev}\n"))?;
            mon.update(&store, "antigravity", &brain)?;
        }

        let u = mon.update(&store, "antigravity", &brain)?;
        assert_eq!(u.latest, Some(200), "order={order:?}");
        assert_eq!(u.today, Some(300), "order={order:?}");
    }

    // Exact same timestamp tie-breaker: independent of import order and survives restart.
    let tie_a = json!({
        "step_index": 90,
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": ts(2, 500),
        "input_tokens": 100,
        "cache_read_tokens": 0,
        "output_tokens": 11
    });
    let tie_b = json!({
        "step_index": 1,
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": ts(2, 500),
        "input_tokens": 200,
        "cache_read_tokens": 0,
        "output_tokens": 22
    });

    let mut observed = Vec::new();
    for order in [["conv-a", "conv-b"], ["conv-b", "conv-a"]] {
        let dir = tempdir()?;
        let store = Store::open(&dir.path().join("monitor.sqlite"))?;
        store.settings(false, || vec![agent("antigravity", "installed")])?;
        store.select(vec!["antigravity".into()])?;
        let brain = dir.path().join("brain");
        fs::create_dir_all(&brain)?;
        let mut mon = Monitor::default();

        for conv in order {
            let logs = brain.join(conv).join(".system_generated/logs");
            fs::create_dir_all(&logs)?;
            let ev = if conv == "conv-a" { &tie_a } else { &tie_b };
            fs::write(logs.join("transcript.jsonl"), format!("{ev}\n"))?;
            mon.update(&store, "antigravity", &brain)?;
        }

        let u1 = mon.update(&store, "antigravity", &brain)?;
        let u2 = Monitor::default().update(&store, "antigravity", &brain)?;
        assert_eq!(u1.latest, u2.latest);
        assert_eq!(u1.today, Some(333));
        assert_eq!(u2.today, Some(333));
        observed.push(u1.latest);
    }
    // session DESC picks conv-b (222) deterministically in both import orders.
    assert_eq!(observed, vec![Some(222), Some(222)]);
    Ok(())
}

#[test]
fn legacy_db_upgrade_backfills_antigravity_preserves_deleted_logs_and_keeps_codex_cursors()
-> anyhow::Result<()> {
    let dir = tempdir()?;
    let db_path = dir.path().join("monitor.sqlite");
    let brain = dir.path().join("brain");
    let codex_root = dir.path().join("codex-sessions");
    fs::create_dir_all(&codex_root)?;

    let today = chrono::Local::now().date_naive();
    let ts_dt = |hour: u32, sec: u32, ms: u32| {
        today
            .and_hms_milli_opt(hour, 0, sec, ms)
            .unwrap()
            .and_local_timezone(chrono::Local)
            .earliest()
            .unwrap()
    };

    // On-disk Antigravity logs:
    // - conv-a step 90 at 10:00:01.100 (100 tokens, complete)
    // - conv-b step 1  at 10:00:01.900 (200 tokens, complete)
    // - conv-c step 1  at 09:30:00.500 (input 300, output 20, missing cache_read -> incomplete)
    let logs_a = brain.join("conv-a/.system_generated/logs");
    let logs_b = brain.join("conv-b/.system_generated/logs");
    let logs_c = brain.join("conv-c/.system_generated/logs");
    fs::create_dir_all(&logs_a)?;
    fs::create_dir_all(&logs_b)?;
    fs::create_dir_all(&logs_c)?;

    let file_a = logs_a.join("transcript.jsonl");
    let file_b = logs_b.join("transcript.jsonl");
    let file_c = logs_c.join("transcript.jsonl");
    let codex_file = codex_root.join("rollout.jsonl");

    fs::write(
        &file_a,
        format!(
            "{}\n",
            json!({
                "step_index": 90, "type": "PLANNER_RESPONSE", "status": "DONE",
                "created_at": ts_dt(10, 1, 100).to_rfc3339(),
                "input_tokens": 80, "cache_read_tokens": 10, "output_tokens": 10
            })
        ),
    )?;
    fs::write(
        &file_b,
        format!(
            "{}\n",
            json!({
                "step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE",
                "created_at": ts_dt(10, 1, 900).to_rfc3339(),
                "input_tokens": 150, "cache_read_tokens": 30, "output_tokens": 20
            })
        ),
    )?;
    fs::write(
        &file_c,
        format!(
            "{}\n",
            json!({
                "step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE",
                "created_at": ts_dt(9, 30, 500).to_rfc3339(),
                "input_tokens": 300, "output_tokens": 20
            })
        ),
    )?;
    fs::write(
        &codex_file,
        format!(
            "{}\n",
            json!({
                "type": "token_usage_record",
                "timestamp": ts_dt(8, 0, 0).to_rfc3339(),
                "payload": {"session_id": "s1", "response_id": "r1", "usage": {"total_tokens": 5000}}
            })
        ),
    )?;

    // Build an authentic legacy v0 SQLite database (5-column usage table, EOF cursors).
    {
        let con = rusqlite::Connection::open(&db_path)?;
        con.execute_batch(
            "PRAGMA user_version=0;
             CREATE TABLE settings(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
             CREATE TABLE last_quota(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
             CREATE TABLE usage(provider TEXT, session TEXT, response TEXT, at INTEGER NOT NULL, tokens INTEGER NOT NULL, PRIMARY KEY(provider,session,response));
             CREATE INDEX usage_date ON usage(provider,at);
             CREATE TABLE cursors(provider TEXT, path TEXT, fingerprint TEXT, pos INTEGER NOT NULL, PRIMARY KEY(provider,path));",
        )?;
        let settings = json!({
            "agents": [
                {"id": "codex", "name": "OpenAI Codex", "status": "installed", "binary": null},
                {"id": "antigravity", "name": "Antigravity", "status": "installed", "binary": null}
            ],
            "enabled": ["codex", "antigravity"],
            "confirmed": true
        });
        con.execute("INSERT INTO settings VALUES(1, ?1)", [settings.to_string()])?;

        // Seed legacy rows: Codex (5000), Antigravity A/B/C (on disk), Antigravity D (source log deleted!).
        con.execute(
            "INSERT INTO usage VALUES('codex','s1','r1',?1,5000)",
            [ts_dt(8, 0, 0).timestamp()],
        )?;
        con.execute(
            "INSERT INTO usage VALUES('antigravity','conv-a','90',?1,100)",
            [ts_dt(10, 1, 100).timestamp()],
        )?;
        con.execute(
            "INSERT INTO usage VALUES('antigravity','conv-b','1',?1,200)",
            [ts_dt(10, 1, 900).timestamp()],
        )?;
        con.execute(
            "INSERT INTO usage VALUES('antigravity','conv-c','1',?1,320)",
            [ts_dt(9, 30, 500).timestamp()],
        )?;
        con.execute(
            "INSERT INTO usage VALUES('antigravity','conv-deleted','1',?1,777)",
            [ts_dt(9, 0, 0).timestamp()],
        )?;

        // Seed EOF cursors for Codex and Antigravity using real file fingerprints & exact lengths.
        con.execute(
            "INSERT INTO cursors VALUES('codex', ?1, 'codex-fp', ?2)",
            rusqlite::params![codex_file.to_string_lossy(), codex_file.metadata()?.len() as i64],
        )?;
        for f in [&file_a, &file_b, &file_c] {
            con.execute(
                "INSERT INTO cursors VALUES('antigravity', ?1, ?2, ?3)",
                rusqlite::params![
                    f.to_string_lossy(),
                    test_file_id(f)?,
                    f.metadata()?.len() as i64
                ],
            )?;
        }
    }

    // Open with new Store -> upgrades schema to v5, preserves Antigravity cursors & queues repair tasks.
    let store = Store::open(&db_path)?;
    {
        let con = store.connect()?;
        let ver: i32 = con.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        assert_eq!(ver, agent_core::store::CURRENT_SCHEMA_VERSION);
        assert!(store.antigravity_repair_pending()?);
        let codex_cursor_fp: String = con.query_row(
            "SELECT fingerprint FROM cursors WHERE provider='codex'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(codex_cursor_fp, "codex-fp", "Codex cursor must stay untouched");
        let ag_cursors_before: i64 = con.query_row(
            "SELECT COUNT(*) FROM cursors WHERE provider='antigravity'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(ag_cursors_before, 3, "Antigravity cursors should be preserved to prove collected prefix");
    }

    // Run Antigravity monitor after upgrade:
    // - conv-a & conv-b recover sub-second precision -> latest = 200 (conv-b 10:00:01.900)
    // - conv-c is corrected from false-complete 320 to incomplete (today_incomplete_steps = 1)
    // - conv-deleted is preserved SEPARATELY as legacy history (777 tokens, today_legacy_steps = 1)
    // - verified complete today sum = 100 + 200 = 300 (legacy 777 is NOT mixed into verified sum!)
    let u_after = Monitor::default().update(&store, "antigravity", &brain)?;
    assert!(!store.antigravity_repair_pending()?);
    assert_eq!(u_after.latest, Some(200));
    assert_eq!(u_after.today, Some(300));
    assert_eq!(u_after.today_complete_steps, 2);
    assert_eq!(u_after.today_incomplete_steps, 1);
    assert_eq!(u_after.today_legacy_steps, 1);
    assert_eq!(u_after.today_legacy_tokens, Some(777));
    assert!(!u_after.latest_incomplete);

    let ag_row_count: i64 = store
        .connect()?
        .query_row("SELECT COUNT(*) FROM usage WHERE provider='antigravity'", [], |r| r.get(0))?;
    assert_eq!(ag_row_count, 4);

    // Reopening Store and Monitor again must NOT clear cursors or double history.
    let store_reopened = Store::open(&db_path)?;
    let ag_cursors_after: i64 = store_reopened.connect()?.query_row(
        "SELECT COUNT(*) FROM cursors WHERE provider='antigravity'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(ag_cursors_after, 3);

    let u_reopened = Monitor::default().update(&store_reopened, "antigravity", &brain)?;
    assert_eq!(u_reopened.latest, Some(200));
    assert_eq!(u_reopened.today, Some(300));
    assert_eq!(u_reopened.today_incomplete_steps, 1);
    assert_eq!(u_reopened.today_legacy_steps, 1);
    assert_eq!(u_reopened.today_legacy_tokens, Some(777));

    // Also verify History daily/weekly/monthly totals do not double across reopens.
    let hist_day = history::query(&store_reopened, Granularity::Day, 0, Some("antigravity"), None, None)?;
    assert_eq!(hist_day.buckets.len(), 1);
    let today_bucket = hist_day.buckets.first().unwrap();
    assert_eq!(today_bucket.verified_tokens, Some(300));
    assert_eq!(today_bucket.incomplete_steps, 1);
    assert_eq!(today_bucket.legacy_steps, 1);
    assert_eq!(today_bucket.legacy_tokens, Some(777));

    // Codex history remained untouched (5000, legacy = 0).
    let (codex_tokens, codex_legacy): (i64, i64) = store_reopened.connect()?.query_row(
        "SELECT tokens, legacy FROM usage WHERE provider='codex'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!((codex_tokens, codex_legacy), (5000, 0));

    Ok(())
}

#[test]
fn history_cross_day_week_month_and_cross_year_boundaries() -> anyhow::Result<()> {
    use chrono::{FixedOffset, NaiveDate, TimeZone};
    let tz = FixedOffset::east_opt(8 * 3600).unwrap();
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("monitor.sqlite"))?;
    store.settings(false, || vec![agent("codex", "installed")])?;
    store.select(vec!["codex".into()])?;

    let sessions = dir.path().join("sessions");
    fs::create_dir_all(&sessions)?;
    let write_ev = |id: &str, rfc: &str, tokens: i64| {
        json!({
            "type": "token_usage_record",
            "timestamp": rfc,
            "payload": {"session_id": "s1", "response_id": id, "usage": {"total_tokens": tokens}}
        })
    };
    fs::write(
        sessions.join("boundaries.jsonl"),
        [
            // Cross-year: 2025-12-31 23:59:59+08:00 (50) and 2026-01-01 00:00:00+08:00 (75)
            write_ev("y1", "2025-12-31T23:59:59+08:00", 50),
            write_ev("y2", "2026-01-01T00:00:00+08:00", 75),
            // Acceptance example: 2026-11-29 Sun 23:59:59 (100), 11-30 Mon 00:00:00 (200), 12-01 Tue 00:00:00 (300)
            write_ev("r1", "2026-11-29T23:59:59+08:00", 100),
            write_ev("r2", "2026-11-30T00:00:00+08:00", 200),
            write_ev("r3", "2026-12-01T00:00:00+08:00", 300),
        ]
        .map(|v| v.to_string())
        .join("\n")
            + "\n",
    )?;
    Monitor::default().update(&store, "codex", &sessions)?;

    let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();

    // Daily single-day pages: offset 0 = 12-01 (300), offset 1 = 11-30 (200), offset 2 = 11-29 (100)
    let day0 = history::query_with_tz(&store, Granularity::Day, 0, None, None, None, today, &tz)?;
    assert_eq!(day0.buckets.len(), 1);
    assert_eq!(day0.range_start, "2026-12-01");
    assert_eq!(day0.summary.verified_tokens, Some(300));
    assert!(day0.has_older);
    assert!(!day0.has_newer);
    let day1 = history::query_with_tz(&store, Granularity::Day, 1, None, None, None, today, &tz)?;
    assert_eq!(day1.range_start, "2026-11-30");
    assert_eq!(day1.summary.verified_tokens, Some(200));
    let day2 = history::query_with_tz(&store, Granularity::Day, 2, None, None, None, today, &tz)?;
    assert_eq!(day2.range_start, "2026-11-29");
    assert_eq!(day2.summary.verified_tokens, Some(100));

    // Weekly single-week pages (Monday start): offset 0 = 11-30..12-01 (500), offset 1 = 11-23..11-29 (100)
    let week0 = history::query_with_tz(&store, Granularity::Week, 0, None, None, None, today, &tz)?;
    assert_eq!(week0.range_start, "2026-11-30");
    assert_eq!(week0.range_end, "2026-12-01");
    assert!(week0.is_current);
    assert_eq!(week0.summary.verified_tokens, Some(500));
    let week1 = history::query_with_tz(&store, Granularity::Week, 1, None, None, None, today, &tz)?;
    assert_eq!(week1.range_start, "2026-11-23");
    assert_eq!(week1.range_end, "2026-11-29");
    assert!(!week1.is_current);
    assert_eq!(week1.summary.verified_tokens, Some(100));

    // Monthly single-month pages: 2026-12 = 300, 2026-11 = 300, 2026-01 = 75, 2025-12 = 50
    let dec26 = history::query_with_tz(&store, Granularity::Month, 0, None, None, None, today, &tz)?;
    assert_eq!(dec26.range_start, "2026-12-01");
    assert_eq!(dec26.range_end, "2026-12-01");
    assert_eq!(dec26.summary.verified_tokens, Some(300));
    let nov26 = history::query_with_tz(&store, Granularity::Month, 1, None, None, None, today, &tz)?;
    assert_eq!(nov26.range_start, "2026-11-01");
    assert_eq!(nov26.range_end, "2026-11-30");
    assert_eq!(nov26.summary.verified_tokens, Some(300));
    let jan26 = history::query_with_tz(&store, Granularity::Month, 11, None, None, None, today, &tz)?;
    assert_eq!(jan26.summary.verified_tokens, Some(75));
    let dec25 = history::query_with_tz(&store, Granularity::Month, 12, None, None, None, today, &tz)?;
    assert!(dec25.has_newer);
    assert!(!dec25.has_older);
    assert_eq!(dec25.summary.verified_tokens, Some(50));
    let _ = tz.timestamp_opt(0, 0);
    Ok(())
}

#[test]
fn history_partial_backfill_merges_fields_and_preserves_original_date() -> anyhow::Result<()> {
    use chrono::{FixedOffset, NaiveDate};
    let tz = FixedOffset::east_opt(8 * 3600).unwrap();
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("monitor.sqlite"))?;
    store.settings(false, || vec![agent("antigravity", "installed")])?;
    store.select(vec!["antigravity".into()])?;

    let brain = dir.path().join("brain");
    let logs = brain.join("conv-backfill/.system_generated/logs");
    fs::create_dir_all(&logs)?;
    let transcript = logs.join("transcript.jsonl");

    // Nov 29 reports input=300, output=20 (no cache_read_tokens)
    let mut f = fs::File::create(&transcript)?;
    writeln!(
        f,
        "{}",
        json!({
            "step_index": 5,
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-11-29T10:00:00+08:00",
            "input_tokens": 300,
            "output_tokens": 20
        })
    )?;
    f.flush()?;

    let mut mon = Monitor::default();
    mon.update(&store, "antigravity", &brain)?;

    // Dec 1 backfills ONLY cache_read_tokens=100 for the same step
    writeln!(
        f,
        "{}",
        json!({
            "step_index": 5,
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-12-01T10:00:00+08:00",
            "cache_read_tokens": 100
        })
    )?;
    f.flush()?;
    mon.update(&store, "antigravity", &brain)?;

    let count: i64 = store
        .connect()?
        .query_row("SELECT COUNT(*) FROM usage WHERE provider='antigravity'", [], |r| r.get(0))?;
    assert_eq!(count, 1);

    let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
    let day_dec1 = history::query_with_tz(&store, Granularity::Day, 0, None, None, None, today, &tz)?;
    assert_eq!(day_dec1.summary.verified_tokens, None);
    let day_nov29 = history::query_with_tz(&store, Granularity::Day, 2, None, None, None, today, &tz)?;
    assert_eq!(day_nov29.summary.verified_tokens, Some(420));

    let week_curr = history::query_with_tz(&store, Granularity::Week, 0, None, None, None, today, &tz)?;
    assert_eq!(week_curr.summary.verified_tokens, None);
    let week_prev = history::query_with_tz(&store, Granularity::Week, 1, None, None, None, today, &tz)?;
    assert_eq!(week_prev.summary.verified_tokens, Some(420));

    let month_dec = history::query_with_tz(&store, Granularity::Month, 0, None, None, None, today, &tz)?;
    assert_eq!(month_dec.summary.verified_tokens, None);
    let month_nov = history::query_with_tz(&store, Granularity::Month, 1, None, None, None, today, &tz)?;
    assert_eq!(month_nov.summary.verified_tokens, Some(420));
    Ok(())
}

#[test]
fn history_distinguishes_empty_zero_all_missing_legacy_and_disabled_provider() -> anyhow::Result<()> {
    use chrono::{FixedOffset, NaiveDate};
    let tz = FixedOffset::east_opt(8 * 3600).unwrap();
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("monitor.sqlite"))?;
    store.settings(false, || {
        vec![agent("codex", "installed"), agent("antigravity", "installed")]
    })?;
    store.select(vec!["codex".into(), "antigravity".into()])?;

    let brain = dir.path().join("brain");
    let logs = brain.join("conv-states/.system_generated/logs");
    fs::create_dir_all(&logs)?;
    // Day 2026-11-21: empty (no record)
    // Day 2026-11-22: explicit zero (0, 0, 0)
    // Day 2026-11-23: DONE step with all 3 token fields missing
    // Day 2026-11-24: legacy-only row inserted directly (simulating deleted source log)
    // Day 2026-11-25: Codex 100 + Antigravity 200 -> All = 300
    fs::write(
        logs.join("transcript.jsonl"),
        [
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-11-22T10:00:00+08:00", "input_tokens": 0, "cache_read_tokens": 0, "output_tokens": 0}),
            json!({"step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-11-23T10:00:00+08:00"}),
            json!({"step_index": 3, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-11-25T10:00:00+08:00", "input_tokens": 150, "cache_read_tokens": 30, "output_tokens": 20}),
        ]
        .map(|v| v.to_string())
        .join("\n")
            + "\n",
    )?;
    Monitor::default().update(&store, "antigravity", &brain)?;

    let codex_dir = dir.path().join("codex-sessions");
    fs::create_dir_all(&codex_dir)?;
    fs::write(
        codex_dir.join("rollout.jsonl"),
        format!(
            "{}\n",
            json!({
                "type": "token_usage_record",
                "timestamp": "2026-11-25T11:00:00+08:00",
                "payload": {"session_id": "s1", "response_id": "r1", "usage": {"total_tokens": 100}}
            })
        ),
    )?;
    Monitor::default().update(&store, "codex", &codex_dir)?;

    // Insert a legacy-only Antigravity row on 2026-11-24
    let legacy_ts = chrono::DateTime::parse_from_rfc3339("2026-11-24T12:00:00+08:00")?.timestamp();
    store.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy)
         VALUES('antigravity','deleted-conv','1',?1,777,NULL,1,1)",
        [legacy_ts],
    )?;

    let today = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
    let page = history::query_with_tz(&store, Granularity::Month, 0, None, None, None, today, &tz)?;
    let bucket = |k: &str| page.buckets.iter().find(|b| b.key == k).unwrap();

    // 1. Empty
    let b21 = bucket("2026-11-21");
    assert_eq!((b21.verified_tokens, b21.incomplete_steps, b21.legacy_steps), (None, 0, 0));
    // 2. Explicit zero
    let b22 = bucket("2026-11-22");
    assert_eq!((b22.verified_tokens, b22.verified_steps, b22.incomplete_steps), (Some(0), 1, 0));
    // 3. All 3 fields missing -> preserved as incomplete with incomplete_known = None
    let b23 = bucket("2026-11-23");
    assert_eq!(b23.verified_tokens, None);
    assert_eq!(b23.incomplete_steps, 1);
    assert_eq!(b23.incomplete_known, None);
    // 4. Legacy-only -> separated from verified_tokens, legacy_tokens = Some(777)
    let b24 = bucket("2026-11-24");
    assert_eq!(b24.verified_tokens, None);
    assert_eq!(b24.legacy_steps, 1);
    assert_eq!(b24.legacy_tokens, Some(777));
    // 5. Codex 100 + Antigravity 200 -> All = 300
    let b25 = bucket("2026-11-25");
    assert_eq!(b25.verified_tokens, Some(300));
    assert_eq!(b25.providers.len(), 2);

    // Disable Antigravity: its saved 200 must still be queryable without re-enabling collection!
    store.select(vec!["codex".into()])?;
    let ag_only = history::query_with_tz(&store, Granularity::Month, 0, Some("antigravity"), None, None, today, &tz)?;
    assert_eq!(
        ag_only.buckets.iter().find(|b| b.key == "2026-11-25").unwrap().verified_tokens,
        Some(200)
    );
    assert!(
        !ag_only
            .available_providers
            .iter()
            .find(|p| p.id == "antigravity")
            .unwrap()
            .enabled
    );
    assert!(store.enabled_agent("antigravity").is_err());
    Ok(())
}

#[test]
fn history_dst_23h_and_25h_days_do_not_assume_86400_seconds() -> anyhow::Result<()> {
    use chrono::{FixedOffset, LocalResult, NaiveDate, NaiveDateTime, TimeZone};

    // Minimal US-like DST timezone:
    // - Spring forward: 2026-03-08 02:00 EST (-5) -> 03:00 EDT (-4) (23-hour day)
    // - Fall back:      2026-11-01 02:00 EDT (-4) -> 01:00 EST (-5) (25-hour day)
    #[derive(Clone, Copy)]
    struct MockDstTz;
    impl MockDstTz {
        fn is_dst_utc(utc_ts: i64) -> bool {
            // 2026-03-08 07:00:00Z .. 2026-11-01 06:00:00Z
            let start = NaiveDate::from_ymd_opt(2026, 3, 8).unwrap().and_hms_opt(7, 0, 0).unwrap().and_utc().timestamp();
            let end = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap().and_hms_opt(6, 0, 0).unwrap().and_utc().timestamp();
            utc_ts >= start && utc_ts < end
        }
    }
    impl TimeZone for MockDstTz {
        type Offset = FixedOffset;
        fn from_offset(_offset: &Self::Offset) -> Self { MockDstTz }
        fn offset_from_local_date(&self, local: &NaiveDate) -> LocalResult<Self::Offset> {
            self.offset_from_local_datetime(&local.and_hms_opt(0, 0, 0).unwrap())
        }
        fn offset_from_local_datetime(&self, local: &NaiveDateTime) -> LocalResult<Self::Offset> {
            let est = FixedOffset::west_opt(5 * 3600).unwrap();
            let edt = FixedOffset::west_opt(4 * 3600).unwrap();
            let est_utc = local.and_utc().timestamp() + 5 * 3600;
            let edt_utc = local.and_utc().timestamp() + 4 * 3600;
            let valid_est = !Self::is_dst_utc(est_utc);
            let valid_edt = Self::is_dst_utc(edt_utc);
            match (valid_edt, valid_est) {
                (true, false) => LocalResult::Single(edt),
                (false, true) => LocalResult::Single(est),
                (true, true) => LocalResult::Ambiguous(edt, est),
                (false, false) => LocalResult::None,
            }
        }
        fn offset_from_utc_date(&self, utc: &NaiveDate) -> Self::Offset {
            self.offset_from_utc_datetime(&utc.and_hms_opt(0, 0, 0).unwrap())
        }
        fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> Self::Offset {
            if Self::is_dst_utc(utc.and_utc().timestamp()) {
                FixedOffset::west_opt(4 * 3600).unwrap()
            } else {
                FixedOffset::west_opt(5 * 3600).unwrap()
            }
        }
    }

    // Verify 23-hour spring-forward day and 25-hour fall-back day boundaries!
    let s1 = history::local_day_start_sec(NaiveDate::from_ymd_opt(2026, 3, 8).unwrap(), &MockDstTz)?;
    let s2 = history::local_day_start_sec(NaiveDate::from_ymd_opt(2026, 3, 9).unwrap(), &MockDstTz)?;
    assert_eq!(s2 - s1, 23 * 3600);

    let f1 = history::local_day_start_sec(NaiveDate::from_ymd_opt(2026, 11, 1).unwrap(), &MockDstTz)?;
    let f2 = history::local_day_start_sec(NaiveDate::from_ymd_opt(2026, 11, 2).unwrap(), &MockDstTz)?;
    assert_eq!(f2 - f1, 25 * 3600);

    // Event at 23:30 EST on the 25-hour day (24.5 hours after 00:00 EDT!) must STILL land in 2026-11-01!
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("monitor.sqlite"))?;
    store.settings(false, || vec![agent("codex", "installed")])?;
    store.select(vec!["codex".into()])?;
    let late_25h_ts = f1 + 24 * 3600 + 1800; // 23:30 EST on 2026-11-01
    store.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy)
         VALUES('codex','s1','dst1',?1,456,?2,1,0)",
        rusqlite::params![late_25h_ts, late_25h_ts * 1_000_000_000],
    )?;

    let page = history::query_with_tz(
        &store,
        Granularity::Month,
        0,
        None,
        None,
        None,
        NaiveDate::from_ymd_opt(2026, 11, 2).unwrap(),
        &MockDstTz,
    )?;
    assert_eq!(page.buckets.iter().find(|b| b.key == "2026-11-01").unwrap().verified_tokens, Some(456));
    assert_eq!(page.buckets.iter().find(|b| b.key == "2026-11-02").unwrap().verified_tokens, None);
    Ok(())
}

#[test]
fn antigravity_out_of_order_field_merge_and_restart_persistence() -> anyhow::Result<()> {
    use chrono::{FixedOffset, NaiveDate};
    let tz = FixedOffset::east_opt(8 * 3600).unwrap();

    // Sequence 1: Nov 27 complete 300 -> Nov 29 complete 500 -> replay Nov 28 complete 400.
    // Final: 1 step, 500 tokens attributed to Nov 27; replaying again yields identical state.
    {
        let dir = tempdir()?;
        let db_path = dir.path().join("seq1.sqlite");
        let store = Store::open(&db_path)?;
        store.settings(false, || vec![agent("antigravity", "installed")])?;
        store.select(vec!["antigravity".into()])?;

        let brain = dir.path().join("brain");
        let logs = brain.join("conv-seq1/.system_generated/logs");
        fs::create_dir_all(&logs)?;
        let transcript = logs.join("transcript.jsonl");
        let mut f = fs::File::create(&transcript)?;

        let e27 = json!({
            "step_index": 7, "type": "PLANNER_RESPONSE", "status": "DONE",
            "created_at": "2026-11-27T10:00:00+08:00",
            "input_tokens": 200, "cache_read_tokens": 50, "output_tokens": 50
        });
        let e29 = json!({
            "step_index": 7, "type": "PLANNER_RESPONSE", "status": "DONE",
            "created_at": "2026-11-29T10:00:00+08:00",
            "input_tokens": 350, "cache_read_tokens": 100, "output_tokens": 50
        });
        let e28 = json!({
            "step_index": 7, "type": "PLANNER_RESPONSE", "status": "DONE",
            "created_at": "2026-11-28T10:00:00+08:00",
            "input_tokens": 250, "cache_read_tokens": 100, "output_tokens": 50
        });

        writeln!(f, "{e27}")?;
        writeln!(f, "{e29}")?;
        writeln!(f, "{e28}")?;
        f.flush()?;

        let mut mon = Monitor::default();
        mon.update(&store, "antigravity", &brain)?;

        // Replay Nov 28 again
        writeln!(f, "{e28}")?;
        f.flush()?;
        mon.update(&store, "antigravity", &brain)?;

        let count: i64 = store.connect()?.query_row(
            "SELECT COUNT(*) FROM usage WHERE provider='antigravity'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(count, 1);

        let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let page = history::query_with_tz(&store, Granularity::Month, 1, None, None, None, today, &tz)?;
        assert_eq!(page.buckets.iter().find(|b| b.key == "2026-11-27").unwrap().verified_tokens, Some(500));
        assert_eq!(page.buckets.iter().find(|b| b.key == "2026-11-28").unwrap().verified_tokens, None);
        assert_eq!(page.buckets.iter().find(|b| b.key == "2026-11-29").unwrap().verified_tokens, None);
    }

    // Sequence 2: Dec 1 complete 420 -> restart -> Nov 29 earlier partial record.
    // Final: keeps complete 420, attributed to Nov 29; Dec 1 no longer has this step.
    {
        let dir = tempdir()?;
        let db_path = dir.path().join("seq2.sqlite");
        let brain = dir.path().join("brain");
        let logs = brain.join("conv-seq2/.system_generated/logs");
        fs::create_dir_all(&logs)?;
        let transcript = logs.join("transcript.jsonl");

        {
            let store = Store::open(&db_path)?;
            store.settings(false, || vec![agent("antigravity", "installed")])?;
            store.select(vec!["antigravity".into()])?;
            fs::write(
                &transcript,
                format!(
                    "{}\n",
                    json!({
                        "step_index": 9, "type": "PLANNER_RESPONSE", "status": "DONE",
                        "created_at": "2026-12-01T10:00:00+08:00",
                        "input_tokens": 300, "cache_read_tokens": 100, "output_tokens": 20
                    })
                ),
            )?;
            Monitor::default().update(&store, "antigravity", &brain)?;
        }

        // Restart Store & Monitor, then append earlier Nov 29 partial record
        let store = Store::open(&db_path)?;
        let mut f = fs::OpenOptions::new().append(true).open(&transcript)?;
        writeln!(
            f,
            "{}",
            json!({
                "step_index": 9, "type": "PLANNER_RESPONSE", "status": "DONE",
                "created_at": "2026-11-29T10:00:00+08:00",
                "input_tokens": 280, "output_tokens": 15
            })
        )?;
        f.flush()?;
        Monitor::default().update(&store, "antigravity", &brain)?;

        let count: i64 = store.connect()?.query_row(
            "SELECT COUNT(*) FROM usage WHERE provider='antigravity'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(count, 1);

        let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let day_nov29 = history::query_with_tz(&store, Granularity::Day, 2, None, None, None, today, &tz)?;
        assert_eq!(day_nov29.summary.verified_tokens, Some(420));
        let day_dec01 = history::query_with_tz(&store, Granularity::Day, 0, None, None, None, today, &tz)?;
        assert_eq!(day_dec01.summary.verified_tokens, None);

        let month_nov = history::query_with_tz(&store, Granularity::Month, 1, None, None, None, today, &tz)?;
        assert_eq!(month_nov.summary.verified_tokens, Some(420));
        let month_dec = history::query_with_tz(&store, Granularity::Month, 0, None, None, None, today, &tz)?;
        assert_eq!(month_dec.summary.verified_tokens, None);
    }

    // Explicit 0 is a valid newer value and must not be overwritten by later missing field.
    {
        let dir = tempdir()?;
        let store = Store::open(&dir.path().join("zero.sqlite"))?;
        store.settings(false, || vec![agent("antigravity", "installed")])?;
        store.select(vec!["antigravity".into()])?;
        let brain = dir.path().join("brain");
        let logs = brain.join("conv-zero/.system_generated/logs");
        fs::create_dir_all(&logs)?;
        fs::write(
            logs.join("transcript.jsonl"),
            [
                json!({"step_index": 3, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-11-29T09:00:00+08:00", "input_tokens": 300, "output_tokens": 20}),
                json!({"step_index": 3, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-11-30T09:00:00+08:00", "cache_read_tokens": 0}),
                json!({"step_index": 3, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-12-01T09:00:00+08:00", "input_tokens": 310}),
            ]
            .map(|v| v.to_string())
            .join("\n")
                + "\n",
        )?;
        Monitor::default().update(&store, "antigravity", &brain)?;
        let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let nov_page = history::query_with_tz(&store, Granularity::Month, 1, Some("antigravity"), None, None, today, &tz)?;
        assert_eq!(nov_page.buckets.iter().find(|b| b.key == "2026-11-29").unwrap().verified_tokens, Some(330));
        assert_eq!(nov_page.buckets.iter().find(|b| b.key == "2026-11-30").unwrap().verified_tokens, None);
        let dec_page = history::query_with_tz(&store, Granularity::Day, 0, None, None, None, today, &tz)?;
        assert_eq!(dec_page.summary.verified_tokens, None);
    }

    Ok(())
}

#[test]
fn v2_upgrade_repairs_antigravity_and_resumes_after_interruption() -> anyhow::Result<()> {
    use chrono::{FixedOffset, NaiveDate};
    let tz = FixedOffset::east_opt(8 * 3600).unwrap();
    let dir = tempdir()?;
    let db_v2 = dir.path().join("from_v2.sqlite");
    let db_fresh = dir.path().join("fresh_v3.sqlite");
    let brain = dir.path().join("brain");
    let codex_root = dir.path().join("codex-sessions");
    fs::create_dir_all(&codex_root)?;

    let logs1 = brain.join("conv-main/.system_generated/logs");
    let logs2 = brain.join("conv-second/.system_generated/logs");
    fs::create_dir_all(&logs1)?;
    fs::create_dir_all(&logs2)?;
    let t1 = logs1.join("transcript.jsonl");
    let t2 = logs2.join("transcript.jsonl");

    // conv-main: Step A (DONE, all 3 fields missing) + Step B (Nov 29 in=300, out=20; Dec 1 cache_read=100)
    fs::write(
        &t1,
        [
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-11-29T09:00:00+08:00"}),
            json!({"step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-11-29T10:00:00+08:00", "input_tokens": 300, "output_tokens": 20}),
            json!({"step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-12-01T10:00:00+08:00", "cache_read_tokens": 100}),
        ]
        .map(|v| v.to_string())
        .join("\n")
            + "\n",
    )?;
    fs::write(
        &t2,
        format!(
            "{}\n",
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-11-30T11:00:00+08:00", "input_tokens": 100, "cache_read_tokens": 50, "output_tokens": 25})
        ),
    )?;

    // Build a v2 database matching 7d76bf1's schema & EOF state (Step A skipped, Step B overwritten with Dec 1 partial 100).
    {
        let con = rusqlite::Connection::open(&db_v2)?;
        con.execute_batch(
            "PRAGMA user_version=2;
             CREATE TABLE settings(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
             CREATE TABLE last_quota(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
             CREATE TABLE usage(provider TEXT, session TEXT, response TEXT, at INTEGER NOT NULL, tokens INTEGER NOT NULL, at_ns INTEGER, complete INTEGER NOT NULL DEFAULT 1, input_tokens INTEGER, cache_read_tokens INTEGER, output_tokens INTEGER, legacy INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(provider,session,response));
             CREATE INDEX usage_date ON usage(provider,at);
             CREATE TABLE cursors(provider TEXT, path TEXT, fingerprint TEXT, pos INTEGER NOT NULL, PRIMARY KEY(provider,path));",
        )?;
        let settings = json!({
            "agents": [
                {"id": "codex", "name": "OpenAI Codex", "status": "installed", "binary": null},
                {"id": "antigravity", "name": "Antigravity", "status": "installed", "binary": null}
            ],
            "enabled": ["codex", "antigravity"],
            "confirmed": true
        });
        con.execute("INSERT INTO settings VALUES(1, ?1)", [settings.to_string()])?;
        let nov29_a = chrono::DateTime::parse_from_rfc3339("2026-11-29T09:00:00+08:00")?;
        let nov29_b = chrono::DateTime::parse_from_rfc3339("2026-11-29T10:00:00+08:00")?;
        let nov30 = chrono::DateTime::parse_from_rfc3339("2026-11-30T11:00:00+08:00")?;
        let nov28 = chrono::DateTime::parse_from_rfc3339("2026-11-28T10:00:00+08:00")?;
        let nov29 = chrono::DateTime::parse_from_rfc3339("2026-11-29T08:00:00+08:00")?;
        // 7b1ecd9-written v2 conv-main (Step 1 incomplete 0, Step 2 complete 420) + conv-second (175) + deleted-log (777) + Codex (5000).
        con.execute(
            "INSERT INTO usage VALUES('antigravity','conv-main','1',?1,0,?2,0,NULL,NULL,NULL,0)",
            rusqlite::params![nov29_a.timestamp(), nov29_a.timestamp_nanos_opt()],
        )?;
        con.execute(
            "INSERT INTO usage VALUES('antigravity','conv-main','2',?1,420,?2,1,300,100,20,0)",
            rusqlite::params![nov29_b.timestamp(), nov29_b.timestamp_nanos_opt()],
        )?;
        con.execute(
            "INSERT INTO usage VALUES('antigravity','conv-second','1',?1,175,?2,1,100,50,25,0)",
            rusqlite::params![nov30.timestamp(), nov30.timestamp_nanos_opt()],
        )?;
        con.execute(
            "INSERT INTO usage VALUES('antigravity','conv-deleted','1',?1,777,?2,1,700,50,27,0)",
            rusqlite::params![nov28.timestamp(), nov28.timestamp_nanos_opt()],
        )?;
        con.execute(
            "INSERT INTO usage VALUES('codex','s1','r1',?1,5000,?2,1,NULL,NULL,NULL,0)",
            rusqlite::params![nov29.timestamp(), nov29.timestamp_nanos_opt()],
        )?;
        con.execute(
            "INSERT INTO cursors VALUES('codex', '/fake/codex.jsonl', 'codex-fp', 160)",
            [],
        )?;
        con.execute(
            "INSERT INTO cursors VALUES('antigravity', ?1, ?2, ?3)",
            rusqlite::params![
                t1.to_string_lossy(),
                test_file_id(&t1)?,
                t1.metadata()?.len() as i64
            ],
        )?;
        con.execute(
            "INSERT INTO cursors VALUES('antigravity', ?1, ?2, ?3)",
            rusqlite::params![
                t2.to_string_lossy(),
                test_file_id(&t2)?,
                t2.metadata()?.len() as i64
            ],
        )?;
    }

    // Open with new Store (v4 migration runs) and simulate real mid-repair interruption via task permission error on t2.
    let store = Store::open(&db_v2)?;
    assert!(store.antigravity_repair_pending()?);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let orig_perms = fs::metadata(&t2)?.permissions();
        fs::set_permissions(&t2, fs::Permissions::from_mode(0o000))?;
        let first_attempt = usage::repair_antigravity_history(&store, &brain);
        fs::set_permissions(&t2, orig_perms)?;
        assert!(first_attempt.is_err(), "unreadable second transcript should pause repair");
        assert!(store.antigravity_repair_pending()?);
        let done_count: i64 = store.connect()?.query_row(
            "SELECT COUNT(*) FROM antigravity_repair_tasks WHERE done=1",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(done_count, 1, "conv-main task should stay committed as done=1 across crash");
    }

    // Reopen Store & resume repair without Monitor::update: skips done conv-main, repairs conv-second, marks v4 done!
    let store = Store::open(&db_v2)?;
    assert!(store.antigravity_repair_pending()?);
    usage::repair_antigravity_history(&store, &brain)?;
    assert!(!store.antigravity_repair_pending()?);

    // Build a fresh v3 DB from the exact same on-disk transcripts for field-by-field comparison.
    let fresh = Store::open(&db_fresh)?;
    fresh.settings(false, || vec![agent("antigravity", "installed")])?;
    fresh.select(vec!["antigravity".into()])?;
    Monitor::default().update(&fresh, "antigravity", &brain)?;

    type RowDump = (String, String, i64, Option<i64>, i64, i64, Option<i64>, Option<i64>, Option<i64>, i64);
    let dump = |s: &Store| -> anyhow::Result<Vec<RowDump>> {
        let con = s.connect()?;
        let mut stmt = con.prepare(
            "SELECT session, response, at, at_ns, tokens, complete, input_tokens, cache_read_tokens, output_tokens, legacy
             FROM usage WHERE provider='antigravity' AND session != 'conv-deleted' ORDER BY session, response",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    };
    assert_eq!(dump(&store)?, dump(&fresh)?);

    // Reopen twice more: zero duplication, repair stays done, Codex untouched, conv-deleted preserved as legacy.
    for _ in 0..2 {
        let s = Store::open(&db_v2)?;
        assert!(!s.antigravity_repair_pending()?);
        Monitor::default().update(&s, "antigravity", &brain)?;
        assert_eq!(dump(&s)?, dump(&fresh)?);
    }

    let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
    let nov_page = history::query_with_tz(&store, Granularity::Month, 1, Some("antigravity"), None, None, today, &tz)?;
    let b28 = nov_page.buckets.iter().find(|b| b.key == "2026-11-28").unwrap();
    assert_eq!((b28.verified_tokens, b28.legacy_steps, b28.legacy_tokens), (None, 1, Some(777)));
    let b29 = nov_page.buckets.iter().find(|b| b.key == "2026-11-29").unwrap();
    assert_eq!((b29.verified_tokens, b29.verified_steps, b29.incomplete_steps, b29.incomplete_known.clone()), (Some(420), 1, 1, None));
    let b30 = nov_page.buckets.iter().find(|b| b.key == "2026-11-30").unwrap();
    assert_eq!(b30.verified_tokens, Some(175));
    let dec_page = history::query_with_tz(&store, Granularity::Day, 0, Some("antigravity"), None, None, today, &tz)?;
    assert_eq!((dec_page.summary.verified_tokens, dec_page.summary.incomplete_steps), (None, 0));

    let codex_fp: String = store.connect()?.query_row("SELECT fingerprint FROM cursors WHERE provider='codex'", [], |r| r.get(0))?;
    assert_eq!(codex_fp, "codex-fp");
    Ok(())
}

#[test]
fn history_year_granularity_monthly_drilldown_and_current_end_date_capping() -> anyhow::Result<()> {
    use chrono::{FixedOffset, NaiveDate};
    let tz = FixedOffset::east_opt(8 * 3600).unwrap();
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("monitor.sqlite"))?;
    store.settings(false, || vec![agent("codex", "installed")])?;
    store.select(vec!["codex".into()])?;

    let sessions = dir.path().join("sessions");
    fs::create_dir_all(&sessions)?;
    let write_ev = |id: &str, rfc: &str, tokens: i64| {
        json!({
            "type": "token_usage_record",
            "timestamp": rfc,
            "payload": {"session_id": "s1", "response_id": id, "usage": {"total_tokens": tokens}}
        })
    };
    fs::write(
        sessions.join("yearly.jsonl"),
        [
            write_ev("y1", "2025-12-31T23:59:59+08:00", 50),
            write_ev("y2", "2026-01-01T00:00:00+08:00", 75),
            write_ev("y3", "2026-11-25T12:00:00+08:00", 100),
            write_ev("y4", "2026-11-26T12:00:00+08:00", 200),
        ]
        .map(|v| v.to_string())
        .join("\n")
            + "\n",
    )?;
    Monitor::default().update(&store, "codex", &sessions)?;

    let today = NaiveDate::from_ymd_opt(2026, 11, 26).unwrap();

    // Week: single current week 2026-11-23..2026-11-26 (daily buckets summed to 300), previous week 11-16..11-22 empty.
    let week_page =
        history::query_with_tz(&store, Granularity::Week, 0, None, None, None, today, &tz)?;
    assert_eq!(week_page.range_start, "2026-11-23");
    assert_eq!(week_page.range_end, "2026-11-26");
    assert!(week_page.is_current);
    assert_eq!(week_page.buckets.len(), 4);
    assert_eq!(week_page.summary.verified_tokens, Some(300));

    // Month: single current month 2026-11-01..2026-11-26 (26 daily buckets summed to 300).
    let month_page =
        history::query_with_tz(&store, Granularity::Month, 0, None, None, None, today, &tz)?;
    assert_eq!(month_page.range_start, "2026-11-01");
    assert_eq!(month_page.range_end, "2026-11-26");
    assert!(month_page.is_current);
    assert_eq!(month_page.buckets.len(), 26);
    assert_eq!(month_page.summary.verified_tokens, Some(300));

    // Year: single current year 2026-01-01..2026-11-26 (11 monthly buckets summed to 375).
    let year_page =
        history::query_with_tz(&store, Granularity::Year, 0, None, None, None, today, &tz)?;
    assert_eq!(year_page.range_start, "2026-01-01");
    assert_eq!(year_page.range_end, "2026-11-26");
    assert!(year_page.is_current);
    assert_eq!(year_page.buckets.len(), 11);
    assert_eq!(year_page.summary.verified_tokens, Some(375));
    assert_eq!(year_page.buckets.iter().find(|b| b.key == "2026-01").unwrap().verified_tokens, Some(75));
    assert_eq!(year_page.buckets.iter().find(|b| b.key == "2026-11").unwrap().verified_tokens, Some(300));

    // Previous Year (offset = 1): full calendar year 2025-01-01..2025-12-31 (12 months, total 50).
    let prev_year =
        history::query_with_tz(&store, Granularity::Year, 1, None, None, None, today, &tz)?;
    assert_eq!(prev_year.range_start, "2025-01-01");
    assert_eq!(prev_year.range_end, "2025-12-31");
    assert!(!prev_year.is_current);
    assert_eq!(prev_year.buckets.len(), 12);
    assert_eq!(prev_year.summary.verified_tokens, Some(50));
    Ok(())
}

#[test]
fn v2_upgrade_disabled_antigravity_repairs_only_collected_prefix_and_resumes() -> anyhow::Result<()> {
    use chrono::{FixedOffset, NaiveDate};
    let tz = FixedOffset::east_opt(8 * 3600).unwrap();
    let dir = tempdir()?;
    let db_v2 = dir.path().join("disabled_v2.sqlite");
    let brain = dir.path().join("brain");

    let logs1 = brain.join("conv-disabled/.system_generated/logs");
    let logs2 = brain.join("conv-deleted/.system_generated/logs");
    let logs_post_new = brain.join("conv-post-new/.system_generated/logs");
    fs::create_dir_all(&logs1)?;
    fs::create_dir_all(&logs2)?;
    fs::create_dir_all(&logs_post_new)?;
    let t1 = logs1.join("transcript.jsonl");
    let t2 = logs2.join("transcript.jsonl");

    // Pre-disable collected content written by 7b1ecd9:
    // - Step 1: DONE with all 3 token fields missing (saved as complete=0, 0)
    // - Step 2: Nov 29 input=300, output=20 + Dec 1 cache_read=100 (merged to Nov 29 420, complete=1)
    fs::write(
        &t1,
        [
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-11-29T09:00:00+08:00"}),
            json!({"step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-11-29T10:00:00+08:00", "input_tokens": 300, "output_tokens": 20}),
            json!({"step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-12-01T10:00:00+08:00", "cache_read_tokens": 100}),
        ]
        .map(|v| v.to_string())
        .join("\n")
            + "\n",
    )?;
    let collected_end_pos = t1.metadata()?.len() as i64;
    let fp1 = test_file_id(&t1)?;

    // Deleted transcript recorded under v2 (no longer exists when upgrading)
    fs::write(&t2, "{}\n")?;
    let fp2 = test_file_id(&t2)?;
    let pos2 = t2.metadata()?.len() as i64;
    fs::remove_dir_all(brain.join("conv-deleted"))?;

    // Build v2 database matching 7b1ecd9 where Antigravity was ALREADY DISABLED before upgrading.
    {
        let con = rusqlite::Connection::open(&db_v2)?;
        con.execute_batch(
            "PRAGMA user_version=2;
             CREATE TABLE settings(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
             CREATE TABLE last_quota(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
             CREATE TABLE usage(provider TEXT, session TEXT, response TEXT, at INTEGER NOT NULL, tokens INTEGER NOT NULL, at_ns INTEGER, complete INTEGER NOT NULL DEFAULT 1, input_tokens INTEGER, cache_read_tokens INTEGER, output_tokens INTEGER, legacy INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(provider,session,response));
             CREATE INDEX usage_date ON usage(provider,at);
             CREATE TABLE cursors(provider TEXT, path TEXT, fingerprint TEXT, pos INTEGER NOT NULL, PRIMARY KEY(provider,path));",
        )?;
        let settings = json!({
            "agents": [
                {"id": "codex", "name": "OpenAI Codex", "status": "installed", "binary": null},
                {"id": "antigravity", "name": "Antigravity", "status": "installed", "binary": null}
            ],
            "enabled": ["codex"],
            "confirmed": true
        });
        con.execute("INSERT INTO settings VALUES(1, ?1)", [settings.to_string()])?;
        let nov29_a = chrono::DateTime::parse_from_rfc3339("2026-11-29T09:00:00+08:00")?;
        let nov29_b = chrono::DateTime::parse_from_rfc3339("2026-11-29T10:00:00+08:00")?;
        let nov28 = chrono::DateTime::parse_from_rfc3339("2026-11-28T10:00:00+08:00")?;
        con.execute(
            "INSERT INTO usage VALUES('antigravity','conv-disabled','1',?1,0,?2,0,NULL,NULL,NULL,0)",
            rusqlite::params![nov29_a.timestamp(), nov29_a.timestamp_nanos_opt()],
        )?;
        con.execute(
            "INSERT INTO usage VALUES('antigravity','conv-disabled','2',?1,420,?2,1,300,100,20,0)",
            rusqlite::params![nov29_b.timestamp(), nov29_b.timestamp_nanos_opt()],
        )?;
        con.execute(
            "INSERT INTO usage VALUES('antigravity','conv-deleted','1',?1,777,?2,1,700,50,27,0)",
            rusqlite::params![nov28.timestamp(), nov28.timestamp_nanos_opt()],
        )?;
        con.execute(
            "INSERT INTO cursors VALUES('antigravity', ?1, ?2, ?3)",
            rusqlite::params![t1.to_string_lossy(), fp1, collected_end_pos],
        )?;
        con.execute(
            "INSERT INTO cursors VALUES('antigravity', ?1, ?2, ?3)",
            rusqlite::params![t2.to_string_lossy(), fp2, pos2],
        )?;
    }

    // Post-disable activity BEFORE upgrade: append Step 3 to t1 AND create brand-new conversation conv-post-new.
    {
        let mut f = fs::OpenOptions::new().append(true).open(&t1)?;
        writeln!(
            f,
            "{}",
            json!({"step_index": 3, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-12-02T10:00:00+08:00", "input_tokens": 900, "cache_read_tokens": 50, "output_tokens": 50})
        )?;
    }
    fs::write(
        logs_post_new.join("transcript.jsonl"),
        format!(
            "{}\n",
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-12-02T11:00:00+08:00", "input_tokens": 600, "cache_read_tokens": 100, "output_tokens": 100})
        ),
    )?;

    // Upgrade at startup while Antigravity remains disabled.
    let store = Store::open(&db_v2)?;
    assert!(store.antigravity_repair_pending()?);
    usage::repair_antigravity_history(&store, &brain)?;
    assert!(!store.antigravity_repair_pending()?);
    assert!(store.enabled_agent("antigravity").is_err());

    let today = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
    let nov_page = history::query_with_tz(&store, Granularity::Month, 1, Some("antigravity"), None, None, today, &tz)?;
    let b28 = nov_page.buckets.iter().find(|b| b.key == "2026-11-28").unwrap();
    assert_eq!((b28.verified_tokens, b28.legacy_steps, b28.legacy_tokens), (None, 1, Some(777)));
    let b29 = nov_page.buckets.iter().find(|b| b.key == "2026-11-29").unwrap();
    assert_eq!((b29.verified_tokens, b29.verified_steps, b29.incomplete_steps, b29.incomplete_known.clone()), (Some(420), 1, 1, None));
    let dec_page = history::query_with_tz(&store, Granularity::Month, 0, Some("antigravity"), None, None, today, &tz)?;
    assert_eq!((dec_page.summary.verified_tokens, dec_page.summary.incomplete_steps), (None, 0));

    // Reopen twice: zero duplication.
    for _ in 0..2 {
        let s = Store::open(&db_v2)?;
        assert!(!s.antigravity_repair_pending()?);
        usage::repair_antigravity_history(&s, &brain)?;
        let count: i64 = s.connect()?.query_row(
            "SELECT COUNT(*) FROM usage WHERE provider='antigravity'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(count, 3); // Step 1, Step 2, conv-deleted
    }

    Ok(())
}

#[test]
fn v3_cursorless_disabled_antigravity_repairs_verifiable_and_keeps_unverifiable_legacy() -> anyhow::Result<()> {
    use chrono::{FixedOffset, NaiveDate};
    let tz = FixedOffset::east_opt(8 * 3600).unwrap();
    let dir = tempdir()?;
    let db_v3 = dir.path().join("disabled_v3.sqlite");
    let brain = dir.path().join("brain");

    let logs_ok = brain.join("conv-verifiable/.system_generated/logs");
    let logs_mod = brain.join("conv-tampered/.system_generated/logs");
    fs::create_dir_all(&logs_ok)?;
    fs::create_dir_all(&logs_mod)?;
    let t_ok = logs_ok.join("transcript.jsonl");
    let t_mod = logs_mod.join("transcript.jsonl");

    fs::write(
        &t_ok,
        [
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-11-29T09:00:00+08:00"}),
            json!({"step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-11-29T10:00:00+08:00", "input_tokens": 300, "output_tokens": 20}),
            json!({"step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-12-01T10:00:00+08:00", "cache_read_tokens": 100}),
            json!({"step_index": 3, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-12-02T10:00:00+08:00", "input_tokens": 900, "cache_read_tokens": 49, "output_tokens": 50}),
        ]
        .map(|v| v.to_string())
        .join("\n")
            + "\n",
    )?;
    fs::write(
        &t_mod,
        format!(
            "{}\n",
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-11-28T09:00:00+08:00", "input_tokens": 111, "cache_read_tokens": 222, "output_tokens": 333})
        ),
    )?;

    {
        let con = rusqlite::Connection::open(&db_v3)?;
        con.execute_batch(
            "PRAGMA user_version=3;
             CREATE TABLE settings(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
             CREATE TABLE last_quota(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
             CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE usage(
                provider TEXT, session TEXT, response TEXT, at INTEGER NOT NULL, tokens INTEGER NOT NULL,
                at_ns INTEGER, complete INTEGER NOT NULL DEFAULT 1, input_tokens INTEGER,
                cache_read_tokens INTEGER, output_tokens INTEGER, legacy INTEGER NOT NULL DEFAULT 0,
                input_at_ns INTEGER, cache_read_at_ns INTEGER, output_at_ns INTEGER,
                PRIMARY KEY(provider,session,response)
             );
             CREATE INDEX usage_date ON usage(provider,at);
             CREATE TABLE cursors(provider TEXT, path TEXT, fingerprint TEXT, pos INTEGER NOT NULL, PRIMARY KEY(provider,path));",
        )?;
        let settings = json!({
            "agents": [
                {"id": "codex", "name": "OpenAI Codex", "status": "installed", "binary": null},
                {"id": "antigravity", "name": "Antigravity", "status": "installed", "binary": null}
            ],
            "enabled": ["codex"],
            "confirmed": true
        });
        con.execute("INSERT INTO settings VALUES(1, ?1)", [settings.to_string()])?;
        con.execute("INSERT INTO meta VALUES('antigravity_repair_version', '2')", [])?;

        let nov29_a = chrono::DateTime::parse_from_rfc3339("2026-11-29T09:00:00+08:00")?;
        let nov29_b = chrono::DateTime::parse_from_rfc3339("2026-11-29T10:00:00+08:00")?;
        let nov28 = chrono::DateTime::parse_from_rfc3339("2026-11-28T09:00:00+08:00")?;
        con.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,input_tokens,cache_read_tokens,output_tokens,legacy)
             VALUES('antigravity','conv-verifiable','1',?1,0,?2,0,NULL,NULL,NULL,1)",
            rusqlite::params![nov29_a.timestamp(), nov29_a.timestamp_nanos_opt()],
        )?;
        con.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,input_tokens,cache_read_tokens,output_tokens,legacy)
             VALUES('antigravity','conv-verifiable','2',?1,420,?2,1,300,100,20,1)",
            rusqlite::params![nov29_b.timestamp(), nov29_b.timestamp_nanos_opt()],
        )?;
        con.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,input_tokens,cache_read_tokens,output_tokens,legacy)
             VALUES('antigravity','conv-tampered','1',?1,555,?2,1,500,50,5,1)",
            rusqlite::params![nov28.timestamp(), nov28.timestamp_nanos_opt()],
        )?;
    }

    let store = Store::open(&db_v3)?;
    assert!(store.antigravity_repair_pending()?);
    usage::repair_antigravity_history(&store, &brain)?;
    assert!(!store.antigravity_repair_pending()?);
    assert!(store.enabled_agent("antigravity").is_err());

    let today = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
    let nov_page = history::query_with_tz(&store, Granularity::Month, 1, Some("antigravity"), None, None, today, &tz)?;
    let b28 = nov_page.buckets.iter().find(|b| b.key == "2026-11-28").unwrap();
    assert_eq!((b28.verified_tokens, b28.legacy_steps, b28.legacy_tokens), (None, 1, Some(555)));
    let b29 = nov_page.buckets.iter().find(|b| b.key == "2026-11-29").unwrap();
    assert_eq!((b29.verified_tokens, b29.verified_steps, b29.incomplete_steps), (Some(420), 1, 1));
    let dec_page = history::query_with_tz(&store, Granularity::Day, 0, Some("antigravity"), None, None, today, &tz)?;
    assert_eq!(dec_page.summary.verified_tokens, None);

    for _ in 0..2 {
        let s = Store::open(&db_v3)?;
        assert!(!s.antigravity_repair_pending()?);
        let cnt: i64 = s.connect()?.query_row(
            "SELECT COUNT(*) FROM usage WHERE provider='antigravity'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(cnt, 3);
    }
    Ok(())
}

#[test]
fn p1_v2_disabled_partial_7d76bf1_original_and_equal_length_rewrite_stay_legacy() -> anyhow::Result<()> {
    use chrono::{FixedOffset, NaiveDate};
    let tz = FixedOffset::east_opt(8 * 3600).unwrap();

    // Test BOTH cases for 7d76bf1 partial 100 (Dec 1) overwriting Nov 29 300+20:
    // 1. Original unmodified log (reconstructed = 420, DB only saved 100 -> lacks evidence for 300+20)
    // 2. Equal-length in-place rewrite changing 300 -> 900 (reconstructed = 1020, identical DB/inode/len)
    for rewritten in [false, true] {
        let dir = tempdir()?;
        let db_v2 = dir.path().join("partial_v2.sqlite");
        let brain = dir.path().join("brain");
        let logs = brain.join("conv-rw/.system_generated/logs");
        fs::create_dir_all(&logs)?;
        let t1 = logs.join("transcript.jsonl");

        let l1_orig = json!({
            "step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE",
            "created_at": "2026-11-29T10:00:00+08:00",
            "input_tokens": 300, "output_tokens": 20
        })
        .to_string()
            + "\n";
        let l1_rewritten = json!({
            "step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE",
            "created_at": "2026-11-29T10:00:00+08:00",
            "input_tokens": 900, "output_tokens": 20
        })
        .to_string()
            + "\n";
        assert_eq!(l1_orig.len(), l1_rewritten.len());

        let l2 = json!({
            "step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE",
            "created_at": "2026-12-01T10:00:00+08:00",
            "cache_read_tokens": 100
        })
        .to_string()
            + "\n";

        fs::write(&t1, format!("{l1_orig}{l2}"))?;
        let fp_orig = test_file_id(&t1)?;
        let len_orig = l1_orig.len() + l2.len();

        {
            let con = rusqlite::Connection::open(&db_v2)?;
            con.execute_batch(
                "PRAGMA user_version=2;
                 CREATE TABLE settings(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
                 CREATE TABLE last_quota(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
                 CREATE TABLE usage(provider TEXT, session TEXT, response TEXT, at INTEGER NOT NULL, tokens INTEGER NOT NULL, at_ns INTEGER, complete INTEGER NOT NULL DEFAULT 1, input_tokens INTEGER, cache_read_tokens INTEGER, output_tokens INTEGER, legacy INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(provider,session,response));
                 CREATE INDEX usage_date ON usage(provider,at);
                 CREATE TABLE cursors(provider TEXT, path TEXT, fingerprint TEXT, pos INTEGER NOT NULL, PRIMARY KEY(provider,path));",
            )?;
            let settings = json!({
                "agents": [{"id": "antigravity", "name": "Antigravity", "status": "installed", "binary": null}],
                "enabled": [],
                "confirmed": true
            });
            con.execute("INSERT INTO settings VALUES(1, ?1)", [settings.to_string()])?;
            let dec1 = chrono::DateTime::parse_from_rfc3339("2026-12-01T10:00:00+08:00")?;
            con.execute(
                "INSERT INTO usage VALUES('antigravity','conv-rw','2',?1,100,?2,0,NULL,100,NULL,0)",
                rusqlite::params![dec1.timestamp(), dec1.timestamp_nanos_opt()],
            )?;
            con.execute(
                "INSERT INTO cursors VALUES('antigravity', ?1, ?2, ?3)",
                rusqlite::params![t1.to_string_lossy(), fp_orig, len_orig as i64],
            )?;
        }

        if rewritten {
            let mut f = fs::OpenOptions::new().write(true).truncate(true).open(&t1)?;
            f.write_all(format!("{l1_rewritten}{l2}").as_bytes())?;
            f.flush()?;
            assert_eq!(test_file_id(&t1)?, fp_orig);
            assert_eq!(t1.metadata()?.len() as usize, len_orig);
        }

        let store = Store::open(&db_v2)?;
        usage::repair_antigravity_history(&store, &brain)?;
        assert!(!store.antigravity_repair_pending()?);
        assert_eq!(store.antigravity_repair_version()?, 5);

        // Neither original 420 nor rewritten 1020 may enter verified_tokens without DB evidence of input/output!
        let con = store.connect()?;
        let rows: Vec<(String, i64, i64)> = {
            let mut stmt = con.prepare(
                "SELECT response, tokens, legacy FROM usage WHERE provider='antigravity' ORDER BY response",
            )?;
            let out = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            out
        };
        assert_eq!(rows, vec![("2".to_string(), 100, 1)]);

        let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let dec = history::query_with_tz(&store, Granularity::Day, 0, Some("antigravity"), None, None, today, &tz)?;
        assert_eq!(dec.summary.verified_tokens, None);
        assert_eq!((dec.summary.legacy_steps, dec.summary.legacy_tokens), (1, Some(100)));
    }
    Ok(())
}

#[test]
fn p2_mixed_7d76bf1_and_7b1ecd9_same_session_recovers_verified_step() -> anyhow::Result<()> {
    use chrono::{FixedOffset, NaiveDate};
    let tz = FixedOffset::east_opt(8 * 3600).unwrap();
    let dir = tempdir()?;
    let db_path = dir.path().join("mixed_v3.sqlite");
    let brain = dir.path().join("brain");
    let logs = brain.join("conv-mixed/.system_generated/logs");
    fs::create_dir_all(&logs)?;
    let t1 = logs.join("transcript.jsonl");

    // Same log file holds Step 1 (300+20 then 100) + Step 2 (300+20 then 100) + post-disable Step 3 (999)
    fs::write(
        &t1,
        [
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-11-29T09:00:00+08:00", "input_tokens": 300, "output_tokens": 20}),
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-12-01T09:00:00+08:00", "cache_read_tokens": 100}),
            json!({"step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-11-29T10:00:00+08:00", "input_tokens": 300, "output_tokens": 20}),
            json!({"step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-12-01T10:00:00+08:00", "cache_read_tokens": 100}),
            json!({"step_index": 3, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-12-02T10:00:00+08:00", "input_tokens": 900, "cache_read_tokens": 49, "output_tokens": 50}),
        ]
        .map(|v| v.to_string())
        .join("\n")
            + "\n",
    )?;

    // DB had Step 1 written by 7d76bf1 (Dec 1 partial 100), Step 2 written by 7b1ecd9 (Nov 29 complete 420), then 969f12a v3 cursorless.
    {
        let con = rusqlite::Connection::open(&db_path)?;
        con.execute_batch(
            "PRAGMA user_version=3;
             CREATE TABLE settings(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
             CREATE TABLE last_quota(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
             CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE usage(
                provider TEXT, session TEXT, response TEXT, at INTEGER NOT NULL, tokens INTEGER NOT NULL,
                at_ns INTEGER, complete INTEGER NOT NULL DEFAULT 1, input_tokens INTEGER,
                cache_read_tokens INTEGER, output_tokens INTEGER, legacy INTEGER NOT NULL DEFAULT 0,
                input_at_ns INTEGER, cache_read_at_ns INTEGER, output_at_ns INTEGER,
                PRIMARY KEY(provider,session,response)
             );
             CREATE INDEX usage_date ON usage(provider,at);
             CREATE TABLE cursors(provider TEXT, path TEXT, fingerprint TEXT, pos INTEGER NOT NULL, PRIMARY KEY(provider,path));",
        )?;
        let settings = json!({
            "agents": [{"id": "antigravity", "name": "Antigravity", "status": "installed", "binary": null}],
            "enabled": [],
            "confirmed": true
        });
        con.execute("INSERT INTO settings VALUES(1, ?1)", [settings.to_string()])?;
        con.execute("INSERT INTO meta VALUES('antigravity_repair_version', '2')", [])?;

        let dec1 = chrono::DateTime::parse_from_rfc3339("2026-12-01T09:00:00+08:00")?;
        let nov29 = chrono::DateTime::parse_from_rfc3339("2026-11-29T10:00:00+08:00")?;
        con.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,input_tokens,cache_read_tokens,output_tokens,legacy)
             VALUES('antigravity','conv-mixed','1',?1,100,?2,0,NULL,100,NULL,1)",
            rusqlite::params![dec1.timestamp(), dec1.timestamp_nanos_opt()],
        )?;
        con.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,input_tokens,cache_read_tokens,output_tokens,legacy)
             VALUES('antigravity','conv-mixed','2',?1,420,?2,1,300,100,20,1)",
            rusqlite::params![nov29.timestamp(), nov29.timestamp_nanos_opt()],
        )?;
    }

    let store = Store::open(&db_path)?;
    usage::repair_antigravity_history(&store, &brain)?;
    assert!(!store.antigravity_repair_pending()?);
    assert_eq!(store.antigravity_repair_version()?, 5);

    let con = store.connect()?;
    let rows: Vec<(String, i64, i64, i64)> = {
        let mut stmt = con.prepare(
            "SELECT response, tokens, complete, legacy FROM usage WHERE provider='antigravity' ORDER BY response",
        )?;
        let out = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        out
    };
    assert_eq!(rows, vec![("1".to_string(), 100, 0, 1), ("2".to_string(), 420, 1, 0)]);

    let today = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
    let nov = history::query_with_tz(&store, Granularity::Day, 3, Some("antigravity"), None, None, today, &tz)?;
    assert_eq!(nov.summary.verified_tokens, Some(420));
    let dec1 = history::query_with_tz(&store, Granularity::Day, 1, Some("antigravity"), None, None, today, &tz)?;
    assert_eq!((dec1.summary.verified_tokens, dec1.summary.legacy_tokens), (None, Some(100)));
    Ok(())
}

#[cfg(unix)]
#[test]
fn p2_all_unreadable_partial_readable_and_recovery_status() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("status.sqlite"))?;
    store.settings(false, || vec![agent("antigravity", "installed")])?;
    store.select(vec!["antigravity".into()])?;

    let brain = dir.path().join("brain");
    let logs_a = brain.join("conv-a/.system_generated/logs");
    fs::create_dir_all(&logs_a)?;
    let ta = logs_a.join("transcript.jsonl");
    let today_str = chrono::Local::now().date_naive().format("%Y-%m-%d").to_string();
    fs::write(
        &ta,
        format!(
            "{}\n",
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": format!("{today_str}T09:00:00+08:00"), "input_tokens": 60, "cache_read_tokens": 20, "output_tokens": 20})
        ),
    )?;

    // 1. All existing logs unreadable -> Monitor::update returns Err (never Ok(Active)!)
    let orig_a = fs::metadata(&ta)?.permissions();
    fs::set_permissions(&ta, fs::Permissions::from_mode(0o000))?;
    let mut mon = Monitor::default();
    let err_all = mon.update(&store, "antigravity", &brain).unwrap_err().to_string();
    assert!(err_all.contains("不可读"), "got: {err_all}");

    // 2. Add a second readable session Z -> status = Partial, today = 222, unreadable_files = 1, warning = Some(...)
    let logs_z = brain.join("conv-z/.system_generated/logs");
    fs::create_dir_all(&logs_z)?;
    let tz_file = logs_z.join("transcript.jsonl");
    fs::write(
        &tz_file,
        format!(
            "{}\n",
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": format!("{today_str}T10:00:00+08:00"), "input_tokens": 200, "cache_read_tokens": 12, "output_tokens": 10})
        ),
    )?;
    let u_partial = mon.update(&store, "antigravity", &brain)?;
    assert_eq!(u_partial.status, SourceStatus::Partial);
    assert_eq!(u_partial.today, Some(222));
    assert_eq!(u_partial.unreadable_files, 1);
    assert!(u_partial.warning.as_deref().is_some_and(|w| w.contains("不可读")));

    // Appending +50 to Z while A stays unreadable still collects Z cleanly and preserves Partial
    {
        let mut f = fs::OpenOptions::new().append(true).open(&tz_file)?;
        writeln!(
            f,
            "{}",
            json!({"step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": format!("{today_str}T11:00:00+08:00"), "input_tokens": 30, "cache_read_tokens": 10, "output_tokens": 10})
        )?;
    }
    let u_partial2 = mon.update(&store, "antigravity", &brain)?;
    assert_eq!(u_partial2.status, SourceStatus::Partial);
    assert_eq!(u_partial2.today, Some(272));

    // 3. Restore A permission -> catches up A (+100 = 372), clears warning, status = Active
    fs::set_permissions(&ta, orig_a)?;
    let u_active = mon.update(&store, "antigravity", &brain)?;
    assert_eq!(u_active.status, SourceStatus::Active);
    assert_eq!(u_active.today, Some(372));
    assert_eq!(u_active.unreadable_files, 0);
    assert!(u_active.warning.is_none());

    // 4. DB write error (e.g. read-only database file) propagates Err instead of being swallowed
    let db_path = dir.path().join("ro.sqlite");
    {
        let s_ro = Store::open(&db_path)?;
        s_ro.settings(false, || vec![agent("antigravity", "installed")])?;
        s_ro.select(vec!["antigravity".into()])?;
    }
    let ro_perms = fs::metadata(&db_path)?.permissions();
    fs::set_permissions(&db_path, fs::Permissions::from_mode(0o444))?;
    let s_ro = Store::open(&db_path)?;
    let db_err = Monitor::default().update(&s_ro, "antigravity", &brain);
    fs::set_permissions(&db_path, ro_perms)?;
    assert!(db_err.is_err(), "readonly sqlite must propagate write error");
    Ok(())
}

#[test]
fn history_single_period_views_exact_totals_paging_filter_and_cross_year() -> anyhow::Result<()> {
    use chrono::{FixedOffset, NaiveDate};
    let tz = FixedOffset::east_opt(8 * 3600).unwrap();
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("single_period.sqlite"))?;
    store.settings(false, || {
        vec![agent("codex", "installed"), agent("claude", "installed")]
    })?;
    store.select(vec!["codex".into(), "claude".into()])?;

    // Exact acceptance dataset:
    // 2026-09-28 = 10 (codex), 2026-11-01 = 30 (claude), 2026-11-23 = 50 (codex),
    // 2026-11-27 = 70 (codex), future 2026-11-28 = 90 (codex).
    for (prov, id, ts, tok) in [
        ("codex", "d_sep28", "2026-09-28T12:00:00+08:00", 10_i64),
        ("claude", "d_nov01", "2026-11-01T12:00:00+08:00", 30_i64),
        ("codex", "d_nov23", "2026-11-23T12:00:00+08:00", 50_i64),
        ("codex", "d_nov27", "2026-11-27T12:00:00+08:00", 70_i64),
        ("codex", "d_nov28_future", "2026-11-28T12:00:00+08:00", 90_i64),
    ] {
        let dt = chrono::DateTime::parse_from_rfc3339(ts)?;
        store.connect()?.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy)
             VALUES(?1,'s1',?2,?3,?4,?5,1,0)",
            rusqlite::params![prov, id, dt.timestamp(), tok, dt.timestamp_nanos_opt()],
        )?;
    }

    let today = NaiveDate::from_ymd_opt(2026, 11, 27).unwrap();

    // Default open on 2026-11-27:
    let day0 = history::query_with_tz(&store, Granularity::Day, 0, None, None, None, today, &tz)?;
    assert_eq!((day0.range_start.as_str(), day0.range_end.as_str(), day0.summary.verified_tokens), ("2026-11-27", "2026-11-27", Some(70)));
    assert!(day0.has_older && !day0.has_newer && day0.is_current);

    let week0 = history::query_with_tz(&store, Granularity::Week, 0, None, None, None, today, &tz)?;
    assert_eq!((week0.range_start.as_str(), week0.range_end.as_str(), week0.summary.verified_tokens), ("2026-11-23", "2026-11-27", Some(120)));
    assert!(week0.has_older && !week0.has_newer && week0.is_current);

    let month0 = history::query_with_tz(&store, Granularity::Month, 0, None, None, None, today, &tz)?;
    assert_eq!((month0.range_start.as_str(), month0.range_end.as_str(), month0.summary.verified_tokens), ("2026-11-01", "2026-11-27", Some(150)));
    assert!(month0.has_older && !month0.has_newer && month0.is_current);

    let year0 = history::query_with_tz(&store, Granularity::Year, 0, None, None, None, today, &tz)?;
    assert_eq!((year0.range_start.as_str(), year0.range_end.as_str(), year0.summary.verified_tokens), ("2026-01-01", "2026-11-27", Some(160)));
    assert_eq!(year0.earliest_date.as_deref(), Some("2026-09-28"));
    assert!(!year0.has_older && !year0.has_newer && year0.is_current);

    // Clicking "older" once in each view:
    let day1 = history::query_with_tz(&store, Granularity::Day, 1, None, None, None, today, &tz)?;
    assert_eq!((day1.range_start.as_str(), day1.range_end.as_str(), day1.summary.verified_tokens), ("2026-11-26", "2026-11-26", None));
    assert!(day1.has_older && day1.has_newer && !day1.is_current);

    let week1 = history::query_with_tz(&store, Granularity::Week, 1, None, None, None, today, &tz)?;
    assert_eq!((week1.range_start.as_str(), week1.range_end.as_str(), week1.summary.verified_tokens), ("2026-11-16", "2026-11-22", None));
    assert!(week1.has_older && week1.has_newer);

    let month1 = history::query_with_tz(&store, Granularity::Month, 1, None, None, None, today, &tz)?;
    assert_eq!((month1.range_start.as_str(), month1.range_end.as_str(), month1.summary.verified_tokens), ("2026-10-01", "2026-10-31", None));
    // Empty October still allows paging back to September (earliest = 2026-09-28).
    assert!(month1.has_older && month1.has_newer);
    let month2 = history::query_with_tz(&store, Granularity::Month, 2, None, None, None, today, &tz)?;
    assert_eq!((month2.range_start.as_str(), month2.range_end.as_str(), month2.summary.verified_tokens), ("2026-09-01", "2026-09-30", Some(10)));
    assert!(!month2.has_older && month2.has_newer);

    // Provider filter: Claude only has Nov 01 (30), earliest_date = 2026-11-01, Month offset=0 has has_older = false.
    let claude_month = history::query_with_tz(&store, Granularity::Month, 0, Some("claude"), None, None, today, &tz)?;
    assert_eq!(claude_month.summary.verified_tokens, Some(30));
    assert_eq!(claude_month.earliest_date.as_deref(), Some("2026-11-01"));
    assert!(!claude_month.has_older);

    // Add 2025-12-31 record -> Year enables "上一年度" and shows full 2025-01-01..2025-12-31
    let y25 = chrono::DateTime::parse_from_rfc3339("2025-12-31T23:59:59+08:00")?;
    store.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy)
         VALUES('codex','s1','y25',?1,?2,?3,1,0)",
        rusqlite::params![y25.timestamp(), 40_i64, y25.timestamp_nanos_opt()],
    )?;
    let year0_b = history::query_with_tz(&store, Granularity::Year, 0, None, None, None, today, &tz)?;
    assert!(year0_b.has_older);
    let year1 = history::query_with_tz(&store, Granularity::Year, 1, None, None, None, today, &tz)?;
    assert_eq!((year1.range_start.as_str(), year1.range_end.as_str(), year1.summary.verified_tokens), ("2025-01-01", "2025-12-31", Some(40)));
    assert!(!year1.has_older && year1.has_newer && !year1.is_current);
    Ok(())
}

#[test]
fn p1_v3_cursorless_reenable_keeps_unverified_legacy_and_imports_new_steps() -> anyhow::Result<()> {
    use chrono::{FixedOffset, NaiveDate};
    use std::io::Write;
    let tz = FixedOffset::east_opt(8 * 3600).unwrap();

    for rewritten in [false, true] {
        let dir = tempdir()?;
        let db_v3 = dir.path().join("cursorless_v3.sqlite");
        let brain = dir.path().join("brain");
        let logs = brain.join("conv-reenable/.system_generated/logs");
        fs::create_dir_all(&logs)?;
        let t1 = logs.join("transcript.jsonl");

        let l1 = json!({
            "step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE",
            "created_at": "2026-11-29T10:00:00+08:00",
            "input_tokens": if rewritten { 900 } else { 300 },
            "output_tokens": 20
        });
        let l2 = json!({
            "step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE",
            "created_at": "2026-12-01T10:00:00+08:00",
            "cache_read_tokens": 100
        });
        let raw_orig = format!("{}\n{}\n", l1.to_string().replace("900", "300"), l2);
        let raw = format!("{l1}\n{l2}\n");
        if rewritten {
            assert_eq!(raw.len(), raw_orig.len());
        }
        fs::write(&t1, &raw)?;

        // Seed cursorless v3 DB left after 7d76bf1 (Dec 1 partial 100) + 969f12a (legacy=1, no cursors).
        {
            let con = rusqlite::Connection::open(&db_v3)?;
            con.execute_batch(
                "PRAGMA user_version=3;
                 CREATE TABLE settings(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
                 CREATE TABLE last_quota(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
                 CREATE TABLE usage(provider TEXT, session TEXT, response TEXT, at INTEGER NOT NULL, tokens INTEGER NOT NULL, at_ns INTEGER, complete INTEGER NOT NULL DEFAULT 1, input_tokens INTEGER, cache_read_tokens INTEGER, output_tokens INTEGER, legacy INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(provider,session,response));
                 CREATE INDEX usage_date ON usage(provider,at);
                 CREATE TABLE cursors(provider TEXT, path TEXT, fingerprint TEXT, pos INTEGER NOT NULL, PRIMARY KEY(provider,path));",
            )?;
            let settings = json!({
                "agents": [{"id": "antigravity", "name": "Antigravity", "status": "installed", "binary": null}],
                "enabled": [],
                "confirmed": true
            });
            con.execute("INSERT INTO settings VALUES(1, ?1)", [settings.to_string()])?;
            let dec01 = chrono::DateTime::parse_from_rfc3339("2026-12-01T10:00:00+08:00")?;
            con.execute(
                "INSERT INTO usage VALUES('antigravity','conv-reenable','2',?1,100,?2,0,NULL,100,NULL,1)",
                rusqlite::params![dec01.timestamp(), dec01.timestamp_nanos_opt()],
            )?;
        }

        // Upgrade & repair while disabled -> Step 2 must remain unverified legacy=1 (tokens=100, complete=0).
        let store = Store::open(&db_v3)?;
        usage::repair_antigravity_history(&store, &brain)?;
        let row_dump = |s: &Store| -> anyhow::Result<Vec<(String, i64, i64, i64)>> {
            let con = s.connect()?;
            let mut stmt = con.prepare(
                "SELECT response, tokens, complete, legacy FROM usage WHERE provider='antigravity' ORDER BY response",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        };
        assert_eq!(row_dump(&store)?, vec![("2".into(), 100, 0, 1)]);

        // Re-enable Antigravity without appending any logs; run same Monitor x2 and fresh Monitor + reopened Store.
        store.select(vec!["antigravity".into()])?;
        let mut mon = Monitor::default();
        mon.update(&store, "antigravity", &brain)?;
        assert_eq!(row_dump(&store)?, vec![("2".into(), 100, 0, 1)]);
        mon.update(&store, "antigravity", &brain)?;
        assert_eq!(row_dump(&store)?, vec![("2".into(), 100, 0, 1)]);

        let store_reopen = Store::open(&db_v3)?;
        Monitor::default().update(&store_reopen, "antigravity", &brain)?;
        assert_eq!(row_dump(&store_reopen)?, vec![("2".into(), 100, 0, 1)]);

        // Append genuine new Step 3 (500 tokens on Dec 2): Step 2 remains legacy 100 while Step 3 is imported once.
        {
            let mut f = fs::OpenOptions::new().append(true).open(&t1)?;
            writeln!(
                f,
                "{}",
                json!({
                    "step_index": 3, "type": "PLANNER_RESPONSE", "status": "DONE",
                    "created_at": "2026-12-02T10:00:00+08:00",
                    "input_tokens": 400, "cache_read_tokens": 50, "output_tokens": 50
                })
            )?;
        }
        mon.update(&store_reopen, "antigravity", &brain)?;
        mon.update(&store_reopen, "antigravity", &brain)?;
        assert_eq!(
            row_dump(&store_reopen)?,
            vec![("2".into(), 100, 0, 1), ("3".into(), 500, 1, 0)]
        );
        let today = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
        let dec = history::query_with_tz(&store_reopen, Granularity::Month, 0, Some("antigravity"), None, None, today, &tz)?;
        assert_eq!(dec.summary.verified_tokens, Some(500));
        assert_eq!(dec.summary.legacy_tokens, Some(100));
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn p2_revoke_permission_after_eof_fails_partial_and_recovers_without_reread() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("revoke_eof.sqlite"))?;
    store.settings(false, || vec![agent("antigravity", "installed")])?;
    store.select(vec!["antigravity".into()])?;

    let brain = dir.path().join("brain");
    let logs1 = brain.join("conv-one/.system_generated/logs");
    let logs2 = brain.join("conv-two/.system_generated/logs");
    fs::create_dir_all(&logs1)?;
    let t1 = logs1.join("transcript.jsonl");
    let today = chrono::Local::now().date_naive().format("%Y-%m-%d").to_string();
    fs::write(
        &t1,
        format!(
            "{}\n",
            json!({
                "step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE",
                "created_at": format!("{today}T09:00:00+08:00"),
                "input_tokens": 300, "cache_read_tokens": 100, "output_tokens": 20
            })
        ),
    )?;

    // 1. Read unique transcript to EOF -> Active (420).
    let mut mon = Monitor::default();
    let u0 = mon.update(&store, "antigravity", &brain)?;
    assert_eq!(u0.status, SourceStatus::Active);
    assert_eq!(u0.today, Some(420));

    // 2. Revoke permission AFTER EOF with no append -> existing Monitor AND fresh Monitor both fail!
    let orig_perm = fs::metadata(&t1)?.permissions();
    fs::set_permissions(&t1, fs::Permissions::from_mode(0o000))?;
    assert!(mon.update(&store, "antigravity", &brain).is_err());
    assert!(mon.update(&store, "antigravity", &brain).is_err());
    assert!(Monitor::default().update(&store, "antigravity", &brain).is_err());

    // 3. Restore permission -> back to Active with same 420 and still 1 row.
    fs::set_permissions(&t1, orig_perm.clone())?;
    let u_rec = mon.update(&store, "antigravity", &brain)?;
    assert_eq!(u_rec.status, SourceStatus::Active);
    assert_eq!(u_rec.today, Some(420));
    assert_eq!(u_rec.unreadable_files, 0);

    // 4. Add second transcript -> total 600, then revoke only t1 after EOF -> Partial (unreadable=1, today=600).
    fs::create_dir_all(&logs2)?;
    let t2 = logs2.join("transcript.jsonl");
    fs::write(
        &t2,
        format!(
            "{}\n",
            json!({
                "step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE",
                "created_at": format!("{today}T10:00:00+08:00"),
                "input_tokens": 100, "cache_read_tokens": 50, "output_tokens": 30
            })
        ),
    )?;
    let u_both = mon.update(&store, "antigravity", &brain)?;
    assert_eq!(u_both.status, SourceStatus::Active);
    assert_eq!(u_both.today, Some(600));

    fs::set_permissions(&t1, fs::Permissions::from_mode(0o000))?;
    let u_part1 = mon.update(&store, "antigravity", &brain)?;
    assert_eq!(u_part1.status, SourceStatus::Partial);
    assert_eq!(u_part1.unreadable_files, 1);
    assert!(u_part1.warning.is_some());
    assert_eq!(u_part1.today, Some(600));

    let u_part_fresh = Monitor::default().update(&store, "antigravity", &brain)?;
    assert_eq!(u_part_fresh.status, SourceStatus::Partial);
    assert_eq!(u_part_fresh.unreadable_files, 1);

    // 5. Restore permission on t1 -> returns Active with 600 and exactly 2 rows (no duplicates).
    fs::set_permissions(&t1, orig_perm)?;
    let u_final = mon.update(&store, "antigravity", &brain)?;
    assert_eq!(u_final.status, SourceStatus::Active);
    assert_eq!(u_final.unreadable_files, 0);
    assert_eq!(u_final.warning, None);
    assert_eq!(u_final.today, Some(600));
    let rows: i64 = store
        .connect()?
        .query_row("SELECT COUNT(*) FROM usage WHERE provider='antigravity'", [], |r| r.get(0))?;
    assert_eq!(rows, 2);
    Ok(())
}

#[test]
fn v5_to_v6_migrates_legacy_codex_quota_and_isolates_per_platform_and_account() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let db_path = dir.path().join("quota_v5.sqlite");
    {
        let con = rusqlite::Connection::open(&db_path)?;
        con.execute_batch(
            "PRAGMA user_version=5;
             CREATE TABLE settings(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
             CREATE TABLE last_quota(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
             CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE usage(provider TEXT, session TEXT, response TEXT, at INTEGER NOT NULL, tokens INTEGER NOT NULL, at_ns INTEGER, complete INTEGER NOT NULL DEFAULT 1, input_tokens INTEGER, cache_read_tokens INTEGER, output_tokens INTEGER, legacy INTEGER NOT NULL DEFAULT 0, input_at_ns INTEGER, cache_read_at_ns INTEGER, output_at_ns INTEGER, PRIMARY KEY(provider,session,response));
             CREATE INDEX usage_date ON usage(provider,at);
             CREATE TABLE cursors(provider TEXT, path TEXT, fingerprint TEXT, pos INTEGER NOT NULL, PRIMARY KEY(provider,path));
             CREATE TABLE antigravity_repair_tasks(kind TEXT NOT NULL, target TEXT PRIMARY KEY, fingerprint TEXT, max_pos INTEGER, done INTEGER NOT NULL DEFAULT 0);",
        )?;
        let settings = json!({
            "agents": [
                {"id": "codex", "name": "OpenAI Codex", "status": "installed", "binary": null},
                {"id": "antigravity", "name": "Antigravity", "status": "installed", "binary": null},
                {"id": "claude", "name": "Claude Code", "status": "data", "binary": null}
            ],
            "enabled": ["codex", "antigravity"],
            "confirmed": true
        });
        con.execute("INSERT INTO settings VALUES(1, ?1)", [settings.to_string()])?;
        con.execute("INSERT INTO meta VALUES('antigravity_repair_version', '5')", [])?;
        let legacy_codex_quota = json!({
            "account": "c***@example.com",
            "plan": "plus",
            "checked_at": 1795800000,
            "windows": [{"pool": "codex", "minutes": 10080, "used": 18.0, "reset": 1796200000}]
        });
        con.execute("INSERT INTO last_quota VALUES(1, ?1)", [legacy_codex_quota.to_string()])?;
        let now_ts = chrono::Utc::now().timestamp();
        con.execute(
            "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy) VALUES('claude','s1','m1',?1,333,?2,1,0)",
            rusqlite::params![now_ts, now_ts * 1_000_000_000],
        )?;
    }

    let store = Store::open(&db_path)?;
    assert!(!store.antigravity_repair_pending()?);
    let migrated_codex = store.cached_quota_for("codex", None)?.expect("migrated codex snapshot");
    assert_eq!(migrated_codex.provider, "codex");
    assert_eq!(migrated_codex.source, "Codex CLI app-server");
    assert_eq!(migrated_codex.account, "c***@example.com");
    assert_eq!(migrated_codex.windows[0].remaining_percent, Some(82.0));
    assert!(store.cached_quota_for("antigravity", None)?.is_none());

    // Save two separate Antigravity account snapshots -> Codex & both accounts stay isolated.
    let ag1 = quota::Quota {
        provider: "antigravity".into(),
        account_id: quota::stable_account_id("antigravity", "alice@example.com"),
        account: "a***@example.com".into(),
        plan: Some("Pro".into()),
        checked_at: 1795900000,
        source: "Antigravity CLI statusLine".into(),
        source_kind: "local_snapshot".into(),
        ai_credits: None,
        balance_available: None,
        balances: Vec::new(),
        windows: vec![quota::Window {
            pool: "gemini-shared".into(),
            minutes: Some(300),
            used: 20.0,
            reset: Some(1795918000),
            label: Some("Gemini Shared".into()),
            models: vec!["Gemini 4 Neon".into(), "Gemini 4 Carbon".into()],
            remaining_percent: Some(80.0),
            remaining_amount: None,
            unit: None,
            disabled: false,
        }],
    };
    let ag2 = quota::Quota {
        account_id: quota::stable_account_id("antigravity", "bob@example.com"),
        account: "b***@example.com".into(),
        checked_at: 1795900500,
        plan: Some("Ultra".into()),
        ..ag1.clone()
    };
    store.save_quota_for("antigravity", &ag1)?;
    store.save_quota_for("antigravity", &ag2)?;

    let reopened = Store::open(&db_path)?;
    assert_eq!(reopened.cached_quota_for("codex", None)?.unwrap().account, "c***@example.com");
    assert_eq!(reopened.list_quota_snapshots("antigravity")?.len(), 2);
    assert_eq!(reopened.cached_quota_for("antigravity", ag1.account_id.as_deref())?.unwrap().plan.as_deref(), Some("Pro"));
    assert_eq!(reopened.cached_quota_for("antigravity", ag2.account_id.as_deref())?.unwrap().plan.as_deref(), Some("Ultra"));

    // History-only disabled platform returns read-only saved_totals without enabling.
    assert!(reopened.enabled_agent("claude").is_err());
    let claude_saved = usage::saved_totals(&reopened, "claude")?;
    assert_eq!(claude_saved.today, Some(333));
    Ok(())
}

#[test]
fn antigravity_statusline_parses_pools_models_amounts_resets_and_separates_context_credits() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let snap_path = dir.path().join("statusline.json");
    let captured = chrono::DateTime::parse_from_rfc3339("2026-11-27T12:00:00Z")?;
    let reset_iso = "2026-11-27T17:00:00Z";
    let expected_reset = chrono::DateTime::parse_from_rfc3339(reset_iso)?.timestamp();

    let payload = json!({
        "product": "antigravity",
        "email": "alice@example.com",
        "plan_tier": "Pro",
        "captured_at": "2026-11-27T12:00:00Z",
        "context_window": {
            "remaining_percentage": 85.76,
            "used_percentage": 14.24
        },
        "cost": {
            "total_usd": 0.42
        },
        "ai_credits": {
            "remaining_amount": 42,
            "unit": "Credits"
        },
        "quota": {
            "gemini-4-neon": {
                "pool_id": "gemini-shared",
                "display_name": "Gemini 模型共用配额",
                "model": "Gemini 4 Neon",
                "remaining_fraction": 0.85,
                "reset_time": reset_iso
            },
            "gemini-4-carbon": {
                "pool_id": "gemini-shared",
                "model": "Gemini 4 Carbon",
                "remaining_fraction": 0.85,
                "reset_time": reset_iso
            },
            "partner-credits": {
                "label": "Partner Quota",
                "remaining_amount": 120,
                "unit": "次",
                "reset_in_seconds": 3600
            },
            "legacy-pool": {
                "remaining_fraction": 0.0,
                "reset_time": "1970-01-01T00:00:00Z",
                "reset_in_seconds": 0,
                "disabled": true
            }
        }
    });
    fs::write(&snap_path, payload.to_string())?;

    let q1 = quota::read_antigravity_statusline(&snap_path)?;
    assert_eq!(q1.provider, "antigravity");
    assert_eq!(q1.source, "Antigravity CLI statusLine");
    assert_eq!(q1.account, "a***@example.com");
    assert_eq!(q1.plan.as_deref(), Some("Pro"));
    assert_eq!(q1.checked_at, captured.timestamp());
    assert_eq!(q1.ai_credits, Some(quota::CreditBalance { amount: 42.0, unit: Some("Credits".into()) }));
    // Shared gemini-4-neon + gemini-4-carbon collapse into one pool, + partner-credits + legacy-pool = 3 rows;
    // context_window & cost never enter windows.
    assert_eq!(q1.windows.len(), 3);

    let shared = q1.windows.iter().find(|w| w.pool == "gemini-shared").unwrap();
    assert_eq!(shared.label.as_deref(), Some("Gemini 模型共用配额"));
    assert_eq!(shared.remaining_percent, Some(85.0));
    assert_eq!(shared.reset, Some(expected_reset));
    assert_eq!(shared.models, vec!["Gemini 4 Carbon", "Gemini 4 Neon"]);

    let amount_only = q1.windows.iter().find(|w| w.pool == "partner-credits").unwrap();
    assert_eq!(amount_only.remaining_percent, None);
    assert_eq!(amount_only.remaining_amount, Some(120.0));
    assert_eq!(amount_only.unit.as_deref(), Some("次"));
    assert_eq!(amount_only.reset, Some(captured.timestamp() + 3600));

    let disabled_w = q1.windows.iter().find(|w| w.pool == "legacy-pool").unwrap();
    assert!(disabled_w.disabled);
    assert_eq!(disabled_w.remaining_percent, Some(0.0));
    assert_eq!(disabled_w.reset, None);

    // Re-reading an unchanged file preserves exact checked_at (used to detect fresh=false without bumping time).
    let q2 = quota::read_antigravity_statusline(&snap_path)?;
    assert_eq!(q1, q2);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn same_initial_domain_accounts_stay_isolated_across_codex_and_antigravity_restart() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir()?;
    let db_path = dir.path().join("accounts.sqlite");

    // Seed legacy unrecoverable snapshot ("a***@example.com", no account_id) in v5 DB first.
    {
        let con = rusqlite::Connection::open(&db_path)?;
        con.execute_batch(
            "PRAGMA user_version=5;
             CREATE TABLE settings(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
             CREATE TABLE last_quota(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
             CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE usage(provider TEXT, session TEXT, response TEXT, at INTEGER NOT NULL, tokens INTEGER NOT NULL, at_ns INTEGER, complete INTEGER NOT NULL DEFAULT 1, input_tokens INTEGER, cache_read_tokens INTEGER, output_tokens INTEGER, legacy INTEGER NOT NULL DEFAULT 0, input_at_ns INTEGER, cache_read_at_ns INTEGER, output_at_ns INTEGER, PRIMARY KEY(provider,session,response));
             CREATE INDEX usage_date ON usage(provider,at);
             CREATE TABLE cursors(provider TEXT, path TEXT, fingerprint TEXT, pos INTEGER NOT NULL, PRIMARY KEY(provider,path));
             CREATE TABLE antigravity_repair_tasks(kind TEXT NOT NULL, target TEXT PRIMARY KEY, fingerprint TEXT, max_pos INTEGER, done INTEGER NOT NULL DEFAULT 0);",
        )?;
        let settings = json!({
            "agents": [
                {"id": "codex", "name": "OpenAI Codex", "status": "installed", "binary": null},
                {"id": "antigravity", "name": "Antigravity", "status": "installed", "binary": null}
            ],
            "enabled": ["codex", "antigravity"],
            "confirmed": true
        });
        con.execute("INSERT INTO settings VALUES(1, ?1)", [settings.to_string()])?;
        con.execute("INSERT INTO meta VALUES('antigravity_repair_version', '5')", [])?;
        let legacy_codex = json!({
            "account": "a***@example.com",
            "plan": "free",
            "checked_at": 1795000000,
            "windows": [{"pool": "codex", "minutes": 10080, "used": 50.0, "reset": 1795500000}]
        });
        con.execute("INSERT INTO last_quota VALUES(1, ?1)", [legacy_codex.to_string()])?;
    }

    // Build mock Codex CLI that serves alice@example.com or adam@example.com via env var.
    let bin = dir.path().join("codex-multi");
    fs::write(
        &bin,
        r#"#!/usr/bin/env python3
import json, os, sys
email = os.environ["MOCK_EMAIL"]
used = float(os.environ["MOCK_USED"])
plan = os.environ["MOCK_PLAN"]
for line in sys.stdin:
    msg = json.loads(line)
    if msg["method"] == "initialized": continue
    if msg["method"] == "initialize": result = {}
    elif msg["method"] == "account/read":
        result = {"account": {"type": "chatgpt", "email": email, "planType": plan}}
    elif msg["method"] == "account/rateLimits/read":
        result = {"rateLimitsByLimitId": {"codex": {"primary": {"windowDurationMins": 10080, "usedPercent": used, "resetsAt": 1796000000}, "secondary": None}}}
    else: sys.exit(1)
    print(json.dumps({"id": msg["id"], "result": result}), flush=True)
"#,
    )?;
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700))?;

    let store = Store::open(&db_path)?;

    // Save alice@example.com & adam@example.com on Codex (both mask to "a***@example.com").
    std::env::set_var("MOCK_EMAIL", "alice@example.com");
    std::env::set_var("MOCK_USED", "10");
    std::env::set_var("MOCK_PLAN", "plus");
    let c_alice = quota::query(&bin).await?;
    std::env::set_var("MOCK_EMAIL", "adam@example.com");
    std::env::set_var("MOCK_USED", "40");
    std::env::set_var("MOCK_PLAN", "pro");
    let c_adam = quota::query(&bin).await?;

    assert_eq!(c_alice.account, "a***@example.com");
    assert_eq!(c_adam.account, "a***@example.com");
    assert_ne!(c_alice.account_id, c_adam.account_id);
    assert!(c_alice.account_id.is_some() && c_adam.account_id.is_some());
    store.save_quota_for("codex", &c_alice)?;
    store.save_quota_for("codex", &c_adam)?;

    // Save alice@example.com & adam@example.com on Antigravity via statusLine JSON.
    let ag_alice = quota::parse_antigravity_statusline_value(
        &json!({
            "product": "antigravity",
            "email": "alice@example.com",
            "plan_tier": "Pro",
            "captured_at": 1795900100,
            "quota": {"gemini-5h": {"remaining_fraction": 0.90}}
        }),
        1795900100,
    )?;
    let ag_adam = quota::parse_antigravity_statusline_value(
        &json!({
            "product": "antigravity",
            "email": "adam@example.com",
            "plan_tier": "Ultra",
            "captured_at": 1795900200,
            "quota": {"gemini-5h": {"remaining_fraction": 0.35}}
        }),
        1795900200,
    )?;
    assert_eq!(ag_alice.account, "a***@example.com");
    assert_eq!(ag_adam.account, "a***@example.com");
    assert_ne!(ag_alice.account_id, ag_adam.account_id);
    store.save_quota_for("antigravity", &ag_alice)?;
    store.save_quota_for("antigravity", &ag_adam)?;

    // Reopen Store (restart): legacy unrecoverable Codex row + alice + adam = 3 Codex rows, and 2 Antigravity rows!
    let reopened = Store::open(&db_path)?;
    let codex_all = reopened.list_quota_snapshots("codex")?;
    assert_eq!(codex_all.len(), 3, "legacy + alice + adam must all stay preserved");
    let got_c_alice = reopened.cached_quota_for("codex", c_alice.account_id.as_deref())?.unwrap();
    let got_c_adam = reopened.cached_quota_for("codex", c_adam.account_id.as_deref())?.unwrap();
    let got_c_legacy = reopened.cached_quota_for("codex", Some("a***@example.com"))?.unwrap();
    assert_eq!((got_c_alice.plan.as_deref(), got_c_alice.windows[0].remaining_percent), (Some("plus"), Some(90.0)));
    assert_eq!((got_c_adam.plan.as_deref(), got_c_adam.windows[0].remaining_percent), (Some("pro"), Some(60.0)));
    assert_eq!((got_c_legacy.plan.as_deref(), got_c_legacy.windows[0].remaining_percent), (Some("free"), Some(50.0)));

    let ag_all = reopened.list_quota_snapshots("antigravity")?;
    assert_eq!(ag_all.len(), 2, "alice and adam on Antigravity must stay separate");
    let got_a_alice = reopened.cached_quota_for("antigravity", ag_alice.account_id.as_deref())?.unwrap();
    let got_a_adam = reopened.cached_quota_for("antigravity", ag_adam.account_id.as_deref())?.unwrap();
    assert_eq!((got_a_alice.plan.as_deref(), got_a_alice.windows[0].remaining_percent), (Some("Pro"), Some(90.0)));
    assert_eq!((got_a_adam.plan.as_deref(), got_a_adam.windows[0].remaining_percent), (Some("Ultra"), Some(35.0)));
    Ok(())
}

#[test]
fn disabled_only_bucket_stays_none_and_older_or_empty_snapshot_cannot_overwrite_newer() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("merge_guards.sqlite"))?;
    store.settings(false, || vec![agent("antigravity", "installed")])?;
    store.select(vec!["antigravity".into()])?;

    // 0. First-ever anonymous empty `{}` snapshot must not insert a phantom row and returns None with guidance.
    let first_empty = quota::parse_antigravity_statusline_value(&json!({}), 150)?;
    let (eff0, upd0, note0) = store.merge_quota_for("antigravity", &first_empty)?;
    assert!(!upd0 && eff0.is_none());
    assert_eq!(note0.as_deref(), Some("暂无有效额度快照"));
    assert!(store.cached_quota_for("antigravity", None)?.is_none());
    assert!(store.list_quota_snapshots("antigravity")?.is_empty());

    // 1. Disabled-only & reset-only buckets must remain remaining_percent = None after parse, save, and reload.
    let parsed_disabled = quota::parse_antigravity_statusline_value(
        &json!({
            "product": "antigravity",
            "email": "alice@example.com",
            "plan_tier": "Pro",
            "captured_at": 200,
            "quota": {
                "disabled-only": {"disabled": true},
                "reset-only": {"reset_time": "2026-11-27T18:00:00Z"},
                "amount-only": {"remaining_amount": 75, "unit": "次"}
            }
        }),
        200,
    )?;
    assert_eq!(parsed_disabled.source_kind, "local_snapshot");
    let (saved, updated, _) = store.merge_quota_for("antigravity", &parsed_disabled)?;
    let saved = saved.expect("valid snapshot must be stored");
    assert!(updated);
    let reloaded = store
        .cached_quota_for("antigravity", saved.account_id.as_deref())?
        .unwrap();
    let d_w = reloaded.windows.iter().find(|w| w.pool == "disabled-only").unwrap();
    assert!(d_w.disabled && d_w.remaining_percent.is_none() && d_w.remaining_amount.is_none());
    let r_w = reloaded.windows.iter().find(|w| w.pool == "reset-only").unwrap();
    assert!(r_w.remaining_percent.is_none() && r_w.reset.is_some());
    let a_w = reloaded.windows.iter().find(|w| w.pool == "amount-only").unwrap();
    assert!(a_w.remaining_percent.is_none() && a_w.remaining_amount == Some(75.0) && a_w.unit.as_deref() == Some("次"));

    // 1b. AI Credits-only snapshot (no quota windows) is still valid effective data.
    let credits_only = quota::parse_antigravity_statusline_value(
        &json!({
            "product": "antigravity",
            "email": "credits@example.com",
            "captured_at": 250,
            "ai_credits": {"remaining": 42, "unit": "Credits"}
        }),
        250,
    )?;
    let (eff_c, upd_c, _) = store.merge_quota_for("antigravity", &credits_only)?;
    let eff_c = eff_c.expect("ai_credits-only snapshot must be stored");
    assert!(upd_c && eff_c.ai_credits.is_some() && eff_c.windows.is_empty());

    // 2. Save t=300 with 37%, then try importing older t=100 (95%), same-account empty t=400,
    //    AND anonymous `{}` (no email, no quota, no ai_credits) at t=400 -> must keep t=300 (37%) across refresh & reopen!
    let newer = quota::parse_antigravity_statusline_value(
        &json!({
            "product": "antigravity",
            "email": "alice@example.com",
            "captured_at": 300,
            "quota": {"gemini-5h": {"remaining_fraction": 0.37}}
        }),
        300,
    )?;
    let (eff1, upd1, _) = store.merge_quota_for("antigravity", &newer)?;
    let eff1 = eff1.unwrap();
    assert!(upd1 && eff1.checked_at == 300 && eff1.windows[0].remaining_percent == Some(37.0));

    let older = quota::parse_antigravity_statusline_value(
        &json!({
            "product": "antigravity",
            "email": "alice@example.com",
            "captured_at": 100,
            "quota": {"gemini-5h": {"remaining_fraction": 0.95}}
        }),
        100,
    )?;
    let (eff2, upd2, note2) = store.merge_quota_for("antigravity", &older)?;
    let eff2 = eff2.unwrap();
    assert!(!upd2 && note2.is_some());
    assert_eq!(eff2.checked_at, 300);
    assert_eq!(eff2.windows[0].remaining_percent, Some(37.0));

    let empty_newer = quota::parse_antigravity_statusline_value(
        &json!({
            "product": "antigravity",
            "email": "alice@example.com",
            "captured_at": 400,
            "quota": {}
        }),
        400,
    )?;
    let (eff3, upd3, note3) = store.merge_quota_for("antigravity", &empty_newer)?;
    let eff3 = eff3.unwrap();
    assert!(!upd3 && note3.is_some());
    assert_eq!(eff3.checked_at, 300);
    assert_eq!(eff3.windows[0].remaining_percent, Some(37.0));

    let anon_empty = quota::parse_antigravity_statusline_value(&json!({}), 400)?;
    assert_eq!(anon_empty.account, "未提供账号");
    let (eff4, upd4, note4) = store.merge_quota_for("antigravity", &anon_empty)?;
    let eff4 = eff4.unwrap();
    assert!(!upd4 && note4.is_some());
    assert_eq!(eff4.checked_at, 300);
    assert_eq!(eff4.account, "a***@example.com");
    assert_eq!(eff4.windows[0].remaining_percent, Some(37.0));

    // Confirm anonymous `{}` did NOT insert a phantom row in quota_snapshots.
    let raw_rows: i64 = store.connect()?.query_row(
        "SELECT COUNT(*) FROM quota_snapshots WHERE provider='antigravity'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(raw_rows, 2, "only alice and credits@example.com rows should exist");

    // Reopen DB -> default cached_quota_for("antigravity", None) STILL returns alice 37% (t=300)!
    let reopened = Store::open(&dir.path().join("merge_guards.sqlite"))?;
    let persisted = reopened.cached_quota_for("antigravity", None)?.unwrap();
    assert_eq!(persisted.checked_at, 300);
    assert_eq!(persisted.account, "a***@example.com");
    assert_eq!(persisted.windows[0].remaining_percent, Some(37.0));

    // 3. Even if a pre-existing empty row (t=999) already sits in SQLite from an older build,
    //    cached_quota_for and list_quota_snapshots skip it and surface valid 37% (t=300).
    let phantom = serde_json::to_string(&anon_empty)?;
    reopened.connect()?.execute(
        "INSERT OR REPLACE INTO quota_snapshots(provider, account_key, checked_at, updated_at, data)
         VALUES('antigravity', '未提供账号', 999, 999, ?1)",
        [phantom],
    )?;
    let reopened2 = Store::open(&dir.path().join("merge_guards.sqlite"))?;
    let resilient = reopened2.cached_quota_for("antigravity", None)?.unwrap();
    assert_eq!(resilient.checked_at, 300);
    assert_eq!(resilient.account, "a***@example.com");
    assert_eq!(resilient.windows[0].remaining_percent, Some(37.0));
    let listed = reopened2.list_quota_snapshots("antigravity")?;
    assert_eq!(listed.len(), 2, "pre-existing empty row must be skipped");
    Ok(())
}

#[test]
fn antigravity_v3_upgrade_enabled_imports_new_step3_written_before_step2_backfill_once() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let db_v3 = dir.path().join("enabled_v3.sqlite");
    let brain = dir.path().join("brain");
    let logs = brain.join("conv-order/.system_generated/logs");
    fs::create_dir_all(&logs)?;
    let t1 = logs.join("transcript.jsonl");

    // Log order:
    // 1) Old Step 2 initial (Nov 29: 300+20) + partial (Dec 1: 100)
    // 2) While app was closed, NEW Step 3 (500) was appended BEFORE a late backfill of Step 2!
    let lines = [
        json!({"step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-11-29T10:00:00+08:00", "input_tokens": 300, "output_tokens": 20}),
        json!({"step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-12-01T10:00:00+08:00", "cache_read_tokens": 100}),
        json!({"step_index": 3, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-12-02T09:00:00+08:00", "input_tokens": 400, "cache_read_tokens": 50, "output_tokens": 50}),
        json!({"step_index": 2, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-12-02T10:00:00+08:00", "cache_read_tokens": 100}),
    ];
    fs::write(&t1, lines.map(|v| v.to_string()).join("\n") + "\n")?;

    // Seed enabled cursorless v3 DB containing Step 2 (420 complete from 7b1ecd9 -> legacy=1 in v3, no cursors).
    {
        let con = rusqlite::Connection::open(&db_v3)?;
        con.execute_batch(
            "PRAGMA user_version=3;
             CREATE TABLE settings(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
             CREATE TABLE last_quota(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
             CREATE TABLE usage(provider TEXT, session TEXT, response TEXT, at INTEGER NOT NULL, tokens INTEGER NOT NULL, at_ns INTEGER, complete INTEGER NOT NULL DEFAULT 1, input_tokens INTEGER, cache_read_tokens INTEGER, output_tokens INTEGER, legacy INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(provider,session,response));
             CREATE INDEX usage_date ON usage(provider,at);
             CREATE TABLE cursors(provider TEXT, path TEXT, fingerprint TEXT, pos INTEGER NOT NULL, PRIMARY KEY(provider,path));",
        )?;
        let settings = json!({
            "agents": [{"id": "antigravity", "name": "Antigravity", "status": "installed", "binary": null}],
            "enabled": ["antigravity"],
            "confirmed": true
        });
        con.execute("INSERT INTO settings VALUES(1, ?1)", [settings.to_string()])?;
        let nov29 = chrono::DateTime::parse_from_rfc3339("2026-11-29T10:00:00+08:00")?;
        con.execute(
            "INSERT INTO usage VALUES('antigravity','conv-order','2',?1,420,?2,1,300,100,20,1)",
            rusqlite::params![nov29.timestamp(), nov29.timestamp_nanos_opt()],
        )?;
    }

    let store = Store::open(&db_v3)?;
    usage::repair_antigravity_history(&store, &brain)?;
    let mut mon = Monitor::default();
    mon.update(&store, "antigravity", &brain)?;

    let dump = |s: &Store| -> anyhow::Result<Vec<(String, i64, i64, i64)>> {
        let con = s.connect()?;
        let mut stmt = con.prepare(
            "SELECT response, tokens, complete, legacy FROM usage WHERE provider='antigravity' ORDER BY response",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    };
    assert_eq!(
        dump(&store)?,
        vec![("2".into(), 420, 1, 0), ("3".into(), 500, 1, 0)],
        "Step 3 written before Step 2 backfill must be imported once"
    );

    // Reopen twice -> zero duplicates.
    for _ in 0..2 {
        let reopened = Store::open(&db_v3)?;
        Monitor::default().update(&reopened, "antigravity", &brain)?;
        assert_eq!(dump(&reopened)?, vec![("2".into(), 420, 1, 0), ("3".into(), 500, 1, 0)]);
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn codex_and_claude_unreadable_eof_file_does_not_block_sibling_file_new_tokens() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let today_rfc = chrono::Utc::now().to_rfc3339();

    // Test both Codex and Claude Code.
    for (prov, make_line) in [
        (
            "codex",
            Box::new(|id: &str, tok: i64, ts: &str| {
                json!({
                    "type": "token_usage_record",
                    "timestamp": ts,
                    "payload": {"session_id": "s1", "response_id": id, "usage": {"total_tokens": tok}}
                })
                .to_string()
            }) as Box<dyn Fn(&str, i64, &str) -> String>,
        ),
        (
            "claude",
            Box::new(|id: &str, tok: i64, ts: &str| {
                json!({
                    "type": "assistant",
                    "timestamp": ts,
                    "sessionId": "s1",
                    "message": {"id": id, "usage": {"input_tokens": tok, "output_tokens": 0, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}}
                })
                .to_string()
            }) as Box<dyn Fn(&str, i64, &str) -> String>,
        ),
    ] {
        let dir = tempdir()?;
        let store = Store::open(&dir.path().join("sibling.sqlite"))?;
        store.settings(false, || vec![agent(prov, "installed")])?;
        store.select(vec![prov.into()])?;
        let root = dir.path().join("logs");
        fs::create_dir_all(&root)?;
        let f1 = root.join("01_old.jsonl");
        let f2 = root.join("02_live.jsonl");

        fs::write(&f1, format!("{}\n", make_line("r1", 300, &today_rfc)))?;
        fs::write(&f2, "")?;

        let mut mon = Monitor::default();
        let u1 = mon.update(&store, prov, &root)?;
        assert_eq!(u1.today, Some(300));
        assert_eq!(u1.status, SourceStatus::Active);

        // Revoke permission on old EOF file 01_old.jsonl, then append 300 tokens to 02_live.jsonl.
        let orig = fs::metadata(&f1)?.permissions();
        fs::set_permissions(&f1, fs::Permissions::from_mode(0o000))?;
        fs::write(&f2, format!("{}\n", make_line("r2", 300, &today_rfc)))?;

        let u2 = mon.update(&store, prov, &root)?;
        assert_eq!(u2.today, Some(600), "{prov}: sibling file must still ingest +300 -> 600");
        assert_eq!(u2.status, SourceStatus::Partial);
        assert_eq!(u2.unreadable_files, 1);

        // Fresh Monitor must also keep 600 & Partial.
        let u2_fresh = Monitor::default().update(&store, prov, &root)?;
        assert_eq!(u2_fresh.today, Some(600));
        assert_eq!(u2_fresh.status, SourceStatus::Partial);

        // Restore permission -> Active, still 600 (no duplication).
        fs::set_permissions(&f1, orig)?;
        let u3 = mon.update(&store, prov, &root)?;
        assert_eq!(u3.today, Some(600));
        assert_eq!(u3.status, SourceStatus::Active);
        assert_eq!(u3.unreadable_files, 0);
    }
    Ok(())
}

#[test]
fn db_history_only_platform_survives_rescan_and_restart_with_saved_usage() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let db_path = dir.path().join("db_history_only.sqlite");
    let store = Store::open(&db_path)?;
    store.settings(false, || vec![agent("claude", "installed"), agent("codex", "installed")])?;
    store.select(vec!["claude".into(), "codex".into()])?;

    let now_ts = chrono::Utc::now().timestamp();
    store.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy)
         VALUES('claude','s1','m1',?1,777,?2,1,0)",
        rusqlite::params![now_ts, now_ts * 1_000_000_000],
    )?;

    // Disable Claude, then rescan where both app and ~/.claude/projects are gone ("missing").
    store.select(vec!["codex".into()])?;
    let after_rescan = store.settings(true, || {
        vec![agent("claude", "missing"), agent("codex", "installed")]
    })?;
    let claude = after_rescan.agents.iter().find(|a| a.id == "claude").unwrap();
    assert_eq!(claude.status, "history", "DB-only platform must surface as history after rescan");
    assert!(!after_rescan.enabled.contains(&"claude".to_string()));
    assert!(store.select(vec!["codex".into(), "claude".into()]).is_err(), "DB-only platform without app/dir cannot be enabled");

    // Restart (reopen Store + settings(false)): still status="history" and saved_totals reads 777 read-only.
    let reopened = Store::open(&db_path)?;
    let after_restart = reopened.settings(false, Vec::new)?;
    assert_eq!(
        after_restart.agents.iter().find(|a| a.id == "claude").unwrap().status,
        "history"
    );
    let saved = usage::saved_totals(&reopened, "claude")?;
    assert_eq!(saved.today, Some(777));
    Ok(())
}

#[cfg(unix)]
#[test]
fn antigravity_statusline_bridge_cleans_temp_files_and_preserves_upstream_output_and_exit_code()
-> anyhow::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};

    let src_bridge = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/antigravity-statusline-bridge.sh");
    assert!(src_bridge.is_file(), "bridge script must exist at {src_bridge:?}");

    let dir = tempdir()?;
    // Put both the copied bridge script and data dir under paths containing spaces.
    let app_dir = dir.path().join("Agent Use.app/Contents/Resources");
    let data_dir = dir.path().join("Application Support/dev.agentuse.desktop");
    let tmp_dir = dir.path().join("isolated tmp");
    fs::create_dir_all(&app_dir)?;
    fs::create_dir_all(&tmp_dir)?;
    let bridge = app_dir.join("antigravity-statusline-bridge.sh");
    fs::copy(&src_bridge, &bridge)?;
    fs::set_permissions(&bridge, fs::Permissions::from_mode(0o755))?;

    // Upstream script echoes stdin byte length & custom bar line, and exits with MOCK_EXIT_CODE.
    let upstream = dir.path().join("my statusline.sh");
    fs::write(
        &upstream,
        "#!/usr/bin/env sh\npayload=\"$(cat)\"\nprintf 'CUSTOM_BAR|%s\\n' \"$payload\"\nexit \"${MOCK_EXIT_CODE:-0}\"\n",
    )?;
    fs::set_permissions(&upstream, fs::Permissions::from_mode(0o755))?;

    let run_bridge = |payload: &str,
                      target_env: (&str, &std::path::Path),
                      exit_code: &str|
     -> anyhow::Result<(i32, String)> {
        let mut child = Command::new(&bridge)
            .arg(&upstream)
            .env("TMPDIR", &tmp_dir)
            .env(target_env.0, target_env.1)
            .env("MOCK_EXIT_CODE", exit_code)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child.stdin.as_mut().unwrap().write_all(payload.as_bytes())?;
        let out = child.wait_with_output()?;
        Ok((
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        ))
    };

    // Case 1: 3 consecutive runs -> 0 leftover temp files, snapshot updated, stdout intact.
    for i in 1..=3 {
        let payload = format!(
            r#"{{"product":"antigravity","email":"alice@example.com","captured_at":{},"quota":{{"gemini-5h":{{"remaining_fraction":0.8{}}}}}}}"#,
            1796000000 + i,
            i
        );
        let (code, stdout) = run_bridge(&payload, ("AGENT_USE_DATA_DIR", &data_dir), "0")?;
        assert_eq!(code, 0);
        assert_eq!(stdout, format!("CUSTOM_BAR|{payload}\n"));
    }
    let tmp_leftovers: Vec<_> = fs::read_dir(&tmp_dir)?.collect::<Result<_, _>>()?;
    assert!(
        tmp_leftovers.is_empty(),
        "TMPDIR must have 0 leftover files after 3 runs, found: {tmp_leftovers:?}"
    );
    let snap_path = data_dir.join("antigravity_statusline.json");
    let snap = quota::read_antigravity_statusline(&snap_path)?;
    assert_eq!(snap.checked_at, 1796000003);
    assert_eq!(snap.windows[0].remaining_percent, Some(83.0));
    let hidden_leftovers: Vec<_> = fs::read_dir(&data_dir)?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with('.'))
        .collect();
    assert!(hidden_leftovers.is_empty(), "data_dir must have no leftover temp files");

    // Case 2: Unwritable target directory -> upstream still receives full stdin, outputs stdout, exits 0, 0 temp files.
    let ro_dir = dir.path().join("readonly_target");
    fs::create_dir_all(&ro_dir)?;
    fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555))?;
    let payload_ro = r#"{"product":"antigravity","quota":{"gemini-5h":{"remaining_fraction":0.5}}}"#;
    let res_ro = run_bridge(
        payload_ro,
        ("AGENT_USE_ANTIGRAVITY_STATUSLINE_PATH", &ro_dir.join("snap.json")),
        "0",
    );
    fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755))?;
    let (code_ro, stdout_ro) = res_ro?;
    assert_eq!(code_ro, 0, "unwritable target must not break upstream exit code");
    assert_eq!(stdout_ro, format!("CUSTOM_BAR|{payload_ro}\n"));
    assert!(
        fs::read_dir(&tmp_dir)?.next().is_none(),
        "TMPDIR must have 0 leftover files on unwritable target"
    );

    // Case 3: Upstream exits non-zero (7) -> preserve stdout, write snapshot, clean temp files, return 7.
    let payload_nz = r#"{"product":"antigravity","captured_at":1796000099,"quota":{"gemini-5h":{"remaining_fraction":0.42}}}"#;
    let (code_nz, stdout_nz) = run_bridge(payload_nz, ("AGENT_USE_DATA_DIR", &data_dir), "7")?;
    assert_eq!(code_nz, 7, "must propagate exact upstream non-zero exit code");
    assert_eq!(stdout_nz, format!("CUSTOM_BAR|{payload_nz}\n"));
    assert!(
        fs::read_dir(&tmp_dir)?.next().is_none(),
        "TMPDIR must have 0 leftover files on non-zero upstream exit"
    );
    let snap_nz = quota::read_antigravity_statusline(&snap_path)?;
    assert_eq!(snap_nz.checked_at, 1796000099);
    assert_eq!(snap_nz.windows[0].remaining_percent, Some(42.0));
    let directory_target = dir.path().join("directory instead of snapshot");
    fs::create_dir(&directory_target)?;
    let (code, output) = run_bridge(payload_nz, ("AGENT_USE_ANTIGRAVITY_STATUSLINE_PATH", &directory_target), "7")?;
    assert_eq!(code, 7);
    assert_eq!(output, format!("CUSTOM_BAR|{payload_nz}\n"));
    assert!(fs::read_dir(&directory_target)?.next().is_none());
    Ok(())
}

#[test]
fn account_switch_empty_snapshot_clears_previous_account_across_refresh_and_restart()
-> anyhow::Result<()> {
    let dir = tempdir()?;
    let db_path = dir.path().join("account_switch.sqlite");
    let store = Store::open(&db_path)?;
    store.settings(false, || vec![agent("antigravity", "installed")])?;
    store.select(vec!["antigravity".into()])?;

    // 1. Save Alice 37% at t=300.
    let alice_37 = quota::parse_antigravity_statusline_value(
        &json!({
            "product": "antigravity",
            "email": "alice@example.com",
            "captured_at": 300,
            "quota": {"gemini-5h": {"remaining_fraction": 0.37, "reset_in_seconds": 3600}}
        }),
        300,
    )?;
    let (eff, upd, _) = store.merge_quota_for("antigravity", &alice_37)?;
    assert!(upd && eff.as_ref().unwrap().windows[0].remaining_percent == Some(37.0));

    // 2. Anonymous `{}` keeps Alice 37% & Alice label (both refresh and reopen).
    let anon_empty = quota::parse_antigravity_statusline_value(&json!({}), 350)?;
    let (eff_anon, upd_anon, note_anon) = store.merge_quota_for("antigravity", &anon_empty)?;
    assert!(!upd_anon && note_anon.is_some());
    let eff_anon = eff_anon.expect("anonymous {} must keep Alice 37%");
    assert_eq!(eff_anon.account, "a***@example.com");
    assert_eq!(eff_anon.windows[0].remaining_percent, Some(37.0));

    // 3. Explicit Bob identity with empty quota (Bob has NEVER had effective quota):
    //    must NOT return Alice's 37%, must return None + "该账号暂无有效额度快照".
    let bob_empty = quota::parse_antigravity_statusline_value(
        &json!({
            "product": "antigravity",
            "email": "bob@example.com",
            "captured_at": 400,
            "quota": {}
        }),
        400,
    )?;
    let (eff_bob, upd_bob, note_bob) = store.merge_quota_for("antigravity", &bob_empty)?;
    assert!(!upd_bob && eff_bob.is_none(), "empty Bob must not return Alice's quota");
    assert_eq!(note_bob.as_deref(), Some("该账号暂无有效额度快照"));

    // No phantom row inserted for Bob; Alice's row stays preserved under Alice's key.
    let raw_rows: i64 = store.connect()?.query_row(
        "SELECT COUNT(*) FROM quota_snapshots WHERE provider='antigravity'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(raw_rows, 1);
    assert_eq!(
        store
            .cached_quota_for("antigravity", alice_37.account_id.as_deref())?
            .unwrap()
            .windows[0]
            .remaining_percent,
        Some(37.0)
    );

    // 4. Reopen app: default cached_quota_for("antigravity", None) must STILL be None (never Alice!),
    //    and subsequent anonymous `{}` must not resurrect Alice either.
    let reopened = Store::open(&db_path)?;
    assert!(reopened.has_active_quota_account("antigravity")?);
    assert!(
        reopened.cached_quota_for("antigravity", None)?.is_none(),
        "reopen after switching to empty Bob must not show Alice's 37%"
    );
    let (eff_anon2, _, note_anon2) = reopened.merge_quota_for("antigravity", &anon_empty)?;
    assert!(eff_anon2.is_none());
    assert_eq!(note_anon2.as_deref(), Some("该账号暂无有效额度快照"));

    // 5. Bob receives valid 62% (t=500), then Alice 37% (t=600), then Bob empty (t=700):
    //    Bob empty must look up ONLY Bob's own 62% (never Alice's 37%) across refresh & reopen.
    let bob_62 = quota::parse_antigravity_statusline_value(
        &json!({
            "product": "antigravity",
            "email": "bob@example.com",
            "captured_at": 500,
            "quota": {"gemini-5h": {"remaining_fraction": 0.62}}
        }),
        500,
    )?;
    let (eff_b62, upd_b62, _) = reopened.merge_quota_for("antigravity", &bob_62)?;
    assert!(upd_b62 && eff_b62.unwrap().windows[0].remaining_percent == Some(62.0));

    let alice_t600 = quota::parse_antigravity_statusline_value(
        &json!({
            "product": "antigravity",
            "email": "alice@example.com",
            "captured_at": 600,
            "quota": {"gemini-5h": {"remaining_fraction": 0.37}}
        }),
        600,
    )?;
    let _ = reopened.merge_quota_for("antigravity", &alice_t600)?;

    let bob_empty_t700 = quota::parse_antigravity_statusline_value(
        &json!({
            "product": "antigravity",
            "email": "bob@example.com",
            "captured_at": 700,
            "quota": {}
        }),
        700,
    )?;
    let (eff_bob_prev, upd_bob_prev, note_bob_prev) =
        reopened.merge_quota_for("antigravity", &bob_empty_t700)?;
    assert!(!upd_bob_prev && note_bob_prev.is_some());
    let eff_bob_prev = eff_bob_prev.expect("Bob with prior 62% must recover Bob's own 62%");
    assert_eq!(eff_bob_prev.account, "b***@example.com");
    assert_eq!(eff_bob_prev.checked_at, 500);
    assert_eq!(eff_bob_prev.windows[0].remaining_percent, Some(62.0));

    let reopened2 = Store::open(&db_path)?;
    let after_reopen = reopened2.cached_quota_for("antigravity", None)?.unwrap();
    assert_eq!(after_reopen.account, "b***@example.com");
    assert_eq!(after_reopen.windows[0].remaining_percent, Some(62.0));
    Ok(())
}

#[cfg(unix)]
#[test]
fn bridge_info_commands_include_custom_target_with_spaces_and_single_quotes_in_isolated_env()
-> anyhow::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};

    let src_bridge = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/antigravity-statusline-bridge.sh");
    let dir = tempdir()?;

    // Paths containing BOTH spaces AND single quotes!
    let app_res = dir
        .path()
        .join("Bob's Apps/Agent Use.app/Contents/Resources");
    let custom_data_dir = dir.path().join("Alice's Data Dir/custom snapshot");
    let unrelated_home = dir.path().join("cli_unrelated_home");
    let isolated_tmp = dir.path().join("cli_isolated_tmp");
    fs::create_dir_all(&app_res)?;
    fs::create_dir_all(&unrelated_home)?;
    fs::create_dir_all(&isolated_tmp)?;

    let bridge = app_res.join("antigravity-statusline-bridge.sh");
    fs::copy(&src_bridge, &bridge)?;
    fs::set_permissions(&bridge, fs::Permissions::from_mode(0o755))?;
    let custom_snapshot = custom_data_dir.join("antigravity_statusline.json");

    let info = quota::build_antigravity_bridge_info(&bridge, &custom_snapshot)?;
    let parsed_settings: serde_json::Value = serde_json::from_str(&info.settings_snippet)?;
    let settings_cmd = parsed_settings["statusLine"]["command"]
        .as_str()
        .expect("settings_snippet must contain statusLine.command");
    assert!(
        settings_cmd.contains("--target "),
        "settings command must include --target: {settings_cmd}"
    );
    assert!(
        info.wrap_command.contains("--target "),
        "wrap_command must include --target: {}",
        info.wrap_command
    );

    // 1. Execute copied settings_snippet command in a completely separate CLI env (no AGENT_USE_* vars!).
    let payload1 = r#"{"product":"antigravity","email":"cli.user@example.com","captured_at":1796100001,"quota":{"gemini-5h":{"remaining_fraction":0.74}}}"#;
    let mut child1 = Command::new("sh")
        .arg("-c")
        .arg(settings_cmd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &unrelated_home)
        .env("TMPDIR", &isolated_tmp)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child1.stdin.as_mut().unwrap().write_all(payload1.as_bytes())?;
    let out1 = child1.wait_with_output()?;
    assert_eq!(
        out1.status.code(),
        Some(0),
        "copied settings command failed: stderr={}",
        String::from_utf8_lossy(&out1.stderr)
    );
    assert!(
        custom_snapshot.is_file(),
        "copied settings command must write to custom snapshot path"
    );
    assert!(
        !unrelated_home
            .join("Library/Application Support/dev.agentuse.desktop/antigravity_statusline.json")
            .exists(),
        "must not write to default HOME directory instead of custom target"
    );
    let q1 = quota::read_antigravity_statusline(&custom_snapshot)?;
    assert_eq!(q1.account, "c***@example.com");
    assert_eq!(q1.windows[0].remaining_percent, Some(74.0));

    // 2. Execute copied wrap_command with a real upstream script at ~/.gemini/antigravity-cli/statusline.sh
    //    inside the unrelated CLI HOME -> preserves stdout & updates custom_snapshot!
    let cli_cfg_dir = unrelated_home.join(".gemini/antigravity-cli");
    fs::create_dir_all(&cli_cfg_dir)?;
    let user_statusline = cli_cfg_dir.join("statusline.sh");
    fs::write(
        &user_statusline,
        "#!/usr/bin/env sh\ncat >/dev/null\nprintf 'WRAPPED_OK\\n'\n",
    )?;
    fs::set_permissions(&user_statusline, fs::Permissions::from_mode(0o755))?;

    let payload2 = r#"{"product":"antigravity","email":"wrap.user@example.com","captured_at":1796100002,"quota":{"gemini-5h":{"remaining_fraction":0.61}}}"#;
    let mut child2 = Command::new("sh")
        .arg("-c")
        .arg(&info.wrap_command)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &unrelated_home)
        .env("TMPDIR", &isolated_tmp)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child2.stdin.as_mut().unwrap().write_all(payload2.as_bytes())?;
    let out2 = child2.wait_with_output()?;
    assert_eq!(
        out2.status.code(),
        Some(0),
        "copied wrap_command failed: stderr={}",
        String::from_utf8_lossy(&out2.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out2.stdout), "WRAPPED_OK\n");
    let q2 = quota::read_antigravity_statusline(&custom_snapshot)?;
    assert_eq!(q2.account, "w***@example.com");
    assert_eq!(q2.windows[0].remaining_percent, Some(61.0));
    assert!(
        fs::read_dir(&isolated_tmp)?.next().is_none(),
        "isolated TMPDIR must have 0 leftover files"
    );
    Ok(())
}

#[test]
fn explicit_statusline_source_never_falls_back_to_default_dir_and_recovers_when_restored()
-> anyhow::Result<()> {
    let dir = tempdir()?;
    let data_dir = dir.path().join("default_data");
    let home_dir = dir.path().join("home");
    let explicit_dir = dir.path().join("explicit_source");
    fs::create_dir_all(&data_dir)?;
    fs::create_dir_all(&home_dir)?;
    fs::create_dir_all(&explicit_dir)?;

    // Default directory holds Alice's old 37% snapshot file.
    let default_alice_file = data_dir.join("antigravity_statusline.json");
    fs::write(
        &default_alice_file,
        json!({
            "product": "antigravity",
            "email": "alice@example.com",
            "captured_at": 300,
            "quota": {"gemini-5h": {"remaining_fraction": 0.37}}
        })
        .to_string(),
    )?;

    // Explicit file holds Bob's identity with empty quota.
    let explicit_bob_file = explicit_dir.join("bob_statusline.json");
    fs::write(
        &explicit_bob_file,
        json!({
            "product": "antigravity",
            "email": "bob@example.com",
            "captured_at": 400,
            "quota": {}
        })
        .to_string(),
    )?;

    let db_path = data_dir.join("monitor.sqlite");
    let store = Store::open(&db_path)?;
    store.settings(false, || vec![agent("antigravity", "installed")])?;
    store.select(vec!["antigravity".into()])?;

    // Seed Alice 37% in DB (e.g. from prior session before switching to explicit source).
    let alice_snap = quota::read_antigravity_statusline(&default_alice_file)?;
    let _ = store.merge_quota_for("antigravity", &alice_snap)?;

    // 1. Read explicit Bob empty file -> clears Alice, returns None + "该账号暂无有效额度快照".
    let found1 = quota::discover_antigravity_statusline_path_with_explicit(
        Some(&explicit_bob_file),
        &data_dir,
        &home_dir,
    );
    assert_eq!(found1.as_deref(), Some(explicit_bob_file.as_path()));
    let bob_empty = quota::read_antigravity_statusline(&explicit_bob_file)?;
    let (eff1, _, note1) = store.merge_quota_for("antigravity", &bob_empty)?;
    assert!(eff1.is_none());
    assert_eq!(note1.as_deref(), Some("该账号暂无有效额度快照"));

    // 2. Remove explicit file & simulate auto-poll refresh: MUST NOT fall back to default_alice_file!
    fs::remove_file(&explicit_bob_file)?;
    let found_missing = quota::discover_antigravity_statusline_path_with_explicit(
        Some(&explicit_bob_file),
        &data_dir,
        &home_dir,
    );
    assert!(
        found_missing.is_none(),
        "explicit source missing must return None instead of falling back to default Alice file"
    );
    assert!(store.cached_quota_for("antigravity", None)?.is_none());
    assert!(store.has_active_quota_account("antigravity")?);

    // 3. Reopen DB while explicit file is still absent -> still None (never Alice 37%!).
    let reopened = Store::open(&db_path)?;
    assert!(
        quota::discover_antigravity_statusline_path_with_explicit(
            Some(&explicit_bob_file),
            &data_dir,
            &home_dir,
        )
        .is_none()
    );
    assert!(reopened.cached_quota_for("antigravity", None)?.is_none());
    assert!(reopened.has_active_quota_account("antigravity")?);

    // 4. Restore explicit file with Bob's valid 55% -> reads Bob 55%!
    fs::write(
        &explicit_bob_file,
        json!({
            "product": "antigravity",
            "email": "bob@example.com",
            "captured_at": 500,
            "quota": {"gemini-5h": {"remaining_fraction": 0.55}}
        })
        .to_string(),
    )?;
    let found_restored = quota::discover_antigravity_statusline_path_with_explicit(
        Some(&explicit_bob_file),
        &data_dir,
        &home_dir,
    );
    assert_eq!(found_restored.as_deref(), Some(explicit_bob_file.as_path()));
    let bob_55 = quota::read_antigravity_statusline(&explicit_bob_file)?;
    let (eff_restored, upd_restored, _) = reopened.merge_quota_for("antigravity", &bob_55)?;
    let eff_restored = eff_restored.expect("restored explicit Bob file must load Bob 55%");
    assert!(upd_restored);
    assert_eq!(eff_restored.account, "b***@example.com");
    assert!((eff_restored.windows[0].remaining_percent.unwrap() - 55.0).abs() < 1e-9);

    // 5. Remove explicit file again -> retains Bob's own 55% cache (still never Alice 37%).
    fs::remove_file(&explicit_bob_file)?;
    assert!(
        quota::discover_antigravity_statusline_path_with_explicit(
            Some(&explicit_bob_file),
            &data_dir,
            &home_dir,
        )
        .is_none()
    );
    let bob_cached = Store::open(&db_path)?
        .cached_quota_for("antigravity", None)?
        .unwrap();
    assert_eq!(bob_cached.account, "b***@example.com");
    assert!((bob_cached.windows[0].remaining_percent.unwrap() - 55.0).abs() < 1e-9);

    // 6. Only when no explicit source is configured does default discovery find default_alice_file.
    let found_default =
        quota::discover_antigravity_statusline_path_with_explicit(None, &data_dir, &home_dir);
    assert_eq!(found_default.as_deref(), Some(default_alice_file.as_path()));
    Ok(())
}

#[cfg(unix)]
#[test]
fn relative_custom_paths_resolve_against_app_cwd_and_work_from_different_cli_cwd()
-> anyhow::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};

    let src_bridge = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/antigravity-statusline-bridge.sh");
    let dir = tempdir()?;

    let app_cwd = dir.path().join("app launch cwd");
    let cli_cwd = dir.path().join("cli different cwd");
    let cli_home = dir.path().join("cli_home");
    let cli_tmp = dir.path().join("cli_tmp");
    let app_res = dir.path().join("Bob's Apps/Agent Use.app/Contents/Resources");
    for d in [&app_cwd, &cli_cwd, &cli_home, &cli_tmp, &app_res] {
        fs::create_dir_all(d)?;
    }

    let bridge = app_res.join("antigravity-statusline-bridge.sh");
    fs::copy(&src_bridge, &bridge)?;
    fs::set_permissions(&bridge, fs::Permissions::from_mode(0o755))?;

    // Target file & parent dir do NOT exist yet, and path is relative with spaces & single quote!
    let rel_snapshot = std::path::Path::new("relative dir/Bob's snap/snapshot.json");
    let rel_data_dir = std::path::Path::new("relative data/agent use");

    let resolved_data_dir = quota::resolve_path_from_cwd(rel_data_dir, &app_cwd);
    let resolved_snap = quota::preferred_antigravity_statusline_path_with_explicit(
        Some(rel_snapshot),
        &resolved_data_dir,
        &app_cwd,
    );
    assert!(resolved_data_dir.is_absolute());
    assert!(resolved_snap.is_absolute());
    assert!(
        resolved_snap.starts_with(fs::canonicalize(&app_cwd)?),
        "resolved snapshot must anchor at app_cwd, got: {resolved_snap:?}"
    );
    assert!(!resolved_snap.exists(), "target file does not exist yet on first config");

    let info = quota::build_antigravity_bridge_info_from_cwd(&bridge, rel_snapshot, &app_cwd)?;
    assert_eq!(std::path::Path::new(&info.snapshot_path), resolved_snap.as_path());
    let parsed: serde_json::Value = serde_json::from_str(&info.settings_snippet)?;
    let settings_cmd = parsed["statusLine"]["command"].as_str().unwrap();

    // 1. Run copied settings command from cli_cwd (different cwd, clean env) -> writes under app_cwd!
    let p1 = r#"{"product":"antigravity","email":"rel.user@example.com","captured_at":1796200001,"quota":{"gemini-5h":{"remaining_fraction":0.71}}}"#;
    let mut c1 = Command::new("sh")
        .arg("-c")
        .arg(settings_cmd)
        .current_dir(&cli_cwd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &cli_home)
        .env("TMPDIR", &cli_tmp)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    c1.stdin.as_mut().unwrap().write_all(p1.as_bytes())?;
    let out1 = c1.wait_with_output()?;
    assert_eq!(out1.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out1.stderr));
    assert!(resolved_snap.is_file(), "must write under app_cwd");
    assert!(!cli_cwd.join("relative dir").exists(), "must NOT write under cli_cwd");
    let q1 = quota::read_antigravity_statusline(&resolved_snap)?;
    assert_eq!(q1.windows[0].remaining_percent, Some(71.0));

    // 2. Run copied wrap_command from cli_cwd with upstream script -> preserves stdout & updates same file!
    let cli_cfg = cli_home.join(".gemini/antigravity-cli");
    fs::create_dir_all(&cli_cfg)?;
    let user_sl = cli_cfg.join("statusline.sh");
    fs::write(&user_sl, "#!/usr/bin/env sh\ncat >/dev/null\nprintf 'REL_WRAP_OK\\n'\n")?;
    fs::set_permissions(&user_sl, fs::Permissions::from_mode(0o755))?;

    let p2 = r#"{"product":"antigravity","email":"rel.user@example.com","captured_at":1796200002,"quota":{"gemini-5h":{"remaining_fraction":0.83}}}"#;
    let mut c2 = Command::new("sh")
        .arg("-c")
        .arg(&info.wrap_command)
        .current_dir(&cli_cwd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &cli_home)
        .env("TMPDIR", &cli_tmp)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    c2.stdin.as_mut().unwrap().write_all(p2.as_bytes())?;
    let out2 = c2.wait_with_output()?;
    assert_eq!(out2.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out2.stderr));
    assert_eq!(String::from_utf8_lossy(&out2.stdout), "REL_WRAP_OK\n");
    assert!(!cli_cwd.join("relative dir").exists());
    let q2 = quota::read_antigravity_statusline(&resolved_snap)?;
    assert_eq!(q2.windows[0].remaining_percent, Some(83.0));
    assert!(fs::read_dir(&cli_tmp)?.next().is_none());
    Ok(())
}

#[cfg(unix)]
#[test]
fn snapshot_path_follows_symlink_before_parent_component() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let launch = dir.path().join("launch");
    let actual = dir.path().join("actual");
    fs::create_dir(&launch)?;
    fs::create_dir_all(actual.join("child"))?;
    std::os::unix::fs::symlink(actual.join("child"), launch.join("link"))?;

    let input = std::path::Path::new("link/../new/snapshot.json");
    let resolved = quota::resolve_path_from_cwd(input, &launch);
    fs::create_dir_all(resolved.parent().unwrap())?;
    fs::write(&resolved, b"{}")?;
    assert_eq!(fs::read(launch.join(input))?, b"{}");
    assert!(!launch.join("new").exists());
    Ok(())
}

#[test]
fn antigravity_multi_root_collects_both_desktop_and_cli_brain_directories() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let home = dir.path().join("home");
    let desktop_conv = home.join(".gemini/antigravity/brain/conv-desktop/.system_generated/logs");
    let cli_conv = home.join(".gemini/antigravity-cli/brain/conv-cli/.system_generated/logs");
    fs::create_dir_all(&desktop_conv)?;
    fs::create_dir_all(&cli_conv)?;

    let now_iso = chrono::Utc::now().to_rfc3339();
    fs::write(
        desktop_conv.join("transcript.jsonl"),
        format!(
            "{}\n",
            serde_json::json!({
                "step_index": 1,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "created_at": now_iso,
                "input_tokens": 1000,
                "cache_read_tokens": 200,
                "output_tokens": 50
            })
        ),
    )?;
    fs::write(
        cli_conv.join("transcript.jsonl"),
        format!(
            "{}\n",
            serde_json::json!({
                "step_index": 1,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "created_at": now_iso,
                "input_tokens": 2000,
                "cache_read_tokens": 300,
                "output_tokens": 100
            })
        ),
    )?;

    let store = Store::open(&dir.path().join("monitor.sqlite"))?;
    store.settings(false, || {
        vec![agent_core::discovery::Agent {
            id: "antigravity".into(),
            name: "Antigravity".into(),
            status: "installed".into(),
            binary: None,
        }]
    })?;
    store.select(vec!["antigravity".into()])?;

    let roots = vec![
        home.join(".gemini/antigravity/brain"),
        home.join(".gemini/antigravity-cli/brain"),
    ];
    let mut monitor = usage::MultiMonitor::default();
    let u = monitor.update(&store, "antigravity", &roots)?;
    assert_eq!(u.status, usage::SourceStatus::Active);
    assert_eq!(u.today, Some(1250 + 2400));
    assert_eq!(u.today_complete_steps, 2);

    // Incremental write to CLI transcript updates totals cleanly without double-counting desktop.
    use std::io::Write;
    let mut f = fs::OpenOptions::new()
        .append(true)
        .open(cli_conv.join("transcript.jsonl"))?;
    writeln!(
        f,
        "{}",
        serde_json::json!({
            "step_index": 2,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": chrono::Utc::now().to_rfc3339(),
            "input_tokens": 400,
            "cache_read_tokens": 0,
            "output_tokens": 100
        })
    )?;
    let u2 = monitor.update(&store, "antigravity", &roots)?;
    assert_eq!(u2.today, Some(1250 + 2400 + 500));
    assert_eq!(u2.today_complete_steps, 3);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn antigravity_cli_usage_overrides_old_95_7_snapshot_with_live_71_6_and_preserves_account_isolation()
-> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir()?;
    let data_dir = dir.path().join("data");
    let home_dir = dir.path().join("home");
    fs::create_dir_all(&data_dir)?;
    fs::create_dir_all(&home_dir)?;

    let old_ts = 1_796_472_000i64;
    let statusline_file = data_dir.join("antigravity_statusline.json");
    fs::write(
        &statusline_file,
        serde_json::json!({
            "product": "antigravity",
            "email": "alice@example.com",
            "plan_tier": "Google AI Pro",
            "captured_at": old_ts,
            "quota": {
                "gemini-5h": { "remaining_fraction": 0.957, "reset_time": "2026-12-05T16:17:34Z" },
                "gemini-weekly": { "remaining_fraction": 0.963, "reset_time": "2026-12-09T14:06:22Z" },
                "3p-5h": { "remaining_fraction": 1.0, "reset_time": "1970-01-01T00:00:00Z" },
                "3p-weekly": { "remaining_fraction": 1.0, "reset_time": "1970-01-01T00:00:00Z" }
            }
        })
        .to_string(),
    )?;

    // Mock official `agy` binary returning real `agy usage --json` schema (no email, non-zero top-level usage).
    let mock_agy = dir.path().join("agy");
    fs::write(
        &mock_agy,
        r#"#!/bin/sh
if [ "$1" = "usage" ] && [ "$2" = "--json" ]; then
  cat <<'EOF'
{"conversation_id":"","status":"SUCCESS","response":"ok","duration_seconds":0,"num_turns":0,"usage":{"input_tokens":999999,"output_tokens":50000,"total_tokens":1049999},"command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.8905,"reset_time":"2026-12-09T14:06:22Z"},{"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.716,"reset_time":"2026-12-05T16:17:34Z"}]},{"name":"Claude and GPT models","buckets":[{"id":"3p-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"},{"id":"3p-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"}]}]}}}
EOF
  exit 0
fi
exit 2
"#,
    )?;
    fs::set_permissions(&mock_agy, fs::Permissions::from_mode(0o755))?;

    let store = Store::open(&data_dir.join("monitor.sqlite"))?;
    store.settings(false, || {
        vec![agent_core::discovery::Agent {
            id: "antigravity".into(),
            name: "Antigravity".into(),
            status: "installed".into(),
            binary: Some(mock_agy.clone()),
        }]
    })?;
    store.select(vec!["antigravity".into()])?;

    // Seed DB with old 95.7% statusLine snapshot first.
    let old_q = quota::read_antigravity_statusline(&statusline_file)?;
    store.merge_quota_for("antigravity", &old_q)?;
    let seeded = store.cached_quota_for("antigravity", None)?.unwrap();
    let seeded_5h = seeded.windows.iter().find(|w| w.pool == "gemini-5h").unwrap();
    assert!((seeded_5h.remaining_percent.unwrap() - 95.7).abs() < 1e-6);

    // Refresh with official CLI -> MUST return live 71.6% (NOT old 95.7%), source="官方 CLI", fresh=true!
    let live_res = quota::refresh_antigravity_quota(
        &store,
        Some(&mock_agy),
        None,
        &data_dir,
        &home_dir,
        std::time::Duration::from_secs(15),
    )
    .await?;
    assert!(live_res.fresh);
    assert!(live_res.error.is_none());
    let live_q = live_res.quota.expect("must return live CLI quota");
    assert_eq!(live_q.source, "官方 CLI");
    assert_eq!(live_q.source_kind, "live_query");
    assert_eq!(live_q.windows.len(), 4);

    let g5h = live_q.windows.iter().find(|w| w.pool == "gemini-5h").unwrap();
    let gwk = live_q.windows.iter().find(|w| w.pool == "gemini-weekly").unwrap();
    let tp5h = live_q.windows.iter().find(|w| w.pool == "3p-5h").unwrap();
    let tpwk = live_q.windows.iter().find(|w| w.pool == "3p-weekly").unwrap();
    assert!((g5h.remaining_percent.unwrap() - 71.6).abs() < 1e-6);
    assert_eq!(g5h.minutes, Some(300));
    assert_eq!(g5h.reset, Some(1_796_487_454));
    assert!((gwk.remaining_percent.unwrap() - 89.05).abs() < 1e-6);
    assert_eq!(gwk.minutes, Some(10080));
    assert_eq!(gwk.reset, Some(1_796_825_182));
    assert_eq!(tp5h.remaining_percent, Some(100.0));
    assert_eq!(tp5h.reset, None);
    assert_eq!(tpwk.remaining_percent, Some(100.0));
    assert_eq!(tpwk.reset, None);

    // Account isolation: anonymous CLI output MUST NOT overwrite Alice's persisted DB row!
    let cached_after_anon = store.cached_quota_for("antigravity", None)?.unwrap();
    assert_eq!(cached_after_anon.account, "a***@example.com");
    assert_eq!(cached_after_anon.checked_at, old_ts);
    let cached_5h = cached_after_anon
        .windows
        .iter()
        .find(|w| w.pool == "gemini-5h")
        .unwrap();
    assert!((cached_5h.remaining_percent.unwrap() - 95.7).abs() < 1e-6);

    // When CLI DOES return explicit email ownership, it persists into that account's isolated cache.
    let mock_agy_with_email = dir.path().join("agy-named");
    fs::write(
        &mock_agy_with_email,
        r#"#!/bin/sh
cat <<'EOF'
{"status":"SUCCESS","email":"alice@example.com","plan_tier":"Google AI Pro","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-5h","window":"5h","remaining_fraction":0.716,"reset_time":"2026-12-05T16:17:34Z"}]}]}}}
EOF
"#,
    )?;
    fs::set_permissions(&mock_agy_with_email, fs::Permissions::from_mode(0o755))?;
    let named_res = quota::refresh_antigravity_quota(
        &store,
        Some(&mock_agy_with_email),
        None,
        &data_dir,
        &home_dir,
        std::time::Duration::from_secs(15),
    )
    .await?;
    assert!(named_res.fresh);
    let cached_after_named = store.cached_quota_for("antigravity", None)?.unwrap();
    assert_eq!(cached_after_named.source, "官方 CLI");
    assert_eq!(cached_after_named.account, "a***@example.com");
    assert!(cached_after_named.checked_at > old_ts);
    assert!((cached_after_named.windows[0].remaining_percent.unwrap() - 71.6).abs() < 1e-6);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn antigravity_cli_failure_falls_back_to_confirmed_account_and_never_advances_time()
-> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir()?;
    let data_dir = dir.path().join("data");
    let home_dir = dir.path().join("home");
    fs::create_dir_all(&data_dir)?;
    fs::create_dir_all(&home_dir)?;

    let old_ts = 1_796_400_000i64;
    let statusline_file = data_dir.join("antigravity_statusline.json");
    fs::write(
        &statusline_file,
        serde_json::json!({
            "product": "antigravity",
            "email": "alice@example.com",
            "captured_at": old_ts,
            "quota": {
                "gemini-5h": { "remaining_fraction": 0.957, "reset_time": "2026-12-05T16:17:34Z" }
            }
        })
        .to_string(),
    )?;

    let store = Store::open(&data_dir.join("monitor.sqlite"))?;
    store.settings(false, || {
        vec![agent_core::discovery::Agent {
            id: "antigravity".into(),
            name: "Antigravity".into(),
            status: "installed".into(),
            binary: None,
        }]
    })?;
    store.select(vec!["antigravity".into()])?;

    // Desktop-only re-reading same file twice never marks fresh or advances checked_at.
    let sl1 = quota::refresh_antigravity_quota(
        &store,
        None,
        None,
        &data_dir,
        &home_dir,
        std::time::Duration::from_secs(5),
    )
    .await?;
    let sl2 = quota::refresh_antigravity_quota(
        &store,
        None,
        None,
        &data_dir,
        &home_dir,
        std::time::Duration::from_secs(5),
    )
    .await?;
    assert!(!sl1.fresh && !sl2.fresh);
    assert_eq!(sl1.quota.as_ref().unwrap().checked_at, old_ts);
    assert_eq!(sl2.quota.as_ref().unwrap().checked_at, old_ts);

    // 1. Unauthenticated CLI -> falls back to Alice's confirmed snapshot with original old_ts.
    let agy_noauth = dir.path().join("agy-noauth");
    fs::write(
        &agy_noauth,
        "#!/bin/sh\necho 'Error: Please sign in to view account usage.' >&2\nexit 1\n",
    )?;
    fs::set_permissions(&agy_noauth, fs::Permissions::from_mode(0o755))?;
    let r_noauth = quota::refresh_antigravity_quota(
        &store,
        Some(&agy_noauth),
        None,
        &data_dir,
        &home_dir,
        std::time::Duration::from_secs(15),
    )
    .await?;
    assert!(!r_noauth.fresh);
    assert!(r_noauth.error.as_deref().unwrap_or("").contains("尚未登录"));
    assert_eq!(r_noauth.retry_after_secs, Some(120));
    let fb1 = r_noauth.quota.expect("must fall back to confirmed snapshot");
    assert_eq!(fb1.checked_at, old_ts);
    assert!((fb1.windows[0].remaining_percent.unwrap() - 95.7).abs() < 1e-6);

    // 2. Timeout CLI -> falls back cleanly with unchanged old_ts.
    let agy_slow = dir.path().join("agy-slow");
    fs::write(&agy_slow, "#!/bin/sh\nsleep 2\n")?;
    fs::set_permissions(&agy_slow, fs::Permissions::from_mode(0o755))?;
    let r_timeout = quota::refresh_antigravity_quota(
        &store,
        Some(&agy_slow),
        None,
        &data_dir,
        &home_dir,
        std::time::Duration::from_millis(150),
    )
    .await?;
    assert!(!r_timeout.fresh);
    assert!(r_timeout.error.as_deref().unwrap_or("").contains("超时"));
    assert_eq!(r_timeout.quota.unwrap().checked_at, old_ts);

    // 3. Rate limit CLI -> returns 300s cooldown + unchanged old_ts fallback.
    let agy_429 = dir.path().join("agy-429");
    fs::write(
        &agy_429,
        "#!/bin/sh\necho '429 Too Many Requests' >&2\nexit 1\n",
    )?;
    fs::set_permissions(&agy_429, fs::Permissions::from_mode(0o755))?;
    let r_429 = quota::refresh_antigravity_quota(
        &store,
        Some(&agy_429),
        None,
        &data_dir,
        &home_dir,
        std::time::Duration::from_secs(15),
    )
    .await?;
    assert!(!r_429.fresh);
    assert!(r_429.error.as_deref().unwrap_or("").contains("限流"));
    assert_eq!(r_429.retry_after_secs, Some(300));
    assert_eq!(r_429.quota.unwrap().checked_at, old_ts);

    // 4. Switch statusLine to Bob (empty quota) + CLI fails -> must NOT leak Alice's 95.7%!
    fs::write(
        &statusline_file,
        serde_json::json!({
            "product": "antigravity",
            "email": "bob@example.com",
            "captured_at": old_ts + 50,
            "quota": {}
        })
        .to_string(),
    )?;
    let r_bob = quota::refresh_antigravity_quota(
        &store,
        Some(&agy_noauth),
        None,
        &data_dir,
        &home_dir,
        std::time::Duration::from_secs(15),
    )
    .await?;
    assert!(!r_bob.fresh);
    assert!(
        r_bob.quota.is_none(),
        "must not leak Alice's cached quota when active account switched to Bob"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn antigravity_cli_failure_keeps_active_bob_official_quota_over_older_alice_disk_snapshot_and_preserves_real_switch()
-> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir()?;
    let data_dir = dir.path().join("data");
    let home_dir = dir.path().join("home");
    fs::create_dir_all(&data_dir)?;
    fs::create_dir_all(&home_dir)?;

    let mock_agy_bob = dir.path().join("agy-bob");
    fs::write(
        &mock_agy_bob,
        r#"#!/bin/sh
if [ "$1" = "usage" ] && [ "$2" = "--json" ]; then
  cat <<'EOF'
{"status":"SUCCESS","email":"bob@example.com","plan_tier":"Google AI Pro","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-5h","window":"5h","remaining_fraction":0.716,"reset_time":"2026-12-05T16:17:34Z"}]}]}}}
EOF
  exit 0
fi
exit 2
"#,
    )?;
    fs::set_permissions(&mock_agy_bob, fs::Permissions::from_mode(0o755))?;

    let mock_agy_fail = dir.path().join("agy-fail");
    fs::write(
        &mock_agy_fail,
        "#!/bin/sh\necho 'network connection failed' >&2\nexit 1\n",
    )?;
    fs::set_permissions(&mock_agy_fail, fs::Permissions::from_mode(0o755))?;

    let db_path = data_dir.join("monitor.sqlite");
    let store = Store::open(&db_path)?;
    store.settings(false, || {
        vec![agent_core::discovery::Agent {
            id: "antigravity".into(),
            name: "Antigravity".into(),
            status: "installed".into(),
            binary: Some(mock_agy_bob.clone()),
        }]
    })?;
    store.select(vec!["antigravity".into()])?;

    // 1. Seed Bob's confirmed official CLI quota (71.6%) into DB as active account.
    let live_bob = quota::refresh_antigravity_quota(
        &store,
        Some(&mock_agy_bob),
        None,
        &data_dir,
        &home_dir,
        std::time::Duration::from_secs(15),
    )
    .await?;
    assert!(live_bob.fresh);
    assert!(live_bob.error.is_none());
    let bob_q = live_bob.quota.expect("Bob official CLI quota must be returned");
    let bob_official_ts = bob_q.checked_at;
    let bob_key = agent_core::store::quota_snapshot_account_key(&bob_q);
    assert_eq!(bob_q.account, "b***@example.com");
    assert_eq!(bob_q.source, "官方 CLI");
    assert_eq!(bob_q.source_kind, "live_query");
    assert!((bob_q.windows[0].remaining_percent.unwrap() - 71.6).abs() < 1e-6);
    assert_eq!(
        store.active_quota_account_key("antigravity")?.as_deref(),
        Some(bob_key.as_str())
    );

    // 2. Place Alice's 95.7% snapshot on disk captured 10 minutes earlier than Bob's official query.
    let statusline_file = data_dir.join("antigravity_statusline.json");
    let alice_ts = bob_official_ts - 600;
    fs::write(
        &statusline_file,
        serde_json::json!({
            "product": "antigravity",
            "email": "alice@example.com",
            "plan_tier": "Google AI Pro",
            "captured_at": alice_ts,
            "quota": {
                "gemini-5h": { "remaining_fraction": 0.957, "reset_time": "2026-12-05T16:17:34Z" }
            }
        })
        .to_string(),
    )?;

    // 3. Simulate CLI query failure -> must return Bob's 71.6%, keep DB active account = Bob,
    //    preserve original official source & timestamp, and NOT write Alice into DB.
    let fb_res = quota::refresh_antigravity_quota(
        &store,
        Some(&mock_agy_fail),
        None,
        &data_dir,
        &home_dir,
        std::time::Duration::from_secs(15),
    )
    .await?;
    assert!(!fb_res.fresh);
    assert!(fb_res.error.is_some());
    let fb_q = fb_res.quota.expect("must fall back to Bob's official quota");
    assert_eq!(fb_q.account, "b***@example.com");
    assert_eq!(agent_core::store::quota_snapshot_account_key(&fb_q), bob_key);
    assert!((fb_q.windows[0].remaining_percent.unwrap() - 71.6).abs() < 1e-6);
    assert_eq!(fb_q.source, "官方 CLI");
    assert_eq!(fb_q.source_kind, "live_query");
    assert_eq!(fb_q.checked_at, bob_official_ts);

    assert_eq!(
        store.active_quota_account_key("antigravity")?.as_deref(),
        Some(bob_key.as_str())
    );
    let persisted = store
        .cached_quota_for("antigravity", None)?
        .expect("Bob's cached quota must stay persisted");
    assert_eq!(persisted.account, "b***@example.com");
    assert!((persisted.windows[0].remaining_percent.unwrap() - 71.6).abs() < 1e-6);
    assert_eq!(persisted.source, "官方 CLI");
    assert_eq!(persisted.source_kind, "live_query");
    assert_eq!(persisted.checked_at, bob_official_ts);
    assert_eq!(
        store.list_quota_snapshots("antigravity")?.len(),
        1,
        "stale Alice snapshot must not be written into DB during Bob fallback"
    );

    // Reopen DB and verify persistence a second time.
    let reopened = Store::open(&db_path)?;
    assert_eq!(
        reopened.active_quota_account_key("antigravity")?.as_deref(),
        Some(bob_key.as_str())
    );
    let reopened_q = reopened
        .cached_quota_for("antigravity", None)?
        .expect("reopened DB must keep Bob's official quota");
    assert_eq!(reopened_q.account, "b***@example.com");
    assert!((reopened_q.windows[0].remaining_percent.unwrap() - 71.6).abs() < 1e-6);
    assert_eq!(reopened_q.source, "官方 CLI");
    assert_eq!(reopened_q.source_kind, "live_query");
    assert_eq!(reopened_q.checked_at, bob_official_ts);
    assert_eq!(reopened.list_quota_snapshots("antigravity")?.len(), 1);

    // 4. Legitimate newer switch to another account (Carol) with empty quota must switch
    //    active account to Carol and return empty state without leaking Bob's 71.6%.
    fs::write(
        &statusline_file,
        serde_json::json!({
            "product": "antigravity",
            "email": "carol@example.com",
            "captured_at": bob_official_ts + 60,
            "quota": {}
        })
        .to_string(),
    )?;
    let carol_id = quota::stable_account_id("antigravity", "carol@example.com").unwrap();
    let carol_key = format!("id:{}", carol_id.to_ascii_lowercase());

    let switch_res = quota::refresh_antigravity_quota(
        &reopened,
        Some(&mock_agy_fail),
        None,
        &data_dir,
        &home_dir,
        std::time::Duration::from_secs(15),
    )
    .await?;
    assert!(!switch_res.fresh);
    assert!(switch_res.error.is_some());
    assert!(
        switch_res.quota.is_none(),
        "real switch to newer empty account must show empty state, never Bob's 71.6%"
    );
    assert_eq!(
        reopened.active_quota_account_key("antigravity")?.as_deref(),
        Some(carol_key.as_str())
    );
    assert!(reopened.cached_quota_for("antigravity", None)?.is_none());

    let reopened_after_switch = Store::open(&db_path)?;
    assert_eq!(
        reopened_after_switch
            .active_quota_account_key("antigravity")?
            .as_deref(),
        Some(carol_key.as_str())
    );
    assert!(
        reopened_after_switch
            .cached_quota_for("antigravity", None)?
            .is_none()
    );
    // Bob's own row remains preserved under Bob's account key.
    let bob_preserved = reopened_after_switch
        .cached_quota_for("antigravity", bob_q.account_id.as_deref())?
        .expect("Bob's isolated row must stay intact");
    assert!((bob_preserved.windows[0].remaining_percent.unwrap() - 71.6).abs() < 1e-6);
    assert_eq!(bob_preserved.source, "官方 CLI");
    assert_eq!(bob_preserved.checked_at, bob_official_ts);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn antigravity_cli_failure_ignores_timestamp_less_same_account_file_with_newer_mtime_and_supports_first_time_local_snapshot()
-> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    use std::time::UNIX_EPOCH;

    let dir = tempdir()?;
    let mock_agy_bob = dir.path().join("agy-bob");
    fs::write(
        &mock_agy_bob,
        r#"#!/bin/sh
if [ "$1" = "usage" ] && [ "$2" = "--json" ]; then
  cat <<'EOF'
{"status":"SUCCESS","email":"bob@example.com","plan_tier":"Google AI Pro","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-5h","window":"5h","remaining_fraction":0.716,"reset_time":"2026-12-05T16:17:34Z"}]}]}}}
EOF
  exit 0
fi
exit 2
"#,
    )?;
    fs::set_permissions(&mock_agy_bob, fs::Permissions::from_mode(0o755))?;

    let mock_agy_fail = dir.path().join("agy-fail");
    fs::write(
        &mock_agy_fail,
        "#!/bin/sh\necho 'network connection failed' >&2\nexit 1\n",
    )?;
    fs::set_permissions(&mock_agy_fail, fs::Permissions::from_mode(0o755))?;

    let bob_timestamp_less_json = serde_json::json!({
        "product": "antigravity",
        "email": "bob@example.com",
        "plan_tier": "Google AI Pro",
        "quota": {
            "gemini-5h": { "remaining_fraction": 0.957, "reset_time": "2026-12-05T16:17:34Z" }
        }
    })
    .to_string();
    let bob_id = quota::stable_account_id("antigravity", "bob@example.com").unwrap();
    let bob_key = format!("id:{}", bob_id.to_ascii_lowercase());

    // Part A: First-time use without official cache still displays attributable local snapshot
    // with its local source labeled.
    {
        let first_data = dir.path().join("first_data");
        let first_home = dir.path().join("first_home");
        fs::create_dir_all(&first_data)?;
        fs::create_dir_all(&first_home)?;
        let first_sl = first_data.join("antigravity_statusline.json");
        fs::write(&first_sl, &bob_timestamp_less_json)?;

        let (parsed_first, has_explicit_ts) = quota::read_antigravity_statusline_with_meta(&first_sl)?;
        assert!(!has_explicit_ts, "fixture JSON must have no capture timestamp field");
        let first_mtime = parsed_first.checked_at;

        let first_db_path = first_data.join("first_time.sqlite");
        let first_store = Store::open(&first_db_path)?;
        first_store.settings(false, || {
            vec![agent_core::discovery::Agent {
                id: "antigravity".into(),
                name: "Antigravity".into(),
                status: "installed".into(),
                binary: Some(mock_agy_fail.clone()),
            }]
        })?;
        first_store.select(vec!["antigravity".into()])?;

        let first_res = quota::refresh_antigravity_quota(
            &first_store,
            Some(&mock_agy_fail),
            None,
            &first_data,
            &first_home,
            std::time::Duration::from_secs(15),
        )
        .await?;
        assert!(!first_res.fresh);
        assert!(first_res.error.is_some());
        let q = first_res
            .quota
            .expect("first-time user without official cache must see attributable local snapshot");
        assert_eq!(q.account, "b***@example.com");
        assert!((q.windows[0].remaining_percent.unwrap() - 95.7).abs() < 1e-6);
        assert_eq!(q.source, "Antigravity CLI statusLine");
        assert_eq!(q.source_kind, "local_snapshot");
        assert_eq!(q.checked_at, first_mtime);
        assert_eq!(
            first_store.active_quota_account_key("antigravity")?.as_deref(),
            Some(bob_key.as_str())
        );

        let reopened_first = Store::open(&first_db_path)?;
        assert_eq!(
            reopened_first.active_quota_account_key("antigravity")?.as_deref(),
            Some(bob_key.as_str())
        );
        let persisted_first = reopened_first
            .cached_quota_for("antigravity", None)?
            .expect("first-time local snapshot must persist across reopen");
        assert!((persisted_first.windows[0].remaining_percent.unwrap() - 95.7).abs() < 1e-6);
        assert_eq!(persisted_first.source, "Antigravity CLI statusLine");
        assert_eq!(persisted_first.source_kind, "local_snapshot");
        assert_eq!(persisted_first.checked_at, first_mtime);
    }

    // Part B: Bob has confirmed official CLI quota (71.6%); rewriting Bob's timestamp-less 95.7%
    // JSON verbatim so its real filesystem mtime > official checked_at MUST NOT overwrite official
    // quota, source, or query time when CLI later fails.
    let data_dir = dir.path().join("official_data");
    let home_dir = dir.path().join("official_home");
    fs::create_dir_all(&data_dir)?;
    fs::create_dir_all(&home_dir)?;

    let db_path = data_dir.join("monitor.sqlite");
    let store = Store::open(&db_path)?;
    store.settings(false, || {
        vec![agent_core::discovery::Agent {
            id: "antigravity".into(),
            name: "Antigravity".into(),
            status: "installed".into(),
            binary: Some(mock_agy_bob.clone()),
        }]
    })?;
    store.select(vec!["antigravity".into()])?;

    let live_res = quota::refresh_antigravity_quota(
        &store,
        Some(&mock_agy_bob),
        None,
        &data_dir,
        &home_dir,
        std::time::Duration::from_secs(15),
    )
    .await?;
    assert!(live_res.fresh);
    assert!(live_res.error.is_none());
    let bob_official = live_res.quota.expect("Bob official CLI quota");
    let bob_official_ts = bob_official.checked_at;
    assert_eq!(bob_official.account, "b***@example.com");
    assert_eq!(bob_official.source, "官方 CLI");
    assert_eq!(bob_official.source_kind, "live_query");
    assert!((bob_official.windows[0].remaining_percent.unwrap() - 71.6).abs() < 1e-6);

    // Genuinely write a timestamp-less file on disk and ensure real mtime > bob_official_ts.
    let statusline_file = data_dir.join("antigravity_statusline.json");
    let mut file_mtime_secs = 0i64;
    for _ in 0..4 {
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        fs::write(&statusline_file, &bob_timestamp_less_json)?;
        file_mtime_secs = fs::metadata(&statusline_file)?
            .modified()?
            .duration_since(UNIX_EPOCH)?
            .as_secs() as i64;
        if file_mtime_secs > bob_official_ts {
            break;
        }
    }
    assert!(
        file_mtime_secs > bob_official_ts,
        "real file mtime ({file_mtime_secs}) must be strictly later than official checked_at ({bob_official_ts})"
    );
    let (disk_parsed, disk_has_explicit_ts) =
        quota::read_antigravity_statusline_with_meta(&statusline_file)?;
    assert!(!disk_has_explicit_ts);
    assert_eq!(disk_parsed.checked_at, file_mtime_secs);
    assert!((disk_parsed.windows[0].remaining_percent.unwrap() - 95.7).abs() < 1e-6);

    // Simulate CLI failure -> both API result and persisted DB must retain Bob's 71.6%,
    // official source "官方 CLI", and original bob_official_ts.
    let fb_res = quota::refresh_antigravity_quota(
        &store,
        Some(&mock_agy_fail),
        None,
        &data_dir,
        &home_dir,
        std::time::Duration::from_secs(15),
    )
    .await?;
    assert!(!fb_res.fresh);
    assert!(fb_res.error.is_some());
    let fb_q = fb_res.quota.expect("must keep Bob's official CLI quota");
    assert_eq!(fb_q.account, "b***@example.com");
    assert!((fb_q.windows[0].remaining_percent.unwrap() - 71.6).abs() < 1e-6);
    assert_eq!(fb_q.source, "官方 CLI");
    assert_eq!(fb_q.source_kind, "live_query");
    assert_eq!(fb_q.checked_at, bob_official_ts);

    assert_eq!(
        store.active_quota_account_key("antigravity")?.as_deref(),
        Some(bob_key.as_str())
    );
    let persisted = store
        .cached_quota_for("antigravity", None)?
        .expect("DB must preserve Bob's official quota");
    assert_eq!(persisted.account, "b***@example.com");
    assert!((persisted.windows[0].remaining_percent.unwrap() - 71.6).abs() < 1e-6);
    assert_eq!(persisted.source, "官方 CLI");
    assert_eq!(persisted.source_kind, "live_query");
    assert_eq!(persisted.checked_at, bob_official_ts);

    // Reopen DB and verify active account, quota value, source, and timestamp again.
    let reopened = Store::open(&db_path)?;
    assert_eq!(
        reopened.active_quota_account_key("antigravity")?.as_deref(),
        Some(bob_key.as_str())
    );
    let reopened_q = reopened
        .cached_quota_for("antigravity", None)?
        .expect("reopened DB must preserve Bob's official quota");
    assert_eq!(reopened_q.account, "b***@example.com");
    assert!((reopened_q.windows[0].remaining_percent.unwrap() - 71.6).abs() < 1e-6);
    assert_eq!(reopened_q.source, "官方 CLI");
    assert_eq!(reopened_q.source_kind, "live_query");
    assert_eq!(reopened_q.checked_at, bob_official_ts);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn antigravity_cli_usage_fixed_official_fixture_matches_pools_and_exact_reset_times()
-> anyhow::Result<()> {
    use std::collections::HashMap;
    use std::os::unix::fs::PermissionsExt;

    let gemini_5h = serde_json::json!({
        "id": "gemini-5h",
        "name": "Five Hour Limit Remaining",
        "window": "5h",
        "remaining_fraction": 0.716,
        "reset_time": "2026-12-05T16:17:34Z"
    });
    let gemini_weekly = serde_json::json!({
        "id": "gemini-weekly",
        "name": "Weekly Limit Remaining",
        "window": "weekly",
        "remaining_fraction": 0.8905,
        "reset_time": "2026-12-09T14:06:22Z"
    });
    let third_party_5h = serde_json::json!({
        "id": "3p-5h",
        "name": "Five Hour Limit Remaining",
        "window": "5h",
        "remaining_fraction": 1,
        "reset_time": "1970-01-01T00:00:00Z"
    });
    let third_party_weekly = serde_json::json!({
        "id": "3p-weekly",
        "name": "Weekly Limit Remaining",
        "window": "weekly",
        "remaining_fraction": 0.425,
        "reset_time": "2026-12-11T08:30:45Z"
    });

    // Hardcoded expected values derived directly from the fixture (never via code under test).
    // Concrete RFC3339 timestamps must match to the exact second; Unix epoch placeholder must map to None.
    let expected_pools: &[(&str, f64, Option<i64>, Option<u64>)] = &[
        ("gemini-5h", 71.6, Some(1_796_487_454), Some(300)),
        ("gemini-weekly", 89.05, Some(1_796_825_182), Some(10080)),
        ("3p-5h", 100.0, None, Some(300)),
        ("3p-weekly", 42.5, Some(1_796_977_845), Some(10080)),
    ];

    // Verify both standard and deliberately shuffled group/bucket orders produce identical pool-ID results.
    let fixtures = [
        serde_json::json!({
            "conversation_id": "",
            "status": "SUCCESS",
            "response": "ok",
            "duration_seconds": 0,
            "num_turns": 0,
            "usage": {"input_tokens": 123456, "output_tokens": 7890, "total_tokens": 131346},
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {"name": "Gemini Models", "buckets": [&gemini_weekly, &gemini_5h]},
                        {"name": "Claude and GPT models", "buckets": [&third_party_weekly, &third_party_5h]}
                    ]
                }
            }
        }),
        serde_json::json!({
            "conversation_id": "",
            "status": "SUCCESS",
            "response": "ok",
            "duration_seconds": 0,
            "num_turns": 0,
            "usage": {"input_tokens": 123456, "output_tokens": 7890, "total_tokens": 131346},
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {"name": "Claude and GPT models", "buckets": [&third_party_5h, &third_party_weekly]},
                        {"name": "Gemini Models", "buckets": [&gemini_5h, &gemini_weekly]}
                    ]
                }
            }
        }),
    ];

    for (idx, fixture) in fixtures.iter().enumerate() {
        let dir = tempdir()?;
        let data_dir = dir.path().join("data");
        let home_dir = dir.path().join("home");
        fs::create_dir_all(&data_dir)?;
        fs::create_dir_all(&home_dir)?;

        let fixture_path = dir.path().join("fixture.json");
        fs::write(&fixture_path, fixture.to_string())?;

        let quoted_fixture = fixture_path.to_string_lossy().replace('\'', "'\\''");
        let mock_agy = dir.path().join("agy");
        fs::write(
            &mock_agy,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"usage\" ] && [ \"$2\" = \"--json\" ]; then\n  cat '{quoted_fixture}'\n  exit 0\nfi\nexit 2\n"
            ),
        )?;
        fs::set_permissions(&mock_agy, fs::Permissions::from_mode(0o755))?;

        let store = Store::open(&data_dir.join("monitor.sqlite"))?;
        store.settings(false, || {
            vec![agent_core::discovery::Agent {
                id: "antigravity".into(),
                name: "Antigravity".into(),
                status: "installed".into(),
                binary: Some(mock_agy.clone()),
            }]
        })?;
        store.select(vec!["antigravity".into()])?;

        let res = quota::refresh_antigravity_quota(
            &store,
            Some(&mock_agy),
            None,
            &data_dir,
            &home_dir,
            std::time::Duration::from_secs(15),
        )
        .await?;

        assert!(
            res.fresh,
            "fixture #{idx}: expected fresh=true, error={:?}",
            res.error
        );
        assert!(res.error.is_none(), "fixture #{idx}: unexpected error {:?}", res.error);

        let q = res.quota.expect("must return parsed official CLI quota");
        assert_eq!(q.source, "官方 CLI");
        assert_eq!(q.source_kind, "live_query");
        assert_eq!(q.windows.len(), expected_pools.len());

        let by_pool: HashMap<&str, &quota::Window> =
            q.windows.iter().map(|w| (w.pool.as_str(), w)).collect();
        assert_eq!(
            by_pool.len(),
            expected_pools.len(),
            "fixture #{idx}: duplicate pool IDs detected"
        );

        for &(pool_id, expected_pct, expected_reset, expected_mins) in expected_pools {
            let w = by_pool
                .get(pool_id)
                .unwrap_or_else(|| panic!("fixture #{idx}: missing pool {pool_id}"));
            let actual_pct = w
                .remaining_percent
                .unwrap_or_else(|| panic!("fixture #{idx}: pool {pool_id} missing remaining_percent"));
            assert!(
                (actual_pct - expected_pct).abs() < 1e-9,
                "fixture #{idx}: pool {pool_id} remaining_percent mismatch: actual={actual_pct}, expected={expected_pct}"
            );
            assert_eq!(
                w.reset, expected_reset,
                "fixture #{idx}: pool {pool_id} reset timestamp must match to the exact second"
            );
            assert_eq!(w.minutes, expected_mins);
            assert!(!w.disabled);
        }
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
#[ignore]
async fn live_real_agy_cli_connectivity() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let is_exec = |p: &std::path::Path| -> bool {
        p.metadata()
            .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
            .unwrap_or(false)
    };

    let agy = if let Some(raw) = std::env::var_os("AGENT_USE_AGY_BIN")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("AGY_BIN").filter(|v| !v.is_empty()))
    {
        let p = std::path::PathBuf::from(raw);
        anyhow::ensure!(
            is_exec(&p),
            "configured agy CLI binary is not executable: {}",
            p.display()
        );
        p
    } else {
        let path_var = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&path_var)
            .map(|dir| dir.join("agy"))
            .find(|candidate| is_exec(candidate))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "real agy CLI not found in PATH (set AGENT_USE_AGY_BIN or AGY_BIN to specify it)"
                )
            })?
    };

    let dir = tempdir()?;
    let data_dir = dir.path().join("data");
    let home_dir = dir.path().join("home");
    fs::create_dir_all(&data_dir)?;
    fs::create_dir_all(&home_dir)?;

    let store = Store::open(&data_dir.join("monitor.sqlite"))?;
    store.settings(false, || {
        vec![agent_core::discovery::Agent {
            id: "antigravity".into(),
            name: "Antigravity".into(),
            status: "installed".into(),
            binary: Some(agy.clone()),
        }]
    })?;
    store.select(vec!["antigravity".into()])?;

    // Perform exactly ONE live query through the application refresh entry point.
    let app_res = quota::refresh_antigravity_quota(
        &store,
        Some(&agy),
        None,
        &data_dir,
        &home_dir,
        std::time::Duration::from_secs(25),
    )
    .await?;
    assert!(
        app_res.error.is_none(),
        "real agy CLI query returned error: {:?} (message={:?})",
        app_res.error,
        app_res.message
    );
    assert!(
        app_res.fresh,
        "expected fresh=true from real agy CLI refresh (message={:?})",
        app_res.message
    );
    let app_q = app_res.quota.expect("app live quota");
    assert_eq!(app_q.source, "官方 CLI");
    assert_eq!(app_q.source_kind, "live_query");
    assert!(
        !app_q.windows.is_empty(),
        "real agy CLI must return at least one valid quota pool"
    );
    for w in &app_q.windows {
        assert!(!w.pool.trim().is_empty(), "quota pool ID must not be empty");
        if let Some(pct) = w.remaining_percent {
            assert!(
                (0.0..=100.0).contains(&pct),
                "pool {} remaining_percent out of range: {pct}",
                w.pool
            );
        }
        if let Some(ts) = w.reset {
            assert!(
                ts > 0,
                "pool {} reset placeholder 0 should have been normalized to None",
                w.pool
            );
        }
        assert!(
            w.remaining_percent.is_some()
                || w.remaining_amount.is_some()
                || w.reset.is_some()
                || w.disabled,
            "pool {} must contain at least one valid quota field",
            w.pool
        );
        println!(
            "LIVE_OK agy={} pool={} remaining_pct={:?} reset={:?}",
            agy.display(),
            w.pool,
            w.remaining_percent,
            w.reset
        );
    }
    Ok(())
}

#[tokio::test]
async fn statusline_refreshes_changed_local_quota_and_preserves_named_account() -> anyhow::Result<()>
{
    use std::time::UNIX_EPOCH;

    for cli_unavailable in [false, true] {
        let dir = tempdir()?;
        let root = dir.path();
        let db = root.join("monitor.sqlite");
        let store = Store::open(&db)?;
        store.settings(false, || vec![agent("antigravity", "installed")])?;
        store.select(vec!["antigravity".into()])?;
        let missing_cli = root.join("missing-agy");
        let binary = cli_unavailable.then_some(missing_cli.as_path());
        let file = root.join("antigravity_statusline.json");
        let refresh = || {
            quota::refresh_antigravity_quota(
                &store,
                binary,
                Some(&file),
                root,
                root,
                Duration::from_secs(1),
            )
        };
        let write = |payload: &serde_json::Value, ts| -> anyhow::Result<()> {
            fs::write(&file, payload.to_string())?;
            fs::File::open(&file)?.set_modified(UNIX_EPOCH + Duration::from_secs(ts))?;
            Ok(())
        };
        let mut local = json!({
            "email":"bob@example.org",
            "quota":{"gemini-5h":{"remaining_fraction":0.957, "reset_in_seconds":120}}
        });
        write(&local, 1000)?;
        let first = refresh().await?.quota.unwrap();
        assert_eq!(first.checked_at, 1000);
        write(&local, 1010)?;
        assert_eq!(refresh().await?.quota.unwrap(), first);
        local["quota"]["gemini-5h"]["remaining_fraction"] = json!(0.716);
        write(&local, 1020)?;
        let changed = refresh().await?.quota.unwrap();
        assert_eq!(changed.checked_at, 1020);
        assert_eq!(changed.source_kind, "local_snapshot");
        assert!((changed.windows[0].remaining_percent.unwrap() - 71.6).abs() < 1e-8);
        assert_eq!(changed.windows[0].reset, Some(1140));
        let saved = Store::open(&db)?
            .cached_quota_for("antigravity", None)?
            .unwrap();
        assert_eq!(saved.checked_at, changed.checked_at);
        assert_eq!(saved.account_id, changed.account_id);
        assert_eq!(
            saved.windows[0].remaining_percent,
            changed.windows[0].remaining_percent
        );
        write(&local, 1025)?;
        assert_eq!(refresh().await?.quota.unwrap(), saved);

        let live = quota::parse_antigravity_cli_usage_value(
            &json!({
                "email":"bob@example.org", "command":{"data":{"groups":[{"buckets":[
                    {"id":"gemini-5h","remaining_fraction":0.73}
                ]}]}}
            }),
            1030,
        )?;
        store.merge_quota_for("antigravity", &live)?;
        let key = store.active_quota_account_key("antigravity")?;
        for captured_at in [None, Some(1050)] {
            let mut anon = local.clone();
            anon.as_object_mut().unwrap().remove("email");
            if let Some(ts) = captured_at {
                anon["captured_at"] = json!(ts);
            }
            write(&anon, 1060)?;
            assert_eq!(refresh().await?.quota.unwrap(), live);
            let reopened = Store::open(&db)?;
            assert_eq!(reopened.active_quota_account_key("antigravity")?, key);
            assert_eq!(
                reopened.list_quota_snapshots("antigravity")?,
                vec![live.clone()]
            );
        }
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn deepseek_balance_mock_http_covers_normal_zero_invalid_replace_offline_and_secret_hygiene(
) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir()?;
    let mock_reply_path = dir.path().join("mock_reply.json");
    let mock_audit_path = dir.path().join("mock_audit.jsonl");
    let mock_curl = dir.path().join("mock-curl");
    fs::write(
        &mock_curl,
        format!(
            r#"#!/usr/bin/env python3
import json, pathlib, sys
stdin_cfg = sys.stdin.read()
audit = {{"argv": sys.argv[1:], "stdin": stdin_cfg}}
with open({audit:?}, "a", encoding="utf-8") as f:
    f.write(json.dumps(audit) + "\n")
reply = json.loads(pathlib.Path({reply:?}).read_text(encoding="utf-8"))
exit_code = int(reply.get("exit_code", 0))
if exit_code != 0:
    sys.stderr.write(reply.get("stderr", "curl transport error"))
    sys.exit(exit_code)
body = reply.get("body", "")
status = int(reply.get("status", 200))
sys.stdout.write(f"{{body}}\n{{status}}")
"#,
            audit = mock_audit_path.to_string_lossy(),
            reply = mock_reply_path.to_string_lossy()
        ),
    )?;
    fs::set_permissions(&mock_curl, fs::Permissions::from_mode(0o700))?;

    let set_reply = |val: serde_json::Value| -> anyhow::Result<()> {
        fs::write(&mock_reply_path, val.to_string())?;
        Ok(())
    };
    let last_audit = || -> anyhow::Result<serde_json::Value> {
        let content = fs::read_to_string(&mock_audit_path)?;
        let last = content.lines().last().expect("expected mock curl invocation");
        Ok(serde_json::from_str(last)?)
    };

    let mock_url = deepseek::DEFAULT_BALANCE_URL;
    let db_path = dir.path().join("deepseek_balance.sqlite");
    let store = Store::open(&db_path)?;
    let key_store = deepseek::MemoryKeyStore::with_key(None);

    // Without DeepSeek.app or API key, deepseek starts missing; configuring key makes it available & selectable.
    let initial = store.settings(false, || discovery::scan_with_options(dir.path(), false))?;
    assert_eq!(
        initial
            .agents
            .iter()
            .find(|a| a.id == "deepseek")
            .unwrap()
            .status,
        "missing"
    );

    let key1 = "sk-ds-secret-acct-one-99999";
    deepseek::set_api_key_with_store(&store, &key_store, key1)?;
    let synced = store.sync_provider_availability("deepseek", true)?.unwrap();
    assert_eq!(
        synced
            .agents
            .iter()
            .find(|a| a.id == "deepseek")
            .unwrap()
            .status,
        "installed"
    );
    store.select(vec!["deepseek".into()])?;

    // 1. Normal balance: total 12.34, topped_up 10.00, granted 2.34 (no percentage / windows / countdown).
    set_reply(json!({
        "status": 200,
        "body": json!({
            "is_available": true,
            "balance_infos": [{
                "currency": "CNY",
                "total_balance": "12.34",
                "granted_balance": "2.34",
                "topped_up_balance": "10.00"
            }]
        }).to_string()
    }))?;
    let res1 = deepseek::refresh_balance_with_curl_bin(
        &store,
        &key_store,
        None,
        &mock_curl,
        mock_url,
        Duration::from_secs(5),
    )
    .await?;
    assert!(res1.fresh, "expected fresh balance, got: {res1:?}");
    assert!(res1.error.is_none());
    let q1 = res1.quota.expect("balance quota should exist");
    assert!(q1.windows.is_empty(), "DeepSeek must never invent quota windows or percentages");
    assert_eq!(q1.balance_available, Some(true));
    assert_eq!(
        q1.balances,
        vec![quota::BalanceInfo {
            currency: "CNY".into(),
            total_balance: "12.34".into(),
            granted_balance: "2.34".into(),
            topped_up_balance: "10.00".into(),
        }]
    );
    // Secret hygiene: API key passed via stdin config, NEVER in process argv!
    let audit1 = last_audit()?;
    assert!(
        !audit1["argv"].to_string().contains(key1),
        "API Key must NEVER appear in process argv"
    );
    assert!(
        audit1["stdin"]
            .as_str()
            .unwrap()
            .contains(&format!("Authorization: Bearer {key1}")),
        "Authorization header must be piped via curl --config -"
    );

    // Verify persistence across DB reopen AND strict secret hygiene (key NEVER appears in SQLite file bytes).
    let reopened = Store::open(&db_path)?;
    let cached1 = deepseek::cached_balance_for_current_key(&reopened, &key_store, None)?
        .expect("cached DeepSeek balance should survive restart");
    assert_eq!(cached1.balances, q1.balances);
    let sqlite_bytes = fs::read(&db_path)?;
    assert!(
        !sqlite_bytes
            .windows(key1.len())
            .any(|w| w == key1.as_bytes()),
        "Raw DeepSeek API Key must NEVER be persisted in SQLite"
    );

    // 2. Refresh failure (offline / curl exit code 7) preserves previous cached 12.34 balance & original checked_at.
    set_reply(json!({
        "exit_code": 7,
        "stderr": format!("curl: (7) Failed to connect for key {key1}")
    }))?;
    let res_offline = deepseek::refresh_balance_with_curl_bin(
        &store,
        &key_store,
        None,
        &mock_curl,
        mock_url,
        Duration::from_secs(5),
    )
    .await?;
    assert!(!res_offline.fresh);
    assert!(res_offline.error.as_deref().unwrap().contains("无法连接"));
    assert!(!res_offline.error.as_deref().unwrap().contains(key1));
    let fallback_q = res_offline.quota.expect("previous cached balance must be preserved on error");
    assert_eq!(fallback_q.balances[0].total_balance, "12.34");
    assert_eq!(fallback_q.checked_at, q1.checked_at);

    // 3. Rate limit (HTTP 429) triggers 300s cooldown and keeps cached balance.
    set_reply(json!({
        "status": 429,
        "body": json!({"error": {"message": "rate limit"}}).to_string()
    }))?;
    let res_429 = deepseek::refresh_balance_with_curl_bin(
        &store,
        &key_store,
        None,
        &mock_curl,
        mock_url,
        Duration::from_secs(5),
    )
    .await?;
    assert!(!res_429.fresh);
    assert_eq!(res_429.retry_after_secs, Some(300));
    assert_eq!(res_429.quota.unwrap().balances[0].total_balance, "12.34");

    // 4. Multi-currency response preserves each currency separately.
    set_reply(json!({
        "status": 200,
        "body": json!({
            "is_available": true,
            "balance_infos": [
                {"currency": "CNY", "total_balance": "12.34", "granted_balance": "2.34", "topped_up_balance": "10.00"},
                {"currency": "USD", "total_balance": "5.50", "granted_balance": "0.50", "topped_up_balance": "5.00"}
            ]
        }).to_string()
    }))?;
    let res_multi = deepseek::refresh_balance_with_curl_bin(
        &store,
        &key_store,
        None,
        &mock_curl,
        mock_url,
        Duration::from_secs(5),
    )
    .await?;
    assert_eq!(res_multi.quota.as_ref().unwrap().balances.len(), 2);
    assert_eq!(res_multi.quota.as_ref().unwrap().balances[1].currency, "USD");
    assert_eq!(res_multi.quota.as_ref().unwrap().balances[1].total_balance, "5.50");

    // 5. Zero balance response is stored and displayed as 0.00 (never replaced by fake % or old balance).
    set_reply(json!({
        "status": 200,
        "body": json!({
            "is_available": false,
            "balance_infos": [{
                "currency": "CNY",
                "total_balance": "0.00",
                "granted_balance": "0.00",
                "topped_up_balance": "0.00"
            }]
        }).to_string()
    }))?;
    let res_zero = deepseek::refresh_balance_with_curl_bin(
        &store,
        &key_store,
        None,
        &mock_curl,
        mock_url,
        Duration::from_secs(5),
    )
    .await?;
    assert!(res_zero.fresh);
    let q_zero = res_zero.quota.unwrap();
    assert_eq!(q_zero.balance_available, Some(false));
    assert_eq!(q_zero.balances[0].total_balance, "0.00");

    // 6. Replacing API key immediately clears old account's cached balance; invalid key returns 401 cleanly.
    let key_invalid = "sk-ds-invalid-secret-88888";
    deepseek::set_api_key_with_store(&store, &key_store, key_invalid)?;
    assert!(
        deepseek::cached_balance_for_current_key(&store, &key_store, None)?.is_none(),
        "replacing API key must clear old account balance immediately"
    );
    set_reply(json!({
        "status": 401,
        "body": json!({"error": {"message": "invalid api key"}}).to_string()
    }))?;
    let res_401 = deepseek::refresh_balance_with_curl_bin(
        &store,
        &key_store,
        None,
        &mock_curl,
        mock_url,
        Duration::from_secs(5),
    )
    .await?;
    assert!(!res_401.fresh);
    assert!(res_401.quota.is_none());
    let err401 = res_401.error.unwrap();
    assert!(err401.contains("无效") || err401.contains("失效"));
    assert!(!err401.contains(key_invalid));

    // 7. Replacing with valid account 2 queries new balance; removing key clears cache; env fallback works.
    let key2 = "sk-ds-secret-acct-two-77777";
    deepseek::set_api_key_with_store(&store, &key_store, key2)?;
    set_reply(json!({
        "status": 200,
        "body": json!({
            "is_available": true,
            "balance_infos": [{
                "currency": "CNY",
                "total_balance": "88.80",
                "granted_balance": "0.00",
                "topped_up_balance": "88.80"
            }]
        }).to_string()
    }))?;
    let res2 = deepseek::refresh_balance_with_curl_bin(
        &store,
        &key_store,
        None,
        &mock_curl,
        mock_url,
        Duration::from_secs(5),
    )
    .await?;
    assert_eq!(res2.quota.unwrap().balances[0].total_balance, "88.80");

    deepseek::remove_api_key_with_store(&store, &key_store)?;
    assert!(store.cached_quota_for("deepseek", None)?.is_none());
    let st_removed = deepseek::status_with_store(&store, &key_store, None, false)?;
    assert!(!st_removed.configured);
    assert_eq!(st_removed.source, "none");

    // Env var fallback works without Keychain entry.
    let st_env = deepseek::status_with_store(&store, &key_store, Some("sk-ds-env-66666"), false)?;
    assert!(st_env.configured);
    assert_eq!(st_env.source, "env");
    let res_env = deepseek::refresh_balance_with_curl_bin(
        &store,
        &key_store,
        Some("sk-ds-env-66666"),
        &mock_curl,
        mock_url,
        Duration::from_secs(5),
    )
    .await?;
    assert!(res_env.fresh);
    assert_eq!(res_env.quota.unwrap().balances[0].total_balance, "88.80");

    Ok(())
}

#[test]
fn deepseek_usage_import_accounting_dedup_reopen_disable_and_codex_overlap() -> anyhow::Result<()> {
    use chrono::{FixedOffset, NaiveDate};

    let tz = FixedOffset::east_opt(8 * 3600).unwrap();
    let today = NaiveDate::from_ymd_opt(2026, 12, 6).unwrap();

    // Protocol verification without total_tokens: cache hit & reasoning subfields must NEVER be double-counted,
    // and SSE streaming chunks with the same response_id keep only the final usage.
    let proto_sample = [
        // Chat Completions without total_tokens: prompt=1000 (includes cache hit 800 + miss 200), completion=200 (includes reasoning 120) -> 1200!
        json!({
            "id": "chatcmpl-proto-chat",
            "model": "deepseek-chat",
            "created": 1796520000,
            "usage": {
                "prompt_tokens": 1000,
                "prompt_cache_hit_tokens": 800,
                "prompt_cache_miss_tokens": 200,
                "completion_tokens": 200,
                "completion_tokens_details": {"reasoning_tokens": 120}
            }
        })
        .to_string(),
        // Responses API without total_tokens: input=1000 (includes cached 800), output=200 (includes reasoning 50) -> 1200!
        json!({
            "type": "response.completed",
            "response": {
                "id": "resp-proto-responses",
                "model": "deepseek-reasoner",
                "created_at": 1796520010,
                "usage": {
                    "input_tokens": 1000,
                    "input_tokens_details": {"cached_tokens": 800},
                    "output_tokens": 200,
                    "output_tokens_details": {"reasoning_tokens": 50}
                }
            }
        })
        .to_string(),
        // Streaming SSE chunks with identical id: only final usage (500) is kept!
        format!(
            "data: {}",
            json!({"id":"chatcmpl-stream-1","object":"chat.completion.chunk","model":"deepseek-chat","created":1796520020,"choices":[{"index":0,"delta":{"content":"hi"},"finish_reason":null}],"usage":{"prompt_tokens":300,"completion_tokens":50,"total_tokens":350}})
        ),
        format!(
            "data: {}",
            json!({"id":"chatcmpl-stream-1","object":"chat.completion.chunk","model":"deepseek-chat","created":1796520021,"choices":[],"usage":{"prompt_tokens":300,"completion_tokens":200,"total_tokens":500}})
        ),
        "data: [DONE]".to_string(),
    ]
    .join("\n");
    let (proto_recs, proto_skipped) =
        deepseek::parse_usage_records(&proto_sample, deepseek::SOURCE_OPEN_PLATFORM_API)?;
    assert_eq!(proto_skipped, 0);
    assert_eq!(proto_recs.len(), 3);
    assert_eq!(proto_recs[0].tokens, 1200);
    assert_eq!(proto_recs[1].tokens, 1200);
    assert_eq!(proto_recs[2].tokens, 500);

    // Acceptance check 2: yesterday 900 tokens + today 1,200 tokens (input 1,000 incl. cache hit 800, output 200).
    let dir = tempdir()?;
    let db_path = dir.path().join("deepseek_usage.sqlite");
    let store = Store::open(&db_path)?;
    store.settings(false, || {
        vec![agent("codex", "installed"), agent("deepseek", "installed")]
    })?;
    // Enable ONLY DeepSeek first.
    store.select(vec!["deepseek".into()])?;

    let dataset = [
        json!({
            "id": "chatcmpl-ds-yesterday",
            "timestamp": "2026-12-05T15:00:00+08:00",
            "source": "open_platform_api",
            "usage": {
                "prompt_tokens": 700,
                "completion_tokens": 200,
                "total_tokens": 900
            }
        })
        .to_string(),
        json!({
            "id": "chatcmpl-ds-today",
            "timestamp": "2026-12-06T10:30:00+08:00",
            "source": "open_platform_api",
            "usage": {
                "prompt_tokens": 1000,
                "prompt_cache_hit_tokens": 800,
                "prompt_cache_miss_tokens": 200,
                "completion_tokens": 200,
                "total_tokens": 1200
            }
        })
        .to_string(),
    ]
    .join("\n");

    let imp1 =
        deepseek::import_usage_records(&store, &dataset, deepseek::SOURCE_OPEN_PLATFORM_API)?;
    assert_eq!(imp1.imported, 2);
    assert_eq!(imp1.duplicates, 0);
    assert_eq!(imp1.total_tokens_imported, 2100);

    let ov1 = history::dashboard_stats_with_tz(&store, None, today, &tz)?;
    assert_eq!(ov1.tokens_1d, Some(1200));
    assert_eq!(ov1.tokens_30d, Some(2100));
    assert_eq!(ov1.tokens_total, Some(2100));

    let ds1 = history::dashboard_stats_with_tz(&store, Some("deepseek"), today, &tz)?;
    assert_eq!(ds1.tokens_1d, Some(1200));
    assert_eq!(ds1.tokens_30d, Some(2100));
    assert_eq!(ds1.tokens_total, Some(2100));

    // Re-importing the exact same file & reopening DB must keep counts identical.
    let imp2 =
        deepseek::import_usage_records(&store, &dataset, deepseek::SOURCE_OPEN_PLATFORM_API)?;
    assert_eq!(imp2.imported, 0);
    assert_eq!(imp2.duplicates, 2);
    assert_eq!(imp2.total_tokens_imported, 0);

    let reopened = Store::open(&db_path)?;
    let ov_reopen = history::dashboard_stats_with_tz(&reopened, None, today, &tz)?;
    assert_eq!(ov_reopen.tokens_1d, Some(1200));
    assert_eq!(ov_reopen.tokens_30d, Some(2100));
    assert_eq!(ov_reopen.tokens_total, Some(2100));

    // Disabling DeepSeek removes its 2,100 tokens from Overview, while History keeps all records queryable.
    reopened.select(vec![])?;
    let ov_disabled = history::dashboard_stats_with_tz(&reopened, None, today, &tz)?;
    assert_eq!(ov_disabled.tokens_1d, None);
    assert_eq!(ov_disabled.tokens_30d, None);
    assert_eq!(ov_disabled.tokens_total, None);

    let hist_all = history::query_with_tz(
        &reopened,
        Granularity::Month,
        0,
        None,
        None,
        None,
        today,
        &tz,
    )?;
    assert_eq!(hist_all.summary.verified_tokens, Some(2100));
    assert!(hist_all
        .available_providers
        .iter()
        .any(|p| p.id == "deepseek" && !p.enabled));
    let hist_ds = history::query_with_tz(
        &reopened,
        Granularity::Month,
        0,
        Some("deepseek"),
        None,
        None,
        today,
        &tz,
    )?;
    assert_eq!(hist_ds.summary.verified_tokens, Some(2100));

    // Cross-client deduplication: Codex calls DeepSeek with response_id `resp-shared-codex-ds` (1,200 tokens),
    // and the same response is also imported under DeepSeek (third_party_client).
    // With BOTH Codex and DeepSeek enabled, Overview and History all-providers must NOT double-count it!
    reopened.select(vec!["codex".into(), "deepseek".into()])?;
    let ts_shared =
        chrono::DateTime::parse_from_rfc3339("2026-12-06T14:00:00+08:00")?.timestamp();
    reopened.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy)
         VALUES('codex','codex-s1','resp-shared-codex-ds',?1,1200,?2,1,0)",
        rusqlite::params![ts_shared, ts_shared * 1_000_000_000],
    )?;

    let shared_import = json!({
        "type": "token_usage_record",
        "timestamp": "2026-12-06T14:00:00+08:00",
        "payload": {
            "session_id": "codex-s1",
            "response_id": "resp-shared-codex-ds",
            "model": "deepseek-chat",
            "usage": {"prompt_tokens": 1000, "completion_tokens": 200, "total_tokens": 1200}
        }
    })
    .to_string();
    let imp_shared = deepseek::import_usage_records(
        &reopened,
        &shared_import,
        deepseek::SOURCE_THIRD_PARTY_CLIENT,
    )?;
    assert_eq!(imp_shared.imported, 1);
    assert_eq!(imp_shared.cross_client_overlaps, 1);

    // Overview: yesterday 900 + today 1,200 (direct) + today 1,200 (shared ONCE, not twice!) = today 2,400, total 3,300!
    let ov_both = history::dashboard_stats_with_tz(&reopened, None, today, &tz)?;
    assert_eq!(ov_both.tokens_1d, Some(2400));
    assert_eq!(ov_both.tokens_30d, Some(3300));
    assert_eq!(ov_both.tokens_total, Some(3300));

    // History "全部有历史平台" also counts shared request ONCE (3,300), while individual tabs show their own totals.
    let hist_both = history::query_with_tz(
        &reopened,
        Granularity::Month,
        0,
        None,
        None,
        None,
        today,
        &tz,
    )?;
    assert_eq!(hist_both.summary.verified_tokens, Some(3300));
    let sum_providers: i64 = hist_both
        .summary
        .providers
        .iter()
        .filter_map(|p| p.verified_tokens)
        .sum();
    assert_eq!(sum_providers, 3300);

    // Source breakdown cleanly separates 开放平台 API (2,100) and 第三方客户端 (1,200).
    let sources = deepseek::usage_source_summaries(&reopened)?;
    assert_eq!(sources.len(), 2);
    assert!(sources
        .iter()
        .any(|s| s.source == "open_platform_api" && s.label == "开放平台 API" && s.tokens == 2100));
    assert!(sources
        .iter()
        .any(|s| s.source == "third_party_client" && s.label == "第三方客户端" && s.tokens == 1200));

    Ok(())
}

#[test]
fn deepseek_import_rejects_other_models_and_marks_unattributed_third_party_unverifiable(
) -> anyhow::Result<()> {
    use chrono::{FixedOffset, NaiveDate};

    let tz = FixedOffset::east_opt(8 * 3600).unwrap();
    let today = NaiveDate::from_ymd_opt(2026, 12, 6).unwrap();
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("model_filter.sqlite"))?;
    store.settings(false, || vec![agent("deepseek", "installed")])?;
    store.select(vec!["deepseek".into()])?;

    // Mixed file containing:
    // 1. GPT-4o (1200 tokens) -> MUST be skipped as other platform
    // 2. DeepSeek-chat (900 tokens) -> MUST be imported
    // 3. Unattributed record missing model & provider -> MUST be marked unverifiable ("无法核验")
    let mixed_file = [
        json!({
            "id": "chatcmpl-gpt4o-1",
            "model": "gpt-4o",
            "timestamp": "2026-12-06T10:00:00+08:00",
            "usage": {"prompt_tokens": 1000, "completion_tokens": 200, "total_tokens": 1200}
        })
        .to_string(),
        json!({
            "id": "chatcmpl-deepseek-1",
            "model": "deepseek-chat",
            "timestamp": "2026-12-06T10:05:00+08:00",
            "usage": {"prompt_tokens": 700, "completion_tokens": 200, "total_tokens": 900}
        })
        .to_string(),
        json!({
            "id": "chatcmpl-unknown-model-1",
            "timestamp": "2026-12-06T10:10:00+08:00",
            "usage": {"prompt_tokens": 400, "completion_tokens": 100, "total_tokens": 500}
        })
        .to_string(),
    ]
    .join("\n");

    let res =
        deepseek::import_usage_records(&store, &mixed_file, deepseek::SOURCE_OPEN_PLATFORM_API)?;
    assert_eq!(res.imported, 1);
    assert_eq!(res.skipped_other_platform, 1);
    assert_eq!(res.unverifiable, 1);
    assert_eq!(res.total_tokens_imported, 900);

    let stats = history::dashboard_stats_with_tz(&store, Some("deepseek"), today, &tz)?;
    assert_eq!(stats.tokens_1d, Some(900));
    assert_eq!(stats.tokens_total, Some(900));
    assert_eq!(stats.steps_total, 1);

    // Third-party mixed log missing attribution evidence (Codex token_usage_record / Claude assistant / generic third-party)
    // plus explicit Claude/OpenAI records: ONLY records with DeepSeek evidence can enter!
    let third_party_log = [
        json!({
            "type": "token_usage_record",
            "timestamp": "2026-12-06T11:00:00+08:00",
            "payload": {
                "session_id": "s1",
                "response_id": "resp-no-model-codex",
                "usage": {"total_tokens": 600}
            }
        })
        .to_string(),
        json!({
            "type": "assistant",
            "timestamp": "2026-12-06T11:01:00+08:00",
            "message": {
                "id": "msg-claude-sonnet",
                "model": "claude-3-7-sonnet",
                "usage": {"input_tokens": 500, "output_tokens": 100}
            }
        })
        .to_string(),
        json!({
            "id": "resp-3p-no-model",
            "timestamp": "2026-12-06T11:02:00+08:00",
            "source": "third_party_client",
            "usage": {"total_tokens": 777}
        })
        .to_string(),
    ]
    .join("\n");

    let res_3p = deepseek::import_usage_records(
        &store,
        &third_party_log,
        deepseek::SOURCE_THIRD_PARTY_CLIENT,
    )?;
    assert_eq!(res_3p.imported, 0);
    assert_eq!(res_3p.skipped_other_platform, 1);
    assert_eq!(res_3p.unverifiable, 2);
    assert_eq!(res_3p.total_tokens_imported, 0);

    // DeepSeek total stays strictly 900.
    let stats_after = history::dashboard_stats_with_tz(&store, Some("deepseek"), today, &tz)?;
    assert_eq!(stats_after.tokens_total, Some(900));
    assert_eq!(stats_after.steps_total, 1);
    Ok(())
}

#[test]
fn deepseek_streaming_intermediate_then_final_across_files_and_legacy_upgrade() -> anyhow::Result<()> {
    use chrono::{FixedOffset, NaiveDate};

    let tz = FixedOffset::east_opt(8 * 3600).unwrap();
    let today = NaiveDate::from_ymd_opt(2026, 12, 6).unwrap();
    let dir = tempdir()?;
    let db_path = dir.path().join("streaming_upgrade.sqlite");
    let store = Store::open(&db_path)?;
    store.settings(false, || vec![agent("deepseek", "installed")])?;
    store.select(vec!["deepseek".into()])?;

    // Part A: File 1 imports in-progress streaming chunk (350 tokens, finish_reason: null).
    // Verified totals MUST remain empty (do not count intermediate chunk as verified!).
    let file1_in_progress = json!({
        "id": "chatcmpl-stream-split-1",
        "object": "chat.completion.chunk",
        "model": "deepseek-chat",
        "timestamp": "2026-12-06T10:00:00+08:00",
        "choices": [{"index": 0, "delta": {"content": "partial"}, "finish_reason": null}],
        "usage": {"prompt_tokens": 300, "completion_tokens": 50, "total_tokens": 350}
    })
    .to_string();
    let imp1 = deepseek::import_usage_records(
        &store,
        &file1_in_progress,
        deepseek::SOURCE_OPEN_PLATFORM_API,
    )?;
    assert_eq!(imp1.imported, 0);
    assert_eq!(imp1.in_progress, 1);
    assert_eq!(imp1.total_tokens_imported, 0);
    let stats_mid = history::dashboard_stats_with_tz(&store, Some("deepseek"), today, &tz)?;
    assert_eq!(stats_mid.tokens_1d, None);
    assert_eq!(stats_mid.tokens_total, None);
    assert_eq!(stats_mid.incomplete_steps_total, 1);

    // File 2 imports the final chunk for the SAME response_id (500 tokens, choices: []).
    let file2_final = json!({
        "id": "chatcmpl-stream-split-1",
        "object": "chat.completion.chunk",
        "model": "deepseek-chat",
        "timestamp": "2026-12-06T10:00:02+08:00",
        "choices": [],
        "usage": {"prompt_tokens": 300, "completion_tokens": 200, "total_tokens": 500}
    })
    .to_string();
    let imp2 =
        deepseek::import_usage_records(&store, &file2_final, deepseek::SOURCE_OPEN_PLATFORM_API)?;
    assert_eq!(imp2.updated, 1);
    assert_eq!(imp2.imported, 0);
    assert_eq!(imp2.duplicates, 0);
    assert_eq!(imp2.total_tokens_imported, 500);

    // Re-importing File 2 again (duplicate) AND re-importing stale File 1 (350) must NEVER duplicate or downgrade.
    let imp3 =
        deepseek::import_usage_records(&store, &file2_final, deepseek::SOURCE_OPEN_PLATFORM_API)?;
    assert_eq!(imp3.duplicates, 1);
    assert_eq!(imp3.updated, 0);
    let imp_stale = deepseek::import_usage_records(
        &store,
        &file1_in_progress,
        deepseek::SOURCE_OPEN_PLATFORM_API,
    )?;
    assert_eq!(imp_stale.duplicates, 1);

    // Reopen DB (restart): strictly 1 row for this response, verified total = 500!
    let reopened = Store::open(&db_path)?;
    let row_cnt: i64 = reopened.connect()?.query_row(
        "SELECT COUNT(*) FROM usage WHERE provider='deepseek' AND response='chatcmpl-stream-split-1'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(row_cnt, 1);
    let stats_final = history::dashboard_stats_with_tz(&reopened, Some("deepseek"), today, &tz)?;
    assert_eq!(stats_final.tokens_1d, Some(500));
    assert_eq!(stats_final.tokens_total, Some(500));
    assert_eq!(stats_final.steps_total, 1);
    assert_eq!(stats_final.incomplete_steps_total, 0);

    // Part B: Legacy DB row previously imported by older version as complete=1 with intermediate 350 tokens.
    // Re-importing the final 500-token record must correct the existing row in place to 500!
    let ts_legacy =
        chrono::DateTime::parse_from_rfc3339("2026-12-06T12:00:00+08:00")?.timestamp();
    reopened.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy,source_label)
         VALUES('deepseek','open_platform_api','chatcmpl-legacy-350',?1,350,?2,1,0,'open_platform_api')",
        rusqlite::params![ts_legacy, ts_legacy * 1_000_000_000],
    )?;

    let legacy_final = json!({
        "id": "chatcmpl-legacy-350",
        "model": "deepseek-chat",
        "timestamp": "2026-12-06T12:00:02+08:00",
        "usage": {"prompt_tokens": 300, "completion_tokens": 200, "total_tokens": 500}
    })
    .to_string();
    let imp_legacy = deepseek::import_usage_records(
        &reopened,
        &legacy_final,
        deepseek::SOURCE_OPEN_PLATFORM_API,
    )?;
    assert_eq!(imp_legacy.updated, 1);
    assert_eq!(imp_legacy.total_tokens_imported, 150);

    let legacy_row_cnt: i64 = reopened.connect()?.query_row(
        "SELECT COUNT(*) FROM usage WHERE provider='deepseek' AND response='chatcmpl-legacy-350'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(legacy_row_cnt, 1);
    let stats_both = history::dashboard_stats_with_tz(&reopened, Some("deepseek"), today, &tz)?;
    assert_eq!(stats_both.tokens_total, Some(1000));
    assert_eq!(stats_both.steps_total, 2);
    Ok(())
}

#[test]
fn deepseek_production_balance_url_is_locked_to_official_endpoint() -> anyhow::Result<()> {
    assert_eq!(
        deepseek::DEFAULT_BALANCE_URL,
        "https://api.deepseek.com/user/balance"
    );
    let tauri_main = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../src-tauri/src/main.rs");
    let src = fs::read_to_string(&tauri_main)?;
    assert!(
        !src.contains("AGENT_USE_DEEPSEEK_BALANCE_URL"),
        "Production binary must NOT allow overriding the DeepSeek balance endpoint via env var"
    );
    assert!(
        src.contains("refresh_official_balance_with_store"),
        "Production binary must call refresh_official_balance_with_store locked to official URL"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn deepseek_key_replace_and_remove_concurrency_with_delayed_responses() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    let dir = tempdir()?;
    let mock_curl = dir.path().join("mock-curl-delayed");
    // Virtual keys only! Account A sleeps 0.45s and returns is_available=false with real total_balance=12.34;
    // Account B responds quickly (0.02s) with 88.88.
    fs::write(
        &mock_curl,
        r#"#!/usr/bin/env python3
import json, sys, time
cfg = sys.stdin.read()
if "sk-virtual-acct-a" in cfg:
    time.sleep(0.45)
    body = json.dumps({
        "is_available": False,
        "balance_infos": [{
            "currency": "CNY",
            "total_balance": "12.34",
            "granted_balance": "2.34",
            "topped_up_balance": "10.00"
        }]
    })
    sys.stdout.write(body + "\n200")
elif "sk-virtual-acct-b" in cfg:
    time.sleep(0.02)
    body = json.dumps({
        "is_available": True,
        "balance_infos": [{
            "currency": "CNY",
            "total_balance": "88.88",
            "granted_balance": "8.88",
            "topped_up_balance": "80.00"
        }]
    })
    sys.stdout.write(body + "\n200")
else:
    sys.stdout.write('{"error":"unknown"}\n401')
"#,
    )?;
    fs::set_permissions(&mock_curl, fs::Permissions::from_mode(0o700))?;

    let db_path = dir.path().join("concurrency.sqlite");
    let store = Arc::new(Store::open(&db_path)?);
    store.settings(false, || vec![agent("deepseek", "installed")])?;
    store.select(vec!["deepseek".into()])?;

    let key_store = Arc::new(deepseek::MemoryKeyStore::with_key(None));
    deepseek::set_api_key_with_store(&store, key_store.as_ref(), "sk-virtual-acct-a")?;

    // First verify single non-stale Account A query preserves actual 12.34 even when is_available == false!
    let solo_a = deepseek::refresh_balance_with_curl_bin(
        &store,
        key_store.as_ref(),
        None,
        &mock_curl,
        deepseek::DEFAULT_BALANCE_URL,
        Duration::from_secs(5),
    )
    .await?;
    assert!(solo_a.fresh && !solo_a.stale);
    let qa = solo_a.quota.unwrap();
    assert_eq!(qa.balance_available, Some(false));
    assert_eq!(qa.balances[0].total_balance, "12.34");
    assert_eq!(qa.balances[0].topped_up_balance, "10.00");
    assert_eq!(qa.balances[0].granted_balance, "2.34");

    // Scenario A: Account A refresh is in flight (450ms); switch to Account B after 60ms and refresh B immediately!
    let store_a = Arc::clone(&store);
    let ks_a = Arc::clone(&key_store);
    let curl_a = mock_curl.clone();
    let task_a = tokio::spawn(async move {
        deepseek::refresh_balance_with_curl_bin(
            &store_a,
            ks_a.as_ref(),
            None,
            &curl_a,
            deepseek::DEFAULT_BALANCE_URL,
            Duration::from_secs(5),
        )
        .await
    });

    tokio::time::sleep(Duration::from_millis(60)).await;
    let gen_before = store.quota_generation("deepseek")?;
    deepseek::set_api_key_with_store(&store, key_store.as_ref(), "sk-virtual-acct-b")?;
    let gen_after = store.quota_generation("deepseek")?;
    assert_ne!(
        gen_before, gen_after,
        "replacing API key must bump generation so Account B can refresh immediately"
    );

    let res_b = deepseek::refresh_balance_with_curl_bin(
        &store,
        key_store.as_ref(),
        None,
        &mock_curl,
        deepseek::DEFAULT_BALANCE_URL,
        Duration::from_secs(5),
    )
    .await?;
    assert!(res_b.fresh && !res_b.stale);
    assert_eq!(res_b.quota.as_ref().unwrap().balances[0].total_balance, "88.88");

    // Now await delayed Account A completion: MUST be marked stale and MUST NOT overwrite Account B in cache!
    let res_a_late = task_a.await??;
    assert!(res_a_late.stale, "late Account A response must be marked stale");
    assert!(!res_a_late.fresh);
    assert!(res_a_late.quota.is_none());
    assert!(res_a_late.error.is_none());

    // Reopen DB (app restart): ONLY Account B's 88.88 is persisted!
    let reopened_b = Store::open(&db_path)?;
    let cached_b = deepseek::cached_balance_for_current_key(&reopened_b, key_store.as_ref(), None)?
        .expect("Account B balance must remain intact after late Account A finishes");
    assert_eq!(cached_b.balances[0].total_balance, "88.88");

    // Scenario B: Account A refresh is in flight; user REMOVES API key before A finishes.
    deepseek::set_api_key_with_store(&store, key_store.as_ref(), "sk-virtual-acct-a")?;
    let store_a2 = Arc::clone(&store);
    let ks_a2 = Arc::clone(&key_store);
    let curl_a2 = mock_curl.clone();
    let task_a2 = tokio::spawn(async move {
        deepseek::refresh_balance_with_curl_bin(
            &store_a2,
            ks_a2.as_ref(),
            None,
            &curl_a2,
            deepseek::DEFAULT_BALANCE_URL,
            Duration::from_secs(5),
        )
        .await
    });

    tokio::time::sleep(Duration::from_millis(60)).await;
    deepseek::remove_api_key_with_store(&store, key_store.as_ref())?;
    assert!(store.cached_quota_for("deepseek", None)?.is_none());

    // Await delayed Account A completion: MUST be discarded and MUST NOT restore cleared balance!
    let res_a2_late = task_a2.await??;
    assert!(res_a2_late.stale);
    assert!(res_a2_late.quota.is_none());
    assert!(!res_a2_late.fresh);

    // Reopen DB (app restart): cache stays completely empty!
    let reopened_removed = Store::open(&db_path)?;
    assert!(
        reopened_removed.cached_quota_for("deepseek", None)?.is_none(),
        "late response after key removal must NEVER restore cleared balance"
    );
    assert!(
        reopened_removed.list_quota_snapshots("deepseek")?.is_empty(),
        "quota_snapshots must remain empty after restart"
    );

    Ok(())
}

#[test]
fn deepseek_incomplete_response_does_not_eclipse_verified_codex_or_claude_totals() -> anyhow::Result<()> {
    use chrono::{FixedOffset, NaiveDate};

    let tz = FixedOffset::east_opt(8 * 3600).unwrap();
    let today = NaiveDate::from_ymd_opt(2026, 12, 6).unwrap();
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("cross_client_incomplete.sqlite"))?;
    store.settings(false, || {
        vec![
            agent("codex", "installed"),
            agent("claude", "installed"),
            agent("deepseek", "installed"),
        ]
    })?;
    store.select(vec!["codex".into(), "claude".into(), "deepseek".into()])?;

    let ts = chrono::DateTime::parse_from_rfc3339("2026-12-06T14:00:00+08:00")?.timestamp();

    // Stage 1 (Codex): Codex records verified final usage of 500 tokens for `resp-p1-codex`.
    store.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy)
         VALUES('codex','s-codex','resp-p1-codex',?1,500,?2,1,0)",
        rusqlite::params![ts, ts * 1_000_000_000],
    )?;

    let ov1 = history::dashboard_stats_with_tz(&store, None, today, &tz)?;
    assert_eq!(ov1.tokens_1d, Some(500));
    assert_eq!(ov1.tokens_total, Some(500));
    assert_eq!(ov1.steps_total, 1);
    assert_eq!(ov1.incomplete_steps_total, 0);
    let hist1 = history::query_with_tz(&store, Granularity::Day, 0, None, None, None, today, &tz)?;
    assert_eq!(hist1.summary.verified_tokens, Some(500));
    assert_eq!(hist1.summary.verified_steps, 1);
    assert_eq!(hist1.summary.incomplete_steps, 0);

    // Stage 2 (Codex + incomplete DeepSeek): importing an in-progress 350-token DeepSeek chunk
    // for the SAME response must NOT erase Codex's verified 500 tokens in Overview or History!
    let ds_mid = json!({
        "id": "resp-p1-codex",
        "object": "chat.completion.chunk",
        "model": "deepseek-chat",
        "timestamp": "2026-12-06T14:00:00+08:00",
        "choices": [{"index": 0, "delta": {"content": "part"}, "finish_reason": null}],
        "usage": {"prompt_tokens": 300, "completion_tokens": 50, "total_tokens": 350}
    })
    .to_string();
    let imp_mid =
        deepseek::import_usage_records(&store, &ds_mid, deepseek::SOURCE_THIRD_PARTY_CLIENT)?;
    assert_eq!(imp_mid.in_progress, 1);
    assert_eq!(imp_mid.imported, 0);

    let ov2 = history::dashboard_stats_with_tz(&store, None, today, &tz)?;
    assert_eq!(ov2.tokens_1d, Some(500));
    assert_eq!(ov2.tokens_30d, Some(500));
    assert_eq!(ov2.tokens_total, Some(500));
    assert_eq!(ov2.steps_total, 1);
    assert_eq!(ov2.incomplete_steps_total, 0);
    let hist2 = history::query_with_tz(&store, Granularity::Day, 0, None, None, None, today, &tz)?;
    assert_eq!(hist2.summary.verified_tokens, Some(500));
    assert_eq!(hist2.summary.verified_steps, 1);
    assert_eq!(hist2.summary.incomplete_steps, 0);
    assert!(hist2
        .summary
        .providers
        .iter()
        .any(|p| p.id == "codex" && p.verified_tokens == Some(500)));

    // Single-provider DeepSeek view still reflects its own pending incomplete chunk accurately.
    let hist2_ds_only = history::query_with_tz(
        &store,
        Granularity::Day,
        0,
        Some("deepseek"),
        None,
        None,
        today,
        &tz,
    )?;
    assert_eq!(hist2_ds_only.summary.verified_tokens, None);
    assert_eq!(hist2_ds_only.summary.incomplete_steps, 1);

    // When Codex is disabled in Overview (only DeepSeek enabled), Overview reflects DeepSeek's own incomplete chunk.
    store.select(vec!["deepseek".into()])?;
    let ov2_ds_only = history::dashboard_stats_with_tz(&store, None, today, &tz)?;
    assert_eq!(ov2_ds_only.tokens_total, None);
    assert_eq!(ov2_ds_only.incomplete_steps_total, 1);
    store.select(vec!["codex".into(), "claude".into(), "deepseek".into()])?;

    // Stage 3 (Codex + final DeepSeek): importing DeepSeek final 500 tokens supersedes Codex cleanly, keeping 500!
    let ds_final = json!({
        "id": "resp-p1-codex",
        "object": "chat.completion.chunk",
        "model": "deepseek-chat",
        "timestamp": "2026-12-06T14:00:02+08:00",
        "choices": [],
        "usage": {"prompt_tokens": 300, "completion_tokens": 200, "total_tokens": 500}
    })
    .to_string();
    let imp_final =
        deepseek::import_usage_records(&store, &ds_final, deepseek::SOURCE_THIRD_PARTY_CLIENT)?;
    assert_eq!(imp_final.updated, 1);
    assert_eq!(imp_final.cross_client_overlaps, 1);
    assert_eq!(imp_final.total_tokens_imported, 500);

    let ov3 = history::dashboard_stats_with_tz(&store, None, today, &tz)?;
    assert_eq!(ov3.tokens_1d, Some(500));
    assert_eq!(ov3.tokens_30d, Some(500));
    assert_eq!(ov3.tokens_total, Some(500));
    assert_eq!(ov3.steps_total, 1);
    assert_eq!(ov3.incomplete_steps_total, 0);
    let hist3 = history::query_with_tz(&store, Granularity::Day, 0, None, None, None, today, &tz)?;
    assert_eq!(hist3.summary.verified_tokens, Some(500));
    assert_eq!(hist3.summary.verified_steps, 1);
    assert_eq!(hist3.summary.incomplete_steps, 0);
    assert!(hist3
        .summary
        .providers
        .iter()
        .any(|p| p.id == "deepseek" && p.verified_tokens == Some(500)));
    assert!(!hist3.summary.providers.iter().any(|p| p.id == "codex"));

    // Verify the exact same 3-stage invariant for Claude as well (+500 -> 1000 across all 3 stages).
    store.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy)
         VALUES('claude','s-claude','msg-p1-claude',?1,500,?2,1,0)",
        rusqlite::params![ts + 60, (ts + 60) * 1_000_000_000],
    )?;
    assert_eq!(
        history::dashboard_stats_with_tz(&store, None, today, &tz)?.tokens_total,
        Some(1000)
    );
    let ds_claude_mid = json!({
        "id": "msg-p1-claude",
        "object": "chat.completion.chunk",
        "model": "deepseek-chat",
        "timestamp": "2026-12-06T14:01:00+08:00",
        "choices": [{"index": 0, "delta": {"content": "part"}, "finish_reason": null}],
        "usage": {"total_tokens": 350}
    })
    .to_string();
    deepseek::import_usage_records(&store, &ds_claude_mid, deepseek::SOURCE_THIRD_PARTY_CLIENT)?;
    let ov_c_mid = history::dashboard_stats_with_tz(&store, None, today, &tz)?;
    assert_eq!(ov_c_mid.tokens_total, Some(1000));
    assert_eq!(ov_c_mid.incomplete_steps_total, 0);
    let hist_c_mid =
        history::query_with_tz(&store, Granularity::Day, 0, None, None, None, today, &tz)?;
    assert_eq!(hist_c_mid.summary.verified_tokens, Some(1000));
    assert_eq!(hist_c_mid.summary.incomplete_steps, 0);

    let ds_claude_final = json!({
        "id": "msg-p1-claude",
        "object": "chat.completion.chunk",
        "model": "deepseek-chat",
        "timestamp": "2026-12-06T14:01:02+08:00",
        "choices": [],
        "usage": {"total_tokens": 500}
    })
    .to_string();
    deepseek::import_usage_records(&store, &ds_claude_final, deepseek::SOURCE_THIRD_PARTY_CLIENT)?;
    let ov_c_fin = history::dashboard_stats_with_tz(&store, None, today, &tz)?;
    assert_eq!(ov_c_fin.tokens_total, Some(1000));
    assert_eq!(ov_c_fin.incomplete_steps_total, 0);
    let hist_c_fin =
        history::query_with_tz(&store, Granularity::Day, 0, None, None, None, today, &tz)?;
    assert_eq!(hist_c_fin.summary.verified_tokens, Some(1000));
    assert_eq!(hist_c_fin.summary.incomplete_steps, 0);
    Ok(())
}

#[test]
fn deepseek_import_combines_model_provider_and_official_endpoint_attribution() -> anyhow::Result<()> {
    use chrono::{FixedOffset, NaiveDate};

    let tz = FixedOffset::east_opt(8 * 3600).unwrap();
    let today = NaiveDate::from_ymd_opt(2026, 12, 6).unwrap();
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("endpoint_attribution.sqlite"))?;
    store.settings(false, || vec![agent("deepseek", "installed")])?;
    store.select(vec!["deepseek".into()])?;

    // 1. Exact reported case: provider="custom" + base_url="https://api.deepseek.com" (300 tokens).
    let custom_official = json!({
        "id": "resp-custom-official-1",
        "timestamp": "2026-12-06T12:00:00+08:00",
        "provider": "custom",
        "base_url": "https://api.deepseek.com",
        "usage": {"prompt_tokens": 200, "completion_tokens": 100, "total_tokens": 300}
    })
    .to_string();
    let res1 = deepseek::import_usage_records(
        &store,
        &custom_official,
        deepseek::SOURCE_THIRD_PARTY_CLIENT,
    )?;
    assert_eq!(res1.imported, 1);
    assert_eq!(res1.unverifiable, 0);
    assert_eq!(res1.skipped_other_platform, 0);
    assert_eq!(res1.malformed_lines, 0);
    assert_eq!(res1.total_tokens_imported, 300);

    // 2. Mixed log verifying comprehensive signal checks across model, provider, and endpoint:
    let mixed = [
        // Accepted: openai-compatible + camelCase official baseUrl (200 tokens)
        json!({
            "id": "resp-compat-official-2",
            "timestamp": "2026-12-06T12:01:00+08:00",
            "provider": "openai-compatible",
            "baseUrl": "https://api.deepseek.com/v1",
            "usage": {"total_tokens": 200}
        })
        .to_string(),
        // Accepted: nested request endpoint on official Anthropic-compatible DeepSeek URL (150 tokens)
        json!({
            "id": "resp-anthropic-official-3",
            "timestamp": "2026-12-06T12:02:00+08:00",
            "provider": "custom",
            "request": {"endpoint": "https://api.deepseek.com/anthropic/v1/messages"},
            "usage": {"total_tokens": 150}
        })
        .to_string(),
        // Rejected (OtherPlatform): explicit GPT model MUST be excluded even with official DeepSeek URL!
        json!({
            "id": "resp-gpt-spoof-url",
            "timestamp": "2026-12-06T12:03:00+08:00",
            "model": "gpt-4o",
            "provider": "custom",
            "base_url": "https://api.deepseek.com",
            "usage": {"total_tokens": 1200}
        })
        .to_string(),
        // Rejected (OtherPlatform): provider="custom" + competing OpenAI URL (even with "deepseek" in query!)
        json!({
            "id": "resp-custom-openai-url",
            "timestamp": "2026-12-06T12:04:00+08:00",
            "provider": "custom",
            "base_url": "https://api.openai.com/v1?ref=deepseek",
            "usage": {"total_tokens": 400}
        })
        .to_string(),
        // Unverifiable: spoofed non-deepseek.com host containing "deepseek"
        json!({
            "id": "resp-spoof-host",
            "timestamp": "2026-12-06T12:05:00+08:00",
            "provider": "custom",
            "base_url": "https://evil-deepseek.example.com/v1",
            "usage": {"total_tokens": 400}
        })
        .to_string(),
        // Unverifiable: neutral custom proxy host with no model
        json!({
            "id": "resp-neutral-proxy",
            "timestamp": "2026-12-06T12:06:00+08:00",
            "provider": "custom",
            "base_url": "https://proxy.example.com/v1",
            "usage": {"total_tokens": 400}
        })
        .to_string(),
    ]
    .join("\n");

    let res2 =
        deepseek::import_usage_records(&store, &mixed, deepseek::SOURCE_THIRD_PARTY_CLIENT)?;
    assert_eq!(res2.imported, 2);
    assert_eq!(res2.skipped_other_platform, 2);
    assert_eq!(res2.unverifiable, 2);
    assert_eq!(res2.malformed_lines, 0);
    assert_eq!(res2.total_tokens_imported, 350);

    let stats = history::dashboard_stats_with_tz(&store, Some("deepseek"), today, &tz)?;
    assert_eq!(stats.tokens_1d, Some(650));
    assert_eq!(stats.tokens_total, Some(650));
    assert_eq!(stats.steps_total, 3);
    Ok(())
}

#[test]
fn deepseek_import_counts_malformed_jsonl_lines_explicitly() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("malformed_jsonl.sqlite"))?;
    store.settings(false, || vec![agent("deepseek", "installed")])?;
    store.select(vec!["deepseek".into()])?;

    // 1 valid DeepSeek record + 1 broken JSON line -> imported=1, malformed_lines=1, unverifiable=0!
    let mixed_corrupt = [
        json!({
            "id": "chatcmpl-valid-line-1",
            "model": "deepseek-chat",
            "timestamp": "2026-12-06T10:00:00+08:00",
            "usage": {"prompt_tokens": 200, "completion_tokens": 100, "total_tokens": 300}
        })
        .to_string(),
        "{\"id\":\"chatcmpl-broken-line-2\",\"model\":\"deepseek-chat\"".to_string(),
    ]
    .join("\n");

    let res1 = deepseek::import_usage_records(
        &store,
        &mixed_corrupt,
        deepseek::SOURCE_OPEN_PLATFORM_API,
    )?;
    assert_eq!(res1.imported, 1);
    assert_eq!(res1.malformed_lines, 1);
    assert_eq!(res1.unverifiable, 0);
    assert_eq!(res1.skipped_other_platform, 0);
    assert_eq!(res1.total_tokens_imported, 300);

    // SSE stream with valid framing lines (`event:`, `:`, `[DONE]`), 1 valid record, 1 broken `data:` line, and 1 non-object line.
    let sse_mixed = [
        ": keep-alive".to_string(),
        "event: message".to_string(),
        format!(
            "data: {}",
            json!({
                "id": "chatcmpl-sse-valid-2",
                "model": "deepseek-reasoner",
                "created": 1796525000,
                "usage": {"total_tokens": 450}
            })
        ),
        "data: {\"id\":\"corrupt-sse\"".to_string(),
        "12345".to_string(),
        "data: [DONE]".to_string(),
    ]
    .join("\n");
    let res2 =
        deepseek::import_usage_records(&store, &sse_mixed, deepseek::SOURCE_OPEN_PLATFORM_API)?;
    assert_eq!(res2.imported, 1);
    assert_eq!(res2.malformed_lines, 2);
    assert_eq!(res2.unverifiable, 0);
    assert_eq!(res2.total_tokens_imported, 450);

    // File where every non-empty line is malformed returns an explicit error mentioning the malformed count.
    let all_broken = "{broken line 1\nnot json at all\n";
    let err = deepseek::import_usage_records(
        &store,
        all_broken,
        deepseek::SOURCE_OPEN_PLATFORM_API,
    )
    .expect_err("all-malformed file should fail");
    assert!(
        err.to_string().contains("格式错误 2 条"),
        "expected malformed count in error, got: {err}"
    );
    Ok(())
}

#[test]
fn deepseek_import_handles_unparseable_urls_without_recursion_and_continues_batch() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("unparseable_urls.sqlite"))?;
    store.settings(false, || vec![agent("deepseek", "installed")])?;
    store.select(vec!["deepseek".into()])?;

    // Unparseable / unsupported-scheme URLs in both `base_url` and `provider` must NEVER recurse
    // or crash; they must resolve cleanly to `unverifiable`, while valid records in the same file still import!
    let batch = [
        json!({
            "id": "resp-bad-scheme",
            "timestamp": "2026-12-07T10:00:00+08:00",
            "provider": "custom",
            "base_url": "ftp://api.deepseek.com/v1",
            "usage": {"total_tokens": 100}
        })
        .to_string(),
        json!({
            "id": "resp-empty-authority",
            "timestamp": "2026-12-07T10:01:00+08:00",
            "provider": "https://",
            "base_url": "https:///v1/chat/completions",
            "usage": {"total_tokens": 110}
        })
        .to_string(),
        json!({
            "id": "resp-bad-port",
            "timestamp": "2026-12-07T10:02:00+08:00",
            "provider": "custom",
            "base_url": "https://api.deepseek.com:notaport/v1",
            "usage": {"total_tokens": 120}
        })
        .to_string(),
        json!({
            "id": "resp-custom-scheme-provider",
            "timestamp": "2026-12-07T10:03:00+08:00",
            "provider": "custom://deepseek",
            "usage": {"total_tokens": 130}
        })
        .to_string(),
        json!({
            "id": "resp-bad-ipv6",
            "timestamp": "2026-12-07T10:04:00+08:00",
            "base_url": "http://[invalid",
            "usage": {"total_tokens": 140}
        })
        .to_string(),
        // Valid official record in the same file MUST still be imported!
        json!({
            "id": "resp-valid-after-bad-urls",
            "timestamp": "2026-12-07T10:05:00+08:00",
            "provider": "custom",
            "base_url": "https://api.deepseek.com",
            "usage": {"prompt_tokens": 200, "completion_tokens": 100, "total_tokens": 300}
        })
        .to_string(),
    ]
    .join("\n");

    let res =
        deepseek::import_usage_records(&store, &batch, deepseek::SOURCE_THIRD_PARTY_CLIENT)?;
    assert_eq!(res.imported, 1);
    assert_eq!(res.unverifiable, 5);
    assert_eq!(res.skipped_other_platform, 0);
    assert_eq!(res.malformed_lines, 0);
    assert_eq!(res.total_tokens_imported, 300);
    Ok(())
}

#[test]
fn deepseek_import_parses_standard_sse_events_with_id_and_retry_without_false_errors() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("sse_standard.sqlite"))?;
    store.settings(false, || vec![agent("deepseek", "installed")])?;
    store.select(vec!["deepseek".into()])?;

    // 1. Exact reported SSE case: valid 450-token event with `id:` and `retry:` control fields ->
    //    imported = 1, tokens = 450, malformed_lines = 0!
    let valid_sse = [
        ": stream connected",
        "id: evt-450-1",
        "retry: 3000",
        "event: message",
        r#"data: {"id":"chatcmpl-sse-id-retry-450","model":"deepseek-chat","created":1796525000,"usage":{"prompt_tokens":300,"completion_tokens":150,"total_tokens":450}}"#,
        "",
        "id: evt-450-done",
        "data: [DONE]",
        "",
    ]
    .join("\n");

    let res1 =
        deepseek::import_usage_records(&store, &valid_sse, deepseek::SOURCE_OPEN_PLATFORM_API)?;
    assert_eq!(res1.imported, 1);
    assert_eq!(res1.total_tokens_imported, 450);
    assert_eq!(res1.malformed_lines, 0);
    assert_eq!(res1.unverifiable, 0);
    assert_eq!(res1.skipped_other_platform, 0);

    // 2. Multi-line JSON split across consecutive `data:` lines inside one SSE event (with `id:` & `retry:`).
    let multiline_sse = [
        "id: evt-ml-1",
        "retry: 5000",
        "event: response.completed",
        "data: {",
        r#"data:   "response": {"#,
        r#"data:     "id": "resp-sse-multiline-200","#,
        r#"data:     "model": "deepseek-reasoner","#,
        r#"data:     "created_at": 1796525100,"#,
        r#"data:     "usage": {"input_tokens": 120, "output_tokens": 80, "total_tokens": 200}"#,
        "data:   }",
        "data: }",
        "",
    ]
    .join("\n");

    let res2 = deepseek::import_usage_records(
        &store,
        &multiline_sse,
        deepseek::SOURCE_OPEN_PLATFORM_API,
    )?;
    assert_eq!(res2.imported, 1);
    assert_eq!(res2.total_tokens_imported, 200);
    assert_eq!(res2.malformed_lines, 0);
    assert_eq!(res2.unverifiable, 0);

    // 3. Truly corrupted SSE data payload alongside valid `id:`/`retry:` MUST still be reported as malformed!
    let corrupt_sse = [
        "id: evt-ok",
        "retry: 3000",
        r#"data: {"id":"chatcmpl-sse-ok-300","model":"deepseek-chat","created":1796525200,"usage":{"total_tokens":300}}"#,
        "",
        "id: evt-bad",
        "retry: 3000",
        r#"data: {"id":"chatcmpl-sse-broken""#,
        "",
    ]
    .join("\n");
    let res3 =
        deepseek::import_usage_records(&store, &corrupt_sse, deepseek::SOURCE_OPEN_PLATFORM_API)?;
    assert_eq!(res3.imported, 1);
    assert_eq!(res3.total_tokens_imported, 300);
    assert_eq!(res3.malformed_lines, 1);

    // 4. All-corrupt SSE payload still fails with explicit malformed count (not counting `id:`/`retry:`).
    let only_corrupt_sse = "id: 1\nretry: 3000\ndata: {broken\n";
    let err = deepseek::import_usage_records(
        &store,
        only_corrupt_sse,
        deepseek::SOURCE_OPEN_PLATFORM_API,
    )
    .expect_err("corrupt-only SSE must fail");
    assert!(
        err.to_string().contains("格式错误 1 条"),
        "expected exactly 1 malformed event (excluding id/retry), got: {err}"
    );
    Ok(())
}

#[test]
fn deepseek_import_ignores_extensions_inside_multiline_sse() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("extensions.sqlite"))?;
    let stream = [
        "event: response.completed",
        "id: evt-450",
        "data: {",
        "x-trace: trace1",
        "retry: 3000",
        "x-flag",
        r#"data: "model":"deepseek-chat","id":"ext-450","created":1796500000,"usage":{"total_tokens":450}}"#,
        "",
    ]
    .join("\r\n");
    let result = deepseek::import_usage_records(&store, &stream, deepseek::SOURCE_OPEN_PLATFORM_API)?;
    assert_eq!(result.imported, 1);
    assert_eq!(result.total_tokens_imported, 450);
    assert_eq!(result.malformed_lines, 0);
    Ok(())
}

#[test]
fn deepseek_import_rejects_out_of_range_ports_without_dropping_valid_rows() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("ports.sqlite"))?;
    let batch = [
        "https://api.deepseek.com:70000/v1",
        "api.deepseek.com:65536",
        "https://api.deepseek.com:65535/v1",
        "https://api.deepseek.com:443",
    ]
    .iter()
    .enumerate()
    .map(|(index, url)| json!({
        "provider": "custom", "base_url": url, "id": format!("port-{index}"),
        "created": 1796500000, "usage": {"total_tokens": 300}
    }).to_string())
    .collect::<Vec<_>>()
    .join("\n");
    let result = deepseek::import_usage_records(&store, &batch, deepseek::SOURCE_THIRD_PARTY_CLIENT)?;
    assert_eq!(result.unverifiable, 2);
    assert_eq!(result.imported, 2);
    assert_eq!(result.total_tokens_imported, 600);
    Ok(())
}

#[test]
fn deepseek_envelope_and_raw_response_share_one_cross_client_key() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("envelope.sqlite"))?;
    store.settings(false, || {
        vec![agent("codex", "installed"), agent("deepseek", "installed")]
    })?;
    store.select(vec!["codex".into(), "deepseek".into()])?;
    let ts = chrono::Utc::now().timestamp();
    let db = store.connect()?;
    db.execute(
        "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy)
        VALUES('codex','s','resp-1',?1,500,?2,1,0)",
        rusqlite::params![ts, ts * 1_000_000_000],
    )?;
    let mut event = json!({"id":"evt-1","type":"response.completed","response":{
        "id":"resp-1","model":"deepseek-chat","created_at":ts,"usage":{"total_tokens":500}
    }});
    let import = |value: &serde_json::Value| {
        deepseek::import_usage_records(
            &store,
            &value.to_string(),
            deepseek::SOURCE_OPEN_PLATFORM_API,
        )
    };
    assert_eq!(import(&event)?.cross_client_overlaps, 1);
    assert_eq!(
        history::dashboard_stats(&store, None)?.tokens_total,
        Some(500)
    );
    assert_eq!(import(&event["response"])?.duplicates, 1);

    // Simulate an old release that stored the outer event ID in addition to the raw response.
    db.execute(
        "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy,source_label)
        VALUES('deepseek','open_platform_api','evt-1',?1,500,?2,1,0,'open_platform_api')",
        rusqlite::params![ts, ts * 1_000_000_000],
    )?;
    assert_eq!(import(&event)?.total_tokens_imported, -500);
    assert_eq!(import(&event)?.total_tokens_imported, 0);
    assert_eq!(
        history::dashboard_stats(&store, Some("deepseek"))?.tokens_total,
        Some(500)
    );
    assert_eq!(
        history::dashboard_stats(&store, None)?.tokens_total,
        Some(500)
    );

    event["response_id"] = json!("conflict");
    assert_eq!(import(&event)?.unverifiable, 1);
    event.as_object_mut().unwrap().remove("response_id");
    event["response"].as_object_mut().unwrap().remove("id");
    assert_eq!(import(&event)?.unverifiable, 1);
    Ok(())
}

#[test]
fn deepseek_ambiguous_chunks_wait_for_a_smaller_final_total() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("chunks.sqlite"))?;
    let ts = chrono::Utc::now().timestamp();
    let mut chunk = json!({"id":"stream","object":"chat.completion.chunk","model":"deepseek-chat",
        "created":ts,"usage":{"total_tokens":300}});
    let import = |value: &serde_json::Value| {
        deepseek::import_usage_records(
            &store,
            &value.to_string(),
            deepseek::SOURCE_OPEN_PLATFORM_API,
        )
    };
    assert_eq!(import(&chunk)?.in_progress, 1);
    for choices in [
        json!(null),
        json!({}),
        json!([{"finish_reason":"stop"},{"finish_reason":null}]),
    ] {
        chunk["choices"] = choices;
        assert_eq!(import(&chunk)?.duplicates, 1);
    }
    assert_eq!(
        history::dashboard_stats(&store, Some("deepseek"))?.tokens_total,
        None
    );
    let mut done = chunk.clone();
    done["usage"]["total_tokens"] = json!(250);
    done["choices"] = json!([]);
    assert_eq!(import(&done)?.updated, 1);
    assert_eq!(import(&chunk)?.duplicates, 1);
    assert_eq!(
        history::dashboard_stats(&store, Some("deepseek"))?.tokens_total,
        Some(250)
    );

    // A v7 intermediate record was incorrectly included in verified totals.
    store.connect()?.execute(
        "INSERT INTO usage(provider,session,response,at,tokens,at_ns,complete,legacy,source_label)
        VALUES('deepseek','open_platform_api','older',?1,300,?2,1,0,'open_platform_api')",
        rusqlite::params![ts, ts * 1_000_000_000],
    )?;
    done["id"] = json!("older");
    assert_eq!(import(&done)?.total_tokens_imported, -50);
    done["usage"]["total_tokens"] = json!(200);
    assert_eq!(import(&done)?.duplicates, 1);
    assert_eq!(
        history::dashboard_stats(&store, Some("deepseek"))?.tokens_total,
        Some(500)
    );
    Ok(())
}

#[test]
fn malformed_counters_never_reduce_verified_usage_or_overflow() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("counts.sqlite");
    let store = Store::open(&path)?;
    store.settings(false, || vec![agent("codex", "installed"), agent("claude", "installed")])?;
    store.select(vec!["codex".into(), "claude".into()])?;
    let now = chrono::Utc::now();
    let ts = now.to_rfc3339();
    let codex = |id: &str, usage: serde_json::Value| {
        json!({"type":"token_usage_record","timestamp":ts,
        "payload":{"session_id":"s","response_id":id,"usage":usage}})
        .to_string()
    };
    let claude = |id: &str, i: i64, o: i64, c: i64| {
        json!({"type":"assistant","sessionId":"s","timestamp":ts,
        "message":{"id":id,"usage":{"input_tokens":i,"output_tokens":o,"cache_creation_input_tokens":c}}}).to_string()
    };
    fs::write(
        dir.path().join("rollout-1.jsonl"),
        [
            codex("a", json!({"total_tokens":-9})),
            codex("b", json!({"total_tokens":100,"output_tokens":-1})),
            codex("c", json!({"total_tokens":0})),
            codex("d", json!({"total_tokens":21})),
        ]
        .join("\n")
            + "\n",
    )?;
    fs::write(
        dir.path().join("claude.jsonl"),
        [
            claude("a", 7, -10, 0),
            claude("b", i64::MAX, 1, 0),
            claude("c", 7, 1, -1),
            claude("d", 7, 1, 0),
        ]
        .join("\n")
            + "\n",
    )?;
    let mut monitor = Monitor::default();
    let codex = monitor.update(&store, "codex", dir.path())?;
    assert_eq!((codex.today, codex.today_complete_steps), (Some(21), 2));
    let claude = monitor.update(&store, "claude", dir.path())?;
    assert_eq!((claude.today, claude.today_complete_steps), (Some(8), 1));
    for usage in [
        json!({"total_tokens":-1,"prompt_tokens":5,"completion_tokens":1}),
        json!({"total_tokens":6,"input_tokens_details":{"cached_tokens":-1}}),
    ] {
        let record =
            json!({"model":"deepseek-chat","id":"bad","created":now.timestamp(),"usage":usage});
        assert_eq!(
            deepseek::parse_usage_batch(&record.to_string(), deepseek::SOURCE_OPEN_PLATFORM_API)?
                .unverifiable,
            1
        );
    }
    let db = store.connect()?;
    db.execute_batch("ALTER TABLE usage DROP COLUMN deepseek_checked; PRAGMA user_version=7;")?;
    db.execute(
        "INSERT INTO usage(provider,session,response,at,tokens,complete,legacy)
        VALUES('claude','old','negative',?1,-3,1,0)",
        [now.timestamp()],
    )?;
    drop(db);
    let reopened = Store::open(&path)?;
    let stats = history::dashboard_stats(&reopened, Some("claude"))?;
    assert_eq!(
        (stats.tokens_total, stats.incomplete_steps_total),
        (Some(8), 1)
    );
    Ok(())
}
