import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  copyExactValue,
  formatExactTokens,
  formatTokenCompact,
} from "./format";

export type ReconcileSourceRow = {
  provider: string;
  provider_name: string;
  source_label: string;
  source_display: string;
  unit: string;
  raw_tokens: number;
  effective_tokens: number;
  verified_count: number;
  incomplete_count: number;
  legacy_count: number;
  conflict_count: number;
  dedup_suppressed_count: number;
  merged_duplicates: number;
};

export type ReconcileConflictRow = {
  provider: string;
  redacted_response_id: string;
  chosen_tokens: number;
  chosen_source: string;
  conflicting_tokens: number;
  conflicting_source: string;
  reason: string;
  detected_at: number;
};

export type ReconcileEntryRow = {
  provider: string;
  provider_name: string;
  unit: string;
  source_display: string;
  redacted_response_id: string;
  at: number;
  tokens: number;
  status: string;
  input_tokens: number | null;
  cache_read_tokens: number | null;
  cache_write_tokens: number | null;
  output_tokens: number | null;
  reasoning_tokens: number | null;
  model: string | null;
  attribution: string | null;
  duplicate_copies: number;
};

export type UsageReconciliation = {
  scope_label: string;
  provider: string | null;
  include_disabled: boolean;
  range_start: string | null;
  range_end: string | null;
  exact_verified_tokens: number;
  verified_steps: number;
  model_steps: number;
  response_steps: number;
  incomplete_steps: number;
  legacy_steps: number;
  legacy_tokens: number;
  conflict_steps: number;
  cross_client_dedup_count: number;
  dsh_duplicate_merges: number;
  sources: ReconcileSourceRow[];
  conflicts: ReconcileConflictRow[];
  entries: ReconcileEntryRow[];
};

const STATUS_LABEL: Record<string, string> = {
  verified: "已核验",
  incomplete: "不完整",
  legacy: "旧版未核验",
  conflict: "冲突",
  dedup_suppressed: "跨端去重已跳过",
};

