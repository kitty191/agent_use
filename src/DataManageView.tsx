import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { formatExactTokensLabel, formatTokenCompact } from "./format";

type AccountUsageBucket = {
  provider: string;
  provider_name: string;
  account_key: string;
  account_label: string;
  verified_tokens: number;
  verified_steps: number;
  incomplete_steps: number;
  legacy_steps: number;
};

type CustomLogDir = {
  id: number;
  provider: string;
  path: string;
  enabled: boolean;
};

type DirPreview = {
  path: string;
  exists: boolean;
  is_dir: boolean;
  readable: boolean;
  error: string | null;
  sample_files: number;
  matching_files: number;
  unreadable_files: number;
  overlap_warnings: string[];
  detected_formats: string[];
};

type DeleteImpactPreview = {
  provider: string;
  range_start: string | null;
  range_end: string | null;
  delete_quota_snapshots: boolean;
  delete_cursors: boolean;
  usage_rows: number;
  verified_tokens: number;
  dsh_candidate_rows: number;
  quota_snapshot_rows: number;
  cursor_rows: number;
  preview_token: string;
  external_files_note: string;
};

type BackupInfo = {
  path: string;
  schema_version: number;
  compatible: boolean;
  integrity_ok: boolean;
  usage_rows: number;
  verified_tokens: number;
  backup_fingerprint?: string;
  incompatible_reason?: string | null;
};

type PlatformDiagnostic = {
  provider: string;
  provider_name: string;
  last_activity_at: number | null;
  source_dir_count: number;
  total_files: number;
  readable_files: number;
  unreadable_files: number;
  unreadable_reasons: string[];
  duplicate_merges: number;
  conflict_count: number;
  incomplete_rows: number;
  legacy_rows: number;
  missing_model_rows: number;
  tombstoned_rows: number;
  user_deleted_tombstones?: number;
  ambiguous_tombstones?: number;
  legacy_tombstones?: number;
  remediation_hints: string[];
};

type ReimportPreview = {
  provider: string;
  tombstoned_rows: number;
  user_deleted_tombstones: number;
  ambiguous_tombstones: number;
  legacy_tombstones: number;
  preview_token: string;
};

type ReimportConfirmTarget = {
  provider: string;
  providerName: string;
  preview?: ReimportPreview;
  readError?: string;
};

function validReimportPreview(p: ReimportPreview | null, provider: string): p is ReimportPreview {
  if (!p || p.provider !== provider || typeof p.preview_token !== "string" || !p.preview_token.trim()) return false;
  const counts = [p.tombstoned_rows, p.user_deleted_tombstones, p.ambiguous_tombstones, p.legacy_tombstones];
  return counts.every(n => Number.isSafeInteger(n) && n >= 0)
    && p.ambiguous_tombstones <= p.legacy_tombstones
    && p.user_deleted_tombstones + p.legacy_tombstones <= p.tombstoned_rows;
}

type DiagnosticsReport = {
  generated_at: number;
  schema_version: number;
  platforms: PlatformDiagnostic[];
  redacted_report_json: string;
};

const PROVIDER_LABELS: Record<string, string> = {
  all: "全部平台",
  codex: "OpenAI Codex",
  antigravity: "Antigravity",
  claude: "Claude Code",
  deepseek: "DeepSeek",
  gemini: "Gemini CLI",
  opencode: "OpenCode",
  qwen: "Qwen Code",
  kimi: "Kimi CLI",
};

