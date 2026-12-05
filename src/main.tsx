import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent as ReactMouseEvent,
} from "react";
import { createRoot } from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { HistoryView, type TokenParts } from "./HistoryView";
import "./style.css";

type Agent = { id: string; name: string; status: string };
type Settings = { agents: Agent[]; enabled: string[]; confirmed: boolean };
type SourceStatus = "active" | "partial" | "waiting";
type Usage = {
  today: number | null;
  today_complete_steps: number;
  today_incomplete_steps: number;
  today_incomplete_known: TokenParts | null;
  today_legacy_steps: number;
  today_legacy_tokens: number | null;
  latest: number | null;
  latest_at: number | null;
  latest_at_ms: number | null;
  latest_incomplete: boolean;
  latest_parts: TokenParts | null;
  latest_legacy: boolean;
  latest_legacy_tokens: number | null;
  status: SourceStatus;
  unreadable_files?: number;
  warning?: string | null;
};
type WindowData = {
  pool: string;
  minutes: number | null;
  used: number;
  reset: number | null;
  label?: string | null;
  models?: string[];
  remaining_percent?: number | null;
  remaining_amount?: number | null;
  unit?: string | null;
  disabled?: boolean;
};
type CreditBalance = {
  amount: number;
  unit?: string | null;
};
type Quota = {
  provider?: string;
  account_id?: string | null;
  account: string;
  plan: string | null;
  windows: WindowData[];
  checked_at: number;
  source?: string;
  source_kind?: string;
  ai_credits?: CreditBalance | null;
};
type QuotaRefreshResult = {
  quota: Quota | null;
  fresh: boolean;
  message: string | null;
};
type BridgeInfo = {
  script_path: string;
  snapshot_path: string;
  settings_snippet: string;
  wrap_command: string;
};
type DailyActivityPoint = {
  date: string;
  month: number;
  weekday: number;
  is_today: boolean;
  is_future: boolean;
  tokens: number;
  verified_steps: number;
  incomplete_steps: number;
  legacy_steps: number;
};
type DashboardStats = {
  provider: string | null;
  tokens_1d: number | null;
  steps_1d: number;
  incomplete_steps_1d: number;
  legacy_steps_1d: number;
  tokens_30d: number | null;
  steps_30d: number;
  tokens_total: number | null;
  steps_total: number;
  incomplete_steps_total: number;
  legacy_steps_total: number;
  daily_30d: DailyActivityPoint[];
  heatmap: DailyActivityPoint[];
  heatmap_prior_tokens: number;
};
type QuotaState = {
  quota: Quota | null;
  fresh: boolean;
  busy: boolean;
  err: string;
  note: string;
  retryAt: number;
};

type ThemeMode = "dark" | "light" | "system";
type PageView = "dashboard" | "history" | "settings";
type ActivityMode = "daily" | "weekly" | "cumulative";
type UsageReadState = "loading" | "active" | "partial" | "waiting" | "error";
type PendingAction = "idle" | "initial" | "rescan" | "save";

const USAGE_PROVIDERS = new Set(["codex", "claude", "antigravity"]);
const QUOTA_PROVIDERS = new Set(["codex", "antigravity"]);
const supportsLocalUsage = (id: string) => USAGE_PROVIDERS.has(id);
const supportsQuota = (id: string) => QUOTA_PROVIDERS.has(id);

const SHORT_NAME: Record<string, string> = {
  codex: "Codex",
  antigravity: "Antigravity",
  claude: "Claude",
  deepseek: "DeepSeek",
  qwen: "Qwen",
  kimi: "Kimi",
  trae: "Trae",
  cursor: "Cursor",
  gemini: "Gemini",
};

const shortName = (agent: Agent) => SHORT_NAME[agent.id] ?? agent.name;

const statusText = (a: Agent) =>
  ({
    installed: "已检测到",
    data: "仅发现历史记录",
    history: "仅有本地历史",
    missing: "未检测到",
  })[a.status] ?? a.status;

const capability = (id: string) =>
  id === "codex"
    ? "本机 Token · 在线账号与模型限额"
    : id === "claude"
      ? "本机对话日志 Token · 离线统计"
      : id === "antigravity"
        ? "本机对话日志 Token · CLI statusLine / 官方设置限额"
        : "已发现平台 · 用量与限额来源待验证";

function formatCompactTokens(n: number | null | undefined): string {
  if (n == null || !Number.isFinite(n)) return "—";
  if (n >= 1_000_000_000) {
    const val = n / 1_000_000_000;
    return `${val >= 100 ? val.toFixed(0) : val.toFixed(1)}B`;
  }
  if (n >= 1_000_000) {
    const val = n / 1_000_000;
    return `${val >= 100 ? val.toFixed(0) : val.toFixed(1)}M`;
  }
  if (n >= 10_000) {
    const val = n / 1_000;
    return `${val >= 100 ? val.toFixed(0) : val.toFixed(1)}K`;
  }
  return Math.round(n).toLocaleString();
}

function formatClockHM(seconds: number): string {
  return new Date(seconds * 1000).toLocaleTimeString("zh-CN", {
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });
}

