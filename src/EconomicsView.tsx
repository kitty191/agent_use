import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { formatExactTokensLabel, formatTokenCompact } from "./format";

type CurrencyCostSummary = {
  currency: string;
  api_real_micro: number;
  api_real_formatted: string;
  subscription_equiv_micro: number;
  subscription_equiv_formatted: string;
  estimated_tokens: number;
  estimated_calls: number;
};

type ModelCostRow = {
  provider: string;
  provider_name: string;
  billing_kind: "api_real" | "subscription_equiv";
  model: string;
  currency: string | null;
  cost_micro: number | null;
  cost_formatted: string | null;
  tokens: number;
  calls: number;
  pricing_source: string;
  unestimated_reason: string | null;
};

type CostReport = {
  range_start: string | null;
  range_end: string | null;
  total_verified_tokens: number;
  estimated_tokens: number;
  unestimated_tokens: number;
  coverage_pct: number;
  currencies: CurrencyCostSummary[];
  models: ModelCostRow[];
  note: string;
};

type BudgetRule = {
  id: string;
  name: string;
  scope_kind: "all" | "provider" | "project";
  scope_value: string;
  period_kind: "day" | "month";
  metric_kind: "tokens" | "cost_micro";
  currency: string | null;
  target_value: number;
  warn_pct: number;
  enabled: boolean;
};

type BudgetEvaluation = {
  rule: BudgetRule;
  period_label: string;
  current_value: number;
  current_formatted: string;
  target_formatted: string;
  ratio_pct: number;
  status: "ok" | "warning" | "exceeded";
  alert_dedup_key: string;
  alert_account_key?: string;
  alert_already_delivered?: boolean;
};

type BalanceHistoryPoint = {
  observed_at: number;
  topped_up_formatted: string;
  granted_formatted: string;
  total_formatted: string;
  net_change_formatted: string | null;
  source: string;
};

type BalanceHistorySeries = {
  account_key: string;
  currency: string;
  points: BalanceHistoryPoint[];
  note: string;
};

type QuotaCurveSeries = {
  provider: string;
  account_key: string;
  pool_key: string;
  window_label: string;
  current_remaining_pct: number | null;
  current_reset_at: number | null;
  points: { observed_at: number; remaining_pct: number; segment_index: number }[];
  forecast: {
    status: string;
    sample_count: number;
    burn_pct_per_hour_min: number | null;
    burn_pct_per_hour_median: number | null;
    burn_pct_per_hour_max: number | null;
    exhaust_earliest_at: number | null;
    exhaust_median_at: number | null;
    exhaust_latest_at: number | null;
    will_last_until_reset: boolean | null;
    summary: string;
  };
};

type PricingRule = {
  id: string;
  provider: string;
  model_pattern: string;
  effective_from: string;
  currency: string;
  input_micro_per_1m: number;
  cache_read_micro_per_1m: number;
  cache_write_micro_per_1m: number;
  output_micro_per_1m: number;
  source_label: string;
  is_custom: boolean;
};

type NotificationLogEntry = {
  id: number;
  provider: string;
  account_key: string;
  rule_kind: string;
  title: string;
  body: string;
  created_at: number;
  delivered: boolean;
  suppressed_reason: string | null;
};

function fmtTime(sec: number | null) {
  if (!sec) return "—";
  return new Date(sec * 1000).toLocaleString("zh-CN", {
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
  });
}