function redactText(raw: string, privacyMode: boolean): string {
  if (!privacyMode || !raw) return raw;
  return raw
    .replace(/[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}/g, "[账号已隐藏]")
    .replace(/\/Users\/[^\s"'`<>|:,;)]+/g, "[本机路径已隐藏]")
    .replace(/\/home\/[^\s"'`<>|:,;)]+/g, "[本机路径已隐藏]")
    .replace(/[A-Za-z]:\\[^\s"'`<>|:,;)]+/g, "[本机路径已隐藏]");
}

export function DataManageView({
  privacyMode = false,
  onMutated,
  onRestored,
}: {
  privacyMode?: boolean;
  onMutated?: () => void | Promise<void>;
  onRestored?: () => void;
}) {
  const [accounts, setAccounts] = useState<AccountUsageBucket[]>([]);
  const [customDirs, setCustomDirs] = useState<CustomLogDir[]>([]);
  const [diag, setDiag] = useState<DiagnosticsReport | null>(null);
  const [msg, setMsg] = useState("");
  const [err, setErr] = useState("");

  // Custom directory inputs
  const [dirProv, setDirProv] = useState("codex");
  const [dirPath, setDirPath] = useState("");
  const [dirPreview, setDirPreview] = useState<DirPreview | null>(null);

  // Delete local history inputs + atomic preview invalidation
  const [delProv, setDelProv] = useState("codex");
  const [delStart, setDelStart] = useState("");
  const [delEnd, setDelEnd] = useState("");
  const [delQuota, setDelQuota] = useState(false);
  const [delCursors, setDelCursors] = useState(false);
  const [delPreview, setDelPreview] = useState<DeleteImpactPreview | null>(null);
  const [deleting, setDeleting] = useState(false);
  const delPreviewReqRef = useRef(0);

  // Explicit reimport confirmation modal + synchronous double-click guard
  const [reimportTarget, setReimportTarget] = useState<ReimportConfirmTarget | null>(null);
  const [reimporting, setReimporting] = useState(false);
  const [reimportErr, setReimportErr] = useState("");
  const reimportingRef = useRef(false);
  const reimportRequest = useRef(0);
  const preview = reimportTarget?.preview;
  const loadRequest = useRef(0);

  // Filtered export inputs (Item 42)
  const [expProv, setExpProv] = useState("all");
  const [expIncDisabled, setExpIncDisabled] = useState(false);
  const [expStart, setExpStart] = useState("");
  const [expEnd, setExpEnd] = useState("");

  // Backup / Restore inputs + race-proof request sequencing
  const [lastBackup, setLastBackup] = useState<BackupInfo | null>(null);
  const [restorePath, setRestorePath] = useState("");
  const [restorePreview, setRestorePreview] = useState<BackupInfo | null>(null);
  const [restoring, setRestoring] = useState(false);
  const restoreInspectReqRef = useRef(0);

  const invalidateDeletePreview = useCallback(() => {
    delPreviewReqRef.current += 1;
    setDelPreview(null);
  }, []);

  const invalidateRestorePreview = useCallback(() => {
    restoreInspectReqRef.current += 1;
    setRestorePreview(null);
  }, []);

  const load = useCallback(async () => {
    const request = ++loadRequest.current;
    try {
      const [accs, dirs, d] = await Promise.all([
        invoke<AccountUsageBucket[]>("query_account_usage", {
          provider: null,
          rangeStart: null,
          rangeEnd: null,
        }),
        invoke<CustomLogDir[]>("list_custom_log_dirs", { provider: null }),
        invoke<DiagnosticsReport>("diagnose_data_sources"),
      ]);
      if (request !== loadRequest.current) return;
      setAccounts(accs);
      setCustomDirs(dirs);
      setDiag(d);
    } catch (e) {
      if (request !== loadRequest.current) return;
      setDiag(null);
      setErr(String(e));
    }
  }, []);

  // A diagnostic report can be missing or stale. Both entry points request a fresh
  // platform snapshot; closing or changing the target invalidates outstanding reads.
  const openReimportConfirm = useCallback(async (provider: string, message = "") => {
    if (reimportingRef.current || deleting || restoring) return;
    const request = ++reimportRequest.current;
    const target = { provider, providerName: PROVIDER_LABELS[provider] ?? provider };
    setReimportErr(message);
    setReimportTarget(target);
    try {
      const result = await invoke<ReimportPreview>("preview_reimport_deleted", { provider });
      if (request !== reimportRequest.current) return;
      if (!validReimportPreview(result, provider)) throw new Error("平台或排除标记数量不匹配");
      setReimportTarget({ ...target, preview: result });
    } catch (e) {
      if (request !== reimportRequest.current) return;
      setReimportTarget({ ...target, readError: String(e) || "未收到有效结果" });
    }
  }, [deleting, restoring]);

  const closeReimportConfirm = useCallback(() => {
    if (reimportingRef.current) return;
    ++reimportRequest.current;
    setReimportErr("");
    setReimportTarget(null);
  }, []);

  async function handleConfirmReimport() {
    if (!reimportTarget || !preview || preview.tombstoned_rows === 0 ||
        reimportingRef.current || deleting || restoring) return;
    reimportingRef.current = true;
    setReimporting(true);
    setReimportErr("");
    setErr("");
    const target = reimportTarget;
    try {
      invalidateDeletePreview();
      const [t, c] = await invoke<[number, number]>("allow_reimport_deleted", {
        provider: target.provider,
        expectedPreviewToken: preview.preview_token,
      });
      setReimportTarget(null);
      setMsg(
        `已解除 ${target.providerName} 的 ${t} 条历史用量排除标记并重置 ${c} 个扫描游标，已触发从本地原始日志显式重新导入（原始日志未被修改）。`,
      );
      try {
        await onMutated?.();
      } catch {
        // Keep refreshing diagnostics/account buckets even if a sibling refresh fails
      }
      await load();
    } catch (e) {
      reimportingRef.current = false;
      void openReimportConfirm(target.provider, `显式重新导入失败：${String(e)}`);
    } finally {
      reimportingRef.current = false;
      setReimporting(false);
    }
  }

  useEffect(() => {
    if (!reimportTarget) return;
    const onKey = (ev: KeyboardEvent) => {
      if (ev.key === "Escape") {
        closeReimportConfirm();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [closeReimportConfirm, reimportTarget]);

  useEffect(() => {
    void load();
  }, [load]);

  async function doExport(format: "csv" | "json") {
    setErr("");
    setMsg("");
    try {
      const res = await invoke<{
        format: string;
        row_count: number;
        verified_tokens_sum: number;
        content: string;
        privacy_note: string;
      }>("export_usage_filtered", {
        provider: expProv === "all" ? null : expProv,
        includeDisabled: expProv === "all" ? expIncDisabled : true,
        rangeStart: expStart || null,
        rangeEnd: expEnd || null,
        format,
      });
      const blob = new Blob([res.content], {
        type: format === "json" ? "application/json;charset=utf-8" : "text/csv;charset=utf-8",
      });
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = `agent-use-export-${expProv}-${new Date().toISOString().slice(0, 10)}.${format}`;
      a.click();
      URL.revokeObjectURL(url);
      setMsg(
        `已导出 ${format.toUpperCase()}（范围：${PROVIDER_LABELS[expProv] ?? expProv}，${res.row_count} 行，已核验精确合计 ${res.verified_tokens_sum.toLocaleString()} Token）。${res.privacy_note}`,
      );
    } catch (e) {
      setErr(String(e));
    }
  }

  async function doBackup() {
    setErr("");
    setMsg("");
    try {
      const info = await invoke<BackupInfo>("create_database_backup");
      setLastBackup(info);
      setMsg(
        `已创建一致性 SQLite 备份（v${info.schema_version}，${info.usage_rows} 行，${info.verified_tokens.toLocaleString()} Token）`,
      );
    } catch (e) {
      setErr(String(e));
    }
  }

  async function doPreviewRestore() {
    if (restoring) return;
    const reqId = ++restoreInspectReqRef.current;
    setErr("");
    setRestorePreview(null);
    const target = restorePath.trim();
    if (!target) {
      setErr("请先输入备份文件路径");
      return;
    }
    try {
      const info = await invoke<BackupInfo>("inspect_backup_file", { path: target });
      if (reqId !== restoreInspectReqRef.current) return;
      setRestorePreview(info);
    } catch (e) {
      if (reqId !== restoreInspectReqRef.current) return;
      setRestorePreview(null);
      setErr(String(e));
    }
  }

  async function doRestore() {
    if (restoring || !restorePreview?.compatible || !restorePreview.backup_fingerprint) return;
    if (reimportingRef.current) return;
    closeReimportConfirm();
    const lockedRestore = restorePreview;
    setRestoring(true);
    invalidateDeletePreview();
    setErr("");
    try {
      const [info, safety] = await invoke<[BackupInfo, string]>("restore_database_backup", {
        path: lockedRestore.path,
        expectedFingerprint: lockedRestore.backup_fingerprint,
      });
      invalidateRestorePreview();
      invalidateDeletePreview();
      setMsg(
        `已安全恢复备份（${info.verified_tokens.toLocaleString()} Token）；恢复前安全快照已留存${privacyMode ? "（隐私模式已隐藏路径）" : `：${safety}`}`,
      );
      await load();
      onRestored?.();
      onMutated?.();
    } catch (e) {
      invalidateDeletePreview();
      setErr(String(e));
    } finally {
      setRestoring(false);
    }
  }

  return (
    <details className="obs-details">
      <summary>数据管理、账号隔离、自定义目录与源诊断</summary>
      <div className="analytics-stack" style={{ marginTop: 10 }}>
        {err && (
          <div className="obs-alert" role="alert">
            <span>{redactText(err, privacyMode)}</span>
          </div>
        )}
        {msg && <div className="ds-feedback">{redactText(msg, privacyMode)}</div>}

        {/* Item 39: Account-Isolated Usage */}
        <section className="panel analytics-section">
          <div className="section-head">
            <div>
              <h3>用量与账号归属隔离</h3>
              <small>切换登录或 API 密钥不会迁移旧用量；未带身份的历史单列「本机 · 账号未知」</small>
            </div>
            <span className="count-pill">{accounts.length} 个归属分组</span>
          </div>
          {accounts.length === 0 ? (
            <p className="empty-hint">暂无本地用量记录</p>
          ) : (
            <div className="table-wrap">
              <table className="history-table">
                <thead>
                  <tr>
                    <th>平台</th>
                    <th>归属账号</th>
                    <th className="num">已核验 Token</th>
                    <th className="num">完整 / 不完整 / 旧版</th>
                  </tr>
                </thead>
                <tbody>
                  {accounts.map((a) => {
                    const label =
                      privacyMode && a.account_key !== "__unknown__"
                        ? "账号已隐藏"
                        : a.account_label;
                    return (
                      <tr key={`${a.provider}:${a.account_key}`}>
                        <td>{a.provider_name}</td>
                        <td title={label}>{label}</td>
                        <td className="num" title={formatExactTokensLabel(a.verified_tokens)}>
                          {formatTokenCompact(a.verified_tokens)}
                        </td>
                        <td className="num">
                          {a.verified_steps} / {a.incomplete_steps} / {a.legacy_steps}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          )}
        </section>

        {/* Item 40: Custom Log Directories */}
        <section className="panel analytics-section">
          <h3>自定义日志目录（保留环境变量覆盖）</h3>
          <div className="inline-form-grid">
            <select
              value={dirProv}
              onChange={(e) => {
                setDirProv(e.target.value);
                setDirPreview(null);
              }}
            >
              <option value="codex">OpenAI Codex</option>
              <option value="antigravity">Antigravity</option>
              <option value="claude">Claude Code</option>
              <option value="deepseek">DeepSeek</option>
            </select>
            <input
              type={privacyMode ? "password" : "text"}
              value={dirPath}
              onChange={(e) => {
                setDirPath(e.target.value);
                setDirPreview(null);
              }}
              placeholder={privacyMode ? "隐私模式已隐藏目录输入" : "输入目录路径后先检测可读性与重复"}
              aria-label="自定义日志目录路径"
              style={{ flex: 1, minWidth: 180 }}
            />
            <button
              type="button"
              className="btn-secondary btn-sm"
              onClick={async () => {
                setErr("");
                setDirPreview(null);
                try {
                  const pv = await invoke<DirPreview>("preview_log_directory", {
                    provider: dirProv,
                    path: dirPath,
                  });
                  setDirPreview(pv);
                } catch (e) {
                  setDirPreview(null);
                  setErr(String(e));
                }
              }}
            >
              检测目录
            </button>
            <button
              type="button"
              className="btn-primary btn-sm"
              disabled={!dirPreview?.readable}
              onClick={async () => {
                try {
                  await invoke("add_custom_log_dir", { provider: dirProv, path: dirPath });
                  setDirPath("");
                  setDirPreview(null);
                  setMsg("已添加自定义日志目录");
                  await load();
                  onMutated?.();
                } catch (e) {
                  setErr(String(e));
                }
              }}
            >
              添加
            </button>
          </div>
          {dirPreview && (
            <div className="backfill-banner" style={{ marginTop: 8 }}>
              <strong>
                检测结果：{dirPreview.readable ? "可读" : `不可用 (${redactText(dirPreview.error ?? "权限受限", privacyMode)})`}
              </strong>
              <span>
                抽样 {dirPreview.sample_files} 文件 · 匹配日志 {dirPreview.matching_files} 个 · 不可读{" "}
                {dirPreview.unreadable_files} 个
                {dirPreview.detected_formats.length > 0 && ` · 格式：${dirPreview.detected_formats.join(", ")}`}
              </span>
              {dirPreview.overlap_warnings.map((w) => (
                <small key={w} style={{ color: "#d97706" }}>
                  ⚠ {redactText(w, privacyMode)}
                </small>
              ))}
            </div>
          )}
          {customDirs.length > 0 && (
            <div className="budget-list">
              {customDirs.map((d) => (
                <div key={d.id} className="budget-meta">
                  <span>
                    <b>{d.provider}</b> · <code>{privacyMode ? "[目录已隐藏]" : d.path}</code>
                  </span>
                  <button
                    type="button"
                    className="btn-ghost btn-sm"
                    onClick={async () => {
                      await invoke("remove_custom_log_dir", { id: d.id });
                      await load();
                      onMutated?.();
                    }}
                  >
                    移除
                  </button>
                </div>
              ))}
            </div>
          )}
        </section>

        {/* Item 41: Delete Local History with Atomic Preview Re-verification & Tombstones */}
        <section className="panel analytics-section">
          <h3>本地历史记录清理（不动任何外部原始日志）</h3>
          <div className="inline-form-grid">
            <select
              aria-label="选择要清理的平台"
              value={delProv}
              onChange={(e) => {
                closeReimportConfirm();
                setDelProv(e.target.value);
                invalidateDeletePreview();
              }}
            >
              <option value="codex">OpenAI Codex</option>
              <option value="antigravity">Antigravity</option>
              <option value="claude">Claude Code</option>
              <option value="deepseek">DeepSeek</option>
            </select>
            <input
              type="date"
              aria-label="清理起始日期"
              value={delStart}
              onChange={(e) => {
                setDelStart(e.target.value);
                invalidateDeletePreview();
              }}
            />
            <input
              type="date"
              aria-label="清理结束日期"
              value={delEnd}
              onChange={(e) => {
                setDelEnd(e.target.value);
                invalidateDeletePreview();
              }}
            />
            <label className="muted-label">
              <input
                type="checkbox"
                checked={delQuota}
                onChange={(e) => {
                  setDelQuota(e.target.checked);
                  invalidateDeletePreview();
                }}
              />{" "}
              含额度快照
            </label>
            <label className="muted-label">
              <input
                type="checkbox"
                checked={delCursors}
                onChange={(e) => {
                  setDelCursors(e.target.checked);
                  invalidateDeletePreview();
                }}
              />{" "}
              含游标
            </label>
            <button
              type="button"
              className="btn-secondary btn-sm"
              onClick={async () => {
                const reqId = ++delPreviewReqRef.current;
                setErr("");
                setDelPreview(null);
                try {
                  const pv = await invoke<DeleteImpactPreview>("preview_delete_history", {
                    provider: delProv,
                    rangeStart: delStart || null,
                    rangeEnd: delEnd || null,
                    deleteQuotaSnapshots: delQuota,
                    deleteCursors: delCursors,
                  });
                  if (reqId !== delPreviewReqRef.current) return;
                  setDelPreview(pv);
                } catch (e) {
                  if (reqId !== delPreviewReqRef.current) return;
                  setDelPreview(null);
                  setErr(String(e));
                }
              }}
            >
              预览影响
            </button>
            <button
              type="button"
              className="btn-ghost btn-sm"
              data-reimport-trigger="cleanup"
              disabled={deleting || restoring || reimporting}
              onClick={() => openReimportConfirm(delProv)}
            >
              显式重新导入
            </button>
          </div>
          {delPreview && (
            <div className="unsaved-banner" style={{ marginTop: 8 }} role="region" aria-label="删除影响二次确认">
              <div>
                <strong>
                  二次确认（已锁定预览范围）：平台 {PROVIDER_LABELS[delPreview.provider] ?? delPreview.provider} ·
                  日期 {delPreview.range_start ?? "不限"} 至 {delPreview.range_end ?? "不限"} ·
                  含额度快照：{delPreview.delete_quota_snapshots ? "是" : "否"} ·
                  含游标：{delPreview.delete_cursors ? "是" : "否"}
                </strong>
                <div className="muted-label">
                  将删除本地 {delPreview.usage_rows} 条用量记录（已核验 {delPreview.verified_tokens.toLocaleString()} Token）、
                  {delPreview.quota_snapshot_rows} 条额度快照、{delPreview.cursor_rows} 条游标。
                  {delPreview.external_files_note}
                </div>
              </div>
              <div className="bridge-btn-row">
                <button
                  type="button"
                  className="btn-primary btn-sm"
                  disabled={deleting || restoring}
                  onClick={async () => {
                    if (deleting || restoring || reimportingRef.current) return;
                    closeReimportConfirm();
                    const locked = delPreview;
                    setDeleting(true);
                    try {
                      const res = await invoke<{
                        deleted_usage_rows: number;
                        tombstoned_rows: number;
                        deleted_cursor_rows: number;
                      }>("delete_local_history", {
                        provider: locked.provider,
                        rangeStart: locked.range_start,
                        rangeEnd: locked.range_end,
                        deleteQuotaSnapshots: locked.delete_quota_snapshots,
                        deleteCursors: locked.delete_cursors,
                        expectedPreviewToken: locked.preview_token,
                      });
                      invalidateDeletePreview();
                      setMsg(
                        `已清理本地 ${res.deleted_usage_rows} 条记录、${res.deleted_cursor_rows} 条游标，并写入 ${res.tombstoned_rows} 条历史用量排除标记（不会自动重新导入，仅在执行「显式重新导入」后恢复）。`,
                      );
                      await load();
                      onMutated?.();
                    } catch (e) {
                      invalidateDeletePreview();
                      setErr(String(e));
                    } finally {
                      setDeleting(false);
                    }
                  }}
                >
                  {deleting ? "清理中…" : "确认删除本地记录"}
                </button>
                <button
                  type="button"
                  className="btn-ghost btn-sm"
                  onClick={() => invalidateDeletePreview()}
                >
                  取消
                </button>
              </div>
            </div>
          )}
        </section>

        {/* Item 42: Filtered Exact Export & Safe Consistent Backup/Restore */}
        <section className="panel analytics-section">
          <h3>精确导出与一致性备份恢复</h3>
          <div className="inline-form-grid">
            <select
              aria-label="导出平台范围"
              value={expProv}
              onChange={(e) => setExpProv(e.target.value)}
            >
              <option value="all">全部平台</option>
              <option value="codex">OpenAI Codex</option>
              <option value="antigravity">Antigravity</option>
              <option value="claude">Claude Code</option>
              <option value="deepseek">DeepSeek</option>
            </select>
            {expProv === "all" && (
              <label className="muted-label">
                <input
                  type="checkbox"
                  checked={expIncDisabled}
                  onChange={(e) => setExpIncDisabled(e.target.checked)}
                />{" "}
                含已停用平台
              </label>
            )}
            <input
              type="date"
              aria-label="导出起始日期"
              value={expStart}
              onChange={(e) => setExpStart(e.target.value)}
            />
            <input
              type="date"
              aria-label="导出结束日期"
              value={expEnd}
              onChange={(e) => setExpEnd(e.target.value)}
            />
            <button type="button" className="btn-secondary btn-sm" onClick={() => void doExport("csv")}>
              导出精确整数 CSV
            </button>
            <button type="button" className="btn-secondary btn-sm" onClick={() => void doExport("json")}>
              导出精确整数 JSON
            </button>
            <button type="button" className="btn-primary btn-sm" onClick={() => void doBackup()}>
              创建一致性 SQLite 备份
            </button>
          </div>
          {lastBackup && (
            <small className="muted-label">
              最近备份：{privacyMode ? "[路径已隐藏]" : lastBackup.path}（v{lastBackup.schema_version}，
              {lastBackup.verified_tokens.toLocaleString()} Token）
            </small>
          )}
          <div className="inline-form-grid" style={{ marginTop: 8 }}>
            <input
              type={privacyMode ? "password" : "text"}
              value={restorePath}
              disabled={restoring}
              onChange={(e) => {
                setRestorePath(e.target.value);
                invalidateRestorePreview();
              }}
              placeholder={privacyMode ? "隐私模式已隐藏恢复路径输入" : "输入备份 .sqlite 路径以暂存校验并恢复"}
              aria-label="备份文件路径"
              style={{ flex: 1, minWidth: 200 }}
            />
            <button
              type="button"
              className="btn-secondary btn-sm"
              disabled={restoring}
              onClick={() => void doPreviewRestore()}
            >
              校验并预览
            </button>
            {restorePreview && (
              <button
                type="button"
                className="btn-primary btn-sm"
                disabled={restoring || !restorePreview.compatible || !restorePreview.backup_fingerprint}
                onClick={() => void doRestore()}
              >
                {restoring ? "正在安全恢复…" : "确认恢复（暂存验证+失败自动回滚）"}
              </button>
            )}
          </div>
          {restorePreview && (
            <small className="muted-label">
              校验：{restorePreview.integrity_ok ? "完整性 OK" : "损坏"} ·{" "}
              {restorePreview.compatible
                ? "结构与配置兼容"
                : `校验未通过（已禁止恢复${restorePreview.incompatible_reason ? `：${redactText(restorePreview.incompatible_reason, privacyMode)}` : ""}）`}{" "}
              · 架构 v{restorePreview.schema_version} · {restorePreview.usage_rows} 行 ·{" "}
              {restorePreview.verified_tokens.toLocaleString()} Token
            </small>
          )}
        </section>

        {/* Item 43: Data Source Diagnostics & Partial Rescan */}
        {diag && (
          <section className="panel analytics-section">
            <div className="section-head">
              <div>
                <h3>数据源诊断与局部重扫</h3>
                <small>架构 v{diag.schema_version} · 脱敏诊断报告不含密钥、邮箱与绝对路径</small>
              </div>
              <button
                type="button"
                className="btn-secondary btn-sm"
                onClick={async () => {
                  try {
                    await navigator.clipboard.writeText(diag.redacted_report_json);
                    setMsg("已复制脱敏诊断报告 JSON");
                  } catch {
                    setErr("复制到剪贴板失败");
                  }
                }}
              >
                复制脱敏诊断报告
              </button>
            </div>
            <div className="budget-list">
              {diag.platforms.map((p) => (
                <div key={p.provider} className="budget-row">
                  <div className="budget-head">
                    <strong>{p.provider_name}</strong>
                    <div className="pager-actions">
                      <span className="count-pill">
                        文件 {p.readable_files}/{p.total_files} · 不可读 {p.unreadable_files} · 冲突 {p.conflict_count}
                      </span>
                      <button
                        type="button"
                        className="btn-ghost btn-sm"
                        onClick={async () => {
                          const n = await invoke<number>("rescan_platform_only", { provider: p.provider });
                          setMsg(`已触发 ${p.provider_name} 局部重扫（重置 ${n} 个游标，保留历史用量排除标记）。`);
                          await load();
                          onMutated?.();
                        }}
                      >
                        局部重扫
                      </button>
                      {p.tombstoned_rows > 0 && (
                        <button
                          type="button"
                          className="btn-ghost btn-sm"
                          data-reimport-trigger={`diag-${p.provider}`}
                          disabled={deleting || restoring || reimporting}
                          onClick={() => openReimportConfirm(p.provider)}
                        >
                          显式重新导入
                        </button>
                      )}
                    </div>
                  </div>
                  <small className="muted-label">
                    不完整 {p.incomplete_rows} · 旧版 {p.legacy_rows} · 缺模型 {p.missing_model_rows} · 合并副本{" "}
                    {p.duplicate_merges} · 排除标记 {p.tombstoned_rows}
                    {(p.ambiguous_tombstones ?? 0) > 0 && `（含证据不足 ${p.ambiguous_tombstones}）`}
                  </small>
                  {p.remediation_hints.map((h) => (
                    <small key={h} className="muted-label">
                      • {h}
                    </small>
                  ))}
                </div>
              ))}
            </div>
          </section>
        )}
      </div>
      {reimportTarget && (
        <div
          className="modal-backdrop"
          role="presentation"
          onClick={(e) => {
            if (e.target === e.currentTarget) closeReimportConfirm();
          }}
        >
          <div
            className="reconcile-modal confirm-modal"
            role="dialog"
            aria-modal="true"
            aria-labelledby="reimport-confirm-title"
          >
            <div className="reconcile-head">
              <h2 id="reimport-confirm-title">确认重新导入历史记录？</h2>
              <button
                type="button"
                className="btn-ghost btn-sm"
                disabled={reimporting}
                onClick={closeReimportConfirm}
                aria-label="关闭确认窗口"
              >
                ×
              </button>
            </div>
            <div className="reconcile-body">
              <p className="confirm-modal-desc">
                {preview?.tombstoned_rows === 0
                  ? "当前没有需要解除的排除标记，扫描进度会保持不变。"
                  : "确认后将解除所选平台的全部历史用量排除标记，并重置该平台的扫描进度。此前主动删除的记录也可能重新出现。原始日志文件不会被修改。"}
              </p>
              <div className="reconcile-hero confirm-impact-list">
                <div>
                  <strong>目标平台：</strong>
                  {reimportTarget.providerName}（不影响其他平台）
                </div>
                <div role="status">
                  {preview ? (
                    <>
                      <strong>将解除的标记：</strong>
                      {preview.tombstoned_rows} 条
                      {(preview.user_deleted_tombstones > 0 || preview.legacy_tombstones > 0) && (
                        <span className="muted-label">
                          （手动删除 {preview.user_deleted_tombstones} 条
                          {preview.ambiguous_tombstones > 0 && `、历史证据不足 ${preview.ambiguous_tombstones} 条`}
                          {preview.legacy_tombstones > preview.ambiguous_tombstones &&
                            `、旧版本遗留 ${preview.legacy_tombstones - preview.ambiguous_tombstones} 条`}）
                        </span>
                      )}
                    </>
                  ) : reimportTarget.readError ? "数量尚未核实" : "正在核对排除标记数量…"}
                </div>
              </div>
              {(reimportTarget.readError || reimportErr) && (
                <div className="obs-alert" role="alert">
                  {redactText(reimportTarget.readError
                    ? `读取排除标记失败：${reimportTarget.readError}`
                    : reimportErr, privacyMode)}
                </div>
              )}
              <div className="confirm-modal-actions">
                <button
                  type="button"
                  className="btn-ghost btn-sm"
                  disabled={reimporting}
                  onClick={closeReimportConfirm}
                >
                  取消
                </button>
                {reimportTarget.readError ? (
                  <button
                    type="button"
                    className="primary-pill-btn"
                    onClick={() => void openReimportConfirm(reimportTarget.provider)}
                  >
                    重新读取
                  </button>
                ) : (
                  <button
                    type="button"
                    className="primary-pill-btn"
                    disabled={!preview || preview.tombstoned_rows === 0 || reimporting || deleting || restoring}
                    onClick={() => void handleConfirmReimport()}
                  >
                    {reimporting ? "重新导入中…" : "确认重新导入"}
                  </button>
                )}
              </div>
            </div>
          </div>
        </div>
      )}
    </details>
  );
}
