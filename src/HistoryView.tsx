import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  copyExactValue,
  formatExactTokensLabel,
  formatTokenCompact,
} from "./format";
import { ReconcileModal } from "./ReconcileModal";
import { AnalyticsView } from "./AnalyticsView";
import { EconomicsView } from "./EconomicsView";
import { getProviderColor } from "./providers";

export function localDateKey(d = new Date()) {
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, "0");
  const day = String(d.getDate()).padStart(2, "0");
  return `${y}-${m}-${day}`;
}

export type Granularity = "day" | "week" | "month" | "year";

export type TokenParts = {
  input: number | null;
  cache_read: number | null;
  output: number | null;
};

export type ProviderOption = {
  id: string;
  name: string;
  unit: string;
  enabled: boolean;
};

export type ProviderBreakdown = {
  id: string;
  name: string;
  unit: string;
  verified_tokens: number | null;
  verified_steps: number;
  incomplete_steps: number;
  incomplete_known: TokenParts | null;
  legacy_steps: number;
  legacy_tokens: number | null;
};

export type HistoryBucket = {
  key: string;
  label: string;
  start_date: string;
  end_date: string;
  is_current: boolean;
  verified_tokens: number | null;
  verified_steps: number;
  incomplete_steps: number;
  incomplete_known: TokenParts | null;
  legacy_steps: number;
  legacy_tokens: number | null;
  providers: ProviderBreakdown[];
};

export type HistorySummary = {
  verified_tokens: number | null;
  verified_steps: number;
  incomplete_steps: number;
  incomplete_known: TokenParts | null;
  legacy_steps: number;
  legacy_tokens: number | null;
  providers: ProviderBreakdown[];
};

export type PeriodComparison = {
  label: string;
  previous_start: string;
  previous_end: string;
  previous_tokens: number | null;
  current_tokens: number | null;
  delta_tokens: number | null;
  change_pct: number | null;
  note: string | null;
};

export type HistoryPage = {
  granularity: Granularity;
  bucket_granularity: Granularity;
  is_current: boolean;
  offset: number;
  provider: string | null;
  include_disabled: boolean;
  range_start: string;
  range_end: string;
  earliest_date: string | null;
  has_older: boolean;
  has_newer: boolean;
  available_providers: ProviderOption[];
  summary: HistorySummary;
  buckets: HistoryBucket[];
  comparison?: PeriodComparison | null;
  drill_key?: string | null;
  drill?: HistoryPage | null;
};

function providerColor(id: string) {
  return getProviderColor(id);
}

const formatCompact = formatTokenCompact;
const exactTokens = formatExactTokensLabel;

function tokenValue(n: number | null) {
  return n == null ? "—" : <span title={exactTokens(n)}>{formatCompact(n)}</span>;
}

function formatPartsText(parts: TokenParts | null) {
  if (!parts) return "分项全部未知";
  const values = [
    ["输入", parts.input],
    ["缓存读取", parts.cache_read],
    ["输出", parts.output],
  ] as const;
  const known = values.filter(([, value]) => value != null);
  return known.length ? known.map(([name, value], i) => (
    <span key={name}>{i > 0 && " · "}{name} {tokenValue(value)}</span>
  )) : "分项全部未知";
}

type BucketKind = "verified" | "zero" | "incomplete" | "legacy" | "empty";

function bucketKind(b: {
  verified_tokens: number | null;
  incomplete_steps: number;
  legacy_steps: number;
}): BucketKind {
  if (b.verified_tokens != null) {
    return b.verified_tokens === 0 ? "zero" : "verified";
  }
  if (b.incomplete_steps > 0) return "incomplete";
  if (b.legacy_steps > 0) return "legacy";
  return "empty";
}

function primaryValueLabel(b: {
  verified_tokens: number | null;
  incomplete_steps: number;
  legacy_steps: number;
}) {
  if (b.verified_tokens != null) return formatCompact(b.verified_tokens);
  if (b.incomplete_steps > 0) return "用量不完整";
  if (b.legacy_steps > 0) return "仅含旧版记录";
  return "无已记录用量";
}

function formatBucketPeriod(b: HistoryBucket, granularity: Granularity) {
  if (granularity === "day") return b.start_date;
  if (granularity === "week") return `${b.start_date} ~ ${b.end_date}`;
  return b.label;
}

function formatRangeSummary(page: HistoryPage) {
  if (page.granularity === "day") {
    return page.is_current ? `今天 · ${page.range_start}` : page.range_start;
  }
  const prefix = page.is_current
    ? page.granularity === "week"
      ? "本周 · "
      : page.granularity === "month"
        ? "本月 · "
        : "今年 · "
    : "";
  return `${prefix}${page.range_start} 至 ${page.range_end}`;
}

function formatChartTitle(page: HistoryPage) {
  if (page.granularity === "week") {
    return page.is_current
      ? "本周逐日趋势"
      : `${page.range_start} 至 ${page.range_end} 逐日趋势`;
  }
  if (page.granularity === "month") {
    if (page.is_current) return "本月逐日趋势";
    const [year, month] = page.range_start.split("-");
    return `${year}年${Number(month)}月逐日趋势`;
  }
  return page.is_current
    ? "今年逐月趋势"
    : `${page.range_start.slice(0, 4)}年逐月趋势`;
}

