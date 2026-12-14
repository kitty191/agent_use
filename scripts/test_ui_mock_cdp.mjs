/**
 * Tier ② Automated UI Rendering & Interaction Verification (Mocked Tauri IPC + Real Headless Chrome CDP).
 * Verifies 660x800 & 540x640 layouts, dark & light themes, Case E M/B numbers, Reconcile modal,
 * History/Analytics/Economics tabs, Privacy Mode, Quota Display Mode, and Unsaved Settings confirmation.
 */
import assert from "node:assert/strict";
import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import { spawn } from "node:child_process";

const ROOT = path.resolve(path.dirname(new URL(import.meta.url).pathname), "..");
const DIST = path.join(ROOT, "dist");
const ARTIFACT_DIR = process.env.UI_ARTIFACT_DIR || path.join(ROOT, "target", "ui-verify");
const CHROME = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";

fs.mkdirSync(ARTIFACT_DIR, { recursive: true });

function mimeFor(file) {
  if (file.endsWith(".html")) return "text/html; charset=utf-8";
  if (file.endsWith(".js")) return "application/javascript; charset=utf-8";
  if (file.endsWith(".css")) return "text/css; charset=utf-8";
  if (file.endsWith(".svg")) return "image/svg+xml";
  if (file.endsWith(".png")) return "image/png";
  return "application/octet-stream";
}

const server = http.createServer((req, res) => {
  const urlPath = (req.url || "/").split("?")[0];
  const filePath = path.join(DIST, urlPath === "/" ? "index.html" : urlPath);
  if (fs.existsSync(filePath) && fs.statSync(filePath).isFile()) {
    res.writeHead(200, { "Content-Type": mimeFor(filePath) });
    fs.createReadStream(filePath).pipe(res);
  } else {
    res.writeHead(404);
    res.end("Not found");
  }
});

await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
const port = server.address().port;
const baseUrl = `http://127.0.0.1:${port}/`;

const tmpProfile = fs.mkdtempSync("/tmp/agent-use-cdp-");
const chrome = spawn(
  CHROME,
  [
    "--headless=new",
    "--disable-gpu",
    "--no-sandbox",
    "--remote-debugging-port=0",
    `--user-data-dir=${tmpProfile}`,
    "about:blank",
  ],
  { stdio: ["ignore", "pipe", "pipe"] },
);

const wsUrl = await new Promise((resolve, reject) => {
  let buf = "";
  const timer = setTimeout(() => reject(new Error("Chrome CDP startup timeout: " + buf)), 15000);
  const onData = (d) => {
    buf += d.toString();
    const m = buf.match(/DevTools listening on (ws:\/\/[^\s]+)/);
    if (m) {
      clearTimeout(timer);
      resolve(m[1]);
    }
  };
  chrome.stderr.on("data", onData);
  chrome.stdout.on("data", onData);
  chrome.on("exit", (code) => reject(new Error(`Chrome exited early (${code}): ${buf}`)));
});

const debugHost = new URL(wsUrl).host;
const targets = await (await fetch(`http://${debugHost}/json/list`)).json();
const pageTarget = targets.find((t) => t.type === "page") || targets[0];
const ws = new WebSocket(pageTarget.webSocketDebuggerUrl);
await new Promise((resolve, reject) => {
  ws.addEventListener("open", resolve);
  ws.addEventListener("error", reject);
});

let nextId = 1;
const pending = new Map();
ws.addEventListener("message", (ev) => {
  const msg = JSON.parse(String(ev.data));
  if (msg.id && pending.has(msg.id)) {
    const { resolve, reject } = pending.get(msg.id);
    pending.delete(msg.id);
    if (msg.error) reject(new Error(msg.error.message));
    else resolve(msg.result);
  }
});
function cdp(method, params = {}) {
  const id = nextId++;
  ws.send(JSON.stringify({ id, method, params }));
  return new Promise((resolve, reject) => pending.set(id, { resolve, reject }));
}
async function evalJs(expression) {
  const res = await cdp("Runtime.evaluate", {
    expression,
    awaitPromise: true,
    returnByValue: true,
  });
  if (res.exceptionDetails) {
    throw new Error("Page JS error: " + JSON.stringify(res.exceptionDetails));
  }
  return res.result?.value;
}
async function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