export function ReconcileModal({
  open,
  provider,
  includeDisabled,
  rangeStart,
  rangeEnd,
  onClose,
}: {
  open: boolean;
  provider: string | null;
  includeDisabled: boolean;
  rangeStart: string | null;
  rangeEnd: string | null;
  onClose: () => void;
}) {
  const [data, setData] = useState<UsageReconciliation | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");
  const [copied, setCopied] = useState(false);

  useEffect(() => {
    if (!open) return;
    let active = true;
    setLoading(true);
    setError("");
    void invoke<UsageReconciliation>("reconcile_usage", {
      provider: provider && provider !== "all" && provider !== "enabled" ? provider : null,
      includeDisabled,
      rangeStart,
      rangeEnd,
      limit: 100,
    })
      .then((res) => {
        if (active) {
          setData(res);
          setLoading(false);
        }
      })
      .catch((e) => {
        if (active) {
          setError(String(e));
          setLoading(false);
        }
      });
    return () => {
      active = false;
    };
  }, [open, provider, includeDisabled, rangeStart, rangeEnd]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose]);

  if (!open) return null;

  const handleCopy = async () => {
    if (!data) return;
    const ok = await copyExactValue(data.exact_verified_tokens);
    if (ok) {
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1600);
    }
  };

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="核对用量"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="panel reconcile-modal">
        <div className="reconcile-head">
          <div>
            <h2>核对用量</h2>
            <small className="muted">
              {data ? data.scope_label : "读取快照中…"}
              {rangeStart && rangeEnd
                ? ` · ${rangeStart} 至 ${rangeEnd}`
                : " · 全部已保存时间"}
            </small>
          </div>
          <button type="button" className="btn-secondary btn-sm" onClick={onClose}>
            关闭
          </button>
        </div>

        {loading && <p className="muted">正在从 SQLite 汇总核对明细…</p>}
        {error && <p className="notice">{error}</p>}

        {data && !loading && (
          <div className="reconcile-body">
            <div className="reconcile-hero">
              <div>
                <small className="muted">最终已核验精确合计</small>
                <div className="reconcile-exact-row">
                  <strong>{formatExactTokens(data.exact_verified_tokens)}</strong>
                  <span className="count-pill">
                    {formatTokenCompact(data.exact_verified_tokens)}
                  </span>
                  <button
                    type="button"
                    className="btn-secondary btn-sm"
                    onClick={() => void handleCopy()}
                  >
                    {copied ? "已复制精确值" : "复制精确值"}
                  </button>
                </div>
              </div>
              <div className="reconcile-badges">
                {data.model_steps > 0 && (
                  <span className="count-pill">
                    模型步骤 {data.model_steps.toLocaleString()}
                  </span>
                )}
                {data.response_steps > 0 && (
                  <span className="count-pill">
                    响应次数 {data.response_steps.toLocaleString()}
                  </span>
                )}
                <span className="count-pill">
                  跨端去重 {data.cross_client_dedup_count}
                </span>
                <span className="count-pill">
                  DSH 重复合并 {data.dsh_duplicate_merges}
                </span>
                {data.incomplete_steps > 0 && (
                  <span className="caveat-pill caveat-incomplete">
                    不完整 {data.incomplete_steps}
                  </span>
                )}
                {data.legacy_steps > 0 && (
                  <span className="caveat-pill caveat-legacy">
                    旧版 {data.legacy_steps}（{formatExactTokens(data.legacy_tokens)}）
                  </span>
                )}
                {data.conflict_steps > 0 && (
                  <span className="caveat-pill caveat-incomplete">
                    冲突 {data.conflict_steps}
                  </span>
                )}
              </div>
            </div>

            <div className="reconcile-section">
              <h3>来源分项与去重贡献</h3>
              <div className="table-wrap">
                <table className="history-table">
                  <thead>
                    <tr>
                      <th>平台 / 来源</th>
                      <th className="num">有效贡献</th>
                      <th className="num">自身原值</th>
                      <th className="num">计量次数</th>
                      <th className="num">去重 / 合并</th>
                    </tr>
                  </thead>
                  <tbody>
                    {data.sources.map((s) => (
                      <tr key={`${s.provider}:${s.source_label}`}>
                        <td>
                          <b>{s.provider_name}</b>{" "}
                          <small className="muted">{s.source_display}</small>
                        </td>
                        <td className="num" title={`${formatExactTokens(s.effective_tokens)} Token`}>
                          {formatExactTokens(s.effective_tokens)}
                        </td>
                        <td className="num">
                          {formatExactTokens(s.raw_tokens)}
                        </td>
                        <td className="num">
                          {s.verified_count.toLocaleString()} {s.unit}
                        </td>
                        <td className="num">
                          {s.dedup_suppressed_count > 0 || s.merged_duplicates > 0
                            ? `跨端 ${s.dedup_suppressed_count} / 合并 ${s.merged_duplicates}`
                            : "—"}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>

            {data.conflicts.length > 0 && (
              <div className="reconcile-section">
                <h3>数值或归属冲突记录（未叠加计入）</h3>
                <div className="conflict-list">
                  {data.conflicts.map((c, idx) => (
                    <div className="conflict-item" key={`${c.provider}:${c.redacted_response_id}:${idx}`}>
                      <div>
                        <code>{c.redacted_response_id}</code> · 保留{" "}
                        <b>{formatExactTokens(c.chosen_tokens)}</b>（{c.chosen_source}）vs 冲突值{" "}
                        <b>{formatExactTokens(c.conflicting_tokens)}</b>（{c.conflicting_source}）
                      </div>
                      <small className="muted">{c.reason}</small>
                    </div>
                  ))}
                </div>
              </div>
            )}

            <div className="reconcile-section">
              <h3>脱敏响应明细（按用量排序，前 {data.entries.length} 条）</h3>
              <div className="table-wrap">
                <table className="history-table">
                  <thead>
                    <tr>
                      <th>平台 / 来源</th>
                      <th>脱敏响应标识</th>
                      <th>状态</th>
                      <th className="num">精确 Token</th>
                      <th>模型 / 分项</th>
                    </tr>
                  </thead>
                  <tbody>
                    {data.entries.map((e, idx) => (
                      <tr key={`${e.provider}:${e.redacted_response_id}:${e.at}:${idx}`}>
                        <td>
                          {e.provider_name} <small className="muted">{e.source_display}</small>
                        </td>
                        <td>
                          <code>{e.redacted_response_id}</code>
                          {e.duplicate_copies > 0 && (
                            <small className="muted"> (+{e.duplicate_copies} 合并)</small>
                          )}
                        </td>
                        <td>{STATUS_LABEL[e.status] ?? e.status}</td>
                        <td className="num">{formatExactTokens(e.tokens)}</td>
                        <td>
                          <small className="muted">
                            {e.model ? `${e.model} · ` : ""}
                            {[
                              e.input_tokens != null ? `入 ${formatExactTokens(e.input_tokens)}` : null,
                              e.cache_read_tokens != null ? `缓读 ${formatExactTokens(e.cache_read_tokens)}` : null,
                              e.cache_write_tokens != null ? `缓写 ${formatExactTokens(e.cache_write_tokens)}` : null,
                              e.output_tokens != null ? `出 ${formatExactTokens(e.output_tokens)}` : null,
                              e.reasoning_tokens != null ? `推理 ${formatExactTokens(e.reasoning_tokens)}` : null,
                            ]
                              .filter(Boolean)
                              .join(" / ") || "—"}
                          </small>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
