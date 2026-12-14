import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { formatExactTokensLabel, formatTokenCompact } from "./format";

export type TokenSplitSummary = {
  total_verified_tokens: number;
  input_tokens: number | null;
  cache_read_tokens: number | null;
  cache_write_tokens: number | null;
  output_tokens: number | null;
  reasoning_tokens: number | null;
  non_cached_input_tokens: number | null;
  cache_hit_rate_pct: number | null;
  cache_note: string;
  inclusion_rules: string[];
};

export type ModelUsageRow = {
  model: string;
  providers: string[];
  verified_tokens: number;
  share_pct: number;
  calls: number;
  input_tokens: number | null;
  cache_read_tokens: number | null;
  cache_write_tokens: number | null;
  output_tokens: number | null;
  reasoning_tokens: number | null;
};

export type ProjectUsageRow = {
  project_key: string;
  display_name: string;
  nickname: string | null;
  verified_tokens: number;
  share_pct: number;
  calls: number;
  session_count: number;
  last_at: number;
};

export type SessionDetailRow = {
  provider: string;
  provider_name: string;
  redacted_session_id: string;
  project_key: string;
  project_display: string;
  models: string[];
  first_at: number;
  last_at: number;
  calls: number;
  total_tokens: number;
  peak_single_tokens: number;
};

export type PeakResponseRow = {
  provider: string;
  provider_name: string;
  unit: string;
  redacted_session_id: string;
  redacted_response_id: string;
  model: string;
  project_display: string;
  at: number;
  tokens: number;
  input_tokens: number | null;
  cache_read_tokens: number | null;
  cache_write_tokens: number | null;
  output_tokens: number | null;
  reasoning_tokens: number | null;
};

export type AnalyticsReport = {
  range_start: string | null;
  range_end: string | null;
  provider: string | null;
  include_disabled: boolean;
  filter_model: string | null;
  filter_project: string | null;
  total_verified_tokens: number;
  total_calls: number;
  token_split: TokenSplitSummary;
  models: ModelUsageRow[];
  projects: ProjectUsageRow[];
  sessions: SessionDetailRow[];
  peak_responses: PeakResponseRow[];
};

type BackfillReport = {
  backup_path: string;
  total_rows: number;
  backfilled_rows: number;
  coverage_pct: number;
  verified_tokens_before: number;
  verified_tokens_after: number;
  delta_tokens: number;
};

function fmtTs(sec: number) {
  if (!sec) return "—";
  return new Date(sec * 1000).toLocaleString("zh-CN", {
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
  });
}

function fmtOpt(n: number | null) {
  return n == null ? (
    <span className="muted-dash">—</span>
  ) : (
    <span title={formatExactTokensLabel(n)}>{formatTokenCompact(n)}</span>
  );
}