export function EconomicsView({
  provider,
  includeDisabled,
  rangeStart,
  rangeEnd,
  privacyMode = false,
  onBudgetMutated,
}: {
  provider: string | null;
  includeDisabled: boolean;
  rangeStart: string | null;
  rangeEnd: string | null;
  privacyMode?: boolean;
  onBudgetMutated?: () => void;
}) {
  const [cost, setCost] = useState<CostReport | null>(null);
  const [budgets, setBudgets] = useState<BudgetEvaluation[]>([]);
  const [balances, setBalances] = useState<BalanceHistorySeries[]>([]);
  const [curves, setCurves] = useState<QuotaCurveSeries[]>([]);
  const [pricing, setPricing] = useState<PricingRule[]>([]);
  const [notifs, setNotifs] = useState<NotificationLogEntry[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");
  const [showPricingForm, setShowPricingForm] = useState(false);
  const [showBudgetForm, setShowBudgetForm] = useState(false);

  // New budget form state (supports all / provider / project scope!)
  const [bName, setBName] = useState("每月 Token 预算");
  const [bScope, setBScope] = useState<"all" | "provider" | "project">("all");
  const [bProject, setBProject] = useState("");
  const [knownProjects, setKnownProjects] = useState<{ project_key: string; display_name: string }[]>([]);
  const [bPeriod, setBPeriod] = useState<"day" | "month">("month");
  const [bMetric, setBMetric] = useState<"tokens" | "cost_micro">("tokens");
  const [bCurrency, setBCurrency] = useState("USD");
  const [bTarget, setBTarget] = useState("10000000");

  // Custom pricing form state
  const [pModel, setPModel] = useState("");
  const [pProvider, setPProvider] = useState("*");
  const [pCurrency, setPCurrency] = useState("USD");
  const [pInput, setPInput] = useState("1.0");
  const [pOutput, setPOutput] = useState("4.0");
  const [pEff, setPEff] = useState(new Date().toISOString().slice(0, 10));

  const loadAll = useCallback(async () => {
    setLoading(true);
    setError("");
    try {
      const [c, b, bh, qc, pr, nl, ana] = await Promise.all([
        invoke<CostReport>("query_cost_report", {
          provider,
          includeDisabled,
          rangeStart,
          rangeEnd,
        }),
        invoke<BudgetEvaluation[]>("evaluate_budgets"),
        invoke<BalanceHistorySeries[]>("query_balance_history", { accountKey: null }),
        invoke<QuotaCurveSeries[]>("query_quota_curves", {
          provider: provider ?? null,
          accountKey: null,
        }),
        invoke<PricingRule[]>("list_pricing_rules"),
        invoke<NotificationLogEntry[]>("list_notification_log", { limit: 30 }),
        invoke<{ projects: { project_key: string; display_name: string }[] }>("query_analytics", {
          provider: null,
          includeDisabled: true,
          rangeStart: null,
          rangeEnd: null,
          model: null,
          project: null,
          limit: 1,
        }).catch(() => ({ projects: [] })),
      ]);
      setCost(c);
      setBudgets(b);
      setBalances(bh);
      setCurves(qc);
      setPricing(pr);
      setNotifs(nl);
      setKnownProjects(ana.projects.filter((p) => p.project_key !== "unknown"));
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  }, [provider, includeDisabled, rangeStart, rangeEnd]);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  async function saveBudget() {
    const rawNum = Number(bTarget);
    if (!Number.isFinite(rawNum) || rawNum <= 0) {
      setError("请输入大于 0 的预算目标");
      return;
    }
    const targetValue =
      bMetric === "cost_micro" ? Math.round(rawNum * 1_000_000) : Math.round(rawNum);
    const scopeKind = bScope === "provider" && !provider ? "all" : bScope;
    const scopeValue =
      scopeKind === "provider"
        ? provider ?? ""
        : scopeKind === "project"
          ? bProject.trim()
          : "";
    if (scopeKind === "project" && !scopeValue) {
      setError("请选择或输入项目标识");
      return;
    }
    try {
      await invoke("upsert_budget", {
        rule: {
          id: `b-${Date.now()}`,
          name: bName.trim() || "预算目标",
          scope_kind: scopeKind,
          scope_value: scopeValue,
          period_kind: bPeriod,
          metric_kind: bMetric,
          currency: bMetric === "cost_micro" ? bCurrency : null,
          target_value: targetValue,
          warn_pct: 80,
          enabled: true,
        },
      });
      setShowBudgetForm(false);
      await loadAll();
      onBudgetMutated?.();
    } catch (e) {
      setError(String(e));
    }
  }

  async function removeBudget(id: string) {
    try {
      await invoke("delete_budget", { id });
      await loadAll();
    } catch (e) {
      setError(String(e));
    }
  }

  async function saveCustomPrice() {
    const inVal = Math.round(Number(pInput) * 1_000_000);
    const outVal = Math.round(Number(pOutput) * 1_000_000);
    if (!pModel.trim() || !Number.isFinite(inVal) || !Number.isFinite(outVal)) {
      setError("请填写有效模型规则和单价");
      return;
    }
    try {
      await invoke("upsert_pricing_rule", {
        rule: {
          id: `custom:${Date.now()}`,
          provider: pProvider,
          model_pattern: pModel.trim(),
          effective_from: pEff,
          currency: pCurrency,
          input_micro_per_1m: inVal,
          cache_read_micro_per_1m: Math.round(inVal * 0.1),
          cache_write_micro_per_1m: inVal,
          output_micro_per_1m: outVal,
          source_label: "用户自定义单价",
          is_custom: true,
        },
      });
      setPModel("");
      setShowPricingForm(false);
      await loadAll();
    } catch (e) {
      setError(String(e));
    }
  }

  async function sendTestNotification() {
    setError("");
    const title = "Agent Use 测试提醒";
    const body = "桌面通知通道正常（此消息仅用于测试，不改变真实额度状态）。";
    let delivered = true;
    let suppressedReason: string | null = null;
    try {
      await invoke("desktop_notification", { body: `${title}\n${body}` });
    } catch (e) {
      delivered = false;
      suppressedReason = String(e);
      setError(`测试通知发送失败：${suppressedReason}`);
    }
    try {
      await invoke("record_notification_log", {
        dedupKey: "",
        provider: provider ?? "system",
        accountKey: "local",
        ruleKind: "test",
        title,
        body,
        delivered,
        suppressedReason,
      });
      await loadAll();
    } catch (e) {
      setError(String(e));
    }
  }

  function maskAcc(acc: string) {
    if (!privacyMode) return acc;
    return "账号已隐藏";
  }

  return (
    <div className="analytics-stack">
      <div className="panel analytics-toolbar">
        <span className="muted-label">
          成本与额度分析 · 区间 {rangeStart ?? "全部"}
          {rangeEnd && rangeEnd !== rangeStart ? ` 至 ${rangeEnd}` : ""}
        </span>
        <div className="pager-actions">
          <button
            type="button"
            className="btn-secondary btn-sm"
            onClick={() => setShowBudgetForm((v) => !v)}
          >
            + 预算目标
          </button>
          <button
            type="button"
            className="btn-secondary btn-sm"
            onClick={() => setShowPricingForm((v) => !v)}
          >
            自定义单价
          </button>
          <button
            type="button"
            className="btn-ghost btn-sm"
            onClick={() => void sendTestNotification()}
          >
            测试通知
          </button>
          <button
            type="button"
            className="btn-ghost btn-sm"
            disabled={loading}
            onClick={() => void loadAll()}
          >
            {loading ? "刷新中…" : "刷新"}
          </button>
        </div>
      </div>

      {error && (
        <p role="alert" className="notice">
          <span>{error}</span>
        </p>
      )}

      {showBudgetForm && (
        <section className="panel analytics-section">
          <h3>新增预算目标（接近 80% 提醒一次）</h3>
          <div className="inline-form-grid">
            <input value={bName} onChange={(e) => setBName(e.target.value)} placeholder="预算名称" />
            <select
              value={bScope}
              onChange={(e) => setBScope(e.target.value as "all" | "provider" | "project")}
            >
              <option value="all">全部平台</option>
              {provider && <option value="provider">当前平台 ({provider})</option>}
              <option value="project">按项目</option>
            </select>
            {bScope === "project" && (
              knownProjects.length > 0 ? (
                <select value={bProject} onChange={(e) => setBProject(e.target.value)}>
                  <option value="">选择项目</option>
                  {knownProjects.map((p) => (
                    <option key={p.project_key} value={p.project_key}>
                      {privacyMode ? "项目已隐藏" : p.display_name}
                    </option>
                  ))}
                </select>
              ) : (
                <input
                  value={bProject}
                  onChange={(e) => setBProject(e.target.value)}
                  placeholder="输入项目标识"
                />
              )
            )}
            <select value={bPeriod} onChange={(e) => setBPeriod(e.target.value as "day" | "month")}>
              <option value="day">按日</option>
              <option value="month">按月</option>
            </select>
            <select
              value={bMetric}
              onChange={(e) => setBMetric(e.target.value as "tokens" | "cost_micro")}
            >
              <option value="tokens">Token 数</option>
              <option value="cost_micro">等效/API 金额</option>
            </select>
            {bMetric === "cost_micro" && (
              <select value={bCurrency} onChange={(e) => setBCurrency(e.target.value)}>
                <option value="USD">USD ($)</option>
                <option value="CNY">CNY (¥)</option>
              </select>
            )}
            <input
              value={bTarget}
              onChange={(e) => setBTarget(e.target.value)}
              placeholder={bMetric === "tokens" ? "目标 Token 数" : "目标金额"}
            />
            <button type="button" className="btn-primary btn-sm" onClick={() => void saveBudget()}>
              保存预算
            </button>
          </div>
        </section>
      )}

      {showPricingForm && (
        <section className="panel analytics-section">
          <h3>配置自定义模型单价（每百万 Token）</h3>
          <div className="inline-form-grid">
            <input
              value={pModel}
              onChange={(e) => setPModel(e.target.value)}
              placeholder="模型通配符，如 gpt-5*"
            />
            <select value={pProvider} onChange={(e) => setPProvider(e.target.value)}>
              <option value="*">全部平台</option>
              <option value="deepseek">DeepSeek</option>
              <option value="codex">Codex</option>
              <option value="claude">Claude Code</option>
              <option value="antigravity">Antigravity</option>
            </select>
            <select value={pCurrency} onChange={(e) => setPCurrency(e.target.value)}>
              <option value="USD">USD</option>
              <option value="CNY">CNY</option>
            </select>
            <input value={pInput} onChange={(e) => setPInput(e.target.value)} placeholder="输入单价/1M" />
            <input value={pOutput} onChange={(e) => setPOutput(e.target.value)} placeholder="输出单价/1M" />
            <input type="date" value={pEff} onChange={(e) => setPEff(e.target.value)} />
            <button type="button" className="btn-primary btn-sm" onClick={() => void saveCustomPrice()}>
              保存单价
            </button>
          </div>
          <small className="muted-label">当前已加载 {pricing.length} 条版本化价目规则（自定义规则优先于内置参考价）</small>
        </section>
      )}

      {/* Item 24: Equivalent API Cost */}
      {cost && (
        <section className="panel analytics-section">
          <div className="section-head">
            <div>
              <h2>等效 API 成本与覆盖率</h2>
              <small>{cost.note}</small>
            </div>
            <span className="count-pill">
              估算覆盖率 {cost.coverage_pct.toFixed(1)}%
              {cost.unestimated_tokens > 0 && `（未估算 ${formatTokenCompact(cost.unestimated_tokens)}）`}
            </span>
          </div>
          {cost.currencies.length === 0 ? (
            <p className="empty-hint">当前筛选范围内暂无可按价目表估算的记录（需同时具备模型与输入/输出分项）</p>
          ) : (
            <div className="split-grid">
              {cost.currencies.map((c) => (
                <div key={c.currency} className="split-tile">
                  <small>{c.currency} · API 参考成本</small>
                  <strong>{c.api_real_micro > 0 ? c.api_real_formatted : "—"}</strong>
                  <span className="split-sub">
                    订阅等效估算：{c.subscription_equiv_micro > 0 ? c.subscription_equiv_formatted : "—"}
                  </span>
                </div>
              ))}
            </div>
          )}
          {cost.models.length > 0 && (
            <div className="table-wrap" style={{ marginTop: 10 }}>
              <table className="history-table">
                <thead>
                  <tr>
                    <th>平台 / 模型</th>
                    <th>口径</th>
                    <th className="num">Token</th>
                    <th className="num">估算金额</th>
                    <th>依据 / 说明</th>
                  </tr>
                </thead>
                <tbody>
                  {cost.models.map((m, i) => (
                    <tr key={`${m.provider}:${m.model}:${i}`}>
                      <td>
                        <b>{m.provider_name}</b> · {m.model}
                      </td>
                      <td>
                        <span className="count-pill">
                          {m.billing_kind === "api_real" ? "API 计费参考" : "等效估算"}
                        </span>
                      </td>
                      <td className="num" title={formatExactTokensLabel(m.tokens)}>
                        {formatTokenCompact(m.tokens)}
                      </td>
                      <td className="num">{m.cost_formatted ?? "—"}</td>
                      <td>
                        <small className="muted-label">
                          {m.unestimated_reason ?? m.pricing_source}
                        </small>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </section>
      )}

      {/* Item 25: Budgets */}
      <section className="panel analytics-section">
        <div className="section-head">
          <div>
            <h2>预算进度</h2>
            <small>按日或按月追踪 Token / 金额目标，超过预警线提醒一次</small>
          </div>
          <span className="count-pill">{budgets.length} 项预算</span>
        </div>
        {budgets.length === 0 ? (
          <p className="empty-hint">尚未配置预算目标，点击上方「+ 预算目标」添加。</p>
        ) : (
          <div className="budget-list">
            {budgets.map((b) => (
              <div key={b.rule.id} className="budget-row">
                <div className="budget-head">
                  <strong>{b.rule.name}</strong>
                  <span className={`budget-badge budget-${b.status}`}>
                    {b.status === "exceeded" ? "已超预算" : b.status === "warning" ? "接近预算" : "正常"} ·{" "}
                    {b.ratio_pct.toFixed(1)}%
                  </span>
                </div>
                <div className="budget-meta">
                  <span>
                    {b.period_label}：{b.current_formatted} / {b.target_formatted}
                  </span>
                  <button
                    type="button"
                    className="btn-ghost btn-sm"
                    onClick={() => void removeBudget(b.rule.id)}
                  >
                    删除
                  </button>
                </div>
              </div>
            ))}
          </div>
        )}
      </section>

      {/* Items 27 & 28: Quota Consumption Curves & Exhaustion Forecast */}
      <section className="panel analytics-section">
        <div className="section-head">
          <div>
            <h2>额度消耗曲线与耗尽预估</h2>
            <small>仅基于在线观测点分段计算，绝不从 Token 数反推百分比；样本不足或重置后自动停止预测</small>
          </div>
          <span className="count-pill">{curves.length} 条窗口曲线</span>
        </div>
        {curves.length === 0 ? (
          <p className="empty-hint">暂无在线额度观测点（完成在线额度刷新后自动累积）。</p>
        ) : (
          <div className="budget-list">
            {curves.map((c) => (
              <div key={`${c.provider}:${c.account_key}:${c.pool_key}`} className="budget-row">
                <div className="budget-head">
                  <strong>
                    {c.provider.toUpperCase()} · {c.window_label} ({maskAcc(c.account_key)})
                  </strong>
                  <span className="count-pill">
                    当前剩余 {c.current_remaining_pct != null ? `${c.current_remaining_pct.toFixed(1)}%` : "—"} ·{" "}
                    {c.points.length} 个观测点
                  </span>
                </div>
                <div className="muted-label">{c.forecast.summary}</div>
                {c.forecast.status === "forecast_ready" && (
                  <small className="muted-label">
                    参考耗尽区间：{fmtTime(c.forecast.exhaust_earliest_at)} ～{" "}
                    {fmtTime(c.forecast.exhaust_latest_at)}
                    {c.current_reset_at ? ` · 预计重置：${fmtTime(c.current_reset_at)}` : ""}
                  </small>
                )}
              </div>
            ))}
          </div>
        )}
      </section>

      {/* Item 26: DeepSeek Balance History */}
      <section className="panel analytics-section">
        <div className="section-head">
          <div>
            <h2>DeepSeek 余额历史</h2>
            <small>按密钥标识与币种分开记录充值余额、赠金、总额与净变化</small>
          </div>
          <span className="count-pill">{balances.length} 个余额序列</span>
        </div>
        {balances.length === 0 ? (
          <p className="empty-hint">尚未记录到 DeepSeek 在线余额历史快照。</p>
        ) : (
          balances.map((s) => (
            <div key={`${s.account_key}:${s.currency}`} style={{ marginTop: 8 }}>
              <div className="muted-label" style={{ marginBottom: 4 }}>
                密钥标识 {maskAcc(s.account_key)} · 币种 {s.currency}（{s.note}）
              </div>
              <div className="table-wrap">
                <table className="history-table">
                  <thead>
                    <tr>
                      <th>时间</th>
                      <th className="num">总额</th>
                      <th className="num">充值余额</th>
                      <th className="num">赠金</th>
                      <th className="num">净变化</th>
                    </tr>
                  </thead>
                  <tbody>
                    {[...s.points].reverse().slice(0, 10).map((pt, idx) => (
                      <tr key={idx}>
                        <td>{fmtTime(pt.observed_at)}</td>
                        <td className="num">{pt.total_formatted}</td>
                        <td className="num">{pt.topped_up_formatted}</td>
                        <td className="num">{pt.granted_formatted}</td>
                        <td className="num">{pt.net_change_formatted ?? "—"}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>
          ))
        )}
      </section>

      {/* Item 31: Notification Log */}
      <section className="panel analytics-section">
        <div className="section-head">
          <div>
            <h2>提醒通知记录</h2>
            <small>保留同账号同窗口去重与免打扰抑制记录</small>
          </div>
          <span className="count-pill">最近 {notifs.length} 条</span>
        </div>
        {notifs.length === 0 ? (
          <p className="empty-hint">暂无提醒发送记录，可点击上方「测试通知」验证通道。</p>
        ) : (
          <div className="table-wrap">
            <table className="history-table">
              <thead>
                <tr>
                  <th>时间</th>
                  <th>平台 / 类型</th>
                  <th>内容</th>
                  <th>状态</th>
                </tr>
              </thead>
              <tbody>
                {notifs.map((n) => (
                  <tr key={n.id}>
                    <td>{fmtTime(n.created_at)}</td>
                    <td>
                      <b>{n.provider}</b> · {n.rule_kind}
                    </td>
                    <td>
                      <div>{n.title}</div>
                      <small className="muted-label">{n.body}</small>
                    </td>
                    <td>
                      {n.delivered ? "已发送" : `已抑制 (${n.suppressed_reason ?? "免打扰"})`}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>
    </div>
  );
}