const mockBootstrap = `
(() => {
  const today = new Date().toISOString().slice(0, 10);
  const heatmap = Array.from({ length: 32 * 7 }, (_, i) => ({
    date: today,
    month: 12,
    weekday: i % 7,
    is_today: i === 32 * 7 - 1,
    is_future: false,
    tokens: i % 5 === 0 ? 12500000 : i % 7 === 0 ? 0 : 0,
    verified_steps: i % 5 === 0 ? 10 : i % 7 === 0 ? 1 : 0,
    incomplete_steps: 0,
    legacy_steps: 0,
  }));
  const daily30 = Array.from({ length: 30 }, (_, i) => ({
    date: today,
    month: 12,
    weekday: i % 7,
    is_today: i === 29,
    is_future: false,
    tokens: i === 29 ? 257340000 : 10000000,
    verified_steps: 12,
    incomplete_steps: 0,
    legacy_steps: 0,
  }));
  const settings = {
    agents: [
      { id: "codex", name: "OpenAI Codex", status: "installed", binary: "/usr/local/bin/codex" },
      { id: "antigravity", name: "Antigravity", status: "installed", binary: null },
      { id: "deepseek", name: "DeepSeek", status: "installed", binary: null },
      { id: "claude", name: "Claude Code", status: "data", binary: null },
      { id: "cursor", name: "Cursor", status: "installed", binary: null },
    ],
    enabled: ["codex", "antigravity", "deepseek"],
    confirmed: true,
  };
  const now = Math.floor(Date.now() / 1000);
  window.__MOCK_NOTIFY_CALLS__ = [];
  window.__MOCK_LOG_CALLS__ = [];
  window.__MOCK_RESTORE_CALLS__ = [];
  window.__MOCK_REIMPORT_CALLS__ = [];
  window.__MOCK_LOCAL_USAGE_CALLS__ = [];
  window.__MOCK_EVAL_COUNT__ = 0;
  window.__MOCK_REIMPORT_FAIL__ = false;
  window.__MOCK_REIMPORT_DELAY_MS__ = 180;
  const diagCleared = { deepseek: false, codex: false };
  if (typeof window.__MOCK_NOTIFY_REJECT__ === "undefined") {
    window.__MOCK_NOTIFY_REJECT__ = window.sessionStorage.getItem("__mock_notify_reject") === "1";
  }
  window.__MOCK_DATA_VER__ = Number(window.sessionStorage.getItem("__mock_data_ver") || "7");
  // Shared complete mock notification history (represents full SQLite notification_log table):
  // list_notification_log returns ONLY paginated slices (<=200), while evaluate_budgets and
  // check_delivered_notifications query this SAME complete history with zero pagination limit!
  const buildFullNotificationHistory = () => {
    const n = Number(window.sessionStorage.getItem("review4_count") || "-1");
    const rows = [];
    if (n >= 0) {
      for (let i = 0; i < n; i++) {
        rows.push({
          id: n + 1 - i,
          rule_kind: "quota_alert",
          delivered: true,
          dedup_key: "q" + i,
          account_key: "other",
        });
      }
      rows.push({
        id: 1,
        rule_kind: "budget_alert",
        delivered: true,
        dedup_key: "budget:b1:2026-12:warning",
        account_key: "all",
      });
    }
    for (const logged of window.__MOCK_LOG_CALLS__) {
      rows.unshift({
        id: 100000 + rows.length,
        rule_kind: logged.ruleKind || "budget_alert",
        delivered: Boolean(logged.delivered),
        dedup_key: logged.dedupKey || "",
        account_key: logged.accountKey || "all",
      });
    }
    return rows;
  };
  const isDeliveredInFullHistory = (dedupKey, accountKey) =>
    buildFullNotificationHistory().some(
      (r) => r.delivered === true && r.dedup_key === dedupKey && (r.account_key || "all") === (accountKey || "all"),
    );
  const buildMockBudgets = () => {
    const mode = window.sessionStorage.getItem("__mock_budget_mode") || "warning";
    const periodKey = mode === "next_period" ? "2027-01" : "2026-12";
    const status = mode === "exceeded" ? "exceeded" : "warning";
    const currentVal = mode === "exceeded" ? 105 : 85;
    const dedupKey = "budget:b1:" + periodKey + ":" + status;
    const acctKey = "all";
    return [{
      rule: {
        id: "b1", name: "月度预算", scope_kind: "all", scope_value: "",
        period_kind: "month", metric_kind: "tokens", currency: null,
        target_value: 100, warn_pct: 80, enabled: true,
      },
      period_label: mode === "next_period" ? "本月 (01-01 至 01-05)" : "本月 (12-01 至 12-13)",
      current_value: currentVal, target_value: 100,
      current_formatted: currentVal + " Token", target_formatted: "100 Token",
      ratio_pct: currentVal, status,
      alert_dedup_key: dedupKey,
      alert_account_key: acctKey,
      alert_already_delivered: isDeliveredInFullHistory(dedupKey, acctKey),
    }];
  };
  window.__TAURI_INTERNALS__ = {
    invoke: async (cmd, args = {}) => {
      switch (cmd) {
        case "load_settings": return settings;
        case "save_selection":
          settings.enabled = args.ids || settings.enabled;
          return settings;
        case "deepseek_status":
          return { configured: true, source: "keychain", desktop_installed: false, usage_sources: ["dsh"], error: null };
        case "antigravity_bridge_info":
          return { snapshot_path: "/tmp/ag/snapshot.json", bridge_script: "/tmp/ag/bridge.sh", settings_snippet: "{}", wrap_command: "sh /tmp/ag/bridge.sh" };
        case "update_menu":
        case "set_always_on_top":
        case "set_compact_mode":
          return null;
        case "desktop_notification":
          window.__MOCK_NOTIFY_CALLS__.push({ body: args.body, at: Date.now() });
          if (window.__MOCK_NOTIFY_REJECT__) {
            throw new Error("Simulated notification permission denied");
          }
          return null;
        case "record_notification_log": {
          window.__MOCK_LOG_CALLS__.push({ ...args });
          return true;
        }
        case "usage_data_version": return window.__MOCK_DATA_VER__;
        case "local_usage":
        case "saved_usage": {
          if (cmd === "local_usage") {
            window.__MOCK_LOCAL_USAGE_CALLS__.push(args.id);
          }
          const map = { codex: 257341111, antigravity: 191234567, deepseek: 690874564, claude: 461956 };
          const tok = map[args.id] ?? 0;
          return {
            deepseek_sources: args.id === "deepseek" ? [{ source_label: "dsh", tokens: 690874564, steps: 20 }] : null,
            dsh_revision: "rev1",
            today: tok, today_complete_steps: 10, today_incomplete_steps: 0, today_incomplete_known: null,
            today_legacy_steps: 0, today_legacy_tokens: null,
            latest: 12000, latest_at: now - 30, latest_at_ms: (now - 30) * 1000,
            latest_incomplete: false, latest_parts: { input: 8000, cache_read: 2000, output: 2000 },
            latest_legacy: false, latest_legacy_tokens: null,
            status: "active", unreadable_files: 0, warning: null,
          };
        }
        case "last_provider_quota":
        case "refresh_provider_quota": {
          if (args.id === "codex") {
            return {
              quota: {
                provider: "codex", account_id: "alice@example.com", account: "a***@example.com", plan: "Plus",
                checked_at: now - 60, source: "Codex CLI app-server", source_kind: "live_query",
                ai_credits: null, balance_available: null, balances: [],
                windows: [
                  { pool: "5h", minutes: 300, used: 28, reset: now + 7200, label: "5 小时窗口", models: ["gpt-5"], remaining_percent: 72, remaining_amount: null, unit: null, disabled: false },
                  { pool: "empty", minutes: 10080, used: 100, reset: now + 86400, label: "已耗尽窗口", models: ["gpt-5"], remaining_percent: 0, remaining_amount: null, unit: null, disabled: false },
                  { pool: "full", minutes: 10080, used: 0, reset: now + 86400, label: "满额窗口", models: ["gpt-5"], remaining_percent: 100, remaining_amount: null, unit: null, disabled: false },
                  { pool: "unknown", minutes: null, used: 0, reset: null, label: "未知窗口", models: ["gpt-5"], remaining_percent: null, remaining_amount: null, unit: null, disabled: false },
                  { pool: "off", minutes: null, used: 0, reset: null, label: "停用窗口", models: ["gpt-5"], remaining_percent: null, remaining_amount: null, unit: null, disabled: true },
                ],
              },
              fresh: true, message: null, error: null, retry_after_secs: null, stale: false,
            };
          }
          if (args.id === "deepseek") {
            return {
              quota: {
                provider: "deepseek", account_id: "key-1", account: "DeepSeek API", plan: null,
                checked_at: now - 60, source: "DeepSeek API", source_kind: "live_query",
                ai_credits: null, balance_available: true,
                balances: [{ currency: "CNY", total_balance: "46.75", granted_balance: "6.75", topped_up_balance: "40.00" }],
                windows: [],
              },
              fresh: true, message: null, error: null, retry_after_secs: null, stale: false,
            };
          }
          return { quota: null, fresh: false, message: null, error: null, retry_after_secs: null, stale: false };
        }
        case "dashboard_stats":
          return {
            provider: args.provider ?? null,
            today_date: today, month_start: today.slice(0, 8) + "01", month_end: today,
            day30_start: "2026-11-14", day30_end: today,
            tokens_1d: 1139450242, steps_1d: 40,
            tokens_month: 1139450242, steps_month: 40,
            tokens_30d: 1139450242, steps_30d: 40,
            tokens_total: 1139450242, steps_total: 40,
            incomplete_steps_total: 0, legacy_steps_total: 0, future_steps: 0, future_tokens: 0,
            heatmap_prior_tokens: 0, daily_30d: daily30, heatmap,
          };
        case "usage_history": {
          const inc = Boolean(args.includeDisabled);
          const tot = inc ? 1139912198 : 1139450242;
          return {
            granularity: args.granularity || "day",
            bucket_granularity: args.granularity === "year" ? "month" : "day",
            is_current: (args.offset || 0) === 0,
            offset: args.offset || 0,
            provider: args.provider ?? null,
            include_disabled: inc,
            range_start: args.rangeStart || today,
            range_end: args.rangeEnd || today,
            earliest_date: "2026-09-28",
            has_older: true, has_newer: (args.offset || 0) > 0,
            available_providers: [
              { id: "codex", name: "OpenAI Codex", unit: "次响应", enabled: true },
              { id: "antigravity", name: "Antigravity", unit: "个模型步骤", enabled: true },
              { id: "deepseek", name: "DeepSeek", unit: "次响应", enabled: true },
              { id: "claude", name: "Claude Code", unit: "次响应", enabled: false },
            ],
            summary: {
              verified_tokens: tot, verified_steps: 40, incomplete_steps: 0, incomplete_known: null,
              legacy_steps: 0, legacy_tokens: null,
              providers: [
                { id: "deepseek", name: "DeepSeek", unit: "次响应", verified_tokens: 690874564, verified_steps: 20, incomplete_steps: 0, incomplete_known: null, legacy_steps: 0, legacy_tokens: null },
                { id: "codex", name: "OpenAI Codex", unit: "次响应", verified_tokens: 257341111, verified_steps: 10, incomplete_steps: 0, incomplete_known: null, legacy_steps: 0, legacy_tokens: null },
                { id: "antigravity", name: "Antigravity", unit: "个模型步骤", verified_tokens: 191234567, verified_steps: 10, incomplete_steps: 0, incomplete_known: null, legacy_steps: 0, legacy_tokens: null },
              ],
            },
            buckets: [{
              key: today, label: today, start_date: today, end_date: today, is_current: true,
              verified_tokens: tot, verified_steps: 40, incomplete_steps: 0, incomplete_known: null,
              legacy_steps: 0, legacy_tokens: null, providers: [],
            }],
            comparison: {
              label: "较昨日", previous_start: "2026-12-12", previous_end: "2026-12-12",
              previous_tokens: 1000000000, current_tokens: tot, delta_tokens: tot - 1000000000,
              change_pct: 13.9, note: null,
            },
          };
        }
        case "reconcile_usage":
          return {
            scope_label: "已启用平台",
            range_start: today, range_end: today, provider: null, include_disabled: false,
            exact_verified_tokens: 1139450242, verified_steps: 40, model_steps: 10, response_steps: 30,
            incomplete_steps: 0, legacy_steps: 0, legacy_tokens: 0, conflict_steps: 0,
            cross_client_dedup_count: 2, dsh_duplicate_merges: 5,
            sources: [{
              provider: "deepseek", provider_name: "DeepSeek", source_label: "dsh", source_display: "DSH 原始会话",
              unit: "次响应", raw_tokens: 690874564, effective_tokens: 690874564, verified_count: 20,
              incomplete_count: 0, legacy_count: 0, conflict_count: 0, dedup_suppressed_count: 0, merged_duplicates: 5,
            }],
            conflicts: [],
            entries: [{
              provider: "deepseek", provider_name: "DeepSeek", unit: "次响应", source_display: "DSH 原始会话",
              redacted_response_id: "resp…9f2a", at: now - 30, tokens: 12000, status: "verified",
              input_tokens: 8000, cache_read_tokens: 2000, cache_write_tokens: 0, output_tokens: 2000,
              reasoning_tokens: 500, model: "deepseek-reasoner", attribution: "verified", duplicate_copies: 1,
            }],
          };
        case "query_analytics":
          return {
            range_start: today, range_end: today, provider: null, include_disabled: false,
            filter_model: null, filter_project: null, total_verified_tokens: 1139450242, total_calls: 40,
            token_split: { total_verified_tokens: 1139450242, input_tokens: 400000000, cache_read_tokens: 500000000, cache_write_tokens: 39450242, output_tokens: 200000000, reasoning_tokens: 80000000, non_cached_input_tokens: 400000000, cache_hit_rate_pct: 55.56, cache_note: "基于 40 条含完整分项的记录计算", inclusion_rules: ["DeepSeek / DSH：reasoningTokens 已包含在 outputTokens 中"] },
            models: [{ model: "deepseek-reasoner", providers: ["deepseek"], verified_tokens: 690874564, share_pct: 60.6, calls: 20, input_tokens: 200000000, cache_read_tokens: 300000000, cache_write_tokens: 0, output_tokens: 190874564, reasoning_tokens: 80000000 }],
            projects: [{ project_key: "agent_use", display_name: "核心监控", nickname: "核心监控", verified_tokens: 690874564, share_pct: 60.6, calls: 20, session_count: 3, last_at: now - 30 }],
            sessions: [{ provider: "deepseek", provider_name: "DeepSeek", redacted_session_id: "sess…001", project_key: "agent_use", project_display: "核心监控", models: ["deepseek-reasoner"], first_at: now - 3600, last_at: now - 30, calls: 20, total_tokens: 690874564, peak_single_tokens: 95000000 }],
            peak_responses: [{ provider: "deepseek", provider_name: "DeepSeek", unit: "次响应", redacted_session_id: "sess…001", redacted_response_id: "resp…9f2a", model: "deepseek-reasoner", project_display: "核心监控", at: now - 30, tokens: 95000000, input_tokens: 40000000, cache_read_tokens: 45000000, cache_write_tokens: 0, output_tokens: 10000000, reasoning_tokens: 4000000 }],
          };
        case "query_cost_report":
          return {
            range_start: today, range_end: today, total_verified_tokens: 1139450242, estimated_tokens: 1139450242, unestimated_tokens: 0, coverage_pct: 100,
            currencies: [
              { currency: "CNY", api_real_micro: 1032623000, api_real_formatted: "¥1032.62", subscription_equiv_micro: 0, subscription_equiv_formatted: "¥0.00", estimated_tokens: 690874564, estimated_calls: 20 },
              { currency: "USD", api_real_micro: 0, api_real_formatted: "$0.00", subscription_equiv_micro: 412500000, subscription_equiv_formatted: "$412.50", estimated_tokens: 448575678, estimated_calls: 20 },
            ],
            models: [], daily_trend: [], note: "订阅平台费用为等效估算，与 API 账单分开",
          };
        case "evaluate_budgets":
          window.__MOCK_EVAL_COUNT__ += 1;
          if (window.sessionStorage.getItem("__mock_eval_error") === "1") {
            throw new Error("Simulated SQLite read failure");
          }
          return buildMockBudgets();
        case "check_delivered_notifications": {
          const pairs = Array.isArray(args.keys) ? args.keys : [];
          return pairs.filter(([dk, ak]) => isDeliveredInFullHistory(dk, ak));
        }
        case "query_balance_history": return [];
        case "query_quota_curves": return [];
        case "list_pricing_rules": return [];
        case "list_notification_log": {
          const rows = buildFullNotificationHistory();
          return rows.slice(0, Math.min(200, args.limit || 50));
        }
        case "inspect_backup_file": {
          if (args.path === "/tmp/backup-a.sqlite") {
            await new Promise((r) => setTimeout(r, 350));
            return {
              path: args.path, schema_version: 9, compatible: true, integrity_ok: true,
              usage_rows: 1, verified_tokens: 123456, backup_fingerprint: "fp-A", incompatible_reason: null,
            };
          }
          return {
            path: args.path, schema_version: 9, compatible: true, integrity_ok: true,
            usage_rows: 2, verified_tokens: 654321, backup_fingerprint: "fp-B", incompatible_reason: null,
          };
        }
        case "restore_database_backup": {
          window.__MOCK_RESTORE_CALLS__.push({ ...args });
          return [{
            path: args.path, schema_version: 9, compatible: true, integrity_ok: true,
            usage_rows: 2, verified_tokens: 654321, backup_fingerprint: args.expectedFingerprint || "",
          }, "/tmp/safety.sqlite"];
        }
        case "preview_delete_history":
          return {
            provider: args.provider || "codex",
            range_start: args.rangeStart || null,
            range_end: args.rangeEnd || null,
            delete_quota_snapshots: Boolean(args.deleteQuotaSnapshots),
            delete_cursors: Boolean(args.deleteCursors),
            usage_rows: 10, verified_tokens: 257341111, dsh_candidate_rows: 0,
            quota_snapshot_rows: args.deleteQuotaSnapshots ? 1 : 0,
            cursor_rows: args.deleteCursors ? 2 : 0,
            preview_token: "mock-token-1",
            external_files_note: "不动外部原日志",
          };
        case "query_account_usage":
          return [{ provider: "codex", provider_name: "OpenAI Codex", account_key: "alice@example.com", account_label: "a***@example.com", verified_tokens: 257341111, verified_steps: 10, incomplete_steps: 0, legacy_steps: 0 }];
        case "list_custom_log_dirs": return [];
        case "preview_reimport_deleted": {
          const mode = window.__PREVIEW_MODE__;
          if (mode === "pending") await new Promise(resolve => { window.__RESOLVE_PREVIEW__ = resolve; });
          if (mode === "error") throw new Error("Mock preview unavailable");
          if (mode === "missing") return null;
          const id = args.provider;
          const n = diagCleared[id] ? 0 : id === "deepseek" ? 2 : id === "codex" ? 1 : 0;
          return {
            provider: mode === "wrong" ? "codex" : id,
            preview_token: "preview-" + id,
            tombstoned_rows: n,
            user_deleted_tombstones: n > 0 ? 1 : 0,
            legacy_tombstones: n === 2 ? 1 : 0,
            ambiguous_tombstones: n === 2 ? 1 : 0,
          };
        }
        case "allow_reimport_deleted": {
          window.__MOCK_REIMPORT_CALLS__.push({ ...args, at: Date.now() });
          if (args.expectedPreviewToken !== "preview-" + args.provider) throw new Error("Missing preview");
          if (window.__MOCK_REIMPORT_DELAY_MS__ > 0) {
            await new Promise((r) => setTimeout(r, window.__MOCK_REIMPORT_DELAY_MS__));
          }
          if (window.__MOCK_REIMPORT_FAIL__) {
            throw new Error("Simulated SQLite busy error during reimport");
          }
          if (args.provider === "deepseek") {
            diagCleared.deepseek = true;
            return [2, 1];
          }
          if (args.provider === "codex") {
            diagCleared.codex = true;
            return [1, 1];
          }
          return [0, 0];
        }
        case "diagnose_data_sources": {
          const dsPlatform = diagCleared.deepseek
            ? {
                provider: "deepseek",
                provider_name: "DeepSeek",
                last_activity_at: now - 30,
                source_dir_count: 1,
                total_files: 1,
                readable_files: 1,
                unreadable_files: 0,
                unreadable_reasons: [],
                duplicate_merges: 0,
                conflict_count: 0,
                incomplete_rows: 0,
                legacy_rows: 0,
                missing_model_rows: 0,
                tombstoned_rows: 0,
                user_deleted_tombstones: 0,
                ambiguous_tombstones: 0,
                legacy_tombstones: 0,
                remediation_hints: ["数据源状态正常，未检测到权限错误或冲突。"],
              }
            : {
                provider: "deepseek",
                provider_name: "DeepSeek",
                last_activity_at: now - 30,
                source_dir_count: 1,
                total_files: 1,
                readable_files: 1,
                unreadable_files: 0,
                unreadable_reasons: [],
                duplicate_merges: 0,
                conflict_count: 0,
                incomplete_rows: 0,
                legacy_rows: 0,
                missing_model_rows: 0,
                tombstoned_rows: 2,
                user_deleted_tombstones: 1,
                ambiguous_tombstones: 1,
                legacy_tombstones: 1,
                remediation_hints: [
                  "当前有 2 条历史用量排除标记，其中 1 条可确认由您手动删除；1 条因旧版本历史证据不足，暂时保留排除状态，以避免错误恢复数据。",
                  "如确认需要恢复，可使用「显式重新导入」（会解除该平台全部历史用量排除标记并重新扫描本地原始日志，此前主动删除的记录也可能一并重新出现，操作前请确认影响范围）。",
                ],
              };
          const codexPlatform = {
            provider: "codex",
            provider_name: "OpenAI Codex",
            last_activity_at: now - 60,
            source_dir_count: 1,
            total_files: 2,
            readable_files: 2,
            unreadable_files: 0,
            unreadable_reasons: [],
            duplicate_merges: 0,
            conflict_count: 0,
            incomplete_rows: 0,
            legacy_rows: 0,
            missing_model_rows: 0,
            tombstoned_rows: diagCleared.codex ? 0 : 1,
            user_deleted_tombstones: diagCleared.codex ? 0 : 1,
            ambiguous_tombstones: 0,
            legacy_tombstones: 0,
            remediation_hints: diagCleared.codex
              ? ["数据源状态正常，未检测到权限错误或冲突。"]
              : [
                  "当前有 1 条已确认手动删除的历史用量排除标记；如确认需要恢复，可使用「显式重新导入」（会解除该平台全部历史用量排除标记并重新扫描本地原始日志，此前主动删除的记录也会重新出现，操作前请确认影响范围）。",
                ],
          };
          return {
            generated_at: now,
            schema_version: 11,
            platforms: [dsPlatform, codexPlatform],
            redacted_report_json: JSON.stringify({ platforms: [dsPlatform, codexPlatform] }),
          };
        }
        default:
          return null;
      }
    },
  };
})();
`;