function pagerLabels(granularity: Granularity) {
  switch (granularity) {
    case "day":
      return { older: "上一天", newer: "下一天", current: "回到今天" };
    case "week":
      return { older: "上一周", newer: "下一周", current: "回到本周" };
    case "month":
      return { older: "上个月", newer: "下个月", current: "回到本月" };
    case "year":
      return { older: "上一年", newer: "下一年", current: "回到今年" };
  }
}

function TrendChart({
  buckets,
  granularity,
  selectedKey,
  onSelect,
  compact,
}: {
  buckets: HistoryBucket[];
  granularity: Granularity;
  selectedKey?: string | null;
  onSelect?: (bucket: HistoryBucket) => void;
  compact?: boolean;
}) {
  const [hoveredKey, setHoveredKey] = useState<string | null>(null);
  const maxTokens = Math.max(
    0,
    ...buckets.map((b) => (b.verified_tokens != null ? b.verified_tokens : 0)),
  );
  const activeBucket =
    buckets.find((b) => b.key === hoveredKey) ??
    buckets.find((b) => b.key === selectedKey) ??
    null;

  const chartHeight = compact ? 132 : 186;
  const padTop = 18;
  const padBottom = 28;
  const padLeft = 64;
  const padRight = 14;
  const innerH = chartHeight - padTop - padBottom;
  const viewWidth = Math.max(600, buckets.length * (compact ? 26 : 30) + padLeft + padRight);
  const innerW = viewWidth - padLeft - padRight;
  const slotW = buckets.length > 0 ? innerW / buckets.length : innerW;
  const barW = Math.max(8, Math.min(34, slotW * 0.62));
  const labelStep = buckets.length > 16 ? Math.ceil(buckets.length / 8) : 1;

  return (
    <div className="chart-wrap">
      <div className="chart-readout">
        {activeBucket ? (
          <>
            <strong>
              {formatBucketPeriod(activeBucket, granularity)}
              {activeBucket.is_current && granularity !== "day" ? "（截至今天）" : ""}
            </strong>
            <span className="readout-val">
              已核验完整：{primaryValueLabel(activeBucket)}
            </span>
            {activeBucket.providers.length > 0 && (
              <span className="readout-parts">
                {activeBucket.providers
                  .map(
                    (p) =>
                      `${p.name} ${primaryValueLabel(p)}${p.verified_steps > 0 ? ` (${p.verified_steps}${p.unit})` : ""}`,
                  )
                  .join(" · ")}
              </span>
            )}
            {activeBucket.incomplete_steps > 0 && (
              <span className="readout-warn">
                不完整 {activeBucket.incomplete_steps} 步
              </span>
            )}
            {activeBucket.legacy_steps > 0 && (
              <span className="readout-warn">
                旧版 {activeBucket.legacy_steps} 步（{tokenValue(activeBucket.legacy_tokens)}）
              </span>
            )}
          </>
        ) : (
          <span className="muted">
            {onSelect
              ? granularity === "year"
                ? "悬停柱状图查看精确数值，点击任意年份展开每月明细"
                : "悬停柱状图查看精确数值，点击任意周期展开每日明细"
              : granularity === "month"
                ? "悬停柱状图查看当月精确数值与平台分项"
                : "悬停柱状图查看当日精确数值与平台分项"}
          </span>
        )}
      </div>

      <svg
        className="trend-svg"
        viewBox={`0 0 ${viewWidth} ${chartHeight}`}
        role="img"
        aria-label="历史 Token 用量趋势图"
      >
        {[0, 0.5, 1].map((ratio) => {
          const y = padTop + innerH * (1 - ratio);
          const val = Math.round(maxTokens * ratio);
          return (
            <g key={ratio}>
              <line
                x1={padLeft}
                y1={y}
                x2={viewWidth - padRight}
                y2={y}
                className="chart-grid"
              />
              <text x={padLeft - 8} y={y + 4} textAnchor="end" className="chart-axis">
                {maxTokens > 0 ? formatCompact(val) : ratio === 0 ? "0" : ""}
              </text>
            </g>
          );
        })}

        {buckets.map((b, i) => {
          const cx = padLeft + i * slotW + slotW / 2;
          const x = cx - barW / 2;
          const baseY = padTop + innerH;
          const kind = bucketKind(b);
          const isSelected = selectedKey === b.key;
          const isHovered = hoveredKey === b.key;
          const clickable = Boolean(onSelect);
          const totalH =
            b.verified_tokens != null && maxTokens > 0 && b.verified_tokens > 0
              ? Math.max(4, (b.verified_tokens / maxTokens) * innerH)
              : 0;

          // Build stacked segments for verified complete tokens per provider
          let stackY = baseY;
          const segments =
            totalH > 0
              ? b.providers
                  .filter((p) => p.verified_tokens != null && p.verified_tokens > 0)
                  .map((p) => {
                    const segH =
                      b.verified_tokens && b.verified_tokens > 0
                        ? ((p.verified_tokens ?? 0) / b.verified_tokens) * totalH
                        : 0;
                    stackY -= segH;
                    return { id: p.id, y: stackY, h: segH };
                  })
              : [];

          const showTick =
            i % labelStep === 0 || i === buckets.length - 1;

          return (
            <g
              key={b.key}
              className={clickable ? "chart-col clickable" : "chart-col"}
              tabIndex={0}
              role={clickable ? "button" : undefined}
              aria-label={`${formatBucketPeriod(b, granularity)} ${exactTokens(b.verified_tokens) ?? primaryValueLabel(b)}`}
              onMouseEnter={() => setHoveredKey(b.key)}
              onMouseLeave={() => setHoveredKey(null)}
              onFocus={() => setHoveredKey(b.key)}
              onBlur={() => setHoveredKey(null)}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  onSelect?.(b);
                }
              }}
              onClick={() => onSelect?.(b)}
            >
              <title>{[
                formatBucketPeriod(b, granularity),
                exactTokens(b.verified_tokens) ?? primaryValueLabel(b),
                ...b.providers.map(p => p.name + " " + (exactTokens(p.verified_tokens) ?? primaryValueLabel(p))),
              ].join("\n")}</title>
              <rect
                x={padLeft + i * slotW}
                y={padTop}
                width={slotW}
                height={innerH}
                className={
                  isSelected
                    ? "chart-hit selected"
                    : isHovered
                      ? "chart-hit hovered"
                      : "chart-hit"
                }
              />

              {kind === "verified" &&
                segments.map((seg, idx) => (
                  <rect
                    key={seg.id}
                    x={x}
                    y={seg.y}
                    width={barW}
                    height={Math.max(1, seg.h)}
                    rx={idx === segments.length - 1 ? 4 : 0}
                    fill={providerColor(seg.id)}
                    opacity={isHovered || isSelected ? 1 : 0.88}
                  />
                ))}

              {kind === "zero" && (
                <rect
                  x={x}
                  y={baseY - 4}
                  width={barW}
                  height={4}
                  rx={2}
                  className="chart-zero-bar"
                />
              )}

              {(kind === "incomplete" || kind === "legacy") && (
                <rect
                  x={x}
                  y={baseY - 12}
                  width={barW}
                  height={12}
                  rx={3}
                  className={
                    kind === "incomplete"
                      ? "chart-incomplete-bar"
                      : "chart-legacy-bar"
                  }
                />
              )}

              {kind === "empty" && (
                <line
                  x1={x + 2}
                  y1={baseY - 1}
                  x2={x + barW - 2}
                  y2={baseY - 1}
                  className="chart-empty-tick"
                />
              )}

              {kind === "verified" &&
                (b.incomplete_steps > 0 || b.legacy_steps > 0) && (
                  <circle
                    cx={cx}
                    cy={Math.max(padTop + 4, baseY - totalH - 6)}
                    r={3.2}
                    className="chart-flag-dot"
                  />
                )}

              {showTick && (
                <text
                  x={cx}
                  y={chartHeight - 8}
                  textAnchor="middle"
                  className={isSelected ? "chart-axis active" : "chart-axis"}
                >
                  {granularity === "week"
                    ? b.start_date.slice(5)
                    : granularity === "month"
                      ? b.label.replace(/^\d+年/, "")
                      : granularity === "year"
                        ? b.key
                        : b.label}
                </text>
              )}
            </g>
          );
        })}
      </svg>

      <div className="chart-legend">
        <span>
          <i className="legend-swatch" style={{ background: "var(--chart-codex)" }} />
          OpenAI Codex
        </span>
        <span>
          <i
            className="legend-swatch"
            style={{ background: "var(--chart-antigravity)" }}
          />
          Antigravity
        </span>
        <span>
          <i className="legend-swatch" style={{ background: "var(--chart-claude)" }} />
          Claude Code
        </span>
        <span>
          <i className="legend-swatch" style={{ background: "var(--chart-deepseek)" }} />
          DeepSeek
        </span>
        <span>
          <i className="legend-swatch swatch-zero" />
          明确为 0
        </span>
        <span>
          <i className="legend-swatch swatch-incomplete" />
          用量不完整 / 仅旧版记录
        </span>
        <span>
          <i className="legend-swatch swatch-empty" />
          无已记录用量
        </span>
      </div>
    </div>
  );
}