function formatDateTime(seconds: number): string {
  return new Date(seconds * 1000).toLocaleString("zh-CN", {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

function formatShortDate(isoDate: string): string {
  const parts = isoDate.split("-");
  if (parts.length !== 3) return isoDate;
  return `${Number(parts[1])}月${Number(parts[2])}日`;
}

function formatPercent(value: number): string {
  return Number.isInteger(value)
    ? value.toLocaleString()
    : Number(value.toFixed(1)).toLocaleString();
}

function formatPlanLabel(plan: string | null | undefined): string {
  if (!plan) return "";
  const trimmed = plan.trim();
  if (!trimmed) return "";
  if (trimmed.length <= 4) {
    return trimmed.charAt(0).toUpperCase() + trimmed.slice(1);
  }
  return trimmed
    .split(/[_\-\s]+/)
    .map((part) => (part ? part[0].toUpperCase() + part.slice(1) : ""))
    .join(" ");
}

function windowRemainingPercent(w: WindowData): number | null {
  if (w.remaining_percent != null && Number.isFinite(w.remaining_percent)) {
    return Math.max(0, Math.min(100, w.remaining_percent));
  }
  return null;
}

function formatKnownPoolTitle(pool: string): string | null {
  switch (pool.trim().toLowerCase()) {
    case "gemini-weekly":
      return "Gemini 每周额度";
    case "gemini-5h":
      return "Gemini 5小时额度";
    case "3p-weekly":
      return "第三方 每周额度";
    case "3p-5h":
      return "第三方 5小时额度";
    default:
      return null;
  }
}

function formatKnownPoolPill(pool: string): string | null {
  switch (pool.trim().toLowerCase()) {
    case "gemini-weekly":
      return "Gemini 周";
    case "gemini-5h":
      return "Gemini 5h";
    case "3p-weekly":
      return "3P 周";
    case "3p-5h":
      return "3P 5h";
    default:
      return null;
  }
}

function windowTitle(w: WindowData): string {
  if (w.label) return w.label;
  const known = formatKnownPoolTitle(w.pool);
  if (known) return known;
  if (w.minutes) {
    if (w.minutes === 10080) return "每周额度";
    if (w.minutes % 1440 === 0) return `${w.minutes / 1440}天额度`;
    if (w.minutes % 60 === 0) return `${w.minutes / 60}小时额度`;
    return `${w.minutes}分钟额度`;
  }
  const pool = w.pool?.trim();
  if (pool && pool.toLowerCase() !== "codex") return pool;
  return "额度窗口";
}

function windowPillTitle(w: WindowData): string {
  if (w.label) return w.label.length > 10 ? w.label.slice(0, 10) : w.label;
  const known = formatKnownPoolPill(w.pool);
  if (known) return known;
  if (w.minutes) {
    if (w.minutes === 10080) return "周额度";
    if (w.minutes % 1440 === 0) return `${w.minutes / 1440}天`;
    if (w.minutes % 60 === 0) return `${w.minutes / 60}h额度`;
    return `${w.minutes}m`;
  }
  const pool = w.pool?.trim();
  if (pool && pool.toLowerCase() !== "codex") return pool;
  return "额度";
}

function formatResetShort(seconds: number): string {
  if (seconds <= 0) return "即将重置";
  const d = Math.floor(seconds / 86400);
  const h = Math.floor(seconds / 3600) % 24;
  const m = Math.floor(seconds / 60) % 60;
  if (d > 0) return `${d}天 ${h}时重置`;
  if (h > 0) return `${h}时 ${m}分重置`;
  return `${Math.max(1, m)}分重置`;
}

function formatResetPill(seconds: number): string {
  if (seconds <= 0) return "即将重置";
  const d = Math.floor(seconds / 86400);
  const h = Math.floor(seconds / 3600) % 24;
  const m = Math.floor(seconds / 60) % 60;
  if (d > 0) return `${d}天重置`;
  if (h > 0) return `${h}时重置`;
  return `${Math.max(1, m)}分重置`;
}

function quotaTone(remaining: number): "healthy" | "warn" | "danger" {
  if (remaining <= 15) return "danger";
  if (remaining <= 35) return "warn";
  return "healthy";
}

function windowPriorityScore(w: WindowData): number {
  const rem = windowRemainingPercent(w);
  const idText = `${w.label ?? ""} ${w.pool ?? ""}`;
  let score = 0;
  if (!w.disabled) score += 1000;
  if (w.reset != null) score += 200;
  if (rem != null && rem < 100) score += 100;
  if (w.minutes === 10080 || /周|week/i.test(idText)) score += 50;
  if (/gemini|codex/i.test(idText)) score += 10;
  if (w.minutes) score += Math.min(20, Math.floor(w.minutes / 600));
  return score;
}

function pickDefaultWindowIndex(windows: WindowData[]): number {
  if (windows.length <= 1) return 0;
  let bestIdx = 0;
  let bestScore = -1;
  windows.forEach((w, idx) => {
    const score = windowPriorityScore(w);
    if (score > bestScore) {
      bestScore = score;
      bestIdx = idx;
    }
  });
  return bestIdx;
}

function formatParts(parts: TokenParts | null): string {
  if (!parts) return "";
  const items: string[] = [];
  if (parts.input != null) items.push(`输入 ${parts.input.toLocaleString()}`);
  if (parts.cache_read != null)
    items.push(`缓存 ${parts.cache_read.toLocaleString()}`);
  if (parts.output != null) items.push(`输出 ${parts.output.toLocaleString()}`);
  return items.join(" · ");
}

function BrandGlyph({ id }: { id: string }) {
  if (id === "codex") {
    return (
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" strokeLinejoin="round">
        <path d="M12 3.2c2.2 0 4 1.3 4.6 3.2 1.9.3 3.4 2 3.4 4.1 0 1.4-.7 2.7-1.8 3.5.3 1.9-.6 3.9-2.4 4.8-1.4.7-3 .6-4.3-.2-1.3.8-2.9.9-4.3.2-1.8-.9-2.7-2.9-2.4-4.8C3.7 13.2 3 11.9 3 10.5c0-2.1 1.5-3.8 3.4-4.1C7 4.5 8.8 3.2 11 3.2Z" />
        <path d="M9.4 9.6 12 8l2.6 1.6v3.2L12 14.4l-2.6-1.6Z" />
      </svg>
    );
  }
  if (id === "antigravity") {
    return (
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round">
        <path d="M12 4.2 5.4 19h2.9l1.4-3.3h4.6l1.4 3.3h2.9L12 4.2Z" />
        <path d="M9.6 12.6c1.5-.8 3.3-.8 4.8 0" />
      </svg>
    );
  }
  if (id === "claude") {
    return (
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round">
        <path d="M12 3.5v17M3.5 12h17M6 6l12 12M18 6 6 18" />
      </svg>
    );
  }
  if (id === "deepseek") {
    return (
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
        <path d="M4.5 13.5c1.2-3.7 4.5-6 8.3-6 2.8 0 5.3 1.4 6.7 3.7-1.4 3.4-4.4 5.5-8.1 5.5-2.8 0-5.2-1.2-6.9-3.2Z" />
        <circle cx="14.5" cy="11.2" r="1.1" fill="currentColor" stroke="none" />
      </svg>
    );
  }
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
      <rect x="4" y="5" width="16" height="14" rx="3" />
      <path d="m8.5 10 2.5 2-2.5 2M13 14h2.5" />
    </svg>
  );
}

function ProviderBadge({
  id,
  size = "md",
}: {
  id: string;
  size?: "xs" | "md" | "silver";
}) {
  return (
    <span
      className={`brand-badge-icon size-${size} brand-${id}`}
      aria-hidden="true"
    >
      <BrandGlyph id={id} />
    </span>
  );
}

function BackChevronIcon() {
  return (
    <svg className="icon-sm" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <polyline points="15 18 9 12 15 6" />
    </svg>
  );
}

function OverviewBarsIcon() {
  return (
    <svg className="icon-sm" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" aria-hidden="true">
      <line x1="4" y1="7" x2="15" y2="7" />
      <line x1="4" y1="12" x2="20" y2="12" />
      <line x1="4" y1="17" x2="11" y2="17" />
    </svg>
  );
}

function PinIcon({ active }: { active: boolean }) {
  return (
    <svg
      className="icon-sm"
      viewBox="0 0 24 24"
      fill={active ? "currentColor" : "none"}
      stroke="currentColor"
      strokeWidth="1.9"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M12 17v5" />
      <path d="M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16h14v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V6a1 1 0 0 1 1-1h.5V4h-9v1H8a1 1 0 0 1 1 1z" />
    </svg>
  );
}

function CollapseChevronIcon({ collapsed }: { collapsed?: boolean }) {
  return (
    <svg className="icon-sm" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      {collapsed ? (
        <polyline points="6 9 12 15 18 9" />
      ) : (
        <polyline points="18 15 12 9 6 15" />
      )}
    </svg>
  );
}

function RefreshIcon({ spinning }: { spinning?: boolean }) {
  return (
    <svg
      className={spinning ? "icon-sm spin" : "icon-sm"}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.9"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M21 12a9 9 0 1 1-2.64-6.36" />
      <polyline points="21 3 21 9 15 9" />
    </svg>
  );
}

function GearIcon() {
  return (
    <svg className="icon-sm" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <circle cx="12" cy="12" r="3" />
      <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 0 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 0 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 0 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 0 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
    </svg>
  );
}

function CloseIcon() {
  return (
    <svg className="icon-xs" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" aria-hidden="true">
      <line x1="18" y1="6" x2="6" y2="18" />
      <line x1="6" y1="6" x2="18" y2="18" />
    </svg>
  );
}

function intensityLevel(value: number, max: number): number {
  if (value <= 0 || max <= 0) return 0;
  const ratio = value / max;
  if (ratio >= 0.86) return 4;
  if (ratio >= 0.54) return 3;
  if (ratio >= 0.24) return 2;
  return 1;
}

function TrendBand({
  stats,
  todayOverride,
  todayLabel,
}: {
  stats: DashboardStats | null;
  todayOverride: number | null;
  todayLabel: string;
}) {
  const [hoveredIdx, setHoveredIdx] = useState<number | null>(null);
  const points = stats?.daily_30d ?? [];
  const maxVal = useMemo(
    () => Math.max(0, ...points.map((p) => p.tokens)),
    [points],
  );
  const hovered = hoveredIdx != null ? points[hoveredIdx] ?? null : null;
  const todayTokens = todayOverride ?? stats?.tokens_1d ?? null;

  return (
    <section className="obs-section trend-band" aria-label="近 30 天 Token 趋势">
      <div className="trend-stat-left">
        <span className="section-label">Token 趋势</span>
        <strong
          className="trend-big-val"
          title={
            hovered
              ? `${hovered.date}: ${hovered.tokens.toLocaleString()} Tokens`
              : stats?.tokens_30d != null
                ? `${stats.tokens_30d.toLocaleString()} Tokens`
                : undefined
          }
        >
          {hovered
            ? formatCompactTokens(hovered.tokens)
            : formatCompactTokens(stats?.tokens_30d)}
        </strong>
        <span className="section-sub">
          {hovered ? formatShortDate(hovered.date) : "近 30 天"}
        </span>
      </div>

      <div
        className="trend-bars"
        role="img"
        aria-label="近 30 天每日 Token 柱状图"
        onMouseLeave={() => setHoveredIdx(null)}
      >
        {(points.length > 0
          ? points
          : Array.from({ length: 30 }, (_, i) => ({
              date: String(i),
              month: 0,
              weekday: 0,
              is_today: false,
              is_future: false,
              tokens: 0,
              verified_steps: 0,
              incomplete_steps: 0,
              legacy_steps: 0,
            }))
        ).map((pt, i) => {
          const pct =
            maxVal > 0 && pt.tokens > 0
              ? Math.max(8, Math.round((pt.tokens / maxVal) * 100))
              : 5;
          const level = intensityLevel(pt.tokens, maxVal);
          return (
            <div
              key={pt.date}
              className={
                hoveredIdx === i ? "trend-bar-col hovered" : "trend-bar-col"
              }
              onMouseEnter={() => setHoveredIdx(i)}
              title={
                pt.month > 0
                  ? `${pt.date} · ${pt.tokens.toLocaleString()} Tokens`
                  : undefined
              }
            >
              <span
                className={`trend-bar bar-lvl-${level}`}
                style={{ height: `${pct}%` }}
              />
            </div>
          );
        })}
      </div>

      <div className="trend-stat-right">
        <span className="section-label">近 1 天</span>
        <strong
          className="trend-big-val"
          title={
            todayTokens != null
              ? `${todayTokens.toLocaleString()} Tokens`
              : undefined
          }
        >
          {formatCompactTokens(todayTokens)}
        </strong>
        <span className="section-sub">{todayLabel}</span>
      </div>
    </section>
  );
}

function ActivityHeatmap({
  stats,
  mode,
  onModeChange,
}: {
  stats: DashboardStats | null;
  mode: ActivityMode;
  onModeChange: (m: ActivityMode) => void;
}) {
  const [hoverInfo, setHoverInfo] = useState<string>("");

  const weeks = useMemo(() => {
    const raw = stats?.heatmap ?? [];
    const cols: DailyActivityPoint[][] = [];
    for (let i = 0; i < raw.length; i += 7) {
      cols.push(raw.slice(i, i + 7));
    }
    return cols;
  }, [stats]);

  const maxDay = useMemo(
    () =>
      Math.max(
        0,
        ...(stats?.heatmap ?? []).filter((d) => !d.is_future).map((d) => d.tokens),
      ),
    [stats],
  );

  const weekTotals = useMemo(
    () =>
      weeks.map((col) =>
        col.reduce((sum, d) => sum + (d.is_future ? 0 : d.tokens), 0),
      ),
    [weeks],
  );
  const maxWeek = useMemo(() => Math.max(0, ...weekTotals), [weekTotals]);

  const cumulativeSeries = useMemo(() => {
    let running = stats?.heatmap_prior_tokens ?? 0;
    return weeks.map((col) => {
      const activeDays = col.filter((d) => !d.is_future);
      for (const d of activeDays) running += d.tokens;
      const start = col[0]?.date ?? "";
      const end = activeDays[activeDays.length - 1]?.date ?? col[col.length - 1]?.date ?? "";
      return { start, end, total: running };
    });
  }, [stats, weeks]);

  const monthMarkers = useMemo(() => {
    const labels: { col: number; label: string }[] = [];
    let lastMonth = -1;
    weeks.forEach((col, idx) => {
      const rep = col.find((d) => !d.is_future) ?? col[0];
      if (!rep) return;
      if (rep.month !== lastMonth) {
        if (labels.length === 0 || idx - labels[labels.length - 1].col >= 2) {
          labels.push({ col: idx, label: `${rep.month}月` });
        }
        lastMonth = rep.month;
      }
    });
    return labels;
  }, [weeks]);

  return (
    <section className="obs-section activity-section" aria-label="Token 活动">
      <div className="activity-header">
        <div className="activity-title-group">
          <span className="section-heading">Token 活动</span>
          {hoverInfo && <span className="activity-hover-pill">{hoverInfo}</span>}
        </div>
        <div className="activity-tabs" role="tablist" aria-label="活动模式">
          {(
            [
              ["daily", "每天"],
              ["weekly", "每周"],
              ["cumulative", "累计"],
            ] as const
          ).map(([id, label]) => (
            <button
              key={id}
              type="button"
              role="tab"
              aria-selected={mode === id}
              className={mode === id ? "act-tab active" : "act-tab"}
              onClick={() => {
                onModeChange(id);
                setHoverInfo("");
              }}
            >
              {label}
            </button>
          ))}
        </div>
      </div>

      {mode === "cumulative" ? (
        <div
          className="cumulative-wrap"
          onMouseLeave={() => setHoverInfo("")}
        >
          {(() => {
            const n = cumulativeSeries.length;
            const maxCum = Math.max(
              1,
              ...cumulativeSeries.map((c) => c.total),
            );
            const minCum =
              n > 0 ? Math.min(...cumulativeSeries.map((c) => c.total)) : 0;
            const span = Math.max(1, maxCum - minCum);
            const w = 560;
            const h = 94;
            const padY = 8;
            const pts = cumulativeSeries.map((c, idx) => {
              const x = n <= 1 ? 0 : (idx / (n - 1)) * w;
              const y =
                maxCum === 0
                  ? h - padY
                  : h - padY - ((c.total - minCum) / span) * (h - padY * 2);
              return { x, y, ...c };
            });
            const linePath = pts
              .map((p, i) => `${i === 0 ? "M" : "L"}${p.x.toFixed(1)},${p.y.toFixed(1)}`)
              .join(" ");
            const areaPath =
              pts.length > 0
                ? `${linePath} L${w},${h} L0,${h} Z`
                : "";
            return (
              <svg
                className="cumulative-svg"
                viewBox={`0 0 ${w} ${h}`}
                preserveAspectRatio="none"
                role="img"
                aria-label="累计 Token 增长趋势"
              >
                <defs>
                  <linearGradient id="cumGrad" x1="0" y1="0" x2="0" y2="1">
                    <stop offset="0%" stopColor="rgba(255,255,255,0.28)" />
                    <stop offset="100%" stopColor="rgba(255,255,255,0.01)" />
                  </linearGradient>
                </defs>
                {areaPath && <path d={areaPath} fill="url(#cumGrad)" />}
                {linePath && (
                  <path
                    d={linePath}
                    fill="none"
                    stroke="rgba(255,255,255,0.88)"
                    strokeWidth="2"
                  />
                )}
                {pts.map((p, idx) => (
                  <rect
                    key={p.start || idx}
                    x={Math.max(0, p.x - w / Math.max(n, 1) / 2)}
                    y={0}
                    width={w / Math.max(n, 1)}
                    height={h}
                    fill="transparent"
                    onMouseEnter={() =>
                      setHoverInfo(
                        `截至 ${formatShortDate(p.end)} · 累计 ${formatCompactTokens(p.total)}`,
                      )
                    }
                  />
                ))}
              </svg>
            );
          })()}
        </div>
      ) : (
        <div
          className="heatmap-grid-outer"
          onMouseLeave={() => setHoverInfo("")}
        >
          <div
            className="heatmap-grid"
            style={{
              gridTemplateColumns: `repeat(${Math.max(weeks.length, 32)}, minmax(0, 1fr))`,
            }}
          >
            {weeks.map((col, colIdx) => {
              const weekTotal = weekTotals[colIdx] ?? 0;
              const weekLvl = intensityLevel(weekTotal, maxWeek);
              const weekStart = col[0]?.date ?? "";
              const weekEnd =
                col.filter((d) => !d.is_future).slice(-1)[0]?.date ??
                col[col.length - 1]?.date ??
                "";
              return (
                <div
                  className={
                    colIdx < 3 ? `hm-col hm-fade-${colIdx}` : "hm-col"
                  }
                  key={weekStart || colIdx}
                >
                  {col.map((day) => {
                    const lvl = day.is_future
                      ? -1
                      : mode === "weekly"
                        ? weekLvl
                        : intensityLevel(day.tokens, maxDay);
                    return (
                      <span
                        key={day.date}
                        className={
                          lvl < 0
                            ? "hm-cell hm-future"
                            : `hm-cell hm-lvl-${lvl}${day.is_today ? " hm-today" : ""}`
                        }
                        onMouseEnter={() => {
                          if (day.is_future) return;
                          if (mode === "weekly") {
                            setHoverInfo(
                              `${formatShortDate(weekStart)}–${formatShortDate(weekEnd)} · ${weekTotal.toLocaleString()} Tokens`,
                            );
                          } else {
                            setHoverInfo(
                              `${formatShortDate(day.date)} · ${day.tokens.toLocaleString()} Tokens`,
                            );
                          }
                        }}
                      />
                    );
                  })}
                </div>
              );
            })}
          </div>
        </div>
      )}

      {weeks.length > 0 && (
        <div className="hm-months" aria-hidden="true">
          {monthMarkers.map((m) => (
            <span
              key={`${m.col}-${m.label}`}
              style={{ left: `${(m.col / weeks.length) * 100}%` }}
            >
              {m.label}
            </span>
          ))}
        </div>
      )}
    </section>
  );
}

function App() {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [pageView, setPageView] = useState<PageView>("dashboard");
  const [activeTab, setActiveTab] = useState<string>("overview");
  const [hasInitializedTab, setHasInitializedTab] = useState(false);
  const [activityMode, setActivityMode] = useState<ActivityMode>("daily");
  const [selectedWindowByProvider, setSelectedWindowByProvider] = useState<
    Record<string, number>
  >({});

  const [pinned, setPinned] = useState(false);
  const [compact, setCompact] = useState(false);
  const [theme, setTheme] = useState<ThemeMode>(() => {
    const saved = window.localStorage.getItem("agent-use-theme");
    return saved === "light" || saved === "system" ? saved : "dark";
  });

  const [draft, setDraft] = useState<string[]>([]);
  const [pending, setPending] = useState<PendingAction>("idle");
  const [error, setError] = useState("");
  const [newIds, setNewIds] = useState<string[]>([]);
  const [enablingId, setEnablingId] = useState<string | null>(null);
  const [historyProvider, setHistoryProvider] = useState<string | null>(null);

  // Live collector maps (kept alive across tab switches & compact mode!)
  const [usageMap, setUsageMap] = useState<Record<string, Usage>>({});
  const [usageErrMap, setUsageErrMap] = useState<Record<string, string>>({});
  const [usageStates, setUsageStates] = useState<Record<string, UsageReadState>>({});
  const [quotaMap, setQuotaMap] = useState<Record<string, QuotaState>>({});
  const [stats, setStats] = useState<DashboardStats | null>(null);
  const [bridgeInfo, setBridgeInfo] = useState<BridgeInfo | null>(null);
  const [copiedKey, setCopiedKey] = useState("");
  const [lastUpdatedSec, setLastUpdatedSec] = useState<number>(() =>
    Math.floor(Date.now() / 1000),
  );
  const [now, setNow] = useState(() => Math.floor(Date.now() / 1000));

  const quotaInFlightRef = useRef<Record<string, boolean>>({});
  const copyTimerRef = useRef(0);
  const lastUsageSigRef = useRef("");

  const busy = pending !== "idle";
  const rescanning = pending === "rescan";
  const saving = pending === "save";

  useEffect(() => {
    if (theme === "system") {
      document.documentElement.removeAttribute("data-theme");
      window.localStorage.setItem("agent-use-theme", "system");
    } else {
      document.documentElement.setAttribute("data-theme", theme);
      window.localStorage.setItem("agent-use-theme", theme);
    }
  }, [theme]);

  useEffect(() => {
    const tick = window.setInterval(
      () => setNow(Math.floor(Date.now() / 1000)),
      1000,
    );
    return () => {
      window.clearInterval(tick);
      window.clearTimeout(copyTimerRef.current);
    };
  }, []);

  const loadSettings = useCallback(
    async (rescan: boolean) => {
      setPending(rescan ? "rescan" : "initial");
      setError("");
      try {
        const next = await invoke<Settings>("load_settings", { rescan });
        if (rescan && settings) {
          setNewIds(
            next.agents
              .filter(
                (a) =>
                  a.status !== "missing" &&
                  !settings.agents.some(
                    (old) => old.id === a.id && old.status !== "missing",
                  ),
              )
              .map((a) => a.id),
          );
        }
        setSettings(next);
        if (!rescan || pageView !== "settings") setDraft(next.enabled);
        if (!next.confirmed) setPageView("settings");
      } catch (e) {
        setError(String(e));
      } finally {
        setPending("idle");
      }
    },
    [pageView, settings],
  );

  useEffect(() => {
    void loadSettings(false);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const found = useMemo(
    () =>
      settings?.agents.filter(
        (a) => a.status !== "missing" || settings.enabled.includes(a.id),
      ) ?? [],
    [settings],
  );

  const orderedTabs = useMemo(() => {
    const enabledSet = new Set(settings?.enabled ?? []);
    return [...found].sort((a, b) => {
      const rank = (x: Agent) => {
        const en = enabledSet.has(x.id);
        if (en && x.status === "installed" && supportsQuota(x.id)) return 0;
        if (en && x.status === "installed") return 1;
        if (en) return 2;
        if (x.status === "installed") return 3;
        if (x.status === "data") return 4;
        return 5;
      };
      return rank(a) - rank(b);
    });
  }, [found, settings]);

  // Default to the first enabled installed platform (e.g. Codex) on launch, matching mockup.
  useEffect(() => {
    if (!settings?.confirmed || hasInitializedTab) return;
    const firstEnabled = orderedTabs.find((a) =>
      settings.enabled.includes(a.id),
    );
    if (firstEnabled) {
      setActiveTab(firstEnabled.id);
    } else {
      setActiveTab("overview");
    }
    setHasInitializedTab(true);
  }, [settings, orderedTabs, hasInitializedTab]);

  // Keep activeTab valid if an agent disappears after rescan.
  useEffect(() => {
    if (
      activeTab !== "overview" &&
      orderedTabs.length > 0 &&
      !orderedTabs.some((a) => a.id === activeTab)
    ) {
      setActiveTab("overview");
    }
  }, [activeTab, orderedTabs]);

  const enabledKey = (settings?.enabled ?? []).join(",");
  const confirmed = settings?.confirmed ?? false;

  // Poll local usage for all enabled/history-backed platforms.
  const pollUsageAll = useCallback(async () => {
    if (!settings?.confirmed) return;
    const enabledSet = new Set(settings.enabled);
    const targets = found.filter((a) => supportsLocalUsage(a.id));

    await Promise.all(
      targets.map(async (agent) => {
        const isEnabled = enabledSet.has(agent.id);
        const isDbHistory = agent.status === "history";
        const hasSavedHistory = agent.status === "data" || isDbHistory;
        if (!isEnabled || isDbHistory) {
          if (hasSavedHistory) {
            try {
              const u = await invoke<Usage>("saved_usage", { id: agent.id });
              setUsageMap((prev) => ({ ...prev, [agent.id]: u }));
              setUsageErrMap((prev) => {
                if (!prev[agent.id]) return prev;
                const next = { ...prev };
                delete next[agent.id];
                return next;
              });
            } catch (e) {
              setUsageErrMap((prev) => ({ ...prev, [agent.id]: String(e) }));
            }
          }
          return;
        }
        try {
          const u = await invoke<Usage>("local_usage", { id: agent.id });
          setUsageMap((prev) => ({ ...prev, [agent.id]: u }));
          setUsageErrMap((prev) => {
            if (!prev[agent.id]) return prev;
            const next = { ...prev };
            delete next[agent.id];
            return next;
          });
          setUsageStates((prev) => ({
            ...prev,
            [agent.id]:
              u.status === "active"
                ? "active"
                : u.status === "partial"
                  ? "partial"
                  : "waiting",
          }));
        } catch (e) {
          setUsageErrMap((prev) => ({ ...prev, [agent.id]: String(e) }));
          setUsageStates((prev) => ({ ...prev, [agent.id]: "error" }));
        }
      }),
    );
  }, [settings, found]);

  useEffect(() => {
    if (!confirmed) return;
    let active = true;
    let timer = 0;
    const run = async () => {
      if (!active) return;
      await pollUsageAll();
      if (active) timer = window.setTimeout(run, 1000);
    };
    const onVisible = () => {
      if (document.visibilityState === "visible") void pollUsageAll();
    };
    window.addEventListener("focus", onVisible);
    document.addEventListener("visibilitychange", onVisible);
    void run();
    return () => {
      active = false;
      window.clearTimeout(timer);
      window.removeEventListener("focus", onVisible);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [confirmed, enabledKey, pollUsageAll]);

  const refreshProviderQuota = useCallback(async (id: string) => {
    if (!supportsQuota(id)) return;
    if (quotaInFlightRef.current[id]) return;
    quotaInFlightRef.current[id] = true;
    setQuotaMap((prev) => ({
      ...prev,
      [id]: {
        quota: prev[id]?.quota ?? null,
        fresh: prev[id]?.fresh ?? false,
        busy: true,
        err: "",
        note: prev[id]?.note ?? "",
        retryAt: prev[id]?.retryAt ?? 0,
      },
    }));
    try {
      const res = await invoke<QuotaRefreshResult>("refresh_provider_quota", {
        id,
      });
      setQuotaMap((prev) => ({
        ...prev,
        [id]: {
          quota: res.quota,
          fresh: res.fresh,
          busy: false,
          err: "",
          note: res.message ?? "",
          retryAt: 0,
        },
      }));
      setLastUpdatedSec(Math.floor(Date.now() / 1000));
    } catch (err) {
      const msg = String(err);
      const retryAt = msg.includes("限流") ? Date.now() + 300000 : 0;
      setQuotaMap((prev) => ({
        ...prev,
        [id]: {
          quota: prev[id]?.quota ?? null,
          fresh: false,
          busy: false,
          err: msg,
          note: prev[id]?.note ?? "",
          retryAt,
        },
      }));
    } finally {
      quotaInFlightRef.current[id] = false;
    }
  }, []);

  // Load cached quotas and poll enabled quota providers (Codex 5m, Antigravity 30s).
  useEffect(() => {
    if (!confirmed || !settings) return;
    const enabledQuotaAgents = found.filter(
      (a) =>
        settings.enabled.includes(a.id) &&
        a.status !== "history" &&
        supportsQuota(a.id),
    );
    const timers: number[] = [];
    for (const agent of enabledQuotaAgents) {
      void invoke<Quota | null>("last_provider_quota", { id: agent.id })
        .then((cached) => {
          setQuotaMap((prev) => ({
            ...prev,
            [agent.id]: {
              quota: cached,
              fresh: false,
              busy: prev[agent.id]?.busy ?? false,
              err: "",
              note: prev[agent.id]?.note ?? "",
              retryAt: prev[agent.id]?.retryAt ?? 0,
            },
          }));
        })
        .catch(() => {})
        .finally(() => {
          void refreshProviderQuota(agent.id);
        });
      const interval = agent.id === "codex" ? 300000 : 30000;
      timers.push(
        window.setInterval(() => {
          void refreshProviderQuota(agent.id);
        }, interval),
      );
    }
    return () => {
      timers.forEach((t) => window.clearInterval(t));
    };
  }, [confirmed, enabledKey, found, settings, refreshProviderQuota]);

  // Antigravity bridge info
  useEffect(() => {
    if (!settings) return;
    const hasAg = found.some((a) => a.id === "antigravity");
    if (!hasAg) {
      setBridgeInfo(null);
      return;
    }
    let active = true;
    void invoke<BridgeInfo>("antigravity_bridge_info")
      .then((info) => {
        if (active) setBridgeInfo(info);
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  }, [settings, found]);

  // Dashboard stats query for current tab (overview => null, provider => id).
  const fetchDashboardStats = useCallback(async () => {
    if (!confirmed) return;
    const providerArg = activeTab === "overview" ? null : activeTab;
    try {
      const data = await invoke<DashboardStats>("dashboard_stats", {
        provider: providerArg,
      });
      setStats(data);
    } catch {
      // Non-fatal; keep previous stats
    }
  }, [confirmed, activeTab]);

  useEffect(() => {
    void fetchDashboardStats();
  }, [fetchDashboardStats]);

  // Re-fetch dashboard stats whenever live usage numbers change!
  const usageSig = useMemo(
    () =>
      Object.entries(usageMap)
        .map(([k, v]) => `${k}:${v.today ?? "n"}:${v.latest_at ?? 0}`)
        .sort()
        .join("|"),
    [usageMap],
  );

  useEffect(() => {
    if (usageSig !== lastUsageSigRef.current) {
      lastUsageSigRef.current = usageSig;
      setLastUpdatedSec(Math.floor(Date.now() / 1000));
      void fetchDashboardStats();
    }
  }, [usageSig, fetchDashboardStats]);

  const handleManualRefresh = useCallback(async () => {
    await pollUsageAll();
    if (activeTab === "overview") {
      const enabledQuotaIds = (settings?.enabled ?? []).filter((id) =>
        supportsQuota(id),
      );
      await Promise.all(enabledQuotaIds.map((id) => refreshProviderQuota(id)));
    } else if (
      supportsQuota(activeTab) &&
      settings?.enabled.includes(activeTab)
    ) {
      await refreshProviderQuota(activeTab);
    }
    await fetchDashboardStats();
    setLastUpdatedSec(Math.floor(Date.now() / 1000));
  }, [
    activeTab,
    fetchDashboardStats,
    pollUsageAll,
    refreshProviderQuota,
    settings,
  ]);

  const copyBridgeText = useCallback(async (key: string, text: string) => {
    try {
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(text);
      } else {
        const el = document.createElement("textarea");
        el.value = text;
        el.style.position = "fixed";
        el.style.opacity = "0";
        document.body.appendChild(el);
        el.select();
        document.execCommand("copy");
        document.body.removeChild(el);
      }
      setCopiedKey(key);
      window.clearTimeout(copyTimerRef.current);
      copyTimerRef.current = window.setTimeout(() => setCopiedKey(""), 1800);
    } catch {
      // Ignore clipboard denial
    }
  }, []);

  async function saveSelection() {
    setPending("save");
    setError("");
    try {
      const next = await invoke<Settings>("save_selection", { ids: draft });
      setSettings(next);
      setPageView("dashboard");
      setNewIds([]);
    } catch (e) {
      setError(String(e));
    } finally {
      setPending("idle");
    }
  }

  async function enableProvider(id: string) {
    if (!settings) return;
    setEnablingId(id);
    setError("");
    try {
      const nextIds = settings.enabled.includes(id)
        ? settings.enabled
        : [...settings.enabled, id];
      const next = await invoke<Settings>("save_selection", { ids: nextIds });
      setSettings(next);
      setDraft(next.enabled);
    } catch (e) {
      setError(String(e));
    } finally {
      setEnablingId(null);
    }
  }

  const togglePin = useCallback(async () => {
    const next = !pinned;
    setPinned(next);
    try {
      await invoke("set_always_on_top", { pinned: next });
    } catch {
      // Browser/mock mode ignores native window command
    }
  }, [pinned]);

  const toggleCompact = useCallback(async () => {
    const next = !compact;
    setCompact(next);
    try {
      await invoke("set_compact_mode", { compact: next });
    } catch {
      // Browser/mock mode ignores native window command
    }
  }, [compact]);

  const handleDragMouseDown = useCallback(
    (e: ReactMouseEvent<HTMLElement>) => {
      if (e.button !== 0) return;
      const target = e.target as HTMLElement | null;
      if (target?.closest("button, a, input, summary, details, [role='tab']")) {
        return;
      }
      void invoke("start_window_drag").catch(() => {});
    },
    [],
  );

  const handleCloseWindow = useCallback(() => {
    void invoke("close_window").catch(() => {});
  }, []);

  const enabledSet = useMemo(
    () => new Set(settings?.enabled ?? []),
    [settings],
  );
  const chosen = useMemo(
    () => found.filter((a) => enabledSet.has(a.id)),
    [found, enabledSet],
  );
  const missing = useMemo(
    () => settings?.agents.filter((a) => !found.includes(a)) ?? [],
    [settings, found],
  );

  // Pick headline provider/window for the collapsed mini pill!
  const pillTargetAgent = useMemo(() => {
    if (activeTab !== "overview") {
      const foundTab = orderedTabs.find((a) => a.id === activeTab);
      if (foundTab) return foundTab;
    }
    return (
      orderedTabs.find((a) => quotaMap[a.id]?.quota?.windows?.length) ??
      chosen[0] ??
      orderedTabs[0] ??
      null
    );
  }, [activeTab, orderedTabs, quotaMap, chosen]);

  const pillSummary = useMemo(() => {
    if (!pillTargetAgent) {
      return {
        tone: "healthy" as const,
        label: "Agent Use",
        value: "就绪",
        sub: "",
      };
    }
    const q = quotaMap[pillTargetAgent.id]?.quota;
    if (q && q.windows.length > 0) {
      const idx =
        selectedWindowByProvider[pillTargetAgent.id] ??
        pickDefaultWindowIndex(q.windows);
      const win = q.windows[idx] ?? q.windows[0];
      const rem = windowRemainingPercent(win);
      return {
        tone: rem != null ? quotaTone(rem) : ("healthy" as const),
        label: windowPillTitle(win),
        value: rem != null ? `${formatPercent(rem)}%` : "—",
        sub: win.reset != null ? formatResetPill(win.reset - now) : shortName(pillTargetAgent),
      };
    }
    const u = usageMap[pillTargetAgent.id];
    return {
      tone: "healthy" as const,
      label: shortName(pillTargetAgent),
      value: formatCompactTokens(u?.today),
      sub: "今日 Token",
    };
  }, [pillTargetAgent, quotaMap, selectedWindowByProvider, usageMap, now]);

  // Compact Mini Floating Pill Mode (matching bottom capsule in mockup!)
  if (compact) {
    return (
      <div className="compact-stage">
        <div
          className="mini-pill"
          onMouseDown={handleDragMouseDown}
          onDoubleClick={() => void toggleCompact()}
          role="region"
          aria-label="迷你额度状态条"
        >
          <span className={`mini-ring tone-${pillSummary.tone}`} aria-hidden="true" />
          <span className="mini-label">{pillSummary.label}</span>
          <strong className="mini-value">{pillSummary.value}</strong>
          {pillSummary.sub && <span className="mini-sub">{pillSummary.sub}</span>}
          <button
            type="button"
            className="mini-expand-btn"
            onClick={() => void toggleCompact()}
            title="展开主面板"
            aria-label="展开主面板"
          >
            <CollapseChevronIcon collapsed />
          </button>
        </div>
      </div>
    );
  }

  const activeAgent =
    activeTab === "overview"
      ? null
      : orderedTabs.find((a) => a.id === activeTab) ?? null;

  const activeQuotaState = activeAgent ? quotaMap[activeAgent.id] : undefined;
  const activeUsage = activeAgent ? usageMap[activeAgent.id] : undefined;
  const activeUsageErr = activeAgent ? usageErrMap[activeAgent.id] ?? "" : "";
  const activeEnabled = activeAgent ? enabledSet.has(activeAgent.id) : false;

  const anyQuotaBusy =
    activeTab === "overview"
      ? Object.values(quotaMap).some((q) => q.busy)
      : Boolean(activeQuotaState?.busy);

  // Compute live footer status
  const usageChosen = chosen.filter((a) => supportsLocalUsage(a.id));
  const hasErrorState = usageChosen.some((a) => usageStates[a.id] === "error");
  const hasPartialState = usageChosen.some(
    (a) => usageStates[a.id] === "partial",
  );
  const hasActiveState = usageChosen.some((a) => usageStates[a.id] === "active");

  const overviewTodaySum = useMemo(() => {
    let sum = 0;
    let hasAny = false;
    for (const a of found) {
      const t = usageMap[a.id]?.today;
      if (t != null) {
        sum += t;
        hasAny = true;
      }
    }
    return hasAny ? sum : stats?.tokens_1d ?? null;
  }, [found, usageMap, stats]);

  const footerTimeSec = useMemo(() => {
    const candidates: number[] = [lastUpdatedSec];
    if (activeAgent) {
      const q = quotaMap[activeAgent.id]?.quota;
      if (q?.checked_at) candidates.push(q.checked_at);
      const u = usageMap[activeAgent.id];
      if (u?.latest_at) candidates.push(u.latest_at);
    }
    return Math.max(...candidates);
  }, [activeAgent, quotaMap, usageMap, lastUpdatedSec]);

  return (
    <div className="viewport-stage">
      <div className="obsidian-card" data-view={pageView}>
        {/* Top Chrome / Titlebar (Draggable) */}
        <header className="card-topbar" onMouseDown={handleDragMouseDown}>
          <div className="topbar-left">
            {pageView === "dashboard" ? (
              <button
                type="button"
                className="pill-nav-btn"
                disabled={!settings || busy}
                onClick={() => {
                  setHistoryProvider(
                    activeTab === "overview" ? null : activeTab,
                  );
                  setPageView("history");
                  setError("");
                }}
              >
                <BackChevronIcon />
                <span>历史明细</span>
              </button>
            ) : (
              <button
                type="button"
                className="pill-nav-btn"
                disabled={!settings?.confirmed || busy}
                onClick={() => {
                  setPageView("dashboard");
                  setError("");
                }}
              >
                <BackChevronIcon />
                <span>返回统计</span>
              </button>
            )}
            <span className="topbar-title">
              {pageView === "history"
                ? "历史用量"
                : pageView === "settings"
                  ? "平台与设置"
                  : "用量统计"}
            </span>
          </div>

          <div className="topbar-right">
            <button
              type="button"
              className={pinned ? "circle-btn active" : "circle-btn"}
              onClick={() => void togglePin()}
              title={pinned ? "取消窗口置顶" : "窗口置顶"}
              aria-label={pinned ? "取消窗口置顶" : "窗口置顶"}
              aria-pressed={pinned}
            >
              <PinIcon active={pinned} />
            </button>
            <button
              type="button"
              className="circle-btn"
              onClick={() => void toggleCompact()}
              title="收起为迷你状态条"
              aria-label="收起为迷你状态条"
            >
              <CollapseChevronIcon />
            </button>
            <button
              type="button"
              className="circle-btn circle-btn-close"
              onClick={handleCloseWindow}
              title="关闭窗口"
              aria-label="关闭窗口"
            >
              <CloseIcon />
            </button>
          </div>
        </header>

        {/* Row 2: Overview + Platform Selector Pills (shown on Dashboard) */}
        {pageView === "dashboard" && settings?.confirmed && (
          <nav className="provider-strip" aria-label="平台切换">
            <button
              type="button"
              className={
                activeTab === "overview" ? "tab-pill active" : "tab-pill"
              }
              onClick={() => setActiveTab("overview")}
            >
              <OverviewBarsIcon />
              <span>总览</span>
            </button>

            <div className="provider-pills-group">
              {orderedTabs.map((agent) => {
                const isSelected = activeTab === agent.id;
                const isEn = enabledSet.has(agent.id);
                return (
                  <button
                    key={agent.id}
                    type="button"
                    className={
                      isSelected
                        ? "tab-pill provider-tab active"
                        : isEn
                          ? "tab-pill provider-tab"
                          : "tab-pill provider-tab dim"
                    }
                    onClick={() => setActiveTab(agent.id)}
                  >
                    <ProviderBadge id={agent.id} size="xs" />
                    <span>{shortName(agent)}</span>
                  </button>
                );
              })}
            </div>
          </nav>
        )}

        {/* Main Scrollable Content */}
        <div className="card-scroll">
          {error && (
            <div role="alert" className="obs-alert">
              <span>{error}</span>
              {!settings && (
                <button
                  type="button"
                  className="mini-action-btn"
                  onClick={() => void loadSettings(false)}
                >
                  重试
                </button>
              )}
            </div>
          )}

          {!settings && !error && (
            <div className="obs-empty">正在载入本机平台…</div>
          )}

          {/* SETTINGS / PLATFORM MANAGEMENT VIEW */}
          {settings && pageView === "settings" && (
            <section className="settings-pane">
              <div className="pane-head">
                <div>
                  <h2>选择要监控的平台</h2>
                  <p className="sub-copy">
                    已发现{" "}
                    <strong>
                      {found.filter((a) => a.status !== "missing").length}
                    </strong>{" "}
                    个本机工具。新安装或移除后可重新扫描。
                  </p>
                </div>
                <button
                  type="button"
                  className="mini-action-btn"
                  disabled={busy}
                  onClick={() => void loadSettings(true)}
                >
                  <RefreshIcon spinning={rescanning} />
                  <span>{rescanning ? "扫描中…" : "重新扫描"}</span>
                </button>
              </div>

              <div className="settings-list">
                {found.map((a) => {
                  const checked = draft.includes(a.id);
                  const dbHistoryOnly = a.status === "history" && !checked;
                  return (
                    <label
                      className={
                        checked ? "settings-row selected" : "settings-row"
                      }
                      key={a.id}
                    >
                      <ProviderBadge id={a.id} size="md" />
                      <div className="settings-row-info">
                        <div className="settings-row-title">
                          <strong>{a.name}</strong>
                          {newIds.includes(a.id) && (
                            <span className="tag-pill tag-accent">新发现</span>
                          )}
                          <span className="tag-pill">{statusText(a)}</span>
                        </div>
                        <small>{capability(a.id)}</small>
                      </div>
                      {dbHistoryOnly ? (
                        <button
                          type="button"
                          className="mini-action-btn"
                          onClick={(e) => {
                            e.preventDefault();
                            setHistoryProvider(a.id);
                            setPageView("history");
                          }}
                        >
                          查看历史
                        </button>
                      ) : (
                        <span className="obs-switch">
                          <input
                            type="checkbox"
                            checked={checked}
                            onChange={(e) =>
                              setDraft(
                                e.target.checked
                                  ? [...draft, a.id]
                                  : draft.filter((id) => id !== a.id),
                              )
                            }
                          />
                          <span className="obs-switch-track" aria-hidden="true" />
                        </span>
                      )}
                    </label>
                  );
                })}
              </div>

              {missing.length > 0 && (
                <details className="obs-details">
                  <summary>未检测到的平台（{missing.length}）</summary>
                  <div className="missing-chips">
                    {missing.map((a) => (
                      <span className="tag-pill" key={a.id}>
                        {a.name}
                      </span>
                    ))}
                  </div>
                </details>
              )}

              {/* Appearance Selector */}
              <div className="settings-subblock">
                <span className="section-label">外观主题</span>
                <div className="activity-tabs" role="radiogroup" aria-label="外观主题">
                  {(
                    [
                      ["dark", "深色"],
                      ["light", "浅色"],
                      ["system", "跟随系统"],
                    ] as const
                  ).map(([mode, label]) => (
                    <button
                      key={mode}
                      type="button"
                      className={theme === mode ? "act-tab active" : "act-tab"}
                      onClick={() => setTheme(mode)}
                    >
                      {label}
                    </button>
                  ))}
                </div>
              </div>

              {/* Antigravity CLI StatusLine Bridge Config */}
              {bridgeInfo && (
                <details className="obs-details">
                  <summary>Antigravity CLI statusLine 桥接配置（内置脚本）</summary>
                  <div className="bridge-box">
                    <div className="bridge-btn-row">
                      <button
                        type="button"
                        className="mini-action-btn"
                        onClick={() =>
                          void copyBridgeText(
                            "settings",
                            bridgeInfo.settings_snippet,
                          )
                        }
                      >
                        {copiedKey === "settings"
                          ? "已复制配置"
                          : "复制 settings.json 配置"}
                      </button>
                      <button
                        type="button"
                        className="mini-action-btn"
                        onClick={() =>
                          void copyBridgeText("wrap", bridgeInfo.wrap_command)
                        }
                      >
                        {copiedKey === "wrap"
                          ? "已复制包装命令"
                          : "复制已有脚本包装命令"}
                      </button>
                    </div>
                    <pre className="bridge-pre">{bridgeInfo.settings_snippet}</pre>
                    <p className="bridge-note">
                      目标路径：<code>{bridgeInfo.snapshot_path}</code>
                      <br />
                      包装已有状态栏脚本：<code>{bridgeInfo.wrap_command}</code>
                    </p>
                  </div>
                </details>
              )}

              <div className="settings-save-row">
                <span className="sub-copy">已勾选 {draft.length} 个平台</span>
                <button
                  type="button"
                  className="primary-pill-btn"
                  disabled={busy}
                  onClick={() => void saveSelection()}
                >
                  {saving
                    ? "保存中…"
                    : settings.confirmed
                      ? "保存选择"
                      : "确认并进入看板"}
                </button>
              </div>
            </section>
          )}

          {/* FULL HISTORY DETAILS VIEW */}
          {settings && pageView === "history" && (
            <div className="history-embed">
              <HistoryView
                active={pageView === "history"}
                initialProvider={historyProvider}
              />
            </div>
          )}

          {/* MAIN OBSIDIAN DASHBOARD VIEW */}
          {settings?.confirmed && pageView === "dashboard" && (
            <>
              {orderedTabs.length === 0 ? (
                <div className="obs-empty">
                  <p>尚未发现本机 AI Agent 平台</p>
                  <button
                    type="button"
                    className="primary-pill-btn"
                    onClick={() => void loadSettings(true)}
                  >
                    重新扫描
                  </button>
                </div>
              ) : activeTab === "overview" ? (
                /* OVERVIEW TAB */
                <div className="dashboard-body">
                  <div className="provider-heading-row">
                    <div className="provider-heading">
                      <span className="overview-emblem" aria-hidden="true">
                        <OverviewBarsIcon />
                      </span>
                      <h1>全部平台总览</h1>
                    </div>
                    <span className="tag-pill">
                      已启用 {chosen.length} / 发现 {orderedTabs.length}
                    </span>
                  </div>

                  <div className="hero-grid">
                    <div className="hero-left">
                      <div className="overview-quota-list">
                        {orderedTabs.map((agent) => {
                          const isEn = enabledSet.has(agent.id);
                          const q = quotaMap[agent.id]?.quota;
                          const u = usageMap[agent.id];
                          const win = q?.windows?.length
                            ? q.windows[pickDefaultWindowIndex(q.windows)]
                            : null;
                          const rem = win ? windowRemainingPercent(win) : null;
                          const tone = rem != null ? quotaTone(rem) : "healthy";
                          return (
                            <button
                              type="button"
                              key={agent.id}
                              className="overview-prov-row"
                              onClick={() => setActiveTab(agent.id)}
                            >
                              <div className="overview-prov-top">
                                <span className="overview-prov-name">
                                  <ProviderBadge id={agent.id} size="xs" />
                                  <strong>{shortName(agent)}</strong>
                                  {!isEn && (
                                    <span className="tag-pill">未启用</span>
                                  )}
                                </span>
                                <span className="overview-prov-right">
                                  {rem != null ? (
                                    <>
                                      <b className={`tone-text-${tone}`}>
                                        {formatPercent(rem)}%
                                      </b>
                                      {win?.reset != null && (
                                        <small>
                                          {formatResetShort(win.reset - now)}
                                        </small>
                                      )}
                                    </>
                                  ) : (
                                    <small>
                                      今日 {formatCompactTokens(u?.today)}
                                    </small>
                                  )}
                                </span>
                              </div>
                              {rem != null && (
                                <div className="mini-progress-track">
                                  <div
                                    className={`mini-progress-fill tone-${tone}`}
                                    style={{ width: `${rem}%` }}
                                  />
                                </div>
                              )}
                            </button>
                          );
                        })}
                      </div>

                      <div className="token-kpi-row">
                        <div className="token-kpi">
                          <span className="section-label">近 1 天 Tokens</span>
                          <strong
                            title={
                              overviewTodaySum != null
                                ? `${overviewTodaySum.toLocaleString()} Tokens`
                                : undefined
                            }
                          >
                            {formatCompactTokens(overviewTodaySum)}
                          </strong>
                        </div>
                        <div className="token-kpi">
                          <span className="section-label">30 天 Tokens</span>
                          <strong
                            title={
                              stats?.tokens_30d != null
                                ? `${stats.tokens_30d.toLocaleString()} Tokens`
                                : undefined
                            }
                          >
                            {formatCompactTokens(stats?.tokens_30d)}
                          </strong>
                        </div>
                        <div className="token-kpi">
                          <span className="section-label">累计 Tokens</span>
                          <strong
                            title={
                              stats?.tokens_total != null
                                ? `${stats.tokens_total.toLocaleString()} Tokens`
                                : undefined
                            }
                          >
                            {formatCompactTokens(stats?.tokens_total)}
                          </strong>
                        </div>
                      </div>
                    </div>

                    <aside className="account-card">
                      <div>
                        <span className="section-label">工作区</span>
                        <div className="account-plan">本机监控</div>
                        <div className="account-email">
                          {hasErrorState
                            ? "部分日志读取异常"
                            : hasPartialState
                              ? "部分日志权限受限"
                              : hasActiveState
                                ? "本地实时增量监听中"
                                : "等待新的对话记录"}
                        </div>
                      </div>
                      <div className="account-mid-row">
                        <span className="section-label">今日步数</span>
                        <strong>
                          {stats ? stats.steps_1d.toLocaleString() : "—"}
                        </strong>
                      </div>
                      <div className="account-bottom-row">
                        <span className="silver-chip">
                          <OverviewBarsIcon />
                        </span>
                        <div className="account-reset-col">
                          <span className="section-label">累计步数</span>
                          <strong>
                            {stats
                              ? formatCompactTokens(stats.steps_total)
                              : "—"}
                          </strong>
                        </div>
                      </div>
                    </aside>
                  </div>

                  <TrendBand
                    stats={stats}
                    todayOverride={overviewTodaySum}
                    todayLabel="今日实测"
                  />
                  <ActivityHeatmap
                    stats={stats}
                    mode={activityMode}
                    onModeChange={setActivityMode}
                  />
                </div>
              ) : activeAgent ? (
                /* SINGLE PROVIDER TAB (Exact Reference Mockup Structure) */
                (() => {
                  const q = activeQuotaState?.quota ?? null;
                  const windows = q?.windows ?? [];
                  const winIdx =
                    selectedWindowByProvider[activeAgent.id] ??
                    pickDefaultWindowIndex(windows);
                  const activeWin = windows[winIdx] ?? windows[0] ?? null;
                  const remPct = activeWin
                    ? windowRemainingPercent(activeWin)
                    : null;
                  const usedPct =
                    remPct != null ? Math.max(0, Math.min(100, 100 - remPct)) : null;
                  const tone = remPct != null ? quotaTone(remPct) : "healthy";
                  const todayVal =
                    activeUsage?.today ?? stats?.tokens_1d ?? null;
                  const todayIncomplete =
                    todayVal == null &&
                    ((activeUsage?.today_incomplete_steps ?? 0) > 0 ||
                      (stats?.incomplete_steps_1d ?? 0) > 0);
                  const todayLegacy =
                    todayVal == null &&
                    !todayIncomplete &&
                    ((activeUsage?.today_legacy_steps ?? 0) > 0 ||
                      (stats?.legacy_steps_1d ?? 0) > 0);
                  const isHistoryOnly =
                    activeAgent.status === "data" ||
                    activeAgent.status === "history";
                  const latestTooltip = activeUsage?.latest_parts
                    ? formatParts(activeUsage.latest_parts)
                    : undefined;

                  return (
                    <div
                      className="dashboard-body"
                      data-provider={activeAgent.id}
                      data-latest-at={activeUsage?.latest_at ?? undefined}
                    >
                      {/* Provider Title Row */}
                      <div className="provider-heading-row">
                        <div className="provider-heading">
                          <ProviderBadge id={activeAgent.id} size="md" />
                          <h1>{shortName(activeAgent)}</h1>
                        </div>
                        <div className="provider-heading-right">
                          {!activeEnabled && activeAgent.status !== "history" && (
                            <button
                              type="button"
                              className="mini-action-btn"
                              disabled={enablingId === activeAgent.id}
                              onClick={() => void enableProvider(activeAgent.id)}
                            >
                              {enablingId === activeAgent.id
                                ? "启用中…"
                                : "启用监控"}
                            </button>
                          )}
                          {isHistoryOnly && (
                            <span className="tag-pill">
                              {statusText(activeAgent)}
                            </span>
                          )}
                        </div>
                      </div>

                      {/* Hero Grid: Left Quota + 3 Token KPIs, Right Account Card */}
                      <div className="hero-grid">
                        <div className="hero-left">
                          {/* Quota Window Header */}
                          <div className="quota-head-row">
                            <span className="quota-win-title">
                              {activeWin
                                ? windowTitle(activeWin)
                                : supportsQuota(activeAgent.id)
                                  ? "账号额度"
                                  : "本地 Token 用量"}
                            </span>
                            <span
                              className="quota-reset-text"
                              title={
                                activeWin?.reset != null
                                  ? `预计重置：${formatDateTime(activeWin.reset)}`
                                  : undefined
                              }
                            >
                              {activeWin?.reset != null
                                ? formatResetShort(activeWin.reset - now)
                                : activeQuotaState?.busy
                                  ? "查询中…"
                                  : activeWin
                                    ? remPct === 100
                                      ? "满额 · 未开始计时"
                                      : "重置时间未知"
                                    : ""}
                            </span>
                          </div>

                          {/* Huge Percentage Row + Progress Bar */}
                          {activeWin ? (
                            <>
                              <div className="quota-percent-row">
                                <div className="quota-big-left">
                                  <strong className="quota-big-num">
                                    {remPct != null
                                      ? `${formatPercent(remPct)}%`
                                      : activeWin.remaining_amount != null
                                        ? activeWin.remaining_amount.toLocaleString()
                                        : "—"}
                                  </strong>
                                  <span className="quota-big-unit">
                                    {remPct != null
                                      ? "剩余"
                                      : activeWin.unit ?? "剩余"}
                                  </span>
                                </div>
                                {usedPct != null && (
                                  <span className="quota-used-text">
                                    已用 {formatPercent(usedPct)}%
                                  </span>
                                )}
                              </div>

                              <div
                                className="neon-track"
                                role="progressbar"
                                aria-label={`${windowTitle(activeWin)}剩余额度`}
                                aria-valuemin={0}
                                aria-valuemax={100}
                                aria-valuenow={remPct ?? 0}
                              >
                                <div
                                  className={`neon-fill tone-${tone}`}
                                  style={{ width: `${remPct ?? 0}%` }}
                                />
                                {remPct != null && remPct < 99 && (
                                  <span className="neon-end-dot" aria-hidden="true" />
                                )}
                              </div>

                              {windows.length > 1 && (
                                <div className="win-dots-row" role="tablist" aria-label="额度池切换">
                                  {windows
                                    .map((w, idx) => ({ w, idx }))
                                    .sort(
                                      (a, b) =>
                                        windowPriorityScore(b.w) -
                                        windowPriorityScore(a.w),
                                    )
                                    .map(({ w, idx }) => {
                                      const wRem = windowRemainingPercent(w);
                                      return (
                                        <button
                                          key={`${w.pool}-${idx}`}
                                          type="button"
                                          role="tab"
                                          aria-selected={idx === winIdx}
                                          className={
                                            idx === winIdx
                                              ? "win-chip active"
                                              : "win-chip"
                                          }
                                          title={
                                            wRem != null
                                              ? `${windowTitle(w)} (${w.pool}) · 剩余 ${formatPercent(wRem)}%`
                                              : `${windowTitle(w)} (${w.pool})`
                                          }
                                          onClick={() =>
                                            setSelectedWindowByProvider(
                                              (prev) => ({
                                                ...prev,
                                                [activeAgent.id]: idx,
                                              }),
                                            )
                                          }
                                        >
                                          <span>{windowPillTitle(w)}</span>
                                          {wRem != null && (
                                            <span className="win-chip-pct">
                                              {formatPercent(wRem)}%
                                            </span>
                                          )}
                                        </button>
                                      );
                                    })}
                                </div>
                              )}

                              {activeWin.models && activeWin.models.length > 0 && (
                                <div className="inline-model-tags">
                                  {activeWin.models.slice(0, 4).map((m) => (
                                    <span className="tag-pill" key={m}>
                                      {m}
                                    </span>
                                  ))}
                                </div>
                              )}
                            </>
                          ) : (
                            <div className="quota-placeholder-box">
                              <p className="quota-placeholder-copy">
                                {activeQuotaState?.err
                                  ? activeQuotaState.err
                                  : activeQuotaState?.note
                                    ? activeQuotaState.note
                                    : !activeEnabled
                                      ? `未启用 ${activeAgent.name} 监控，点击右上角「启用监控」开始采集。`
                                      : activeAgent.id === "antigravity"
                                        ? "桌面版配额可在 Antigravity 设置 → Models 查看；CLI 用户可在右下角 ⚙ 中复制 statusLine 桥接配置。"
                                        : activeAgent.id === "claude"
                                          ? "Claude Code 使用本机日志统计 Token（无在线额度接口）。"
                                          : supportsQuota(activeAgent.id)
                                            ? activeQuotaState?.busy
                                              ? "正在查询额度…"
                                              : "暂无已确认的额度快照"
                                            : "该平台用量与限额来源待验证"}
                              </p>
                              {activeAgent.id === "antigravity" &&
                                bridgeInfo && (
                                  <button
                                    type="button"
                                    className="mini-action-btn"
                                    onClick={() => setPageView("settings")}
                                  >
                                    配置 CLI 桥接
                                  </button>
                                )}
                            </div>
                          )}

                          {activeQuotaState?.err && activeWin && (
                            <p className="inline-warn">{activeQuotaState.err}</p>
                          )}

                          {/* 3-Column Token KPIs (1d / 30d / All-Time) */}
                          <div className="token-kpi-row metrics">
                            <div className="token-kpi">
                              <span className="section-label">近 1 天 Tokens</span>
                              <strong
                                title={
                                  todayVal != null
                                    ? `${todayVal.toLocaleString()} Tokens`
                                    : undefined
                                }
                              >
                                {todayVal != null
                                  ? formatCompactTokens(todayVal)
                                  : todayIncomplete
                                    ? "不完整"
                                    : todayLegacy
                                      ? "仅旧版"
                                      : "—"}
                              </strong>
                            </div>
                            <div className="token-kpi">
                              <span className="section-label">30 天 Tokens</span>
                              <strong
                                title={
                                  stats?.tokens_30d != null
                                    ? `${stats.tokens_30d.toLocaleString()} Tokens`
                                    : undefined
                                }
                              >
                                {formatCompactTokens(stats?.tokens_30d)}
                              </strong>
                            </div>
                            <div className="token-kpi">
                              <span className="section-label">累计 Tokens</span>
                              <strong
                                title={
                                  stats?.tokens_total != null
                                    ? `${stats.tokens_total.toLocaleString()} Tokens`
                                    : undefined
                                }
                              >
                                {formatCompactTokens(stats?.tokens_total)}
                              </strong>
                            </div>
                          </div>
                        </div>

                        {/* Right Side: Account Glass Card */}
                        <aside className="account-card">
                          <div className="account-top">
                            <span className="section-label">账户</span>
                            <div className="account-plan">
                              {q?.plan
                                ? formatPlanLabel(q.plan)
                                : q?.account
                                  ? q.account
                                  : !activeEnabled
                                    ? "未启用"
                                    : activeAgent.id === "claude"
                                      ? "离线统计"
                                      : activeAgent.id === "antigravity"
                                        ? "本机桌面"
                                        : "—"}
                            </div>
                            {q?.plan && q?.account && (
                              <div
                                className="account-email"
                                title={q.account}
                              >
                                {q.account}
                              </div>
                            )}
                          </div>

                          <div className="account-mid-row">
                            <span className="section-label">积分</span>
                            <strong>
                              {q?.ai_credits
                                ? q.ai_credits.amount.toLocaleString()
                                : "—"}
                            </strong>
                          </div>

                          <div className="account-bottom-row">
                            <ProviderBadge id={activeAgent.id} size="silver" />
                            <div
                              className="account-reset-col"
                              title={latestTooltip}
                            >
                              <span className="section-label">
                                {activeAgent.id === "antigravity"
                                  ? "最近步骤"
                                  : "最近响应"}
                              </span>
                              <strong>
                                {activeUsage?.latest != null
                                  ? formatCompactTokens(activeUsage.latest)
                                  : activeUsage?.today_complete_steps
                                    ? `${activeUsage.today_complete_steps}次`
                                    : "—"}
                              </strong>
                            </div>
                          </div>
                        </aside>
                      </div>

                      {activeUsageErr && (
                        <div className="obs-alert">{activeUsageErr}</div>
                      )}
                      {!activeUsageErr && activeUsage?.warning && (
                        <div className="obs-alert">{activeUsage.warning}</div>
                      )}

                      {/* Middle Band: 30-day Token Trend Bar Chart */}
                      <TrendBand
                        stats={stats}
                        todayOverride={todayVal}
                        todayLabel={
                          todayIncomplete
                            ? "部分缺失"
                            : todayLegacy
                              ? "旧版记录"
                              : "实测值"
                        }
                      />

                      {/* Bottom Band: Token Activity Heatmap */}
                      <ActivityHeatmap
                        stats={stats}
                        mode={activityMode}
                        onModeChange={setActivityMode}
                      />
                    </div>
                  );
                })()
              ) : null}
            </>
          )}
        </div>

        {/* Bottom Footer Bar */}
        <footer className="card-footer-bar">
          <div className="footer-status">
            <span
              className={
                hasErrorState
                  ? "status-dot dot-err"
                  : hasPartialState
                    ? "status-dot dot-warn"
                    : hasActiveState
                      ? "status-dot dot-live"
                      : "status-dot dot-idle"
              }
              aria-hidden="true"
            />
            <span>更新于 {formatClockHM(footerTimeSec)}</span>
          </div>

          <div className="footer-actions">
            <button
              type="button"
              className="circle-btn"
              disabled={!settings?.confirmed || anyQuotaBusy}
              onClick={() => void handleManualRefresh()}
              title="刷新额度与本地用量"
              aria-label="刷新额度与本地用量"
            >
              <RefreshIcon spinning={anyQuotaBusy} />
            </button>
            <button
              type="button"
              className={
                pageView === "settings" ? "circle-btn active" : "circle-btn"
              }
              disabled={!settings || busy}
              onClick={() => {
                if (pageView === "settings") {
                  if (settings?.confirmed) setPageView("dashboard");
                } else {
                  setDraft(settings?.enabled ?? []);
                  setPageView("settings");
                }
                setError("");
              }}
              title="平台管理与设置"
              aria-label="平台管理与设置"
            >
              <GearIcon />
            </button>
          </div>
        </footer>
      </div>
    </div>
  );
}

createRoot(document.getElementById("root")!).render(<App />);