export function AnalyticsView({
  provider,
  includeDisabled,
  rangeStart,
  rangeEnd,
  privacyMode = false,
  onJumpDate,
}: {
  provider: string | null;
  includeDisabled: boolean;
  rangeStart: string | null;
  rangeEnd: string | null;
  privacyMode?: boolean;
  onJumpDate?: (date: string) => void;
}) {
  const [report, setReport] = useState<AnalyticsReport | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");
  const [filterModel, setFilterModel] = useState<string | null>(null);
  const [filterProject, setFilterProject] = useState<string | null>(null);
  const [editingProj, setEditingProj] = useState<string | null>(null);
  const [nickInput, setNickInput] = useState("");
  const [backfilling, setBackfilling] = useState(false);
  const [backfillRes, setBackfillRes] = useState<BackfillReport | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    setError("");
    try {
      const res = await invoke<AnalyticsReport>("query_analytics", {
        provider,
        includeDisabled,
        rangeStart,
        rangeEnd,
        model: filterModel,
        project: filterProject,
        limit: 40,
      });
      setReport(res);
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  }, [provider, includeDisabled, rangeStart, rangeEnd, filterModel, filterProject]);

  useEffect(() => {
    void load();
  }, [load]);

  async function saveNickname(projectKey: string) {
    try {
      await invoke("set_project_nickname", {
        projectKey,
        nickname: nickInput,
      });
      setEditingProj(null);
      setNickInput("");
      await load();
    } catch (e) {
      setError(String(e));
    }
  }

  async function runBackfill() {
    setBackfilling(true);
    setError("");
    try {
      const res = await invoke<BackfillReport>("backfill_metadata");
      setBackfillRes(res);
      await load();
    } catch (e) {
      setError(String(e));
    } finally {
      setBackfilling(false);
    }
  }

  function maskProject(name: string) {
    if (!privacyMode || name === "未归属项目") return name;
    return "项目已隐藏";
  }

  return (
    <div className="analytics-stack">
      <div className="panel analytics-toolbar">
        <div className="analytics-filters">
          <span className="muted-label">
            当前区间：{rangeStart ?? "全部"} {rangeEnd && rangeEnd !== rangeStart ? `至 ${rangeEnd}` : ""}
          </span>
          {filterModel && (
            <button
              type="button"
              className="filter-pill active"
              onClick={() => setFilterModel(null)}
            >
              模型：{filterModel} ×
            </button>
          )}
          {filterProject && (
            <button
              type="button"
              className="filter-pill active"
              onClick={() => setFilterProject(null)}
            >
              项目：{maskProject(filterProject)} ×
            </button>
          )}
        </div>
        <div className="pager-actions">
          <button
            type="button"
            className="btn-secondary btn-sm"
            disabled={backfilling}
            onClick={() => void runBackfill()}
            title="先创建一致性 SQLite 备份，再从仍存在的本地日志补齐缺失的模型、项目与分项元数据，绝不改变已核验总数"
          >
            {backfilling ? "备份并补齐中…" : "备份并补齐元数据"}
          </button>
          <button
            type="button"
            className="btn-ghost btn-sm"
            disabled={loading}
            onClick={() => void load()}
          >
            {loading ? "加载中…" : "刷新分析"}
          </button>
        </div>
      </div>

      {error && (
        <p role="alert" className="notice">
          <span>{error}</span>
        </p>
      )}

      {backfillRes && (
        <div className="panel backfill-banner">
          <strong>元数据补齐完成（已先完成备份）</strong>
          <span>
            补齐 {backfillRes.backfilled_rows} 条 · 模型覆盖率 {backfillRes.coverage_pct.toFixed(1)}% ·
            核验总数变化 {backfillRes.delta_tokens === 0 ? "0（无变动）" : backfillRes.delta_tokens}
          </span>
          {!privacyMode && <small>备份文件：{backfillRes.backup_path}</small>}
        </div>
      )}

      {report && (
        <>
          {/* Item 18 & 22: Token Split & Cache Hit Rate */}
          <section className="panel analytics-section">
            <div className="section-head">
              <div>
                <h2>Token 分项与缓存效果</h2>
                <small>{report.token_split.cache_note}</small>
              </div>
              <span className="count-pill" title={formatExactTokensLabel(report.total_verified_tokens)}>
                合计 {formatTokenCompact(report.total_verified_tokens)} · {report.total_calls.toLocaleString()} 次
              </span>
            </div>
            <div className="split-grid">
              <div className="split-tile">
                <small>输入 (Input)</small>
                <strong>{fmtOpt(report.token_split.input_tokens)}</strong>
              </div>
              <div className="split-tile">
                <small>缓存读取</small>
                <strong>{fmtOpt(report.token_split.cache_read_tokens)}</strong>
              </div>
              <div className="split-tile">
                <small>缓存写入</small>
                <strong>{fmtOpt(report.token_split.cache_write_tokens)}</strong>
              </div>
              <div className="split-tile">
                <small>输出 (Output)</small>
                <strong>{fmtOpt(report.token_split.output_tokens)}</strong>
              </div>
              <div className="split-tile">
                <small>推理 (Reasoning)</small>
                <strong>{fmtOpt(report.token_split.reasoning_tokens)}</strong>
              </div>
              <div className="split-tile">
                <small>缓存命中率</small>
                <strong>
                  {report.token_split.cache_hit_rate_pct != null
                    ? `${report.token_split.cache_hit_rate_pct.toFixed(2)}%`
                    : "—"}
                </strong>
                {report.token_split.non_cached_input_tokens != null && (
                  <span className="split-sub">
                    非缓存输入 {formatTokenCompact(report.token_split.non_cached_input_tokens)}
                  </span>
                )}
              </div>
            </div>
            {report.token_split.inclusion_rules.length > 0 && (
              <ul className="rule-notes">
                {report.token_split.inclusion_rules.map((r) => (
                  <li key={r}>{r}</li>
                ))}
              </ul>
            )}
          </section>

          {/* Item 17: Model Breakdown */}
          <section className="panel analytics-section">
            <div className="section-head">
              <div>
                <h2>按模型统计</h2>
                <small>点击模型可向下筛选会话与单次高消耗；旧无模型记录归入「未知模型」</small>
              </div>
              <span className="count-pill">{report.models.length} 个模型</span>
            </div>
            {report.models.length === 0 ? (
              <p className="empty-hint">当前筛选范围内暂无已核验记录</p>
            ) : (
              <div className="table-wrap">
                <table className="history-table">
                  <thead>
                    <tr>
                      <th>模型</th>
                      <th className="num">已核验 Token</th>
                      <th className="num">占比</th>
                      <th className="num">调用</th>
                      <th className="num">输入 / 缓存读 / 输出</th>
                    </tr>
                  </thead>
                  <tbody>
                    {report.models.map((m) => (
                      <tr
                        key={m.model}
                        className={filterModel === m.model ? "row-active" : undefined}
                      >
                        <td>
                          <button
                            type="button"
                            className="period-link"
                            onClick={() =>
                              setFilterModel((cur) => (cur === m.model ? null : m.model))
                            }
                          >
                            <span>{m.model}</span>
                          </button>
                        </td>
                        <td className="num" title={formatExactTokensLabel(m.verified_tokens)}>
                          {formatTokenCompact(m.verified_tokens)}
                        </td>
                        <td className="num">{m.share_pct.toFixed(1)}%</td>
                        <td className="num">{m.calls.toLocaleString()}</td>
                        <td className="num">
                          {fmtOpt(m.input_tokens)} / {fmtOpt(m.cache_read_tokens)} /{" "}
                          {fmtOpt(m.output_tokens)}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </section>

          {/* Item 19: Project Breakdown & Nicknames */}
          <section className="panel analytics-section">
            <div className="section-head">
              <div>
                <h2>按项目统计与昵称</h2>
                <small>默认仅保留项目目录末段名称，隐藏完整本机路径；可自定义昵称</small>
              </div>
              <span className="count-pill">{report.projects.length} 个项目</span>
            </div>
            {report.projects.length === 0 ? (
              <p className="empty-hint">暂无项目归属数据</p>
            ) : (
              <div className="table-wrap">
                <table className="history-table">
                  <thead>
                    <tr>
                      <th>项目名称</th>
                      <th className="num">已核验 Token</th>
                      <th className="num">占比</th>
                      <th className="num">会话 / 调用</th>
                      <th>操作</th>
                    </tr>
                  </thead>
                  <tbody>
                    {report.projects.map((p) => (
                      <tr
                        key={p.project_key}
                        className={filterProject === p.project_key ? "row-active" : undefined}
                      >
                        <td>
                          {editingProj === p.project_key ? (
                            <span className="nick-edit">
                              <input
                                value={nickInput}
                                onChange={(e) => setNickInput(e.target.value)}
                                placeholder="输入昵称（留空还原）"
                              />
                              <button
                                type="button"
                                className="btn-primary btn-sm"
                                onClick={() => void saveNickname(p.project_key)}
                              >
                                保存
                              </button>
                              <button
                                type="button"
                                className="btn-ghost btn-sm"
                                onClick={() => setEditingProj(null)}
                              >
                                取消
                              </button>
                            </span>
                          ) : (
                            <button
                              type="button"
                              className="period-link"
                              onClick={() =>
                                setFilterProject((cur) =>
                                  cur === p.project_key ? null : p.project_key,
                                )
                              }
                            >
                              <span>{maskProject(p.display_name)}</span>
                            </button>
                          )}
                        </td>
                        <td className="num" title={formatExactTokensLabel(p.verified_tokens)}>
                          {formatTokenCompact(p.verified_tokens)}
                        </td>
                        <td className="num">{p.share_pct.toFixed(1)}%</td>
                        <td className="num">
                          {p.session_count} / {p.calls}
                        </td>
                        <td>
                          {p.project_key !== "unknown" && editingProj !== p.project_key && (
                            <button
                              type="button"
                              className="btn-ghost btn-sm"
                              onClick={() => {
                                setEditingProj(p.project_key);
                                setNickInput(p.nickname ?? "");
                              }}
                            >
                              昵称
                            </button>
                          )}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </section>

          {/* Item 20: Active Sessions */}
          <section className="panel analytics-section">
            <div className="section-head">
              <div>
                <h2>活跃会话明细（按用量排序）</h2>
                <small>仅展示元数据与脱敏标识，不读取或保存任何对话正文</small>
              </div>
              <span className="count-pill">前 {report.sessions.length} 个会话</span>
            </div>
            {report.sessions.length === 0 ? (
              <p className="empty-hint">当前筛选范围内暂无会话记录</p>
            ) : (
              <div className="table-wrap">
                <table className="history-table">
                  <thead>
                    <tr>
                      <th>平台 / 会话</th>
                      <th>项目 / 模型</th>
                      <th className="num">总用量</th>
                      <th className="num">单次峰值</th>
                      <th className="num">响应数</th>
                      <th>活动时间</th>
                    </tr>
                  </thead>
                  <tbody>
                    {report.sessions.map((s) => (
                      <tr key={`${s.provider}:${s.redacted_session_id}`}>
                        <td>
                          <b>{s.provider_name}</b>
                          <div className="muted-code">{s.redacted_session_id}</div>
                        </td>
                        <td>
                          <div>{maskProject(s.project_display)}</div>
                          <small className="muted-label">{s.models.join(", ")}</small>
                        </td>
                        <td className="num" title={formatExactTokensLabel(s.total_tokens)}>
                          {formatTokenCompact(s.total_tokens)}
                        </td>
                        <td className="num" title={formatExactTokensLabel(s.peak_single_tokens)}>
                          {formatTokenCompact(s.peak_single_tokens)}
                        </td>
                        <td className="num">{s.calls}</td>
                        <td>
                          <small>
                            {fmtTs(s.first_at)} → {fmtTs(s.last_at)}
                          </small>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </section>

          {/* Item 21: Single High-Consumption Peak Responses */}
          <section className="panel analytics-section">
            <div className="section-head">
              <div>
                <h2>单次高消耗响应排行</h2>
                <small>支持结合上方模型 / 项目筛选定位单次峰值</small>
              </div>
              <span className="count-pill">Top {report.peak_responses.length}</span>
            </div>
            {report.peak_responses.length === 0 ? (
              <p className="empty-hint">暂无单次响应记录</p>
            ) : (
              <div className="table-wrap">
                <table className="history-table">
                  <thead>
                    <tr>
                      <th>时间</th>
                      <th>平台 / 响应</th>
                      <th>模型 / 项目</th>
                      <th className="num">单次 Token</th>
                      <th className="num">输入 / 缓存 / 输出</th>
                    </tr>
                  </thead>
                  <tbody>
                    {report.peak_responses.map((r) => {
                      const d = new Date(r.at * 1000);
                      const dateKey = `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
                      return (
                        <tr key={`${r.provider}:${r.redacted_session_id}:${r.redacted_response_id}`}>
                          <td>
                            {onJumpDate ? (
                              <button
                                type="button"
                                className="period-link"
                                onClick={() => onJumpDate(dateKey)}
                                title="跳转到该日期"
                              >
                                {fmtTs(r.at)}
                              </button>
                            ) : (
                              fmtTs(r.at)
                            )}
                          </td>
                          <td>
                            <b>{r.provider_name}</b>
                            <div className="muted-code">{r.redacted_response_id}</div>
                          </td>
                          <td>
                            <div>{r.model}</div>
                            <small className="muted-label">{maskProject(r.project_display)}</small>
                          </td>
                          <td className="num" title={formatExactTokensLabel(r.tokens)}>
                            <strong>{formatTokenCompact(r.tokens)}</strong>
                          </td>
                          <td className="num">
                            {fmtOpt(r.input_tokens)} / {fmtOpt(r.cache_read_tokens)} /{" "}
                            {fmtOpt(r.output_tokens)}
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            )}
          </section>
        </>
      )}
    </div>
  );
}