function HistoryTable({
  buckets,
  granularity,
  selectedKey,
  onSelect,
}: {
  buckets: HistoryBucket[];
  granularity: Granularity;
  selectedKey?: string | null;
  onSelect?: (bucket: HistoryBucket) => void;
}) {
  const ordered = [...buckets].reverse();
  return (
    <div className="table-wrap">
      <table className="history-table">
        <thead>
          <tr>
            <th>周期</th>
            <th className="num">已核验完整 Token</th>
            <th>平台分项</th>
            <th>补充口径</th>
          </tr>
        </thead>
        <tbody>
          {ordered.map((b) => {
            const kind = bucketKind(b);
            const selected = selectedKey === b.key;
            const clickable = Boolean(onSelect);
            return (
              <tr
                key={b.key}
                className={
                  selected
                    ? "row-active"
                    : kind === "empty"
                      ? "row-empty"
                      : undefined
                }
              >
                <td className="period-cell">
                  <div className="period-main">
                    {clickable ? (
                      <button
                        type="button"
                        className="period-link"
                        onClick={() => onSelect?.(b)}
                      >
                        <span>{formatBucketPeriod(b, granularity)}</span>
                        <span className="drill-cue">
                          {selected
                            ? "已展开"
                            : granularity === "year"
                              ? "查看每月 ›"
                              : "查看每日 ›"}
                        </span>
                      </button>
                    ) : (
                      <span>{formatBucketPeriod(b, granularity)}</span>
                    )}
                    {b.is_current && (
                      <span className="current-badge">
                        {granularity === "day" ? "今天" : "截至今天"}
                      </span>
                    )}
                  </div>
                </td>
                <td className="num">
                  <span className={`val-badge val-${kind}`} title={exactTokens(b.verified_tokens)}>
                    {primaryValueLabel(b)}
                  </span>
                </td>
                <td>
                  {b.providers.length > 0 ? (
                    <div className="provider-chips">
                      {b.providers.map((p) => (
                        <span className="provider-chip" key={p.id}>
                          <i
                            className="chip-dot"
                            style={{ background: providerColor(p.id) }}
                          />
                          <b>{p.name}</b>
                          <span className="chip-val" title={exactTokens(p.verified_tokens)}>
                            {primaryValueLabel(p)}
                          </span>
                          {p.verified_steps > 0 && (
                            <small>
                              {p.verified_steps} {p.unit}
                            </small>
                          )}
                        </span>
                      ))}
                    </div>
                  ) : (
                    <span className="muted-dash">—</span>
                  )}
                </td>
                <td>
                  {b.incomplete_steps > 0 || b.legacy_steps > 0 ? (
                    <details className="caveat-details">
                      <summary>
                        {b.incomplete_steps > 0 && (
                          <span className="caveat-pill caveat-incomplete">
                            不完整 {b.incomplete_steps} 步
                          </span>
                        )}
                        {b.legacy_steps > 0 && (
                          <span className="caveat-pill caveat-legacy">
                            旧版 {b.legacy_steps} 步
                          </span>
                        )}
                      </summary>
                      <div className="caveat-body">
                        {b.incomplete_steps > 0 && (
                          <p>
                            不完整步骤已知分项：{formatPartsText(b.incomplete_known)}
                          </p>
                        )}
                        {b.legacy_steps > 0 && (
                          <p>
                            旧版记录值（原日志已移除，未核验）：
                            {tokenValue(b.legacy_tokens)} Token（
                            {b.legacy_steps} 条）
                          </p>
                        )}
                      </div>
                    </details>
                  ) : (
                    <span className="muted-dash">—</span>
                  )}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

type NavFrame = {
  granularity: Granularity;
  offset: number;
  customStart: string | null;
  customEnd: string | null;
  subTab: "trend" | "analytics" | "economics";
  provider: string;
  includeDisabled: boolean;
  scrollY: number;
};

export function HistoryView({
  active,
  initialProvider,
  initialGranularity,
  initialIncludeDisabled = false,
  privacyMode = false,
  onBudgetMutated,
}: {
  active: boolean;
  initialProvider?: string | null;
  initialGranularity?: Granularity | null;
  initialIncludeDisabled?: boolean;
  privacyMode?: boolean;
  onBudgetMutated?: () => void;
}) {
  const [granularity, setGranularity] = useState<Granularity>(initialGranularity ?? "day");
  const [offset, setOffset] = useState(0);
  const [customStart, setCustomStart] = useState<string | null>(null);
  const [customEnd, setCustomEnd] = useState<string | null>(null);
  const [pickerOpen, setPickerOpen] = useState(false);
  const [draftStart, setDraftStart] = useState(localDateKey());
  const [draftEnd, setDraftEnd] = useState(localDateKey());
  const [navStack, setNavStack] = useState<NavFrame[]>([]);
  const [provider, setProvider] = useState<string>(initialProvider || "enabled");
  const [includeDisabled, setIncludeDisabled] = useState<boolean>(initialIncludeDisabled);
  const [subTab, setSubTab] = useState<"trend" | "analytics" | "economics">("trend");
  const [reconcileOpen, setReconcileOpen] = useState(false);
  const [copiedTotal, setCopiedTotal] = useState(false);
  const [pageState, setPageState] = useState<{ key: string; data: HistoryPage } | null>(null);
  const [availableProviders, setAvailableProviders] = useState<ProviderOption[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    if (initialGranularity) {
      setGranularity(initialGranularity);
      setCustomStart(null);
      setCustomEnd(null);
      setOffset(0);
      setSubTab("trend");
    }
  }, [initialGranularity]);

  useEffect(() => {
    if (initialProvider) {
      setProvider(initialProvider);
      setOffset(0);
    } else {
      setProvider("enabled");
      setIncludeDisabled(initialIncludeDisabled);
      setOffset(0);
    }
  }, [initialProvider, initialIncludeDisabled]);

  const mountedRef = useRef(true);
  const reqIdRef = useRef(0);
  const lastLocalDateRef = useRef(localDateKey());
  const lastDataVersionRef = useRef<number | null>(null);
  const lastFullFetchAtRef = useRef<number>(0);

  const activeQueryKey = `${granularity}|${offset}|${customStart ?? ""}|${customEnd ?? ""}|${provider}|${includeDisabled ? 1 : 0}`;
  const page = pageState && pageState.key === activeQueryKey ? pageState.data : null;

  const pushNavAnd = useCallback(
    (apply: () => void) => {
      const frame: NavFrame = {
        granularity,
        offset,
        customStart,
        customEnd,
        subTab,
        provider,
        includeDisabled,
        scrollY: window.scrollY,
      };
      setNavStack((s) => [...s.slice(-15), frame]);
      apply();
    },
    [granularity, offset, customStart, customEnd, subTab, provider, includeDisabled],
  );

  const popNav = useCallback(() => {
    setNavStack((s) => {
      if (s.length === 0) return s;
      const last = s[s.length - 1];
      setGranularity(last.granularity);
      setOffset(last.offset);
      setCustomStart(last.customStart);
      setCustomEnd(last.customEnd);
      setSubTab(last.subTab);
      setProvider(last.provider);
      setIncludeDisabled(last.includeDisabled);
      window.requestAnimationFrame(() => window.scrollTo(0, last.scrollY));
      return s.slice(0, -1);
    });
  }, []);

  const handleBucketDrill = useCallback(
    (bucket: HistoryBucket) => {
      if (granularity === "year") {
        // Year -> Month (daily buckets covering that month)
        pushNavAnd(() => {
          setGranularity("month");
          setOffset(0);
          setCustomStart(bucket.start_date);
          setCustomEnd(bucket.end_date);
          setSubTab("trend");
        });
      } else if (granularity === "month" || granularity === "week") {
        // Month/Week -> Single Day
        pushNavAnd(() => {
          setGranularity("day");
          setOffset(0);
          setCustomStart(bucket.start_date);
          setCustomEnd(bucket.end_date);
          setSubTab("trend");
        });
      } else {
        // Day -> Session & peak analysis for that exact day
        pushNavAnd(() => {
          setCustomStart(bucket.start_date);
          setCustomEnd(bucket.end_date);
          setSubTab("analytics");
        });
      }
    },
    [granularity, pushNavAnd],
  );

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      reqIdRef.current += 1;
    };
  }, []);

  const fetchSnapshot = useCallback(
    async ({ silent }: { silent: boolean }) => {
      const reqId = ++reqIdRef.current;
      const queryKey = `${granularity}|${offset}|${customStart ?? ""}|${customEnd ?? ""}|${provider}|${includeDisabled ? 1 : 0}`;
      if (!silent) {
        setLoading(true);
        setError("");
      }
      try {
        const isAllScope = provider === "all" || provider === "enabled";
        const data = await invoke<HistoryPage>("usage_history", {
          granularity,
          offset,
          provider: isAllScope ? null : provider,
          includeDisabled: isAllScope ? includeDisabled : true,
          rangeStart: customStart,
          rangeEnd: customEnd,
          drillKey: null,
        });
        if (!mountedRef.current || reqId !== reqIdRef.current) return;
        lastFullFetchAtRef.current = Date.now();
        setAvailableProviders(data.available_providers);
        setPageState({ key: queryKey, data });
        setError("");
        // Any superseding snapshot (including silent background poll) resolves foreground loading.
        setLoading(false);
      } catch (e) {
        if (!mountedRef.current || reqId !== reqIdRef.current) return;
        setLoading(false);
        setError(String(e));
      }
    },
    [granularity, offset, customStart, customEnd, provider, includeDisabled],
  );

  // Initial load whenever view activates or granularity / offset / custom range / provider changes.
  useEffect(() => {
    if (!active) return;
    lastLocalDateRef.current = localDateKey();
    void fetchSnapshot({ silent: false });
  }, [active, granularity, offset, customStart, customEnd, provider, includeDisabled, fetchSnapshot]);

  // Data-version-driven refresh + midnight/timezone/focus detection + 30s low-frequency fallback (Item 11).
  useEffect(() => {
    if (!active) return;
    let inFlight = false;
    const tick = async (force = false) => {
      const todayKey = localDateKey();
      const crossedMidnight = todayKey !== lastLocalDateRef.current;
      if (crossedMidnight) {
        lastLocalDateRef.current = todayKey;
      }
      if (document.visibilityState !== "visible" && !crossedMidnight && !force) return;
      if (inFlight) return;
      inFlight = true;
      try {
        let shouldRefresh = force || crossedMidnight;
        if (!shouldRefresh) {
          const fallbackDue = Date.now() - lastFullFetchAtRef.current >= 30_000;
          try {
            const ver = await invoke<number>("usage_data_version");
            if (lastDataVersionRef.current !== ver) {
              lastDataVersionRef.current = ver;
              shouldRefresh = true;
            } else if (fallbackDue) {
              shouldRefresh = true;
            }
          } catch {
            if (fallbackDue) shouldRefresh = true;
          }
        }
        if (shouldRefresh) {
          await fetchSnapshot({ silent: true });
        }
      } finally {
        inFlight = false;
      }
    };
    const timer = window.setInterval(() => {
      void tick(false);
    }, 2000);
    const onVisible = () => {
      if (document.visibilityState === "visible") void tick(true);
    };
    window.addEventListener("focus", onVisible);
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      window.clearInterval(timer);
      window.removeEventListener("focus", onVisible);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [active, fetchSnapshot]);

  const summary = page?.summary;
  const providersList = page?.available_providers ?? availableProviders;
  const labels = pagerLabels(granularity);
  const detailGranularity: Granularity = page?.bucket_granularity ?? (granularity === "year" ? "month" : "day");

  return (
    <div className="history-view">
      <section className="panel history-toolbar">
        <div className="toolbar-row">
          <div className="segmented" role="tablist" aria-label="时间粒度">
            {(
              [
                ["day", "按日"],
                ["week", "按周"],
                ["month", "按月"],
                ["year", "按年"],
              ] as const
            ).map(([g, label]) => (
              <button
                key={g}
                type="button"
                aria-current={!customStart && granularity === g ? "true" : undefined}
                onClick={() => {
                  setGranularity(g);
                  setCustomStart(null);
                  setCustomEnd(null);
                  setOffset(0);
                }}
              >
                {label}
              </button>
            ))}
          </div>

          <div className="filter-pills" role="group" aria-label="平台筛选">
            <button
              type="button"
              className={
                (provider === "enabled" || provider === "all") && !includeDisabled
                  ? "filter-pill active"
                  : "filter-pill"
              }
              onClick={() => {
                setProvider("enabled");
                setIncludeDisabled(false);
                setOffset(0);
              }}
            >
              已启用平台
            </button>
            <button
              type="button"
              className={
                (provider === "enabled" || provider === "all") && includeDisabled
                  ? "filter-pill active"
                  : "filter-pill"
              }
              onClick={() => {
                setProvider("all");
                setIncludeDisabled(true);
                setOffset(0);
              }}
            >
              含已停用平台
            </button>
            {providersList.map((p) => (
              <button
                key={p.id}
                type="button"
                className={provider === p.id ? "filter-pill active" : "filter-pill"}
                onClick={() => {
                  setProvider(p.id);
                  setOffset(0);
                }}
              >
                <i
                  className="chip-dot"
                  style={{ background: providerColor(p.id) }}
                />
                <span>{p.name}</span>
                {!p.enabled && <small className="disabled-tag">已停用</small>}
              </button>
            ))}
          </div>
        </div>

        <div className="pager-row">
          <div className="pager-info">
            {navStack.length > 0 && (
              <button
                type="button"
                className="btn-secondary btn-sm"
                onClick={popNav}
              >
                ← 返回上一级
              </button>
            )}
            <span className="range-text">
              {customStart && customEnd
                ? customStart === customEnd
                  ? `选定日期 · ${customStart}`
                  : `自定义区间 · ${customStart} 至 ${customEnd}`
                : page
                  ? formatRangeSummary(page)
                  : error
                    ? "加载失败"
                    : "载入中…"}
            </span>
            {!page && loading && <span className="count-pill">查询中…</span>}
            {page?.earliest_date && (
              <small className="earliest-note">
                最早记录 {page.earliest_date}
              </small>
            )}
          </div>
          <div className="pager-actions">
            <div className="segmented segmented-sm" role="tablist" aria-label="视图切换">
              <button
                type="button"
                aria-current={subTab === "trend" ? "true" : undefined}
                onClick={() => setSubTab("trend")}
              >
                趋势明细
              </button>
              <button
                type="button"
                aria-current={subTab === "analytics" ? "true" : undefined}
                onClick={() => setSubTab("analytics")}
              >
                模型与项目
              </button>
              <button
                type="button"
                aria-current={subTab === "economics" ? "true" : undefined}
                onClick={() => setSubTab("economics")}
              >
                成本与预测
              </button>
            </div>
            <button
              type="button"
              className="btn-ghost btn-sm"
              disabled={!page}
              title="按当前平台与日期筛选导出精确整数 CSV"
              onClick={async () => {
                if (!page) return;
                try {
                  const isAllScope = provider === "all" || provider === "enabled";
                  const res = await invoke<{ content: string; format: string }>(
                    "export_usage_filtered",
                    {
                      provider: isAllScope ? null : provider,
                      includeDisabled: isAllScope ? includeDisabled : true,
                      rangeStart: page.range_start,
                      rangeEnd: page.range_end,
                      format: "csv",
                    },
                  );
                  const blob = new Blob([res.content], { type: "text/csv;charset=utf-8" });
                  const url = URL.createObjectURL(blob);
                  const a = document.createElement("a");
                  a.href = url;
                  a.download = `agent-use-${page.range_start}_${page.range_end}.csv`;
                  a.click();
                  URL.revokeObjectURL(url);
                } catch (e) {
                  setError(String(e));
                }
              }}
            >
              导出 CSV
            </button>
            <button
              type="button"
              className={pickerOpen ? "btn-primary btn-sm" : "btn-secondary btn-sm"}
              onClick={() => {
                setDraftStart(page?.range_start ?? localDateKey());
                setDraftEnd(page?.range_end ?? localDateKey());
                setPickerOpen((v) => !v);
              }}
            >
              日期选择
            </button>
            {!customStart && (
              <>
                <button
                  type="button"
                  className="btn-secondary btn-sm"
                  disabled={loading || !page?.has_older}
                  onClick={() => setOffset((o) => o + 1)}
                >
                  ← {labels.older}
                </button>
                <button
                  type="button"
                  className="btn-secondary btn-sm"
                  disabled={loading || !page?.has_newer}
                  onClick={() => setOffset((o) => Math.max(0, o - 1))}
                >
                  {labels.newer} →
                </button>
              </>
            )}
            {(offset > 0 || customStart != null) && (
              <button
                type="button"
                className="btn-ghost btn-sm"
                disabled={loading}
                onClick={() => {
                  setCustomStart(null);
                  setCustomEnd(null);
                  setOffset(0);
                }}
              >
                {labels.current}
              </button>
            )}
          </div>
        </div>
        {pickerOpen && (
          <div className="inline-form-grid" style={{ marginTop: 8 }}>
            <label className="muted-label">起</label>
            <input
              type="date"
              value={draftStart}
              onChange={(e) => setDraftStart(e.target.value)}
            />
            <label className="muted-label">止</label>
            <input
              type="date"
              value={draftEnd}
              onChange={(e) => setDraftEnd(e.target.value)}
            />
            <button
              type="button"
              className="btn-primary btn-sm"
              onClick={() => {
                const s = draftStart <= draftEnd ? draftStart : draftEnd;
                const e = draftStart <= draftEnd ? draftEnd : draftStart;
                setGranularity(s === e ? "day" : "month");
                setCustomStart(s);
                setCustomEnd(e);
                setOffset(0);
                setPickerOpen(false);
              }}
            >
              应用区间
            </button>
            <button
              type="button"
              className="btn-secondary btn-sm"
              onClick={() => {
                setGranularity("day");
                setCustomStart(draftStart);
                setCustomEnd(draftStart);
                setOffset(0);
                setPickerOpen(false);
              }}
            >
              跳至单日
            </button>
          </div>
        )}
      </section>

      {error && (
        <p role="alert" className="notice">
          <span>{error}</span>
          <button
            className="btn-secondary btn-sm"
            onClick={() => void fetchSnapshot({ silent: false })}
          >
            重试
          </button>
        </p>
      )}

      {summary && (
        <div className="history-kpis">
          <div className="panel kpi-card">
            <div className="kpi-card-head">
              <small>本周期已核验完整 Token</small>
              <button
                type="button"
                className="kpi-reconcile-btn"
                onClick={() => setReconcileOpen(true)}
              >
                核对用量
              </button>
            </div>
            <strong
              tabIndex={summary.verified_tokens != null ? 0 : undefined}
              role={summary.verified_tokens != null ? "button" : undefined}
              title={
                summary.verified_tokens != null
                  ? `${exactTokens(summary.verified_tokens)}（点击或按回车复制精确值）`
                  : undefined
              }
              style={summary.verified_tokens != null ? { cursor: "pointer" } : undefined}
              onKeyDown={(e) => {
                if ((e.key === "Enter" || e.key === " ") && summary.verified_tokens != null) {
                  e.preventDefault();
                  void copyExactValue(summary.verified_tokens).then((ok) => {
                    if (ok) {
                      setCopiedTotal(true);
                      window.setTimeout(() => setCopiedTotal(false), 1500);
                    }
                  });
                }
              }}
              onClick={() => {
                if (summary.verified_tokens != null) {
                  void copyExactValue(summary.verified_tokens).then((ok) => {
                    if (ok) {
                      setCopiedTotal(true);
                      window.setTimeout(() => setCopiedTotal(false), 1500);
                    }
                  });
                }
              }}
              className={
                summary.verified_tokens == null && summary.incomplete_steps > 0
                  ? "metric-incomplete"
                  : undefined
              }
            >
              {primaryValueLabel(summary)}
            </strong>
            <span className="kpi-sub">
              {copiedTotal
                ? `已复制精确值：${summary.verified_tokens?.toLocaleString()}`
                : page.is_current && granularity !== "day"
                  ? "统计至本地今天（与下方明细同源）"
                  : "仅含已核验完整记录（按本地日历汇总）"}
            </span>
            {page?.comparison && (
              <span
                className="kpi-compare"
                title={`对比期：${page.comparison.previous_start} 至 ${page.comparison.previous_end}`}
              >
                {page.comparison.label}：
                {page.comparison.delta_tokens != null ? (
                  <>
                    {page.comparison.delta_tokens >= 0 ? "+" : "-"}
                    {formatCompact(Math.abs(page.comparison.delta_tokens))}
                    {page.comparison.change_pct != null &&
                      ` (${page.comparison.change_pct >= 0 ? "+" : ""}${page.comparison.change_pct.toFixed(1)}%)`}
                  </>
                ) : (
                  page.comparison.note ?? "—"
                )}
              </span>
            )}
          </div>

          <div className="panel kpi-card">
            <small>平台构成（保留各自单位）</small>
            {summary.providers.length > 0 ? (
              <div className="kpi-providers">
                {summary.providers.map((p) => (
                  <div className="kpi-prov-row" key={p.id}>
                    <span className="kpi-prov-name">
                      <i
                        className="chip-dot"
                        style={{ background: providerColor(p.id) }}
                      />
                      {p.name}
                    </span>
                    <span className="kpi-prov-val" title={exactTokens(p.verified_tokens)}>
                      {primaryValueLabel(p)}
                      {p.verified_steps > 0 && (
                        <small>{p.verified_steps.toLocaleString()} {p.unit}</small>
                      )}
                    </span>
                  </div>
                ))}
              </div>
            ) : (
              <span className="kpi-sub">本周期无记录</span>
            )}
          </div>

          <div className="panel kpi-card">
            <small>不完整与旧版补充口径</small>
            {summary.verified_steps === 0 &&
            summary.incomplete_steps === 0 &&
            summary.legacy_steps === 0 ? (
              <span className="kpi-sub">本周期无记录</span>
            ) : summary.incomplete_steps === 0 && summary.legacy_steps === 0 ? (
              <span className="kpi-sub kpi-ok">
                当前周期全部记录均已核验完整
              </span>
            ) : (
              <div className="kpi-caveats">
                {summary.incomplete_steps > 0 && (
                  <p>
                    不完整：{summary.incomplete_steps} 步（
                    {formatPartsText(summary.incomplete_known)}）
                  </p>
                )}
                {summary.legacy_steps > 0 && (
                  <p>
                    旧版未核验：{summary.legacy_steps} 条 ·{" "}
                    {tokenValue(summary.legacy_tokens)} Token
                  </p>
                )}
              </div>
            )}
          </div>
        </div>
      )}

      {subTab === "analytics" ? (
        <AnalyticsView
          provider={provider === "all" || provider === "enabled" ? null : provider}
          includeDisabled={provider === "all" || provider === "enabled" ? includeDisabled : true}
          rangeStart={page?.range_start ?? null}
          rangeEnd={page?.range_end ?? null}
          privacyMode={privacyMode}
          onJumpDate={(date) => {
            pushNavAnd(() => {
              setGranularity("day");
              setCustomStart(date);
              setCustomEnd(date);
              setOffset(0);
              setSubTab("trend");
            });
          }}
        />
      ) : subTab === "economics" ? (
        <EconomicsView
          provider={provider === "all" || provider === "enabled" ? null : provider}
          includeDisabled={provider === "all" || provider === "enabled" ? includeDisabled : true}
          rangeStart={page?.range_start ?? null}
          rangeEnd={page?.range_end ?? null}
          privacyMode={privacyMode}
          onBudgetMutated={onBudgetMutated}
        />
      ) : (
        <>
          {page && granularity !== "day" && (
            <section className="panel history-chart-panel">
              <div className="section-head">
                <div>
                  <h2>{formatChartTitle(page)}</h2>
                  <small>
                    图表、明细与上方合计来自同一次 SQLite 读取快照（点击柱条可逐级下钻）；
                    {detailGranularity === "month"
                      ? "按本地自然月汇总"
                      : "按本地 00:00 划分自然日"}
                  </small>
                </div>
                {loading && <span className="count-pill">查询中…</span>}
              </div>
              <TrendChart
                buckets={page.buckets}
                granularity={detailGranularity}
                onSelect={handleBucketDrill}
              />
            </section>
          )}

          {page && (
            <section className="panel history-table-panel">
              <div className="section-head">
                <div>
                  <h2>
                    {granularity === "day"
                      ? "当日明细"
                      : granularity === "year"
                        ? "逐月明细"
                        : "逐日明细"}
                  </h2>
                  <small>
                    {granularity === "day"
                      ? `展示 ${page.range_start} 单日记录`
                      : granularity === "year"
                        ? `共 ${page.buckets.length} 个自然月`
                        : `共 ${page.buckets.length} 个自然日`}
                  </small>
                </div>
                <div className="pager-actions">
                  {granularity === "day" && (
                    <button
                      type="button"
                      className="btn-secondary btn-sm"
                      onClick={() =>
                        pushNavAnd(() => {
                          setSubTab("analytics");
                        })
                      }
                    >
                      查看当日会话与高消耗 ›
                    </button>
                  )}
                  {granularity === "day" && loading && (
                    <span className="count-pill">查询中…</span>
                  )}
                  <span className="count-pill">共 {page.buckets.length} 条</span>
                </div>
              </div>
              <HistoryTable
                buckets={page.buckets}
                granularity={detailGranularity}
                onSelect={handleBucketDrill}
              />
            </section>
          )}
        </>
      )}
      <ReconcileModal
        open={reconcileOpen}
        provider={provider === "all" || provider === "enabled" ? null : provider}
        includeDisabled={provider === "all" || provider === "enabled" ? includeDisabled : true}
        rangeStart={page?.range_start ?? null}
        rangeEnd={page?.range_end ?? null}
        onClose={() => setReconcileOpen(false)}
      />
    </div>
  );
}