try {
  await cdp("Page.enable");
  await cdp("Runtime.enable");
  await cdp("Page.addScriptToEvaluateOnNewDocument", { source: mockBootstrap });

  // 1. Default 660x800 Dark Mode Overview
  await cdp("Emulation.setDeviceMetricsOverride", { width: 660, height: 800, deviceScaleFactor: 2, mobile: false });
  await cdp("Page.navigate", { url: baseUrl });
  await sleep(1200);

  const overviewText = await evalJs("document.body.innerText");
  assert.match(overviewText, /1\.14B/, "Overview must format 1,139,450,242 as 1.14B");
  assert.match(overviewText, /热力图|展开统计摘要|无记录/, "Overview must include heatmap legend & summary");
  assert.match(overviewText, /显剩余/, "Topbar must expose quota display mode toggle");
  assert.match(overviewText, /隐私/, "Topbar must expose privacy mode toggle");

  const overflow660 = await evalJs("document.documentElement.scrollWidth - document.documentElement.clientWidth");
  assert.ok(overflow660 <= 2, `660x800 must not overflow horizontally (got ${overflow660}px)`);

  // Capture 660x800 dark screenshot
  const shotDark = await cdp("Page.captureScreenshot", { format: "png" });
  fs.writeFileSync(path.join(ARTIFACT_DIR, "ui_mock_overview_660_dark.png"), Buffer.from(shotDark.data, "base64"));

  // Toggle Quota Mode -> verify Issue #7: Overview auto-picked urgent 0% window -> used mode shows 100%, width 100%, tone-danger!
  await evalJs(`Array.from(document.querySelectorAll("button")).find(b => b.textContent.trim() === "显剩余")?.click()`);
  await sleep(250);
  assert.match(await evalJs("document.body.innerText"), /显已用/);
  const ovBar = await evalJs(`(() => {
    const row = document.querySelector("[data-overview-provider='codex']");
    const pb = row?.querySelector("[role='progressbar']");
    const fill = row?.querySelector(".mini-progress-fill");
    return {
      text: row?.innerText || "",
      now: pb?.getAttribute("aria-valuenow"),
      width: fill?.style?.width,
      cls: fill?.className || "",
    };
  })()`);
  assert.match(ovBar.text, /100%/, "Overview used mode text for 0%-remaining urgent window must show 100%");
  assert.equal(ovBar.now, "100", "Overview used mode aria-valuenow for 0%-remaining window must be 100");
  assert.equal(ovBar.width, "100%", "Overview used mode fill bar width for 0%-remaining window must be 100%");
  assert.match(ovBar.cls, /tone-danger/, "Alert tone must still follow remaining quota (0% remaining -> danger)");

  // Enter Codex Detail page -> pick 5h (72% remaining) -> verify Issue #7 detail readout + Issue #8 true privacy replacement!
  await evalJs(`document.querySelector("[data-overview-provider='codex']")?.click()`);
  await sleep(300);
  await evalJs(`Array.from(document.querySelectorAll(".win-chip")).find(b => b.textContent.includes("5 小时"))?.click()`);
  await sleep(200);
  const detUsed = await evalJs(`(() => {
    const num = document.querySelector(".quota-big-num")?.textContent?.trim();
    const unit = document.querySelector(".quota-big-unit")?.textContent?.trim();
    const sec = document.querySelector(".quota-used-text")?.textContent?.trim();
    const pb = document.querySelector(".neon-track[role='progressbar']");
    const fill = document.querySelector(".neon-fill");
    const accEl = document.querySelector(".account-email");
    return {
      num, unit, sec,
      now: pb?.getAttribute("aria-valuenow"),
      width: fill?.style?.width,
      cls: fill?.className || "",
      accText: accEl?.textContent?.trim(),
      accTitle: accEl?.getAttribute("title"),
    };
  })()`);
  assert.equal(detUsed.num, "28%");
  assert.equal(detUsed.unit, "已用");
  assert.equal(detUsed.sec, "剩余 72%", "Detail secondary must show opposite readout (剩余 72%), never duplicate 已用 28%");
  assert.equal(detUsed.now, "28");
  assert.equal(detUsed.width, "28%");
  assert.match(detUsed.cls, /tone-healthy/, "72% remaining must keep healthy tone even in used mode");
  assert.equal(detUsed.accText, "a***@example.com");

  // Return to Overview after pinning 5h window -> verify Overview row ALSO reflects 28% text, 28% bar, aria-valuenow=28!
  await evalJs(`Array.from(document.querySelectorAll("button")).find(b => b.textContent.includes("返回总览"))?.click()`);
  await sleep(200);
  const ovPinned = await evalJs(`(() => {
    const row = document.querySelector("[data-overview-provider='codex']");
    const pb = row?.querySelector("[role='progressbar']");
    const fill = row?.querySelector(".mini-progress-fill");
    return {
      text: row?.innerText || "",
      now: pb?.getAttribute("aria-valuenow"),
      width: fill?.style?.width,
      cls: fill?.className || "",
    };
  })()`);
  assert.match(ovPinned.text, /28%/);
  assert.equal(ovPinned.now, "28");
  assert.equal(ovPinned.width, "28%");
  assert.match(ovPinned.cls, /tone-healthy/);

  // Re-enter Codex Detail to test 0%, 100%, unknown, disabled windows + Privacy Mode!
  await evalJs(`document.querySelector("[data-overview-provider='codex']")?.click()`);
  await sleep(250);

  // Check 0% remaining (100% used), 100% remaining (0% used), unknown, and disabled windows!
  await evalJs(`Array.from(document.querySelectorAll(".win-chip")).find(b => b.textContent.includes("已耗尽"))?.click()`);
  await sleep(150);
  assert.equal(await evalJs(`document.querySelector(".neon-track")?.getAttribute("aria-valuenow")`), "100");
  await evalJs(`Array.from(document.querySelectorAll(".win-chip")).find(b => b.textContent.includes("满额"))?.click()`);
  await sleep(150);
  assert.equal(await evalJs(`document.querySelector(".neon-track")?.getAttribute("aria-valuenow")`), "0");
  await evalJs(`Array.from(document.querySelectorAll(".win-chip")).find(b => b.textContent.includes("未知"))?.click()`);
  await sleep(150);
  assert.equal(await evalJs(`document.querySelector(".quota-big-num")?.textContent?.trim()`), "未提供");
  assert.equal(await evalJs(`document.querySelector(".neon-track")`), null);
  await evalJs(`Array.from(document.querySelectorAll(".win-chip")).find(b => b.textContent.includes("停用"))?.click()`);
  await sleep(150);
  assert.equal(await evalJs(`document.querySelector(".quota-big-num")?.textContent?.trim()`), "已停用");
  assert.equal(await evalJs(`document.querySelector(".neon-track")`), null);

  // Issue #8: Enable Privacy Mode on Detail page -> account text, title, and aria-label MUST NOT contain a***@example.com!
  await evalJs(`Array.from(document.querySelectorAll("button")).find(b => b.textContent.trim() === "隐私")?.click()`);
  await sleep(200);
  assert.equal(await evalJs(`document.querySelector(".obsidian-card")?.getAttribute("data-privacy")`), "1");
  const privDet = await evalJs(`(() => {
    const accEl = document.querySelector(".account-email");
    return {
      body: document.body.innerText,
      accText: accEl?.textContent?.trim(),
      accTitle: accEl?.getAttribute("title"),
      accAria: accEl?.getAttribute("aria-label"),
    };
  })()`);
  assert.ok(!privDet.body.includes("a***@example.com"), "Privacy mode must truly replace account label in DOM text");
  assert.equal(privDet.accText, "账号已隐藏");
  assert.equal(privDet.accTitle, "账号已隐藏");
  assert.equal(privDet.accAria, "账号已隐藏");

  // Return to overview
  await evalJs(`Array.from(document.querySelectorAll("button")).find(b => b.textContent.includes("返回总览"))?.click()`);
  await sleep(200);

  // 2. Navigate to History -> verify Comparison, Analytics tab, Economics tab, Reconcile modal
  await evalJs(`Array.from(document.querySelectorAll("button")).find(b => b.textContent.includes("历史明细"))?.click()`);
  await sleep(600);
  const histText = await evalJs("document.body.innerText");
  assert.match(histText, /较昨日/, "History must display period comparison badge");
  assert.match(histText, /导出 CSV/, "History must expose filtered CSV export");
  assert.match(histText, /日期选择/, "History must expose date picker button");
  assert.match(histText, /核对用量/, "History must expose Reconcile modal button");

  // Click Reconcile modal
  await evalJs(`Array.from(document.querySelectorAll("button")).find(b => b.textContent.trim() === "核对用量")?.click()`);
  await sleep(400);
  assert.match(await evalJs("document.body.innerText"), /1,139,450,242/, "Reconcile modal must show exact integer total");
  await evalJs(`Array.from(document.querySelectorAll("button")).find(b => b.textContent.trim() === "关闭")?.click()`);
  await sleep(200);

  // Switch to 模型与项目 (AnalyticsView)
  await evalJs(`Array.from(document.querySelectorAll("button")).find(b => b.textContent.trim() === "模型与项目")?.click()`);
  await sleep(400);
  const anaText = await evalJs("document.body.innerText");
  assert.match(anaText, /deepseek-reasoner/, "Analytics must show model breakdown");
  assert.match(anaText, /55\.56%/, "Analytics must show cache hit rate");
  const shotAna = await cdp("Page.captureScreenshot", { format: "png" });
  fs.writeFileSync(path.join(ARTIFACT_DIR, "ui_mock_analytics_660.png"), Buffer.from(shotAna.data, "base64"));

  // Switch to 成本与预测 (EconomicsView) — default alerts.enabled=false -> MUST NOT notify or mark delivered=true!
  await evalJs(`Array.from(document.querySelectorAll("button")).find(b => b.textContent.trim() === "成本与预测")?.click()`);
  await sleep(500);
  const ecoText = await evalJs("document.body.innerText");
  assert.match(ecoText, /¥1032\.62/, "Economics must show API real CNY cost");
  assert.match(ecoText, /\$412\.50/, "Economics must show subscription equiv USD cost separately");
  assert.match(ecoText, /月度预算/, "Economics must render warning budget");
  const disabledBudgetAudit = await evalJs(`({ notify: window.__MOCK_NOTIFY_CALLS__, logs: window.__MOCK_LOG_CALLS__ })`);
  assert.equal(disabledBudgetAudit.notify.length, 0, "With alerts.enabled=false, desktop_notification must be called 0 times");
  assert.equal(disabledBudgetAudit.logs.filter((x) => x.delivered).length, 0, "With alerts.enabled=false, delivered=true must NEVER be logged");

  // Round 3 Issue #6B: Quiet hours active -> background trigger MUST NOT notify or mark delivered=true!
  await evalJs(`(() => {
    window.localStorage.setItem("agent-use-desktop-v1", JSON.stringify({
      hideDock: false, order: [], hidden: [],
      alerts: { enabled: true, quiet: true, start: "00:00", end: "23:59" },
    }));
    window.sessionStorage.setItem("__mock_notify_reject", "1");
  })()`);
  await cdp("Page.reload");
  await sleep(900);
  const quietAudit = await evalJs(`({ notify: window.__MOCK_NOTIFY_CALLS__, logs: window.__MOCK_LOG_CALLS__ })`);
  assert.equal(quietAudit.notify.length, 0, "During quiet hours, desktop_notification must be called 0 times");
  assert.equal(quietAudit.logs.filter((x) => x.delivered).length, 0, "During quiet hours, delivered=true must NEVER be logged");

  // Round 3 Issue #6C: Enabled & outside quiet hours + simulated permission denied -> background fires WITHOUT opening EconomicsView,
  // records delivered=false with concise error reason, and does NOT consume success dedup key!
  await evalJs(`(() => {
    window.localStorage.setItem("agent-use-desktop-v1", JSON.stringify({
      hideDock: false, order: [], hidden: [],
      alerts: { enabled: true, quiet: false, start: "22:00", end: "08:00" },
    }));
    window.sessionStorage.setItem("__mock_notify_reject", "1");
    window.sessionStorage.setItem("__mock_data_ver", "7");
  })()`);
  await cdp("Page.reload");
  await sleep(900);
  const deniedAudit = await evalJs(`({ notify: window.__MOCK_NOTIFY_CALLS__, logs: window.__MOCK_LOG_CALLS__ })`);
  assert.equal(deniedAudit.notify.length, 1, "Background budget check must run on Overview without opening EconomicsView");
  assert.equal(deniedAudit.logs.length, 1, "Failed notification must be recorded once");
  assert.equal(deniedAudit.logs[0].delivered, false, "Rejected notification MUST log delivered=false");
  assert.match(deniedAudit.logs[0].suppressedReason || "", /permission denied/i, "Rejected notification must log concise failure reason");

  // Round 3 Issue #6D: Permission restored -> background usage_data_version bump delivers ONCE & records delivered=true;
  // switching tabs to EconomicsView and back + another bump MUST NOT duplicate!
  await evalJs(`(() => {
    window.__MOCK_NOTIFY_REJECT__ = false;
    window.sessionStorage.setItem("__mock_notify_reject", "0");
    window.__MOCK_DATA_VER__ = 9;
  })()`);
  await sleep(2500); // wait for 2s background usage_data_version poll
  const recoveredAudit = await evalJs(`({ notify: window.__MOCK_NOTIFY_CALLS__, logs: window.__MOCK_LOG_CALLS__ })`);
  assert.equal(recoveredAudit.notify.length, 2, "After permission recovers, background update must retry and succeed once");
  const deliveredLogs = recoveredAudit.logs.filter((x) => x.delivered === true);
  assert.equal(deliveredLogs.length, 1, "Successful delivery must record delivered=true exactly once");

  // Navigate to History -> EconomicsView -> Trend -> EconomicsView + bump version again -> 0 duplicate notifications!
  await evalJs(`Array.from(document.querySelectorAll("button")).find(b => b.textContent.includes("历史明细"))?.click()`);
  await sleep(300);
  await evalJs(`Array.from(document.querySelectorAll("button")).find(b => b.textContent.trim() === "成本与预测")?.click()`);
  await sleep(350);
  await evalJs(`Array.from(document.querySelectorAll("button")).find(b => b.textContent.trim() === "趋势明细")?.click()`);
  await sleep(200);
  await evalJs(`Array.from(document.querySelectorAll("button")).find(b => b.textContent.trim() === "成本与预测")?.click()`);
  await sleep(350);
  await evalJs(`window.__MOCK_DATA_VER__ = 10`);
  await sleep(2300);
  const dedupAudit = await evalJs(`({ notify: window.__MOCK_NOTIFY_CALLS__, logs: window.__MOCK_LOG_CALLS__ })`);
  assert.equal(dedupAudit.notify.length, 2, "Tab switches & repeated polls for same budget/period/threshold must NOT duplicate notification");
  assert.equal(dedupAudit.logs.filter((x) => x.delivered === true).length, 1, "delivered=true count must stay 1");
  for (const count of [199, 200, 1050]) {
    await evalJs('sessionStorage.setItem("review4_count","' + count + '"); sessionStorage.setItem("__mock_budget_mode","warning"); sessionStorage.setItem("__mock_eval_error","0");');
    await cdp("Page.reload");
    await sleep(1200);
    const stat = await evalJs("({ calls: window.__MOCK_NOTIFY_CALLS__.length, evals: window.__MOCK_EVAL_COUNT__ })");
    console.log("additional logs", count, "duplicate notifications", stat.calls, "evals", stat.evals);
    assert.ok(stat.evals >= 1, "Budget evaluation must actually execute after reload");
    assert.equal(stat.calls, 0, "Already delivered for same account, budget, threshold, and period");
  }

  // Round 4 P2 extra: DB query failure MUST fail closed (never assume unsent and spam user!)
  await evalJs('sessionStorage.setItem("review4_count","-1"); sessionStorage.setItem("__mock_eval_error","1");');
  await cdp("Page.reload");
  await sleep(900);
  const dbErrStat = await evalJs("({ calls: window.__MOCK_NOTIFY_CALLS__.length, evals: window.__MOCK_EVAL_COUNT__ })");
  assert.ok(dbErrStat.evals >= 1, "evaluate_budgets was invoked before failing closed");
  assert.equal(dbErrStat.calls, 0, "DB query error must NOT assume unsent or trigger notification");

  // Round 4 P2 extra: Same period escalation warning -> exceeded MUST send once and then dedup;
  // new period (2027-01) MUST also send once!
  await evalJs('sessionStorage.setItem("review4_count","250"); sessionStorage.setItem("__mock_eval_error","0"); sessionStorage.setItem("__mock_budget_mode","exceeded");');
  await cdp("Page.reload");
  await sleep(1000);
  const escStat = await evalJs("({ calls: window.__MOCK_NOTIFY_CALLS__.length, logs: window.__MOCK_LOG_CALLS__ })");
  assert.equal(escStat.calls, 1, "Escalating from warning to exceeded in same period must send once");
  assert.equal(escStat.logs.filter((x) => x.delivered === true).length, 1);

  await evalJs('sessionStorage.setItem("__mock_budget_mode","next_period");');
  await cdp("Page.reload");
  await sleep(1000);
  const nextPerStat = await evalJs("({ calls: window.__MOCK_NOTIFY_CALLS__.length, logs: window.__MOCK_LOG_CALLS__ })");
  assert.equal(nextPerStat.calls, 1, "New budget period must allow a fresh alert");
  assert.equal(nextPerStat.logs.filter((x) => x.delivered === true).length, 1);
  await evalJs('sessionStorage.setItem("review4_count","-1"); sessionStorage.setItem("__mock_budget_mode","warning");');

  // Round 6: Dark mode 660x800 diagnostic wording + confirmation modal screenshot (before narrow light tests)
  await evalJs(`window.dispatchEvent(new KeyboardEvent("keydown", { key: ",", metaKey: true }))`);
  await sleep(350);
  await evalJs(`Array.from(document.querySelectorAll("summary")).find(s => s.textContent.includes("数据管理"))?.click()`);
  await sleep(350);
  const darkDiagText = await evalJs("document.body.innerText");
  assert.match(darkDiagText, /历史证据不足/, "Diagnostics must display ambiguity explanation");
  assert.match(darkDiagText, /显式重新导入/, "Diagnostics must reference unified button label 显式重新导入");
  assert.ok(!darkDiagText.includes("允许重新导入"), "Old button name 允许重新导入 must not appear anywhere");
  await evalJs(`document.querySelector("[data-reimport-trigger='diag-deepseek']")?.click()`);
  await sleep(250);
  const darkModalText = await evalJs(`document.querySelector("[role='dialog']")?.innerText || ""`);
  assert.match(darkModalText, /确认重新导入历史记录？/);
  assert.match(darkModalText, /DeepSeek/);
  assert.match(darkModalText, /2 条/);
  assert.match(darkModalText, /原始日志文件不会被修改/);
  assert.match(darkModalText, /此前主动删除的记录也可能重新出现/);
  const overflowModalDark = await evalJs("document.documentElement.scrollWidth - document.documentElement.clientWidth");
  assert.ok(overflowModalDark <= 2, `660x800 dark confirmation modal must not overflow (got ${overflowModalDark}px)`);
  const shotModalDark = await cdp("Page.captureScreenshot", { format: "png" });
  fs.writeFileSync(path.join(ARTIFACT_DIR, "ui_mock_reimport_confirm_660_dark.png"), Buffer.from(shotModalDark.data, "base64"));
  // Cancel MUST NOT invoke allow_reimport_deleted!
  await evalJs(`Array.from(document.querySelectorAll("[role='dialog'] button")).find(b => b.textContent.trim() === "取消")?.click()`);
  await sleep(200);
  assert.equal(await evalJs(`document.querySelector("[role='dialog']")`), null, "Cancel must close dialog");
  assert.equal(await evalJs("window.__MOCK_REIMPORT_CALLS__.length"), 0, "Cancel must call allow_reimport_deleted 0 times");

  // Both entry points need a fresh, provider-specific preview, even with cached diagnostics.
  const openCleanup = async (provider, mode) => {
    await evalJs(`(() => {
      window.__PREVIEW_MODE__ = ${JSON.stringify(mode)};
      const select = document.querySelector("select[aria-label='选择要清理的平台']");
      select.value = ${JSON.stringify(provider)};
      select.dispatchEvent(new Event("change", {bubbles: true}));
    })()`);
    await sleep(90);
    await evalJs(`document.querySelector("[data-reimport-trigger='cleanup']").click()`);
    await sleep(130);
  };
  const modalState = () => evalJs(`(() => {
    const dlg = document.querySelector("[role=dialog]");
    const confirm = Array.from(dlg.querySelectorAll("button")).find(b => b.innerText === "确认重新导入");
    return { text: dlg.innerText, canConfirm: !!confirm && !confirm.disabled };
  })()`);
  const clickModal = async label => {
    await evalJs(`Array.from(document.querySelectorAll("[role=dialog] button")).find(b => b.innerText === ${JSON.stringify(label)}).click()`);
    await sleep(120);
  };
  await openCleanup("deepseek", "pending");
  const pending = await modalState();
  assert.match(pending.text, /正在核对/);
  assert.doesNotMatch(pending.text, /0 条/);
  assert.equal(pending.canConfirm, false);
  await clickModal("确认重新导入");
  await evalJs("window.__RESOLVE_PREVIEW__()");
  await sleep(150);
  assert.match((await modalState()).text, /2 条/);
  assert.equal((await modalState()).canConfirm, true);
  await clickModal("取消");

  for (const mode of ["error", "missing", "wrong"]) {
    await openCleanup("deepseek", mode);
    const failed = await modalState();
    assert.match(failed.text, /读取排除标记失败/);
    assert.doesNotMatch(failed.text, /0 条/);
    assert.equal(failed.canConfirm, false);
    await evalJs('window.__PREVIEW_MODE__ = "ok"');
    await clickModal("重新读取");
    assert.match((await modalState()).text, /2 条/);
    assert.equal((await modalState()).canConfirm, true);
    await clickModal("取消");
  }
  await openCleanup("deepseek", "pending");
  await clickModal("取消");
  await openCleanup("claude", "ok");
  await evalJs("window.__RESOLVE_PREVIEW__()");
  await sleep(150);
  const empty = await modalState();
  assert.match(empty.text, /Claude Code/);
  assert.match(empty.text, /0 条/);
  assert.equal(empty.canConfirm, false);
  await clickModal("取消");
  assert.equal(await evalJs("window.__MOCK_REIMPORT_CALLS__.length"), 0);

  await openCleanup("deepseek", "ok");
  await clickModal("确认重新导入");
  await sleep(480);
  const cleanupCalls = await evalJs("window.__MOCK_REIMPORT_CALLS__");
  assert.equal(cleanupCalls.length, 1);
  assert.equal(cleanupCalls[0].provider, "deepseek");
  assert.equal(cleanupCalls[0].expectedPreviewToken, "preview-deepseek");
  assert.equal(await evalJs('!!document.querySelector("[role=dialog]")'), false);
  console.log("PASS: reimport loading, errors, retry, wrong provider, stale responses, zero, verified submit");

  // Reset alerts to disabled for remaining layout tests
  await evalJs(`window.localStorage.setItem("agent-use-desktop-v1", JSON.stringify({ hideDock: false, order: [], hidden: [], alerts: { enabled: false, quiet: false, start: "22:00", end: "08:00" } }))`);

  // 3. Narrow 540x640 Light Mode + Settings Unsaved Confirmation & Discovery-only group
  await evalJs(`window.localStorage.setItem("agent-use-theme", "light")`);
  await cdp("Emulation.setDeviceMetricsOverride", { width: 540, height: 640, deviceScaleFactor: 2, mobile: false });
  await cdp("Page.reload");
  await sleep(900);
  const overflow540 = await evalJs("document.documentElement.scrollWidth - document.documentElement.clientWidth");
  assert.ok(overflow540 <= 2, `540x640 narrow viewport must not overflow horizontally (got ${overflow540}px)`);
  const shotLight540 = await cdp("Page.captureScreenshot", { format: "png" });
  fs.writeFileSync(path.join(ARTIFACT_DIR, "ui_mock_overview_540_light.png"), Buffer.from(shotLight540.data, "base64"));

  // Open Settings via Cmd+, shortcut -> test DataManageView delete preview invalidation, privacy paths, unsaved confirmation
  await evalJs(`window.dispatchEvent(new KeyboardEvent("keydown", { key: ",", metaKey: true }))`);
  await sleep(400);
  const setText = await evalJs("document.body.innerText");
  assert.match(setText, /仅支持安装发现的平台/, "Settings must group discovery-only platforms (Cursor)");
  assert.match(setText, /数据管理、账号隔离、自定义目录与源诊断/, "Settings must embed DataManageView");
  // Verify bridge path is truly redacted in Privacy Mode (remember privacy is persisted as "1"!)
  assert.ok(!setText.includes("/tmp/ag/snapshot.json"), "Privacy mode must redact bridge snapshot path in DOM");

  // Open DataManageView -> click 预览影响 -> verify locked confirmation -> change checkbox -> confirmation MUST vanish!
  await evalJs(`Array.from(document.querySelectorAll("summary")).find(s => s.textContent.includes("数据管理"))?.click()`);
  await sleep(300);
  assert.ok(!(await evalJs("document.body.innerText")).includes("a***@example.com"), "DataManageView must redact account label in privacy mode");

  // Round 6 (Light 540x640 narrow screen): Confirmation modal layout, Cancel, Failure & recovery, Rapid triple-click dedup, and Success refresh!
  await evalJs(`document.querySelector("[data-reimport-trigger='diag-deepseek']")?.click()`);
  await sleep(250);
  const lightModalText = await evalJs(`document.querySelector("[role='dialog']")?.innerText || ""`);
  assert.match(lightModalText, /确认重新导入历史记录？/);
  assert.match(lightModalText, /DeepSeek/);
  assert.match(lightModalText, /2 条/);
  const overflowModal540 = await evalJs("document.documentElement.scrollWidth - document.documentElement.clientWidth");
  assert.ok(overflowModal540 <= 2, `540x640 light confirmation modal must not overflow (got ${overflowModal540}px)`);
  const shotModalLight = await cdp("Page.captureScreenshot", { format: "png" });
  fs.writeFileSync(path.join(ARTIFACT_DIR, "ui_mock_reimport_confirm_540_light.png"), Buffer.from(shotModalLight.data, "base64"));

  // Failure scenario: shows error clearly AND restores button state!
  await evalJs(`window.__MOCK_REIMPORT_FAIL__ = true`);
  await evalJs(`Array.from(document.querySelectorAll("[role='dialog'] button")).find(b => b.textContent.trim() === "确认重新导入")?.click()`);
  await sleep(300);
  const failState = await evalJs(`(() => {
    const dlg = document.querySelector("[role='dialog']");
    const errEl = dlg?.querySelector("[role='alert']");
    const confirmBtn = Array.from(dlg?.querySelectorAll("button") || []).find(b => b.textContent.trim() === "确认重新导入");
    return {
      errText: errEl?.textContent || "",
      btnExists: Boolean(confirmBtn),
      btnDisabled: confirmBtn ? confirmBtn.disabled : true,
    };
  })()`);
  assert.match(failState.errText, /显式重新导入失败.*Simulated SQLite busy error/, "Failure must show clear reason inside dialog");
  assert.equal(failState.btnExists, true, "Button label must restore to 确认重新导入 after failure");
  assert.equal(failState.btnDisabled, false, "Confirm button must be re-enabled after failure");

  // Rapid 3x synchronous click protection + Success refresh!
  await evalJs(`(() => {
    window.__MOCK_REIMPORT_FAIL__ = false;
    window.__MOCK_REIMPORT_CALLS__ = [];
    window.__MOCK_LOCAL_USAGE_CALLS__ = [];
    const btn = Array.from(document.querySelectorAll("[role='dialog'] button")).find(b => b.textContent.trim() === "确认重新导入");
    btn.click();
    btn.click();
    btn.click();
  })()`);
  await sleep(500);
  const afterReimport = await evalJs(`({
    dialogOpen: Boolean(document.querySelector("[role='dialog']")),
    calls: window.__MOCK_REIMPORT_CALLS__,
    usageRefreshes: window.__MOCK_LOCAL_USAGE_CALLS__,
    body: document.body.innerText,
  })`);
  assert.equal(afterReimport.dialogOpen, false, "Successful reimport must close confirmation dialog");
  assert.equal(afterReimport.calls.length, 1, "Rapid triple-click must invoke allow_reimport_deleted strictly ONCE");
  assert.equal(afterReimport.calls[0].provider, "deepseek");
  assert.ok(afterReimport.usageRefreshes.includes("deepseek"), "Successful reimport must trigger stats/usage refresh");
  assert.ok(!afterReimport.body.includes("历史证据不足"), "Diagnostics must refresh and clear DeepSeek ambiguity hint");
  assert.match(afterReimport.body, /数据源状态正常/, "DeepSeek diagnostics must refresh to healthy state");
  assert.match(afterReimport.body, /排除标记 1/, "Codex tombstone must remain untouched");

  await evalJs(`Array.from(document.querySelectorAll("button")).find(b => b.textContent.trim() === "预览影响")?.click()`);
  await sleep(300);
  assert.match(await evalJs("document.body.innerText"), /二次确认（已锁定预览范围）/);
  await evalJs(`Array.from(document.querySelectorAll("label")).find(l => l.textContent.includes("含额度快照"))?.querySelector("input")?.click()`);
  await sleep(200);
  assert.ok(!(await evalJs("document.body.innerText")).includes("二次确认（已锁定预览范围）"), "Changing any delete option must invalidate preview confirmation immediately");

  // Round 3 Issue #2 frontend race: re-preview delete, start slow Backup A inspect, immediately switch to Backup B ->
  // late Backup A response MUST be rejected; restoring Backup B passes expectedFingerprint="fp-B" AND invalidates delete preview!
  await evalJs(`Array.from(document.querySelectorAll("button")).find(b => b.textContent.trim() === "预览影响")?.click()`);
  await sleep(250);
  assert.match(await evalJs("document.body.innerText"), /二次确认（已锁定预览范围）/);
  await evalJs(`(() => {
    const inp = document.querySelector("input[aria-label='备份文件路径']");
    const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value").set;
    setter.call(inp, "/tmp/backup-a.sqlite");
    inp.dispatchEvent(new Event("input", { bubbles: true }));
  })()`);
  await sleep(50);
  await evalJs(`Array.from(document.querySelectorAll("button")).find(b => b.textContent.trim() === "校验并预览")?.click()`);
  await sleep(60);
  // Change path to Backup B BEFORE Backup A's 350ms inspect resolves!
  await evalJs(`(() => {
    const inp = document.querySelector("input[aria-label='备份文件路径']");
    const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value").set;
    setter.call(inp, "/tmp/backup-b.sqlite");
    inp.dispatchEvent(new Event("input", { bubbles: true }));
  })()`);
  await sleep(450); // wait past Backup A's 350ms delay
  assert.ok(!(await evalJs("document.body.innerText")).includes("123,456 Token"), "Late Backup A inspect response must NOT overwrite Backup B state");
  // Now inspect Backup B & confirm restore -> verify expectedFingerprint="fp-B" & delete preview immediately invalidated!
  await evalJs(`Array.from(document.querySelectorAll("button")).find(b => b.textContent.trim() === "校验并预览")?.click()`);
  await sleep(200);
  assert.match(await evalJs("document.body.innerText"), /654,321 Token/);
  await evalJs(`Array.from(document.querySelectorAll("button")).find(b => b.textContent.includes("确认恢复"))?.click()`);
  await sleep(300);
  const restoreCalls = await evalJs("window.__MOCK_RESTORE_CALLS__");
  assert.equal(restoreCalls.length, 1);
  assert.equal(restoreCalls[0].expectedFingerprint, "fp-B", "Restore must bind to inspected backup fingerprint");
  assert.ok(!(await evalJs("document.body.innerText")).includes("二次确认（已锁定预览范围）"), "Successful restore MUST invalidate pre-restore delete preview");

  await evalJs(`document.querySelector(".settings-list input[type='checkbox']")?.click()`);
  await sleep(200);
  await evalJs(`Array.from(document.querySelectorAll("button")).find(b => b.textContent.includes("返回"))?.click()`);
  await sleep(200);
  assert.match(await evalJs("document.body.innerText"), /平台勾选修改尚未保存/, "Leaving Settings with dirty selection must prompt confirmation");

  console.log("PASS: Tier ② Mocked Tauri UI verification passed all assertions (including Issues #2, #7, #8, 0%/100%/unknown/disabled windows, and privacy mode).");
  console.log("Screenshots saved under:", ARTIFACT_DIR);
} finally {
  ws.close();
  chrome.kill("SIGKILL");
  server.close();
  fs.rmSync(tmpProfile, { recursive: true, force: true });
}
