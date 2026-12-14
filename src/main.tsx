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
import { HistoryView, localDateKey, type Granularity, type TokenParts } from "./HistoryView";
import { DesktopSettings, desktopAvailable, menuOrder, useDesktop } from "./DesktopSettings";
import { quotaTone, selectFocusWindow, type AlertOptions } from "./alerts";
import {
  formatExactTokensLabel,
  formatShortDateRange,
  formatTokenCompact as formatCompactTokens,
} from "./format";
import { ReconcileModal } from "./ReconcileModal";
import { DataManageView } from "./DataManageView";
import { getProviderSpec, isDiscoveryOnlyProvider } from "./providers";
import "./style.css";

type Agent = {
  id: string;
  name: string;
  status: string;
  binary?: string | null;
};
type Settings = { agents: Agent[]; enabled: string[]; confirmed: boolean };
type SourceStatus = "active" | "partial" | "waiting";
type Usage = {
  deepseek_sources?: DeepSeekSourceSummary[] | null;
  dsh_revision?: string | null;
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
type BalanceInfo = {
  currency: string;
  total_balance: string;
  granted_balance: string;
  topped_up_balance: string;
};
type DeepSeekSourceSummary = {
  source: string;
  label: string;
  records: number;
  tokens: number;
};
type DeepSeekStatus = {
  configured: boolean;
  source: string;
  desktop_installed: boolean;
  usage_sources: DeepSeekSourceSummary[];
};
type DeepSeekImportResult = {
  imported: number;
  updated: number;
  in_progress: number;
  duplicates: number;
  cross_client_overlaps: number;
  skipped_other_platform: number;
  unverifiable: number;
  malformed_lines: number;
  total_tokens_imported: number;
};
type DeepSeekMutationResponse = {
  status: DeepSeekStatus;
  settings: Settings | null;
};
type DeepSeekImportResponse = {
  result: DeepSeekImportResult;
  status: DeepSeekStatus;
  settings: Settings | null;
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
  balance_available?: boolean | null;
  balances?: BalanceInfo[];
};
type QuotaRefreshResult = {
  quota: Quota | null;
  fresh: boolean;
  message: string | null;
  error?: string | null;
  retry_after_secs?: number | null;
  stale?: boolean;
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
  today_date?: string;
  month_start?: string;
  month_end?: string;
  day30_start?: string;
  day30_end?: string;
  tokens_1d: number | null;
  steps_1d: number;
  incomplete_steps_1d: number;
  legacy_steps_1d: number;
  tokens_month: number | null;
  tokens_30d: number | null;
  steps_30d: number;
  tokens_total: number | null;
  steps_total: number;
  incomplete_steps_total: number;
  legacy_steps_total: number;
  future_steps?: number;
  future_tokens?: number;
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
type StatsEntry = {
  day: string;
  data: DashboardStats | null;
  error: string;
  loading: boolean;
};

type ThemeMode = "dark" | "light" | "system";
type PageView = "dashboard" | "history" | "settings";
type HistoryOrigin =
  | { view: "dashboard"; tab: string }
  | { view: "settings" };
type SettingsOrigin = { tab: string };
type ActivityMode = "daily" | "weekly" | "cumulative";
type UsageReadState = "loading" | "active" | "partial" | "waiting" | "error";
type PendingAction = "idle" | "initial" | "rescan" | "save";
type ActivityKind = "verified" | "zero" | "incomplete" | "legacy" | "empty";
type QuotaTone = "healthy" | "warn" | "danger" | "muted";

const supportsLocalUsage = (id: string) => getProviderSpec(id).supportsLocalUsage;
const supportsQuota = (id: string) => getProviderSpec(id).supportsOnlineQuota;
const hasTauriRuntime = () =>
  typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

const shortName = (agent: Agent) => {
  const spec = getProviderSpec(agent.id);
  return spec.id === agent.id ? spec.shortName : agent.name;
};

const statusText = (a: Agent, dsStatus?: DeepSeekStatus | null) => {
  if (a.id === "deepseek") {
    if (dsStatus?.configured) return "已配置";
    if (dsStatus?.desktop_installed) return "仅桌面端";
    if (a.status === "data") return "本地记录";
    if (a.status === "installed") return "已检测到";
    return "未连接 API";
  }
  return (
    ({
      installed: "已检测到",
      data: "仅发现历史记录",
      history: "仅有本地历史",
      missing: "未检测到",
    })[a.status] ?? a.status
  );
};

const capability = (id: string, dsStatus?: DeepSeekStatus | null) => {
  if (id === "deepseek") {
    if (dsStatus?.configured) {
      return "官方 API 余额 · DSH 本机日志与手动导入";
    }
    if (dsStatus?.desktop_installed) {
      return "已检测到 DeepSeek 桌面端（仅桌面端无余额接口，连接 API 后可查余额）";
    }
    if ((dsStatus?.usage_sources.length ?? 0) > 0) {
      return "已有本地用量记录 · 连接 DeepSeek API 后可查余额";
    }
    return "DSH 本机日志与手动导入 · 连接 DeepSeek API 后可查余额";
  }
  const spec = getProviderSpec(id);
  return `${spec.logSourceNote} · ${spec.quotaSourceNote}`;
};

function formatCurrencyAmount(currency: string, rawAmount: string): string {
  const trimmed = (rawAmount ?? "").trim();
  const num = Number(trimmed);
  let formatted = trimmed || "0.00";
  if (Number.isFinite(num)) {
    const dotIdx = trimmed.indexOf(".");
    const rawFracLen = dotIdx >= 0 ? trimmed.length - dotIdx - 1 : 0;
    const minDigits = 2;
    const maxDigits = Math.max(2, Math.min(rawFracLen, 6));
    formatted = num.toLocaleString("en-US", {
      minimumFractionDigits: minDigits,
      maximumFractionDigits: maxDigits,
    });
  }
  const code = currency.trim().toUpperCase();
  const symbols: Record<string, string> = {
    CNY: "¥",
    RMB: "¥",
    USD: "$",
    EUR: "€",
    GBP: "£",
    HKD: "HK$",
    JPY: "¥",
  };
  const sym = symbols[code];
  return sym ? `${sym}${formatted}` : `${code} ${formatted}`;
}

function describeDeepSeekBalance(q: Quota | null) {
  const balances = q?.balances ?? [];
  const apiAvailable =
    typeof q?.balance_available === "boolean" ? q.balance_available : null;
  if (balances.length > 0) {
    const formattedTotals = balances.map((b) =>
      formatCurrencyAmount(b.currency, b.total_balance),
    );
    const allZero = balances.every((b) => {
      const n = Number(b.total_balance);
      return Number.isFinite(n) && n === 0;
    });
    return {
      hasBalance: true,
      allZero,
      apiAvailable,
      balances,
      formattedTotals,
      compactJoined: formattedTotals.join(" / "),
      tone: (allZero || apiAvailable === false ? "warn" : "healthy") as QuotaTone,
    };
  }
  return {
    hasBalance: false,
    allZero: false,
    apiAvailable,
    balances: [] as BalanceInfo[],
    formattedTotals: [] as string[],
    compactJoined: "余额待读取",
    tone: "muted" as QuotaTone,
  };
}

function formatClockHMS(seconds: number): string {
  return new Date(seconds * 1000).toLocaleTimeString("zh-CN", {
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hour12: false,
  });
}

function formatDateTime(seconds: number): string {
  const date = new Date(seconds * 1000);
  const nowYear = new Date().getFullYear();
  return date.toLocaleString("zh-CN", {
    ...(date.getFullYear() !== nowYear ? { year: "numeric" } : {}),
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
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

function formatCooldownRemaining(seconds: number): string {
  const s = Math.max(1, Math.ceil(seconds));
  const m = Math.floor(s / 60);
  const rem = s % 60;
  return m > 0 ? `${m}分${rem}秒` : `${rem}秒`;
}

function windowRemainingPercent(w: WindowData): number | null {
  if (w.remaining_percent != null && Number.isFinite(w.remaining_percent)) {
    return Math.max(0, Math.min(100, w.remaining_percent));
  }
  return null;
}

function windowRemainingAmount(w: WindowData): number | null {
  if (w.remaining_amount != null && Number.isFinite(w.remaining_amount)) {
    return w.remaining_amount;
  }
  return null;
}

function windowStableKey(w: WindowData): string {
  return `${w.pool.trim().toLowerCase()}::${w.minutes ?? ""}::${(w.label ?? "").trim()}`;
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
      return "第三方 周";
    case "3p-5h":
      return "第三方 5h";
    default:
      return null;
  }
}

function windowTitle(w: WindowData): string {
  if (w.label && w.label.trim()) return w.label.trim();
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
  if (w.label && w.label.trim()) {
    const trimmed = w.label.trim();
    return trimmed.length > 10 ? trimmed.slice(0, 10) : trimmed;
  }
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
  if (seconds <= 0) return "待确认";
  const d = Math.floor(seconds / 86400);
  const h = Math.floor(seconds / 3600) % 24;
  const m = Math.floor(seconds / 60) % 60;
  if (d > 0) return `${d}天 ${h}时重置`;
  if (h > 0) return `${h}时 ${m}分重置`;
  return `${Math.max(1, m)}分重置`;
}

function formatResetPill(seconds: number): string {
  if (seconds <= 0) return "待确认";
  const d = Math.floor(seconds / 86400);
  const h = Math.floor(seconds / 3600) % 24;
  const m = Math.floor(seconds / 60) % 60;
  if (d > 0) return `${d}天重置`;
  if (h > 0) return `${h}时重置`;
  return `${Math.max(1, m)}分重置`;
}

function windowPriorityScore(w: WindowData): number {
  const rem = windowRemainingPercent(w);
  const amt = windowRemainingAmount(w);
  const idText = `${w.label ?? ""} ${w.pool ?? ""}`;
  let score = 0;
  if (!w.disabled) score += 1000;
  if (w.reset != null) score += 200;
  if ((rem != null && rem < 100) || (rem == null && amt != null)) score += 100;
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

function redactSensitiveText(raw: string, privacyMode: boolean): string {
  if (!privacyMode || !raw) return raw;
  return raw
    .replace(/[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}/g, "[账号已隐藏]")
    .replace(/\/Users\/[^\s"'`<>|:,;)]+/g, "[本机路径已隐藏]")
    .replace(/\/home\/[^\s"'`<>|:,;)]+/g, "[本机路径已隐藏]")
    .replace(/[A-Za-z]:\\[^\s"'`<>|:,;)]+/g, "[本机路径已隐藏]");
}

function resolveSelectedWindow(
  windows: WindowData[],
  savedKey: string | undefined,
): WindowData | null {
  if (windows.length === 0) return null;
  if (savedKey && savedKey !== "tightest") {
    const match = windows.find((w) => windowStableKey(w) === savedKey);
    if (match) return match;
  }
  if (savedKey === "tightest") {
    const picked = selectFocusWindow(windows, "tightest");
    if (picked) return picked;
  }
  return windows[pickDefaultWindowIndex(windows)] ?? windows[0];
}

function describeWindowValue(
  w: WindowData,
  alerts: AlertOptions,
  displayMode: "remaining" | "used" = "remaining",
) {
  const isDisabled = Boolean(w.disabled);
  const remPct = windowRemainingPercent(w);
  const amount = windowRemainingAmount(w);
  const unit = w.unit?.trim() ?? "";
  const usedPct =
    remPct != null ? Math.max(0, Math.min(100, 100 - remPct)) : null;
  const displayPct =
    isDisabled || remPct == null
      ? null
      : displayMode === "used"
        ? usedPct
        : remPct;
  const hasProgressBar = !isDisabled && displayPct != null;
  // Alert severity ALWAYS follows remaining quota regardless of display mode.
  const tone: QuotaTone = isDisabled
    ? "muted"
    : remPct != null
      ? quotaTone(remPct, alerts)
      : "healthy";

  const amountLabel =
    amount != null ? `${amount.toLocaleString()}${unit ? ` ${unit}` : ""}` : "";

  let heroPrimary = "未提供";
  let heroUnit = "";
  let compactValue = "未提供";
  let secondaryText: string | null = null;
  const progressLabel = displayMode === "used" ? "已用额度" : "剩余额度";

  if (isDisabled) {
    heroPrimary = "已停用";
    heroUnit = "";
    compactValue = "已停用";
  } else if (remPct != null && displayPct != null) {
    const modeWord = displayMode === "used" ? "已用" : "剩余";
    heroPrimary = `${formatPercent(displayPct)}%`;
    heroUnit = amountLabel ? `${modeWord}（${amountLabel}）` : modeWord;
    compactValue = `${formatPercent(displayPct)}%`;
    secondaryText =
      displayMode === "used"
        ? `剩余 ${formatPercent(remPct)}%`
        : `已用 ${formatPercent(usedPct ?? 0)}%`;
  } else if (amount != null) {
    heroPrimary = amount.toLocaleString();
    heroUnit = unit ? `${unit} 剩余` : "剩余";
    compactValue = amountLabel;
  }

  return {
    isDisabled,
    remPct,
    usedPct,
    displayPct,
    amount,
    unit,
    hasProgressBar,
    tone,
    heroPrimary,
    heroUnit,
    compactValue,
    secondaryText,
    progressLabel,
  };
}

type ActivitySummary = {
  kind: ActivityKind;
  compact: string;
  detail: string;
  caveatShort: string;
  hasCaveat: boolean;
};

function describeActivity(
  tokens: number | null,
  verifiedSteps: number,
  incompleteSteps: number,
  legacySteps: number,
  emptyIsZero = false,
): ActivitySummary {
  const caveatParts: string[] = [];
  if (incompleteSteps > 0) caveatParts.push(`另有 ${incompleteSteps} 步不完整`);
  if (legacySteps > 0) caveatParts.push(`另有 ${legacySteps} 步旧版记录`);
  const caveatJoin = caveatParts.join("、");

  if (verifiedSteps > 0 && tokens != null) {
    const isZero = tokens === 0;
    const baseText = isZero
      ? "已核验为 0 Tokens"
      : `${tokens.toLocaleString()} Tokens`;
    return {
      kind: isZero ? "zero" : "verified",
      compact: isZero ? "0" : formatCompactTokens(tokens),
      detail: caveatJoin ? `${baseText}（仅含已核验部分 · ${caveatJoin}）` : baseText,
      caveatShort: caveatJoin ? "仅含已核验" : "",
      hasCaveat: caveatParts.length > 0,
    };
  }
  if (incompleteSteps > 0) {
    const extra = legacySteps > 0 ? `，旧版 ${legacySteps} 步` : "";
    return {
      kind: "incomplete",
      compact: "不完整",
      detail: `仅有不完整记录（${incompleteSteps} 步${extra}）`,
      caveatShort: "仅有不完整记录",
      hasCaveat: true,
    };
  }
  if (legacySteps > 0) {
    return {
      kind: "legacy",
      compact: "仅旧版",
      detail: `仅有旧版记录（${legacySteps} 步，未计入已核验合计）`,
      caveatShort: "仅有旧版记录",
      hasCaveat: true,
    };
  }
  if (emptyIsZero) {
    return { kind: "zero", compact: "0", detail: "本机此期间未记录 DeepSeek 用量", caveatShort: "本机无新增", hasCaveat: false };
  }
  return {
    kind: "empty",
    compact: "—",
    detail: "无已记录用量",
    caveatShort: "",
    hasCaveat: false,
  };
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

function HistoryIcon() {
  return (
    <svg
      className="icon-sm"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.9"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M3 12a9 9 0 1 0 3-6.7L3 8" />
      <path d="M3 3v5h5" />
      <path d="M12 7v5l3 2" />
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
  todaySummary,
  emptyIsZero = false,
}: {
  emptyIsZero?: boolean;
  stats: DashboardStats | null;
  todaySummary: ActivitySummary;
}) {
  const [hoveredIdx, setHoveredIdx] = useState<number | null>(null);
  const points = stats?.daily_30d ?? [];
  const maxVal = useMemo(
    () => Math.max(0, ...points.map((p) => (p.verified_steps > 0 ? p.tokens : 0))),
    [points],
  );
  const agg30 = useMemo(() => {
    const inc = points.reduce((s, p) => s + p.incomplete_steps, 0);
    const leg = points.reduce((s, p) => s + p.legacy_steps, 0);
    return describeActivity(
      stats?.tokens_30d ?? null,
      stats?.steps_30d ?? 0,
      inc,
      leg,
      emptyIsZero,
    );
  }, [points, stats, emptyIsZero]);

  const hovered = hoveredIdx != null ? points[hoveredIdx] ?? null : null;
  const hoveredSummary = hovered
    ? describeActivity(
        hovered.verified_steps > 0 ? hovered.tokens : null,
        hovered.verified_steps,
        hovered.incomplete_steps,
        hovered.legacy_steps,
      )
    : null;

  const leftVal = hoveredSummary ? hoveredSummary.compact : agg30.compact;
  const leftTitle = hovered && hoveredSummary
    ? `${hovered.date} · ${hoveredSummary.detail}`
    : `近 30 天 · ${agg30.detail}`;
  const leftSub = hovered && hoveredSummary
    ? hoveredSummary.caveatShort
      ? `${formatShortDate(hovered.date)} · ${hoveredSummary.caveatShort}`
      : formatShortDate(hovered.date)
    : agg30.caveatShort
      ? `近 30 天 · ${agg30.caveatShort}`
      : "近 30 天";

  const leftWarn =
    (hoveredSummary?.kind === "incomplete" || hoveredSummary?.kind === "legacy") ||
    (!hoveredSummary && (agg30.kind === "incomplete" || agg30.kind === "legacy"));

  const rightWarn =
    todaySummary.kind === "incomplete" || todaySummary.kind === "legacy";

  return (
    <section className="obs-section trend-band" aria-label="近 30 天 Token 趋势">
      <div className="trend-stat-left">
        <span className="section-label">Token 趋势</span>
        <strong
          className={leftWarn ? "trend-big-val val-warn" : "trend-big-val"}
          title={leftTitle}
        >
          {leftVal}
        </strong>
        <span className="section-sub" title={leftTitle}>
          {leftSub}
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
          const info = describeActivity(
            pt.verified_steps > 0 ? pt.tokens : null,
            pt.verified_steps,
            pt.incomplete_steps,
            pt.legacy_steps,
          );
          let pct = 5;
          let barClass = "trend-bar bar-lvl-0";
          if (info.kind === "verified") {
            pct =
              maxVal > 0 && pt.tokens > 0
                ? Math.max(10, Math.round((pt.tokens / maxVal) * 100))
                : 10;
            barClass = `trend-bar bar-lvl-${intensityLevel(pt.tokens, maxVal)}${
              info.hasCaveat ? " bar-mixed" : ""
            }`;
          } else if (info.kind === "zero") {
            pct = 8;
            barClass = `trend-bar bar-zero${info.hasCaveat ? " bar-mixed" : ""}`;
          } else if (info.kind === "incomplete" || info.kind === "legacy") {
            pct = 16;
            barClass = "trend-bar bar-caveat";
          }
          return (
            <div
              key={pt.date}
              className={
                hoveredIdx === i ? "trend-bar-col hovered" : "trend-bar-col"
              }
              onMouseEnter={() => setHoveredIdx(i)}
              title={
                pt.month > 0 ? `${pt.date} · ${info.detail}` : undefined
              }
            >
              <span className={barClass} style={{ height: `${pct}%` }} />
            </div>
          );
        })}
      </div>

      <div className="trend-stat-right">
        <span className="section-label">今日 Token</span>
        <strong
          className={rightWarn ? "trend-big-val val-warn" : "trend-big-val"}
          title={todaySummary.detail}
        >
          {todaySummary.compact}
        </strong>
        <span className="section-sub" title={todaySummary.detail}>
          {todaySummary.caveatShort ||
            (todaySummary.kind === "zero"
              ? "已核验为 0"
              : todaySummary.kind === "empty"
                ? "无记录"
                : "实测值")}
        </span>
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
        ...(stats?.heatmap ?? [])
          .filter((d) => !d.is_future && d.verified_steps > 0)
          .map((d) => d.tokens),
      ),
    [stats],
  );

  const weekMeta = useMemo(
    () =>
      weeks.map((col) => {
        const active = col.filter((d) => !d.is_future);
        let tokens = 0;
        let verifiedSteps = 0;
        let incompleteSteps = 0;
        let legacySteps = 0;
        for (const d of active) {
          if (d.verified_steps > 0) tokens += d.tokens;
          verifiedSteps += d.verified_steps;
          incompleteSteps += d.incomplete_steps;
          legacySteps += d.legacy_steps;
        }
        return {
          tokens,
          verifiedSteps,
          incompleteSteps,
          legacySteps,
          summary: describeActivity(
            verifiedSteps > 0 ? tokens : null,
            verifiedSteps,
            incompleteSteps,
            legacySteps,
          ),
        };
      }),
    [weeks],
  );

  const maxWeek = useMemo(
    () =>
      Math.max(
        0,
        ...weekMeta.map((w) => (w.verifiedSteps > 0 ? w.tokens : 0)),
      ),
    [weekMeta],
  );

  const cumulativeSeries = useMemo(() => {
    let runningTokens = stats?.heatmap_prior_tokens ?? 0;
    let runningVerified = (stats?.heatmap_prior_tokens ?? 0) > 0 ? 1 : 0;
    let runningInc = 0;
    let runningLeg = 0;
    const extraInc = Math.max(
      0,
      (stats?.incomplete_steps_total ?? 0) -
        weeks.reduce(
          (acc, col) =>
            acc + col.reduce((s, d) => s + (d.is_future ? 0 : d.incomplete_steps), 0),
          0,
        ),
    );
    const extraLeg = Math.max(
      0,
      (stats?.legacy_steps_total ?? 0) -
        weeks.reduce(
          (acc, col) =>
            acc + col.reduce((s, d) => s + (d.is_future ? 0 : d.legacy_steps), 0),
          0,
        ),
    );
    runningInc += extraInc;
    runningLeg += extraLeg;

    return weeks.map((col, idx) => {
      const wm = weekMeta[idx];
      if (wm) {
        runningTokens += wm.tokens;
        runningVerified += wm.verifiedSteps;
        runningInc += wm.incompleteSteps;
        runningLeg += wm.legacySteps;
      }
      const activeDays = col.filter((d) => !d.is_future);
      const start = col[0]?.date ?? "";
      const end =
        activeDays[activeDays.length - 1]?.date ??
        col[col.length - 1]?.date ??
        "";
      return {
        start,
        end,
        total: runningTokens,
        summary: describeActivity(
          runningVerified > 0 ? runningTokens : null,
          runningVerified,
          runningInc,
          runningLeg,
        ),
      };
    });
  }, [stats, weeks, weekMeta]);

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
          {hoverInfo && (
            <span className="activity-hover-pill" title={hoverInfo}>
              {hoverInfo}
            </span>
          )}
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
              0,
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
                  : maxCum === minCum
                    ? h * 0.45
                    : h - padY - ((c.total - minCum) / span) * (h - padY * 2);
              return { x, y, ...c };
            });
            const linePath = pts
              .map(
                (p, i) =>
                  `${i === 0 ? "M" : "L"}${p.x.toFixed(1)},${p.y.toFixed(1)}`,
              )
              .join(" ");
            const areaPath =
              pts.length > 0 ? `${linePath} L${w},${h} L0,${h} Z` : "";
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
                    <stop offset="0%" className="cum-stop-start" />
                    <stop offset="100%" className="cum-stop-end" />
                  </linearGradient>
                </defs>
                {areaPath && (
                  <path
                    d={areaPath}
                    className="cumulative-area"
                    fill="url(#cumGrad)"
                  />
                )}
                {linePath && (
                  <path
                    d={linePath}
                    className="cumulative-line"
                    fill="none"
                    strokeWidth="2.2"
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
                        `截至 ${formatShortDate(p.end)} · 累计 ${p.summary.detail}`,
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
              const wm = weekMeta[colIdx];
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
                    if (day.is_future) {
                      return <span key={day.date} className="hm-cell hm-future" />;
                    }
                    const daySummary = describeActivity(
                      day.verified_steps > 0 ? day.tokens : null,
                      day.verified_steps,
                      day.incomplete_steps,
                      day.legacy_steps,
                    );
                    const effSummary =
                      mode === "weekly" && wm ? wm.summary : daySummary;
                    let cellClass = "hm-cell hm-lvl-0";
                    if (effSummary.kind === "verified") {
                      const lvl =
                        mode === "weekly" && wm
                          ? intensityLevel(wm.tokens, maxWeek)
                          : intensityLevel(day.tokens, maxDay);
                      cellClass = `hm-cell hm-lvl-${lvl}`;
                    } else if (effSummary.kind === "zero") {
                      cellClass = "hm-cell hm-zero";
                    } else if (
                      effSummary.kind === "incomplete" ||
                      effSummary.kind === "legacy"
                    ) {
                      cellClass = "hm-cell hm-caveat";
                    }
                    if (day.is_today) cellClass += " hm-today";

                    const label =
                      mode === "weekly" && wm
                        ? `${formatShortDate(weekStart)}–${formatShortDate(weekEnd)} · ${wm.summary.detail}`
                        : `${formatShortDate(day.date)} · ${daySummary.detail}`;

                    return (
                      <span
                        key={day.date}
                        className={cellClass}
                        title={label}
                        onMouseEnter={() => setHoverInfo(label)}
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

      {/* Item 35: Heatmap legend & expandable activity summary */}
      <div className="hm-footer-bar">
        <div className="hm-legend" aria-label="热力图图例">
          <span><i className="hm-swatch hm-lvl-0" /> 无记录</span>
          <span><i className="hm-swatch hm-zero" /> 明确为 0</span>
          <span>低</span>
          <i className="hm-swatch hm-lvl-1" />
          <i className="hm-swatch hm-lvl-2" />
          <i className="hm-swatch hm-lvl-3" />
          <i className="hm-swatch hm-lvl-4" />
          <span>高</span>
        </div>
        {stats && (
          <details className="hm-summary-details">
            <summary>展开统计摘要</summary>
            {(() => {
              const pastDays = (stats.heatmap ?? []).filter((d) => !d.is_future);
              const activeDays = pastDays.filter((d) => d.verified_steps > 0 && d.tokens > 0);
              const sumActive = activeDays.reduce((s, d) => s + d.tokens, 0);
              const avg = activeDays.length > 0 ? Math.round(sumActive / activeDays.length) : 0;
              const peak = activeDays.reduce<DailyActivityPoint | null>(
                (best, d) => (!best || d.tokens > best.tokens ? d : best),
                null,
              );
              return (
                <div className="hm-summary-pills">
                  <span>活跃天数：<b>{activeDays.length}</b> / {pastDays.length} 天</span>
                  <span title={formatExactTokensLabel(avg)}>活跃日均：<b>{formatCompactTokens(avg)}</b></span>
                  <span title={peak ? formatExactTokensLabel(peak.tokens) : undefined}>
                    峰值日：<b>{peak ? `${peak.date} (${formatCompactTokens(peak.tokens)})` : "—"}</b>
                  </span>
                </div>
              );
            })()}
          </details>
        )}
      </div>
    </section>
  );
}

function menuSnapshot(
  agents: Agent[],
  options: ReturnType<typeof useDesktop>["options"],
  quotas: Record<string, QuotaState>,
  usage: Record<string, Usage>,
  stats: DashboardStats | null,
  now: number,
  displayMode: "remaining" | "used" = "remaining",
) {
  const visible = menuOrder(agents, options.order).filter(a => !options.hidden.includes(a.id));
  const groups = visible.map(agent => {
    const id = agent.id;
    const state = agent.status === "history" ? undefined : quotas[id];
    const quota = state?.quota ?? null;
    const windows = quota?.windows ?? [];
    const cached = quota && (!state?.fresh || state.err);
    const name = shortName(agent);
    const rows: { name: string; value: string; reset?: string; percent?: number | null; tone?: QuotaTone }[] = [];
    let note = state?.err ? "查询失败" : "";
    if (cached) note = state?.err ? "查询失败 · 上次数据" : "上次数据";
    else if (state?.busy) note = "更新中…";
    const u = usage[id];
    const todayTokens = u
      ? describeActivity(u.today, u.today_complete_steps, u.today_incomplete_steps, u.today_legacy_steps).compact
      : "—";
    if (id === "deepseek") {
      const balance = describeDeepSeekBalance(quota);
      if (!cached && balance.apiAvailable === false) note = "API 不可调用";
      for (const b of balance.balances) {
        rows.push({ name: b.currency + " 剩余金额", value: formatCurrencyAmount(b.currency, b.total_balance) });
      }
      if (!rows.length) rows.push({ name: "剩余金额", value: "—" });
      rows.push({ name: "今日 Token", value: todayTokens });
    } else if (windows.length) {
      for (const w of windows) {
        const desc = describeWindowValue(w, options.alerts, displayMode);
        const reset = w.reset && !w.disabled ? formatResetShort(w.reset - now) : "";
        const amount = w.disabled ? "已停用" : desc.compactValue;
        const pct = w.disabled ? null : (displayMode === "used" ? desc.usedPct : desc.remPct);
        rows.push({
          name: `${windowTitle(w)}${displayMode === "used" ? "（已用）" : ""}`,
          value: amount,
          reset,
          tone: desc.tone,
          percent: pct,
        });
      }
      rows.push({ name: "今日 Token", value: todayTokens });
    } else {
      rows.push({ name: "今日 Token", value: todayTokens });
      if (supportsQuota(id)) note ||= "暂无额度";
    }
    return { id, name, note, rows };
  });
  const today = formatCompactTokens(stats?.tokens_1d);
  return JSON.stringify({
    groups, today, month: formatCompactTokens(stats?.tokens_month),
    busy: agents.some(a => quotas[a.id]?.busy),
  });
}

function App() {
  const desktop = useDesktop();
  const { checkAlerts } = desktop;
  const [settings, setSettings] = useState<Settings | null>(null);
  const [pageView, setPageView] = useState<PageView>("dashboard");
  const [activeTab, setActiveTab] = useState<string>("overview");
  const [historyOrigin, setHistoryOrigin] = useState<HistoryOrigin>({
    view: "dashboard",
    tab: "overview",
  });
  const [settingsOrigin, setSettingsOrigin] = useState<SettingsOrigin>({
    tab: "overview",
  });
  const [activityMode, setActivityMode] = useState<ActivityMode>("daily");
  const [reconcileTarget, setReconcileTarget] = useState<{
    provider: string | null;
    rangeStart: string | null;
    rangeEnd: string | null;
  } | null>(null);
  const [selectedWindowKeyByProvider, setSelectedWindowKeyByProvider] =
    useState<Record<string, string>>(() => {
      try {
        return JSON.parse(window.localStorage.getItem("agent-use-focus-pools") || "{}");
      } catch {
        return {};
      }
    });
  useEffect(() => {
    window.localStorage.setItem(
      "agent-use-focus-pools",
      JSON.stringify(selectedWindowKeyByProvider),
    );
  }, [selectedWindowKeyByProvider]);
  const [dashboardDataVer, setDashboardDataVer] = useState<number>(0);
  const [scanProg, setScanProg] = useState<{
    active: boolean;
    paused: boolean;
    total_files: number;
    completed_files: number;
    error_files: number;
  } | null>(null);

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
  const [historyProvider, setHistoryProvider] = useState<string | null>(null);
  const [historyGranularity, setHistoryGranularity] = useState<Granularity | null>(null);
  const [privacyMode, setPrivacyMode] = useState<boolean>(() => {
    return window.localStorage.getItem("agent-use-privacy") === "1";
  });
  const [quotaDisplayMode, setQuotaDisplayMode] = useState<"remaining" | "used">(() => {
    return window.localStorage.getItem("agent-use-quota-mode") === "used" ? "used" : "remaining";
  });
  const [unsavedLeavePrompt, setUnsavedLeavePrompt] = useState(false);

  useEffect(() => {
    window.localStorage.setItem("agent-use-privacy", privacyMode ? "1" : "0");
  }, [privacyMode]);
  useEffect(() => {
    window.localStorage.setItem("agent-use-quota-mode", quotaDisplayMode);
  }, [quotaDisplayMode]);

  // Live collector maps (kept alive across tab switches & compact mode!)
  const [usageMap, setUsageMap] = useState<Record<string, Usage>>({});
  const [usageErrMap, setUsageErrMap] = useState<Record<string, string>>({});
  const [usageStates, setUsageStates] = useState<
    Record<string, UsageReadState>
  >({});
  const [quotaMap, setQuotaMap] = useState<Record<string, QuotaState>>({});
  const [statsByKey, setStatsByKey] = useState<Record<string, StatsEntry>>({});
  const [bridgeInfo, setBridgeInfo] = useState<BridgeInfo | null>(null);
  const [deepseekStatus, setDeepseekStatus] = useState<DeepSeekStatus | null>(
    null,
  );
  const [dsKeyInput, setDsKeyInput] = useState("");
  const [dsBusy, setDsBusy] = useState(false);
  const [dsFeedback, setDsFeedback] = useState<{
    text: string;
    isError: boolean;
  } | null>(null);
  const [dsImportSource, setDsImportSource] = useState<
    "open_platform_api" | "third_party_client" | "web_or_desktop"
  >("open_platform_api");
  const [copiedKey, setCopiedKey] = useState("");
  const [now, setNow] = useState(() => Math.floor(Date.now() / 1000));

  const dsKeyInputRef = useRef<HTMLInputElement | null>(null);
  const dsFileInputRef = useRef<HTMLInputElement | null>(null);

  const quotaInFlightRef = useRef<Record<string, boolean>>({});
  const quotaRetryAtRef = useRef<Record<string, number>>({});
  const autoBackoffUntilRef = useRef<Record<string, number>>({});
  const autoFailCountRef = useRef<Record<string, number>>({});
  const providerEpochRef = useRef<Record<string, number>>({});
  const enabledSetRef = useRef<Set<string>>(new Set());
  const statsReqSeqRef = useRef<Record<string, number>>({});
  const compactBusyRef = useRef(false);
  const pinBusyRef = useRef(false);
  const copyTimerRef = useRef(0);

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

  // Reconcile per-provider state immediately whenever enabled set changes:
  // clears live quota & monitoring state for disabled providers and invalidates any in-flight requests!
  const applySettingsState = useCallback((next: Settings) => {
    const prevEnabled = enabledSetRef.current;
    const nextEnabled = new Set(next.enabled);
    enabledSetRef.current = nextEnabled;

    const disabledAgents = next.agents.filter((a) => !nextEnabled.has(a.id));
    let enabledChanged = prevEnabled.size !== nextEnabled.size;
    for (const a of next.agents) {
      if (prevEnabled.has(a.id) !== nextEnabled.has(a.id)) {
        enabledChanged = true;
        providerEpochRef.current[a.id] =
          (providerEpochRef.current[a.id] ?? 0) + 1;
        if (!nextEnabled.has(a.id)) {
          quotaInFlightRef.current[a.id] = false;
          autoBackoffUntilRef.current[a.id] = 0;
          autoFailCountRef.current[a.id] = 0;
        }
      }
    }

    if (enabledChanged) {
      statsReqSeqRef.current.overview =
        (statsReqSeqRef.current.overview ?? 0) + 1;
      setStatsByKey((prev) => {
        if (!("overview" in prev)) return prev;
        const copy = { ...prev };
        delete copy.overview;
        return copy;
      });
    }

    if (disabledAgents.length > 0) {
      const disabledIds = new Set(disabledAgents.map((a) => a.id));
      for (const id of disabledIds) {
        statsReqSeqRef.current[id] = (statsReqSeqRef.current[id] ?? 0) + 1;
      }
      setQuotaMap((prev) => {
        let changed = false;
        const copy = { ...prev };
        for (const id of disabledIds) {
          if (id in copy) {
            delete copy[id];
            changed = true;
          }
        }
        return changed ? copy : prev;
      });
      setUsageStates((prev) => {
        let changed = false;
        const copy = { ...prev };
        for (const id of disabledIds) {
          if (id in copy) {
            delete copy[id];
            changed = true;
          }
        }
        return changed ? copy : prev;
      });
      setUsageErrMap((prev) => {
        let changed = false;
        const copy = { ...prev };
        for (const id of disabledIds) {
          if (id in copy) {
            delete copy[id];
            changed = true;
          }
        }
        return changed ? copy : prev;
      });
      setSelectedWindowKeyByProvider((prev) => {
        let changed = false;
        const copy = { ...prev };
        for (const id of disabledIds) {
          if (id in copy) {
            delete copy[id];
            changed = true;
          }
        }
        return changed ? copy : prev;
      });
      setUsageMap((prev) => {
        let changed = false;
        const copy = { ...prev };
        for (const id of disabledIds) {
          if (id in copy) {
            delete copy[id];
            changed = true;
          }
        }
        return changed ? copy : prev;
      });
      setStatsByKey((prev) => {
        let changed = false;
        const copy = { ...prev };
        for (const id of disabledIds) {
          if (id in copy) {
            delete copy[id];
            changed = true;
          }
        }
        return changed ? copy : prev;
      });
    }
    setSettings(next);
  }, []);

  const loadDeepSeekStatus = useCallback(async () => {
    try {
      const st = await invoke<DeepSeekStatus>("deepseek_status");
      setDeepseekStatus(st);
      return st;
    } catch {
      return null;
    }
  }, []);

  const loadSettings = useCallback(
    async (rescan: boolean) => {
      setPending(rescan ? "rescan" : "initial");
      setError("");
      try {
        const [next] = await Promise.all([
          invoke<Settings>("load_settings", { rescan }),
          loadDeepSeekStatus(),
        ]);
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
        applySettingsState(next);
        if (!rescan || pageView !== "settings") setDraft(next.enabled);
        if (!next.confirmed) setPageView("settings");
      } catch (e) {
        setError(String(e));
      } finally {
        setPending("idle");
      }
    },
    [applySettingsState, loadDeepSeekStatus, pageView, settings],
  );

  useEffect(() => {
    void loadSettings(false);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const enabledSet = useMemo(
    () => new Set(settings?.enabled ?? []),
    [settings],
  );

  const found = useMemo(
    () =>
      settings?.agents.filter(
        (a) => a.status !== "missing" || settings.enabled.includes(a.id),
      ) ?? [],
    [settings],
  );

  const chosen = useMemo(
    () => found.filter((a) => enabledSet.has(a.id)),
    [found, enabledSet],
  );

  const missing = useMemo(
    () =>
      settings?.agents.filter(
        (a) => a.id !== "deepseek" && !found.includes(a),
      ) ?? [],
    [settings, found],
  );

  // Shared homepage platform list: ONLY saved enabled platforms, in priority order.
  // Settings page continues using `found` to display all discovered platforms.
  const orderedTabs = useMemo(() => {
    return [...chosen].sort((a, b) => {
      const rank = (x: Agent) => {
        if (x.status === "installed" && supportsQuota(x.id)) return 0;
        if (x.status === "installed") return 1;
        return 2;
      };
      return rank(a) - rank(b);
    });
  }, [chosen]);

  // Keep activeTab valid whenever enabled tabs change (save, rescan, or restart).
  // Confirmed users always land on "overview" by default on launch.
  useEffect(() => {
    if (!settings?.confirmed) return;
    if (
      activeTab !== "overview" &&
      !orderedTabs.some((a) => a.id === activeTab)
    ) {
      setActiveTab("overview");
    }
  }, [settings, activeTab, orderedTabs]);

  const resolveDashboardTab = useCallback(
    (tab: string) => {
      if (
        tab !== "overview" &&
        enabledSet.has(tab) &&
        orderedTabs.some((a) => a.id === tab)
      ) {
        return tab;
      }
      return "overview";
    },
    [enabledSet, orderedTabs],
  );

  const enabledKey = (settings?.enabled ?? []).join(",");
  const confirmed = settings?.confirmed ?? false;

  const usageInFlightRef = useRef<Promise<void> | null>(null);
  const usageReqSeqRef = useRef<Record<string, number>>({});

  // Poll local usage only for enabled platforms with epoch, sequence, and single-flight coalescing (Item 13).
  const pollUsageAll = useCallback(async (force = false) => {
    if (!settings?.confirmed) return;
    if (usageInFlightRef.current && !force) {
      return usageInFlightRef.current;
    }
    const targets = chosen.filter((a) => supportsLocalUsage(a.id));

    const run = Promise.all(
      targets.map(async (agent) => {
        const isEnabled = enabledSetRef.current.has(agent.id);
        const isDbHistory = agent.status === "history";
        const reqEpoch = providerEpochRef.current[agent.id] ?? 0;
        const reqSeq = (usageReqSeqRef.current[agent.id] ?? 0) + 1;
        usageReqSeqRef.current[agent.id] = reqSeq;

        if (!isEnabled) return;

        if (isDbHistory) {
          try {
            const u = await invoke<Usage>("saved_usage", { id: agent.id });
            if (
              !enabledSetRef.current.has(agent.id) ||
              (providerEpochRef.current[agent.id] ?? 0) !== reqEpoch ||
              usageReqSeqRef.current[agent.id] !== reqSeq
            ) {
              return;
            }
            setUsageMap((prev) => ({ ...prev, [agent.id]: u }));
            setUsageErrMap((prev) => {
              if (!prev[agent.id]) return prev;
              const next = { ...prev };
              delete next[agent.id];
              return next;
            });
          } catch (e) {
            if (
              !enabledSetRef.current.has(agent.id) ||
              (providerEpochRef.current[agent.id] ?? 0) !== reqEpoch ||
              usageReqSeqRef.current[agent.id] !== reqSeq
            ) {
              return;
            }
            setUsageErrMap((prev) => ({ ...prev, [agent.id]: String(e) }));
          }
          return;
        }

        try {
          const u = await invoke<Usage>("local_usage", {
            id: agent.id,
            force: force || undefined,
          });
          if (
            !enabledSetRef.current.has(agent.id) ||
            (providerEpochRef.current[agent.id] ?? 0) !== reqEpoch ||
            usageReqSeqRef.current[agent.id] !== reqSeq
          ) {
            return;
          }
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
          if (
            !enabledSetRef.current.has(agent.id) ||
            (providerEpochRef.current[agent.id] ?? 0) !== reqEpoch ||
            usageReqSeqRef.current[agent.id] !== reqSeq
          ) {
            return;
          }
          setUsageErrMap((prev) => ({ ...prev, [agent.id]: String(e) }));
          setUsageStates((prev) => ({ ...prev, [agent.id]: "error" }));
        }
      }),
    ).then(() => undefined);

    usageInFlightRef.current = run;
    try {
      await run;
    } finally {
      if (usageInFlightRef.current === run) {
        usageInFlightRef.current = null;
      }
    }
  }, [settings, chosen]);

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
      if (document.visibilityState !== "visible") return;
      setNow(Math.floor(Date.now() / 1000));
      void pollUsageAll();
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

  const reportQuota = useCallback((id: string, failures: number, result?: QuotaRefreshResult) => {
    const q = result?.quota;
    const yuan = q?.balances?.find(b => ["CNY", "RMB"].includes(b.currency.toUpperCase()));
    const usd = q?.balances?.find(b => b.currency.toUpperCase() === "USD");
    checkAlerts(id, {
      provider: getProviderSpec(id).shortName,
      account: q?.account_id || q?.account || id,
      failures,
      live: Boolean(result?.fresh && q && q.source_kind === "live_query"),
      yuan: yuan ? Number(yuan.total_balance) : undefined,
      usd: usd ? Number(usd.total_balance) : undefined,
      windows: (q?.windows ?? []).flatMap(w => {
        const percent = windowRemainingPercent(w);
        return w.disabled || percent == null ? [] : [
          { key: windowStableKey(w), title: windowTitle(w), percent, reset: w.reset },
        ];
      }),
    });
  }, [checkAlerts]);

  const clearDeepSeekQuotaClientState = useCallback(() => {
    localStorage.removeItem("agent-use-alerts:deepseek");
    providerEpochRef.current.deepseek =
      (providerEpochRef.current.deepseek ?? 0) + 1;
    quotaInFlightRef.current.deepseek = false;
    quotaRetryAtRef.current.deepseek = 0;
    autoBackoffUntilRef.current.deepseek = 0;
    autoFailCountRef.current.deepseek = 0;
    setQuotaMap((prev) => {
      if (!("deepseek" in prev)) return prev;
      const copy = { ...prev };
      delete copy.deepseek;
      return copy;
    });
  }, []);

  const refreshProviderQuota = useCallback(
    async (id: string, trigger: "manual" | "auto" = "manual") => {
      if (!supportsQuota(id)) return false;
      if (!enabledSetRef.current.has(id)) return false;
      const nowMs = Date.now();
      const retryUntil = quotaRetryAtRef.current[id] ?? 0;
      if (nowMs < retryUntil) {
        return false;
      }
      if (trigger === "auto" && nowMs < (autoBackoffUntilRef.current[id] ?? 0)) {
        return false;
      }
      if (quotaInFlightRef.current[id]) return false;

      const reqEpoch = providerEpochRef.current[id] ?? 0;
      quotaInFlightRef.current[id] = true;
      setQuotaMap((prev) => ({
        ...prev,
        [id]: {
          quota: prev[id]?.quota ?? null,
          fresh: prev[id]?.fresh ?? false,
          busy: true,
          err: "",
          note: prev[id]?.note ?? "",
          retryAt: 0,
        },
      }));
      try {
        const res = await invoke<QuotaRefreshResult>("refresh_provider_quota", {
          id,
        });
        if (
          !enabledSetRef.current.has(id) ||
          (providerEpochRef.current[id] ?? 0) !== reqEpoch
        ) {
          return false;
        }
        // The backend may detect an external key change even if this view
        // did not initiate it. Never clear a newer request's state.
        if (res.stale && id === "deepseek") {
          clearDeepSeekQuotaClientState();
          return false;
        }
        const errMsg = res.error ?? "";
        if (errMsg) {
          const isRateLimited =
            errMsg.includes("限流") || errMsg.includes("429");
          const baseSecs =
            res.retry_after_secs ?? (isRateLimited ? 300 : 120);
          const failures = (autoFailCountRef.current[id] ?? 0) + 1;
          autoFailCountRef.current[id] = failures;
          reportQuota(id, failures);
          const backoffMs = Math.min(
            30 * 60_000,
            baseSecs * 1000 * Math.pow(2, Math.min(failures - 1, 4)),
          );
          autoBackoffUntilRef.current[id] = Date.now() + backoffMs;
          const hardRetryAt = isRateLimited
            ? Date.now() + baseSecs * 1000
            : 0;
          if (hardRetryAt > 0) {
            quotaRetryAtRef.current[id] = hardRetryAt;
          }
          setQuotaMap((prev) => ({
            ...prev,
            [id]: {
              quota: res.quota,
              fresh: false,
              busy: false,
              err: errMsg,
              note: res.message ?? "",
              retryAt: hardRetryAt,
            },
          }));
          return false;
        }
        quotaRetryAtRef.current[id] = 0;
        autoBackoffUntilRef.current[id] = 0;
        autoFailCountRef.current[id] = 0;
        reportQuota(id, 0, res);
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
        return true;
      } catch (err) {
        if (
          !enabledSetRef.current.has(id) ||
          (providerEpochRef.current[id] ?? 0) !== reqEpoch
        ) {
          return false;
        }
        const msg = String(err);
        const isRateLimited = msg.includes("限流") || msg.includes("429");
        const failures = (autoFailCountRef.current[id] ?? 0) + 1;
        autoFailCountRef.current[id] = failures;
        reportQuota(id, failures);
        const baseMs = isRateLimited ? 300_000 : 120_000;
        const backoffMs = Math.min(
          30 * 60_000,
          baseMs * Math.pow(2, Math.min(failures - 1, 4)),
        );
        autoBackoffUntilRef.current[id] = Date.now() + backoffMs;
        const retryAt = isRateLimited ? Date.now() + 300_000 : 0;
        if (retryAt > 0) {
          quotaRetryAtRef.current[id] = retryAt;
        }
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
        return false;
      } finally {
        if ((providerEpochRef.current[id] ?? 0) === reqEpoch) {
          quotaInFlightRef.current[id] = false;
        }
      }
    },
    [reportQuota, clearDeepSeekQuotaClientState],
  );

  // Load cached quotas and poll enabled quota providers:
  // - Live CLI/API providers (Codex, Antigravity with `agy`, DeepSeek API): 5 min interval + exponential failure backoff
  // - Desktop-only Antigravity (local statusLine file): 30 sec check
  const deepseekConfigured = deepseekStatus?.configured ?? false;
  useEffect(() => {
    if (!confirmed || !settings) return;
    const enabledQuotaAgents = found.filter(
      (a) =>
        settings.enabled.includes(a.id) &&
        a.status !== "history" &&
        supportsQuota(a.id) &&
        (a.id !== "deepseek" || deepseekConfigured),
    );
    const timers: number[] = [];
    for (const agent of enabledQuotaAgents) {
      const reqEpoch = providerEpochRef.current[agent.id] ?? 0;
      void invoke<Quota | null>("last_provider_quota", { id: agent.id })
        .then((cached) => {
          if (
            !enabledSetRef.current.has(agent.id) ||
            (providerEpochRef.current[agent.id] ?? 0) !== reqEpoch
          ) {
            return;
          }
          setQuotaMap((prev) => {
            const existing = prev[agent.id];
            // Never clobber an already-loaded/fresh response from a concurrent key-switch refresh with null.
            if (existing?.fresh || (cached == null && existing?.quota != null)) {
              return prev;
            }
            return {
              ...prev,
              [agent.id]: {
                quota: cached ?? existing?.quota ?? null,
                fresh: existing?.fresh ?? false,
                busy: existing?.busy ?? false,
                err: existing?.err ?? "",
                note: existing?.note ?? "",
                retryAt:
                  quotaRetryAtRef.current[agent.id] ?? existing?.retryAt ?? 0,
              },
            };
          });
        })
        .catch(() => {})
        .finally(() => {
          if (
            enabledSetRef.current.has(agent.id) &&
            (providerEpochRef.current[agent.id] ?? 0) === reqEpoch
          ) {
            void refreshProviderQuota(agent.id, "auto");
          }
        });
      const usesLiveApi =
        agent.id === "codex" ||
        agent.id === "deepseek" ||
        (agent.id === "antigravity" && Boolean(agent.binary));
      const interval = usesLiveApi ? 300_000 : 30_000;
      timers.push(
        window.setInterval(() => {
          void refreshProviderQuota(agent.id, "auto");
        }, interval),
      );
    }
    return () => {
      timers.forEach((t) => window.clearInterval(t));
    };
  }, [
    confirmed,
    enabledKey,
    found,
    settings,
    deepseekConfigured,
    refreshProviderQuota,
  ]);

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

  // Per-tab sequence-guarded dashboard stats query so rapid tab switches & failures never leak stats!
  const fetchDashboardStats = useCallback(
    async (tabKey: string) => {
      if (!confirmed) return;
      if (tabKey !== "overview" && !enabledSetRef.current.has(tabKey)) {
        return;
      }
      const seq = (statsReqSeqRef.current[tabKey] ?? 0) + 1;
      statsReqSeqRef.current[tabKey] = seq;
      const tzNow =
        typeof Intl !== "undefined"
          ? Intl.DateTimeFormat().resolvedOptions().timeZone ?? ""
          : "";
      const day = `${localDateKey()}@${tzNow}`;
      const providerArg = tabKey === "overview" ? null : tabKey;

      setStatsByKey((prev) => ({
        ...prev,
        [tabKey]: {
          day,
          data: prev[tabKey]?.day === day ? prev[tabKey].data : null,
          error: "",
          loading: true,
        },
      }));

      try {
        const data = await invoke<DashboardStats>("dashboard_stats", {
          provider: providerArg,
        });
        if (statsReqSeqRef.current[tabKey] !== seq) return;
        const matchesTab =
          tabKey === "overview"
            ? data.provider == null
            : data.provider === tabKey;
        if (!matchesTab) return;
        setStatsByKey((prev) => ({
          ...prev,
          [tabKey]: { day, data, error: "", loading: false },
        }));
      } catch (e) {
        if (statsReqSeqRef.current[tabKey] !== seq) return;
        setStatsByKey((prev) => ({
          ...prev,
          [tabKey]: { day, data: null, error: String(e), loading: false },
        }));
      }
    },
    [confirmed],
  );

  // The local calendar or timezone advances even when no new usage arrives.
  const localTz =
    typeof Intl !== "undefined"
      ? Intl.DateTimeFormat().resolvedOptions().timeZone ?? ""
      : "";
  const dashboardDay = `${localDateKey(new Date(now * 1000))}@${localTz}`;
  const usageSig = useMemo(
    () =>
      Object.entries(usageMap)
        .map(([k, v]) => `${k}:${v.today ?? "n"}:${v.latest_at ?? 0}:${v.dsh_revision ?? ""}`)
        .sort()
        .join("|"),
    [usageMap],
  );

  // Poll lightweight DB data version + DSH scan progress (Items 11 & 15)
  useEffect(() => {
    if (!confirmed) return;
    let active = true;
    const check = async () => {
      try {
        const ver = await invoke<number>("usage_data_version");
        if (active) setDashboardDataVer((prev) => (prev === ver ? prev : ver));
      } catch {
        // ignore
      }
      if (enabledSetRef.current.has("deepseek")) {
        try {
          const sp = await invoke<{
            active: boolean;
            paused: boolean;
            total_files: number;
            completed_files: number;
            error_files: number;
          }>("scan_progress");
          if (active) setScanProg(sp);
        } catch {
          // ignore
        }
      }
    };
    void check();
    const timer = window.setInterval(() => {
      if (document.visibilityState === "visible") void check();
    }, 2000);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, [confirmed, enabledKey]);

  useEffect(() => {
    void fetchDashboardStats(activeTab);
    if (desktopAvailable && activeTab !== "overview") void fetchDashboardStats("overview");
  }, [activeTab, enabledKey, usageSig, dashboardDay, dashboardDataVer, fetchDashboardStats]);

  // Background budget alert evaluation driven by usage/data changes & alert preference changes
  // (never requires opening EconomicsView, respects global toggle & quiet hours, deduplicated).
  useEffect(() => {
    if (!confirmed) return;
    void desktop.checkBudgetAlerts();
  }, [
    confirmed,
    enabledKey,
    usageSig,
    dashboardDay,
    dashboardDataVer,
    desktop.options.alerts.enabled,
    desktop.options.alerts.quiet,
    desktop.options.alerts.start,
    desktop.options.alerts.end,
    desktop.checkBudgetAlerts,
  ]);

  const handleManualRefresh = useCallback(async (all = false, trigger: "manual" | "auto" = "manual") => {
    await pollUsageAll(trigger === "manual");
    if (all || activeTab === "overview") {
      const enabledQuotaIds = chosen.filter(a => a.status !== "history" && supportsQuota(a.id)
        && (a.id !== "deepseek" || deepseekConfigured)).map(a => a.id);
      await Promise.all(
        enabledQuotaIds.map((id) => refreshProviderQuota(id, trigger)),
      );
    } else if (
      supportsQuota(activeTab) &&
      enabledSetRef.current.has(activeTab)
    ) {
      await refreshProviderQuota(activeTab, "manual");
    }
    await fetchDashboardStats(activeTab);
    if (all && activeTab !== "overview") await fetchDashboardStats("overview");
  }, [
    activeTab,
    chosen,
    deepseekConfigured,
    fetchDashboardStats,
    pollUsageAll,
    refreshProviderQuota,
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
      applySettingsState(next);
      setDraft(next.enabled);
      setActiveTab((prev) =>
        prev === "overview" || next.enabled.includes(prev) ? prev : "overview",
      );
      setSettingsOrigin({ tab: "overview" });
      setPageView("dashboard");
      setNewIds([]);
    } catch (e) {
      setError(String(e));
    } finally {
      setPending("idle");
    }
  }

  const handleSaveDeepSeekKey = useCallback(async () => {
    const trimmed = dsKeyInput.trim();
    if (!trimmed) {
      setDsFeedback({ text: "请输入有效的 DeepSeek API Key。", isError: true });
      return;
    }
    setDsBusy(true);
    setDsFeedback(null);
    try {
      const res = await invoke<DeepSeekMutationResponse>(
        "set_deepseek_api_key",
        { apiKey: trimmed },
      );
      setDsKeyInput("");
      clearDeepSeekQuotaClientState();
      setDeepseekStatus(res.status);
      if (res.settings) {
        applySettingsState(res.settings);
      }
      setDraft((prev) =>
        prev.includes("deepseek") ? prev : [...prev, "deepseek"],
      );
      const alreadyEnabled = Boolean(
        res.settings?.enabled.includes("deepseek"),
      );
      if (alreadyEnabled) {
        void refreshProviderQuota("deepseek", "manual");
      }
      setDsFeedback({
        text: alreadyEnabled
          ? "已保存至 macOS 系统钥匙串，已清除旧余额缓存并重新查询。"
          : "已保存至 macOS 系统钥匙串（状态：已配置）。请点击下方「保存选择」以在主页启用 DeepSeek。",
        isError: false,
      });
    } catch (e) {
      setDsKeyInput("");
      setDsFeedback({ text: String(e), isError: true });
    } finally {
      setDsBusy(false);
    }
  }, [
    applySettingsState,
    clearDeepSeekQuotaClientState,
    dsKeyInput,
    refreshProviderQuota,
  ]);

  const handleRemoveDeepSeekKey = useCallback(async () => {
    setDsBusy(true);
    setDsFeedback(null);
    try {
      const res = await invoke<DeepSeekMutationResponse>(
        "remove_deepseek_api_key",
      );
      setDsKeyInput("");
      clearDeepSeekQuotaClientState();
      setDeepseekStatus(res.status);
      if (res.settings) {
        applySettingsState(res.settings);
      }
      if (
        !res.status.configured &&
        !res.status.desktop_installed &&
        res.status.usage_sources.length === 0 &&
        !res.settings?.enabled.includes("deepseek")
      ) {
        setDraft((prev) => prev.filter((id) => id !== "deepseek"));
      }
      setDsFeedback({
        text: res.status.configured
          ? "已移除系统钥匙串中的密钥（当前仍检测到环境变量 DEEPSEEK_API_KEY），旧余额缓存已清除。"
          : "已从 macOS 系统钥匙串移除 API Key，并清除旧账号余额缓存。",
        isError: false,
      });
    } catch (e) {
      setDsFeedback({ text: String(e), isError: true });
    } finally {
      setDsBusy(false);
    }
  }, [applySettingsState, clearDeepSeekQuotaClientState]);

  const handleImportDeepSeekFile = useCallback(
    async (file: File) => {
      setDsBusy(true);
      setDsFeedback(null);
      try {
        const content = await file.text();
        const res = await invoke<DeepSeekImportResponse>(
          "import_deepseek_usage",
          {
            content,
            defaultSource: dsImportSource,
          },
        );
        setDeepseekStatus(res.status);
        if (res.settings) {
          applySettingsState(res.settings);
        }
        const r = res.result;
        const parts: string[] = [];
        if (r.imported > 0 || r.updated === 0) {
          parts.push(`导入 ${r.imported} 条`);
        }
        if (r.malformed_lines > 0) {
          parts.push(`格式错误 ${r.malformed_lines} 条`);
        }
        if (r.updated > 0) parts.push(`更新用量 ${r.updated} 条`);
        if (r.in_progress > 0)
          parts.push(`流式进行中 ${r.in_progress} 条（未计入已核验）`);
        if (r.duplicates > 0) parts.push(`跳过重复 ${r.duplicates} 条`);
        if (r.skipped_other_platform > 0)
          parts.push(`跳过其他平台 ${r.skipped_other_platform} 条`);
        if (r.unverifiable > 0) parts.push(`无法核验 ${r.unverifiable} 条`);
        if (r.cross_client_overlaps > 0)
          parts.push(`跨客户端重叠 ${r.cross_client_overlaps} 条（总览自动去重）`);
        if (r.total_tokens_imported !== 0) {
          parts.push(`核验增量 ${r.total_tokens_imported > 0 ? "+" : ""}${r.total_tokens_imported.toLocaleString()} Tokens`);
        }
        const nothingUsable =
          r.imported === 0 &&
          r.updated === 0 &&
          r.duplicates === 0 &&
          r.in_progress === 0;
        setDsFeedback({
          text: `导入完成：${parts.join("，")}。`,
          isError: nothingUsable,
        });
        await pollUsageAll();
        void fetchDashboardStats("overview");
        if (enabledSetRef.current.has("deepseek")) {
          void fetchDashboardStats("deepseek");
        }
      } catch (e) {
        setDsFeedback({ text: `导入失败：${String(e)}`, isError: true });
      } finally {
        setDsBusy(false);
      }
    },
    [applySettingsState, dsImportSource, fetchDashboardStats, pollUsageAll],
  );

  const togglePin = useCallback(async () => {
    if (pinBusyRef.current) return;
    pinBusyRef.current = true;
    const prev = pinned;
    const next = !prev;
    try {
      if (hasTauriRuntime()) {
        await invoke("set_always_on_top", { pinned: next });
      }
      setPinned(next);
    } catch (err) {
      setPinned(prev);
      setError(`切换置顶状态失败：${String(err)}`);
    } finally {
      pinBusyRef.current = false;
    }
  }, [pinned]);

  const toggleCompact = useCallback(async () => {
    if (compactBusyRef.current) return;
    compactBusyRef.current = true;
    const prev = compact;
    const next = !prev;
    try {
      if (hasTauriRuntime()) {
        await invoke("set_compact_mode", { compact: next });
      }
      setCompact(next);
    } catch (err) {
      setCompact(prev);
      setError(`切换迷你状态条失败：${String(err)}`);
    } finally {
      compactBusyRef.current = false;
    }
  }, [compact]);

  const handleDragMouseDown = useCallback(
    (e: ReactMouseEvent<HTMLElement>) => {
      if (e.button !== 0) return;
      const target = e.target as HTMLElement | null;
      if (target?.closest("button, a, input, summary, details, [role='tab']")) {
        return;
      }
      if (hasTauriRuntime()) {
        void invoke("start_window_drag").catch(() => {});
      }
    },
    [],
  );

  const handleCloseWindow = useCallback(() => {
    if (hasTauriRuntime()) {
      void invoke("close_window").catch(() => {});
    }
  }, []);

  // ALL remaining derived memos MUST stay strictly ABOVE any early return (e.g. `if (compact)`).
  const activeAgent = useMemo(
    () =>
      activeTab === "overview"
        ? null
        : orderedTabs.find((a) => a.id === activeTab) ?? null,
    [activeTab, orderedTabs],
  );

  const tabStats = statsByKey[activeTab];
  const activeStatsEntry = tabStats?.day === dashboardDay ? tabStats : null;
  const activeStats = useMemo(() => {
    const d = activeStatsEntry?.data ?? null;
    if (!d) return null;
    if (activeTab === "overview") return d.provider == null ? d : null;
    return d.provider === activeTab ? d : null;
  }, [activeStatsEntry, activeTab]);

  const overview = statsByKey.overview;
  const menuPayload = desktopAvailable ? menuSnapshot(
    confirmed ? orderedTabs : [], desktop.options, quotaMap, usageMap,
    overview?.day === dashboardDay ? overview.data : null, now, quotaDisplayMode,
  ) : "";
  useEffect(() => {
    if (menuPayload) void invoke("update_menu", { payload: menuPayload }).catch(e => setError(String(e)));
  }, [menuPayload]);

  // Item 38: Keyboard shortcuts (Cmd/Ctrl+, Settings; Cmd/Ctrl+H History; Cmd/Ctrl+Shift+P Privacy Mode)
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (!(e.metaKey || e.ctrlKey)) return;
      if (e.key === ",") {
        e.preventDefault();
        if (settings && pageView !== "settings") {
          setSettingsOrigin({ tab: activeTab });
          setDraft(settings.enabled);
          setUnsavedLeavePrompt(false);
          setPageView("settings");
        }
      } else if (e.key.toLowerCase() === "h" && !e.shiftKey) {
        e.preventDefault();
        if (settings?.confirmed && pageView !== "history") {
          setHistoryOrigin(pageView === "settings" ? { view: "settings" } : { view: "dashboard", tab: activeTab });
          setHistoryProvider(activeTab === "overview" ? null : activeTab);
          setHistoryGranularity(null);
          setPageView("history");
        }
      } else if (e.key.toLowerCase() === "p" && e.shiftKey) {
        e.preventDefault();
        setPrivacyMode((v) => !v);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [activeTab, pageView, settings]);

  useEffect(() => {
    if (!desktopAvailable) return;
    const onAction = (event: Event) => {
      const action = (event as CustomEvent<string>).detail;
      if (action === "refresh" || action === "wake") {
        setNow(Math.floor(Date.now() / 1000));
        if (confirmed) void handleManualRefresh(true, action === "wake" ? "auto" : "manual");
        return;
      }
      if (compact) void toggleCompact();
      if (busy || !settings) return;
      if (action === "settings" && pageView !== "settings") {
        if (pageView !== "history" || historyOrigin.view !== "settings") {
          setSettingsOrigin({ tab: activeTab });
          setDraft(settings.enabled);
        }
        setUnsavedLeavePrompt(false);
        setPageView("settings");
      } else if (action === "history" || action === "history-day" || action === "history-month") {
        if (confirmed) {
          setHistoryOrigin(pageView === "settings" ? { view: "settings" } : { view: "dashboard", tab: activeTab });
          setHistoryProvider(null);
          setHistoryGranularity(action === "history-month" ? "month" : action === "history-day" ? "day" : null);
          setPageView("history");
        }
      } else if (action.startsWith("provider:") && confirmed) {
        const pid = action.slice("provider:".length);
        setActiveTab(pid);
        setPageView("dashboard");
      }
    };
    window.addEventListener("agent-menu", onAction);
    return () => window.removeEventListener("agent-menu", onAction);
  }, [activeTab, busy, compact, confirmed, handleManualRefresh, historyOrigin, pageView, settings, toggleCompact]);

  // Mini pill ONLY targets enabled agents in the same priority order as homepage tabs.
  const pillTargetAgent = useMemo(() => {
    if (activeTab !== "overview") {
      const foundTab = orderedTabs.find((a) => a.id === activeTab);
      if (foundTab) return foundTab;
    }
    return (
      orderedTabs.find(
        (a) =>
          a.status !== "history" &&
          ((quotaMap[a.id]?.quota?.windows?.length ?? 0) > 0 ||
            (a.id === "deepseek" &&
              (quotaMap[a.id]?.quota?.balances?.length ?? 0) > 0)),
      ) ??
      orderedTabs[0] ??
      null
    );
  }, [activeTab, orderedTabs, quotaMap]);

  const pillSummary = useMemo(() => {
    if (!pillTargetAgent) {
      return {
        tone: "muted" as QuotaTone,
        label: "Agent Use",
        value: "未启用监控",
        sub: "",
      };
    }
    const q =
      enabledSet.has(pillTargetAgent.id) &&
      pillTargetAgent.status !== "history"
        ? quotaMap[pillTargetAgent.id]?.quota
        : null;
    if (pillTargetAgent.id === "deepseek") {
      const qs =
        enabledSet.has("deepseek") && pillTargetAgent.status !== "history"
          ? quotaMap.deepseek
          : undefined;
      const dsBal = describeDeepSeekBalance(q ?? null);
      if (dsBal.hasBalance && q && qs?.err) {
        return {
          tone: "warn" as QuotaTone,
          label: "DeepSeek",
          value: `上次金额 ${dsBal.compactJoined}`,
          sub: `上次 ${formatDateTime(q.checked_at)}`,
        };
      }
      return {
        tone: dsBal.tone,
        label: "DeepSeek",
        value: dsBal.hasBalance
          ? `剩余金额 ${dsBal.compactJoined}`
          : "余额待读取",
        sub: dsBal.apiAvailable === false ? "API 不可调用" : "",
      };
    }
    if (q && q.windows.length > 0) {
      const win = resolveSelectedWindow(
        q.windows,
        selectedWindowKeyByProvider[pillTargetAgent.id],
      );
      if (win) {
        const desc = describeWindowValue(win, desktop.options.alerts, quotaDisplayMode);
        const sub = desc.isDisabled
          ? "已停用"
          : win.reset != null
            ? formatResetPill(win.reset - now)
            : desc.remPct === 100
              ? "满额"
              : shortName(pillTargetAgent);
        return {
          tone: desc.tone,
          label: windowPillTitle(win),
          value: desc.compactValue,
          sub,
        };
      }
    }
    const u = usageMap[pillTargetAgent.id];
    const todayInfo = u
      ? describeActivity(
          u.today,
          u.today_complete_steps,
          u.today_incomplete_steps,
          u.today_legacy_steps,
        )
      : describeActivity(null, 0, 0, 0);
    return {
      tone: "healthy" as QuotaTone,
      label: shortName(pillTargetAgent),
      value: todayInfo.compact,
      sub: "今日 Token",
    };
  }, [
    pillTargetAgent,
    desktop.options.alerts,
    enabledSet,
    quotaMap,
    selectedWindowKeyByProvider,
    usageMap,
    now,
    quotaDisplayMode,
  ]);

  const localFooterLatestSec = useMemo(() => {
    if (activeAgent) {
      const enabled = enabledSet.has(activeAgent.id);
      const isHist =
        activeAgent.status === "data" || activeAgent.status === "history";
      if (!enabled && !isHist) return null;
      return usageMap[activeAgent.id]?.latest_at ?? null;
    }
    let maxAt: number | null = null;
    for (const a of chosen) {
      const at = usageMap[a.id]?.latest_at;
      if (at != null && (maxAt == null || at > maxAt)) {
        maxAt = at;
      }
    }
    return maxAt;
  }, [activeAgent, enabledSet, usageMap, chosen]);

  // Compact Mini Floating Pill Mode (strictly AFTER all hooks!)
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
          <span
            className={`mini-ring tone-${pillSummary.tone}`}
            aria-hidden="true"
          />
          <span className="mini-label">{pillSummary.label}</span>
          <strong className="mini-value">{pillSummary.value}</strong>
          {pillSummary.sub && (
            <span className="mini-sub">{pillSummary.sub}</span>
          )}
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

  const activeEnabled = activeAgent ? enabledSet.has(activeAgent.id) : false;
  const activeQuotaState =
    activeAgent && activeEnabled && activeAgent.status !== "history"
      ? quotaMap[activeAgent.id]
      : undefined;
  const activeUsage =
    activeAgent &&
    (activeEnabled ||
      activeAgent.status === "data" ||
      activeAgent.status === "history")
      ? usageMap[activeAgent.id]
      : undefined;
  const activeUsageErr =
    activeAgent && activeEnabled ? usageErrMap[activeAgent.id] ?? "" : "";

  const activeCooldownActive = Boolean(
    activeQuotaState && activeQuotaState.retryAt > now * 1000,
  );
  const activeCooldownSec = activeQuotaState
    ? Math.max(0, Math.ceil((activeQuotaState.retryAt - now * 1000) / 1000))
    : 0;

  const anyQuotaBusy =
    activeTab === "overview"
      ? chosen.some((a) => Boolean(quotaMap[a.id]?.busy))
      : Boolean(activeQuotaState?.busy);

  const deepSeekTab = pageView === "dashboard" && activeAgent?.id === "deepseek";
  const dsSources = usageMap.deepseek?.deepseek_sources ?? deepseekStatus?.usage_sources ?? [];
  const dshActive = usageMap.deepseek?.status === "active" && !usageErrMap.deepseek;
  const usageChosen = chosen.filter((a) => supportsLocalUsage(a.id) && (!deepSeekTab || a.id === "deepseek"));
  const hasErrorState = usageChosen.some((a) => usageStates[a.id] === "error");
  const hasPartialState = usageChosen.some(
    (a) => usageStates[a.id] === "partial",
  );
  const hasActiveState = usageChosen.some(
    (a) => usageStates[a.id] === "active",
  );

  const onlyDeepSeekEnabled =
    chosen.length > 0 && chosen.every((a) => a.id === "deepseek");

  const footerLocalText = deepSeekTab
    ? hasErrorState ? "DeepSeek 用量读取失败"
      : hasPartialState ? "部分 DSH 日志不可读 · 正在重试"
      : dshActive
        ? localFooterLatestSec != null
          ? `DSH 自动同步 · 最近记录 ${formatDateTime(localFooterLatestSec)}`
          : "DSH 自动同步 · 等待首次用量记录"
        : localFooterLatestSec != null
          ? `本地历史 · 最近记录 ${formatDateTime(localFooterLatestSec)}`
          : "等待 DSH 日志或手动导入"
    : hasErrorState
    ? "本地采集读取失败"
    : hasPartialState
      ? localFooterLatestSec != null
        ? `部分日志不可读 · 最近记录 ${formatDateTime(localFooterLatestSec)}`
        : "部分日志不可读"
      : localFooterLatestSec != null
        ? `本地日志最近记录 ${formatDateTime(localFooterLatestSec)}`
        : hasActiveState
          ? "本地增量监听中"
          : onlyDeepSeekEnabled
            ? "尚无可核验的用量记录"
            : usageChosen.length > 0
              ? "等待首次对话记录"
              : "尚未启用监控平台";

  const refreshBtnTitle =
    activeTab !== "overview" && activeCooldownActive && activeQuotaState
      ? `额度查询冷却至 ${formatClockHMS(Math.ceil(activeQuotaState.retryAt / 1000))}，点击仅刷新本地用量`
      : "刷新额度与本地用量";

  const historyReturnTarget =
    historyOrigin.view === "settings"
      ? ({ view: "settings" } as const)
      : ({
          view: "dashboard",
          tab: resolveDashboardTab(historyOrigin.tab),
        } as const);

  const historyBackLabel =
    historyReturnTarget.view === "settings"
      ? "返回设置"
      : historyReturnTarget.tab === "overview"
        ? "返回总览"
        : `返回 ${shortName(
            orderedTabs.find((a) => a.id === historyReturnTarget.tab) ?? {
              id: historyReturnTarget.tab,
              name: historyReturnTarget.tab,
              status: "installed",
              binary: null,
            },
          )}`;

  const settingsReturnTab = resolveDashboardTab(settingsOrigin.tab);
  const settingsBackLabel =
    settingsReturnTab === "overview"
      ? "返回总览"
      : `返回 ${shortName(
          orderedTabs.find((a) => a.id === settingsReturnTab) ?? {
            id: settingsReturnTab,
            name: settingsReturnTab,
            status: "installed",
            binary: null,
          },
        )}`;

  const hasUnsavedSelection = useMemo(() => {
    if (!settings) return false;
    const a = [...settings.enabled].sort().join(",");
    const b = [...draft].sort().join(",");
    return a !== b;
  }, [settings, draft]);

  const handleBackNavigation = () => {
    setError("");
    if (pageView === "history") {
      setHistoryGranularity(null);
      if (historyReturnTarget.view === "settings") {
        setPageView("settings");
      } else {
        setActiveTab(historyReturnTarget.tab);
        setPageView("dashboard");
      }
      return;
    }
    if (pageView === "settings") {
      if (settings?.confirmed) {
        if (hasUnsavedSelection) {
          setUnsavedLeavePrompt(true);
          return;
        }
        setUnsavedLeavePrompt(false);
        setActiveTab(settingsReturnTab);
        setPageView("dashboard");
      }
      return;
    }
    if (activeTab !== "overview") {
      setActiveTab("overview");
    }
  };

  return (
    <div className="viewport-stage">
      <div className="obsidian-card" data-view={pageView} data-privacy={privacyMode ? "1" : "0"}>
        {/* Top Chrome / Titlebar (Draggable) */}
        <header className="card-topbar" onMouseDown={handleDragMouseDown}>
          <div className="topbar-left">
            {pageView === "dashboard" ? (
              activeTab === "overview" ? (
                <span className="topbar-title topbar-title-home">用量统计</span>
              ) : (
                <>
                  <button
                    type="button"
                    className="pill-nav-btn"
                    disabled={busy}
                    onClick={handleBackNavigation}
                  >
                    <BackChevronIcon />
                    <span>返回总览</span>
                  </button>
                  <span className="topbar-title">用量统计</span>
                </>
              )
            ) : pageView === "history" ? (
              <>
                <button
                  type="button"
                  className="pill-nav-btn"
                  disabled={busy}
                  onClick={handleBackNavigation}
                >
                  <BackChevronIcon />
                  <span>{historyBackLabel}</span>
                </button>
                <span className="topbar-title">历史用量</span>
              </>
            ) : (
              <>
                {settings?.confirmed && (
                  <button
                    type="button"
                    className="pill-nav-btn"
                    disabled={busy}
                    onClick={handleBackNavigation}
                  >
                    <BackChevronIcon />
                    <span>{settingsBackLabel}</span>
                  </button>
                )}
                <span
                  className={
                    settings?.confirmed
                      ? "topbar-title"
                      : "topbar-title topbar-title-home"
                  }
                >
                  平台与设置
                </span>
              </>
            )}
          </div>

          <div className="topbar-right">
            <button
              type="button"
              className={privacyMode ? "pill-nav-btn topbar-action-btn active" : "pill-nav-btn topbar-action-btn"}
              onClick={() => setPrivacyMode((v) => !v)}
              title="截图隐私模式（⌘⇧P）：隐藏账号、项目与本机路径"
              aria-pressed={privacyMode}
            >
              <span>{privacyMode ? "隐私中" : "隐私"}</span>
            </button>
            <button
              type="button"
              className="pill-nav-btn topbar-action-btn"
              onClick={() => setQuotaDisplayMode((m) => (m === "remaining" ? "used" : "remaining"))}
              title="切换额度显示口径：剩余百分比 / 已用百分比"
            >
              <span>{quotaDisplayMode === "remaining" ? "显剩余" : "显已用"}</span>
            </button>
            {pageView === "dashboard" && settings?.confirmed && (
              <button
                type="button"
                className="pill-nav-btn topbar-action-btn"
                disabled={!settings || busy}
                onClick={() => {
                  setHistoryOrigin({ view: "dashboard", tab: activeTab });
                  setHistoryProvider(
                    activeTab === "overview" ? null : activeTab,
                  );
                  setHistoryGranularity(null);
                  setPageView("history");
                  setError("");
                }}
              >
                <HistoryIcon />
                <span>历史明细</span>
              </button>
            )}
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
              title={desktopAvailable ? "隐藏到菜单栏（⌘Q 退出）" : "关闭窗口"}
              aria-label={desktopAvailable ? "隐藏到菜单栏" : "关闭窗口"}
            >
              <CloseIcon />
            </button>
          </div>
        </header>

        {/* Row 2: Overview + Enabled Platform Selector Pills */}
        {pageView === "dashboard" && settings?.confirmed && found.length > 0 && (
          <nav className="provider-strip" aria-label="平台切换">
            <button
              type="button"
              className={
                activeTab === "overview" ? "tab-pill active" : "tab-pill"
              }
              aria-current={activeTab === "overview" ? "page" : undefined}
              onClick={() => setActiveTab("overview")}
            >
              <OverviewBarsIcon />
              <span>总览</span>
            </button>

            <div className="provider-pills-group">
              {orderedTabs.map((agent) => {
                const isSelected = activeTab === agent.id;
                return (
                  <button
                    key={agent.id}
                    type="button"
                    className={
                      isSelected
                        ? "tab-pill provider-tab active"
                        : "tab-pill provider-tab"
                    }
                    aria-current={isSelected ? "page" : undefined}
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
              <span>{redactSensitiveText(error, privacyMode)}</span>
              {!settings ? (
                <button
                  type="button"
                  className="mini-action-btn"
                  onClick={() => void loadSettings(false)}
                >
                  重试
                </button>
              ) : (
                <button
                  type="button"
                  className="mini-action-btn"
                  onClick={() => setError("")}
                >
                  关闭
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
                    个本机工具。平台勾选需点击底部「保存选择」生效；下方桌面偏好与外观即时生效。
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

              {unsavedLeavePrompt && hasUnsavedSelection && (
                <div className="unsaved-banner" role="alert">
                  <span>平台勾选修改尚未保存，离开将丢失未保存选择。</span>
                  <div className="bridge-btn-row">
                    <button
                      type="button"
                      className="primary-pill-btn"
                      onClick={async () => {
                        setUnsavedLeavePrompt(false);
                        await saveSelection();
                      }}
                    >
                      保存并离开
                    </button>
                    <button
                      type="button"
                      className="mini-action-btn"
                      onClick={() => {
                        setUnsavedLeavePrompt(false);
                        setDraft(settings.enabled);
                        setActiveTab(settingsReturnTab);
                        setPageView("dashboard");
                      }}
                    >
                      放弃修改
                    </button>
                    <button
                      type="button"
                      className="mini-action-btn"
                      onClick={() => setUnsavedLeavePrompt(false)}
                    >
                      留在此页
                    </button>
                  </div>
                </div>
              )}

              <div className="settings-list">
                {found.filter((a) => !isDiscoveryOnlyProvider(a.id)).map((a) => {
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
                          <span
                            className={
                              a.id === "deepseek" && deepseekStatus?.configured
                                ? "tag-pill tag-ok"
                                : "tag-pill"
                            }
                          >
                            {statusText(a, deepseekStatus)}
                          </span>
                        </div>
                        <small>{capability(a.id, deepseekStatus)}</small>
                      </div>
                      {dbHistoryOnly ? (
                        <button
                          type="button"
                          className="mini-action-btn"
                          onClick={(e) => {
                            e.preventDefault();
                            setHistoryOrigin({ view: "settings" });
                            setHistoryProvider(a.id);
                            setPageView("history");
                            setError("");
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
                          <span
                            className="obs-switch-track"
                            aria-hidden="true"
                          />
                        </span>
                      )}
                    </label>
                  );
                })}
                {found.some((a) => isDiscoveryOnlyProvider(a.id)) && (
                  <details className="obs-details" open>
                    <summary>
                      仅支持安装发现的平台（{found.filter((a) => isDiscoveryOnlyProvider(a.id)).length}，暂不猜测未公开用量）
                    </summary>
                    <div className="settings-list" style={{ marginTop: 8 }}>
                      {found.filter((a) => isDiscoveryOnlyProvider(a.id)).map((a) => (
                        <div className="settings-row" key={a.id}>
                          <ProviderBadge id={a.id} size="md" />
                          <div className="settings-row-info">
                            <div className="settings-row-title">
                              <strong>{a.name}</strong>
                              <span className="tag-pill">仅识别安装</span>
                            </div>
                            <small>{capability(a.id, deepseekStatus)}</small>
                          </div>
                        </div>
                      ))}
                    </div>
                  </details>
                )}
                {!found.some((a) => a.id === "deepseek") && (
                  <div className="settings-row" data-deepseek-connect-row="true">
                    <ProviderBadge id="deepseek" size="md" />
                    <div className="settings-row-info">
                      <div className="settings-row-title">
                        <strong>DeepSeek</strong>
                        <span className="tag-pill">未连接 API</span>
                      </div>
                      <small>{capability("deepseek", deepseekStatus)}</small>
                    </div>
                    <button
                      type="button"
                      className="mini-action-btn"
                      disabled={busy || dsBusy}
                      onClick={() => {
                        dsKeyInputRef.current?.focus();
                        dsKeyInputRef.current?.scrollIntoView({
                          behavior: "smooth",
                          block: "center",
                        });
                      }}
                    >
                      连接 DeepSeek API
                    </button>
                  </div>
                )}
              </div>

              {/* DeepSeek API Credential & Verified Usage Import Panel */}
              <div className="ds-settings-card" data-deepseek-settings="true">
                <div className="ds-settings-head">
                  <div className="ds-settings-head-left">
                    <ProviderBadge id="deepseek" size="xs" />
                    <div>
                      <div className="settings-row-title">
                        <strong>连接 DeepSeek API</strong>
                        <span
                          className={
                            deepseekStatus?.configured
                              ? "tag-pill tag-ok"
                              : "tag-pill"
                          }
                        >
                          {deepseekStatus?.configured ? "已配置" : "未配置"}
                        </span>
                        {deepseekStatus?.configured && (
                          <span className="tag-pill">
                            {deepseekStatus.source === "keychain"
                              ? "macOS 系统钥匙串"
                              : "环境变量 DEEPSEEK_API_KEY"}
                          </span>
                        )}
                      </div>
                      <p className="sub-copy">
                        API Key 保存在 macOS 系统钥匙串，不写入 SQLite 或日志；访达打开后可随时更换或移除。
                      </p>
                    </div>
                  </div>
                </div>

                <div className="ds-settings-block">
                  <div className="ds-key-form">
                    <input
                      ref={dsKeyInputRef}
                      type="password"
                      className="ds-key-input"
                      autoComplete="off"
                      spellCheck={false}
                      placeholder={
                        deepseekStatus?.configured
                          ? "输入新的 DeepSeek API Key 以更换"
                          : "输入 DeepSeek API Key（仅保存在系统钥匙串）"
                      }
                      aria-label="DeepSeek API Key"
                      value={dsKeyInput}
                      disabled={dsBusy}
                      onChange={(e) => setDsKeyInput(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") {
                          e.preventDefault();
                          void handleSaveDeepSeekKey();
                        }
                      }}
                    />
                    <button
                      type="button"
                      className="mini-action-btn"
                      disabled={dsBusy || !dsKeyInput.trim()}
                      onClick={() => void handleSaveDeepSeekKey()}
                    >
                      {deepseekStatus?.configured ? "更换密钥" : "保存密钥"}
                    </button>
                    {deepseekStatus?.source === "keychain" && (
                      <button
                        type="button"
                        className="mini-action-btn btn-danger"
                        disabled={dsBusy}
                        onClick={() => void handleRemoveDeepSeekKey()}
                      >
                        移除密钥
                      </button>
                    )}
                  </div>
                </div>

                <div className="ds-settings-block">
                  <div className="settings-row-title">
                    <strong>DeepSeek 用量记录</strong>
                    <span className="tag-pill">JSON / JSONL / SSE</span>
                  </div>
                  <p className="sub-copy">
                    启用 DeepSeek 后自动读取本机 DSH 桌面端和命令行会话，统计保存在本机，包含缓存读写。余额按当前 API Key 查询，日志覆盖本机各账号。<br />
                    手动导入需包含响应 ID、时间戳与官方 <code>usage</code>；重复导入或经 Codex/Claude 产生的相同响应会自动去重。
                  </p>
                  <div className="ds-import-controls">
                    <select
                      className="ds-select"
                      aria-label="默认用量来源"
                      value={dsImportSource}
                      disabled={dsBusy}
                      onChange={(e) =>
                        setDsImportSource(
                          e.target.value as
                            | "open_platform_api"
                            | "third_party_client"
                            | "web_or_desktop",
                        )
                      }
                    >
                      <option value="open_platform_api">开放平台 API</option>
                      <option value="third_party_client">第三方客户端</option>
                      <option value="web_or_desktop">网页/桌面聊天</option>
                    </select>
                    <input
                      ref={dsFileInputRef}
                      type="file"
                      accept=".json,.jsonl,.txt,.log,.sse"
                      className="ds-file-input-hidden"
                      aria-label="选择 DeepSeek 用量记录文件"
                      onChange={(e) => {
                        const file = e.target.files?.[0];
                        e.target.value = "";
                        if (file) void handleImportDeepSeekFile(file);
                      }}
                    />
                    <button
                      type="button"
                      className="mini-action-btn"
                      disabled={dsBusy}
                      onClick={() => dsFileInputRef.current?.click()}
                    >
                      {dsBusy ? "处理中…" : "选择记录文件导入"}
                    </button>
                  </div>

                  {dsSources.length > 0 && (
                    <div className="ds-source-chips">
                      <span className="section-sub">已入库来源：</span>
                      {dsSources.map((s) => (
                        <span className="tag-pill" key={s.source}>
                          {s.label} · {s.records} 次 ·{" "}
                          {s.tokens.toLocaleString()}
                        </span>
                      ))}
                    </div>
                  )}

                  {dsFeedback && (
                    <div
                      role="status"
                      className={
                        dsFeedback.isError
                          ? "ds-feedback is-error"
                          : "ds-feedback"
                      }
                    >
                      {dsFeedback.text}
                    </div>
                  )}

                  <details className="obs-details">
                    <summary>如何获取可核验的 DeepSeek 用量文件？</summary>
                    <div className="bridge-box">
                      <p className="bridge-note">
                        除自动同步 DSH 日志外，可将开放平台 API（Chat Completions / Responses / Anthropic 兼容接口）响应、代理抓包或第三方客户端导出的 JSON / JSONL / SSE 保存后在此导入。每条记录需包含 <code>model</code>（或 DeepSeek 提供方 / 官方接口地址如 <code>https://api.deepseek.com</code>）、<code>id</code>（或 <code>response_id</code>）、<code>created</code>（或 RFC3339 <code>timestamp</code>）与官方 <code>usage</code> 字段；非 DeepSeek 模型会自动跳过，缺少归属证据的第三方混合记录将标记为「无法核验」，损坏行会单独统计为「格式错误」，流式响应只把最终用量计入已核验统计。
                      </p>
                      <pre className="bridge-pre">
                        {`{"id":"chatcmpl-demo-1","model":"deepseek-chat","created":1765000000,"source":"open_platform_api","usage":{"prompt_tokens":1000,"prompt_cache_hit_tokens":800,"prompt_cache_miss_tokens":200,"completion_tokens":200,"total_tokens":1200}}`}
                      </pre>
                    </div>
                  </details>
                </div>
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

              {desktopAvailable && <DesktopSettings desktop={desktop} agents={orderedTabs} />}

              {/* Appearance Selector */}
              <div className="settings-subblock">
                <span className="section-label">外观主题</span>
                <div
                  className="activity-tabs"
                  role="radiogroup"
                  aria-label="外观主题"
                >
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

              {/* Phase 6: Data Management, Account Isolation, Custom Dirs, Export/Backup & Diagnostics */}
              <DataManageView
                privacyMode={privacyMode}
                onMutated={async () => {
                  setDashboardDataVer((v) => v + 1);
                  if (confirmed) await handleManualRefresh(true, "manual");
                }}
                onRestored={() => {
                  desktop.resetBudgetAlertCache();
                  setDashboardDataVer((v) => v + 1);
                  setQuotaMap({});
                  setUsageMap({});
                  setStatsByKey({});
                  void loadSettings(false);
                }}
              />

              {/* Antigravity CLI StatusLine Bridge Config */}
              {bridgeInfo && (
                <details className="obs-details">
                  <summary>
                    Antigravity CLI statusLine 桥接配置（内置脚本）
                  </summary>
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
                    <pre className="bridge-pre">
                      {privacyMode
                        ? "（截图隐私模式已隐藏配置片段中的本机路径）"
                        : bridgeInfo.settings_snippet}
                    </pre>
                    <p className="bridge-note">
                      目标路径：
                      <code>
                        {privacyMode ? "[路径已隐藏]" : bridgeInfo.snapshot_path}
                      </code>
                      <br />
                      包装已有状态栏脚本：
                      <code>
                        {privacyMode ? "[命令已隐藏]" : bridgeInfo.wrap_command}
                      </code>
                    </p>
                  </div>
                </details>
              )}

              <div className="settings-save-row">
                <span className="sub-copy">
                  已勾选 {draft.length} 个平台
                  {hasUnsavedSelection && <b className="unsaved-dot"> · 有未保存变更</b>}
                </span>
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
                initialGranularity={historyGranularity}
                privacyMode={privacyMode}
                onBudgetMutated={() => void desktop.checkBudgetAlerts()}
              />
            </div>
          )}

          {/* MAIN OBSIDIAN DASHBOARD VIEW */}
          {settings?.confirmed && pageView === "dashboard" && (
            <>
              {found.length === 0 ? (
                <div className="obs-empty">
                  <p>尚未发现本机 AI Agent 平台</p>
                  <div className="bridge-btn-row">
                    <button
                      type="button"
                      className="primary-pill-btn"
                      onClick={() => void loadSettings(true)}
                    >
                      重新扫描
                    </button>
                    <button
                      type="button"
                      className="mini-action-btn"
                      onClick={() => {
                        setSettingsOrigin({ tab: "overview" });
                        setDraft(settings.enabled);
                        setPageView("settings");
                        setError("");
                      }}
                    >
                      连接 DeepSeek API
                    </button>
                  </div>
                </div>
              ) : activeTab === "overview" || !activeAgent ? (
                /* OVERVIEW TAB */
                (() => {
                  // Only the backend can deduplicate responses shared by multiple providers.
                  const pendingLabel = activeStatsEntry?.error ? "统计读取失败" : "正在读取统计";
                  const overviewTodaySummary = activeStats
                    ? describeActivity(
                        activeStats.tokens_1d,
                        activeStats.steps_1d,
                        activeStats.incomplete_steps_1d,
                        activeStats.legacy_steps_1d,
                      )
                    : {
                        ...describeActivity(null, 0, 0, 0),
                        detail: pendingLabel,
                        caveatShort: pendingLabel,
                      };
                  const ov30Inc = (activeStats?.daily_30d ?? []).reduce(
                    (s, p) => s + p.incomplete_steps,
                    0,
                  );
                  const ov30Leg = (activeStats?.daily_30d ?? []).reduce(
                    (s, p) => s + p.legacy_steps,
                    0,
                  );
                  const ov30Info = describeActivity(
                    activeStats?.tokens_30d ?? null,
                    activeStats?.steps_30d ?? 0,
                    ov30Inc,
                    ov30Leg,
                  );
                  const ovTotalInfo = describeActivity(
                    activeStats?.tokens_total ?? null,
                    activeStats?.steps_total ?? 0,
                    activeStats?.incomplete_steps_total ?? 0,
                    activeStats?.legacy_steps_total ?? 0,
                  );
                  return (
                    <div className="dashboard-body" data-tab="overview">
                      <div className="provider-heading-row">
                        <div className="provider-heading">
                          <span className="overview-emblem" aria-hidden="true">
                            <OverviewBarsIcon />
                          </span>
                          <h1>全部平台总览</h1>
                        </div>
                        <div className="overview-head-actions">
                          <button
                            type="button"
                            className="mini-action-btn"
                            onClick={() =>
                              setReconcileTarget({
                                provider: null,
                                rangeStart: null,
                                rangeEnd: null,
                              })
                            }
                          >
                            核对用量
                          </button>
                          <span className="tag-pill">
                            已启用 {orderedTabs.length} / 发现 {found.length}
                          </span>
                        </div>
                      </div>

                      {activeStatsEntry?.error && (
                        <div role="alert" className="obs-alert">
                          <span>统计读取失败：{activeStatsEntry.error}</span>
                          <button
                            type="button"
                            className="mini-action-btn"
                            onClick={() => void fetchDashboardStats("overview")}
                          >
                            重试统计
                          </button>
                        </div>
                      )}

                      {scanProg && (scanProg.active || scanProg.paused) && (
                        <div className="unsaved-banner" role="status">
                          <span>
                            DSH 扫描{scanProg.paused ? "已暂停" : "进行中"}：已完成{" "}
                            {scanProg.completed_files}/{scanProg.total_files} 个会话
                            {scanProg.error_files > 0 ? ` · 异常 ${scanProg.error_files}` : ""}
                          </span>
                          <div className="bridge-btn-row">
                            {scanProg.paused ? (
                              <button
                                type="button"
                                className="primary-pill-btn btn-compact"
                                onClick={async () => {
                                  await invoke("resume_scan");
                                  void pollUsageAll(true);
                                }}
                              >
                                继续扫描
                              </button>
                            ) : (
                              <button
                                type="button"
                                className="mini-action-btn"
                                onClick={async () => {
                                  await invoke("pause_scan");
                                }}
                              >
                                暂停扫描
                              </button>
                            )}
                          </div>
                        </div>
                      )}

                      <div className="hero-grid">
                        <div className="hero-left">
                          {orderedTabs.length === 0 ? (
                            <div
                              className="quota-placeholder-box"
                              data-empty-enabled="true"
                            >
                              <strong>尚未启用监控平台</strong>
                              <p className="quota-placeholder-copy">
                                已发现 {found.length}{" "}
                                个本机平台，当前均已关闭主页展示与实时采集。已有历史记录仍可在「历史明细」中查看。
                              </p>
                              <button
                                type="button"
                                className="primary-pill-btn btn-compact"
                                onClick={() => {
                                  setSettingsOrigin({ tab: "overview" });
                                  setDraft(settings.enabled);
                                  setPageView("settings");
                                  setError("");
                                }}
                              >
                                前往平台设置
                              </button>
                            </div>
                          ) : (
                            <div className="overview-quota-list">
                              {orderedTabs.map((agent) => {
                                const qs =
                                  agent.status !== "history"
                                    ? quotaMap[agent.id]
                                    : undefined;
                                const q = qs?.quota ?? null;
                                const u = usageMap[agent.id];
                                const win =
                                  q && q.windows.length > 0
                                    ? resolveSelectedWindow(
                                        q.windows,
                                        selectedWindowKeyByProvider[agent.id],
                                      )
                                    : null;
                                const desc = win
                                  ? describeWindowValue(win, desktop.options.alerts, quotaDisplayMode)
                                  : null;
                                const inCooldown = Boolean(
                                  qs && qs.retryAt > now * 1000,
                                );
                                const isDeepSeek = agent.id === "deepseek";
                                const dsBal = isDeepSeek
                                  ? describeDeepSeekBalance(q)
                                  : null;
                                const dsRefreshFailed = Boolean(
                                  isDeepSeek && qs?.err && dsBal?.hasBalance && q,
                                );
                                return (
                                  <button
                                    type="button"
                                    key={agent.id}
                                    className="overview-prov-row"
                                    data-overview-provider={agent.id}
                                    onClick={() => setActiveTab(agent.id)}
                                  >
                                    <div className="overview-prov-top">
                                      <span className="overview-prov-name">
                                        <ProviderBadge id={agent.id} size="xs" />
                                        <strong>{shortName(agent)}</strong>
                                        {!isDeepSeek && desc?.isDisabled && (
                                          <span className="tag-pill tag-disabled">
                                            已停用
                                          </span>
                                        )}
                                        {isDeepSeek &&
                                          dsBal?.apiAvailable === false && (
                                            <span className="tag-pill tag-warn">
                                              API 不可调用
                                            </span>
                                          )}
                                        {inCooldown && qs && (
                                          <span className="tag-pill tag-warn">
                                            冷却至{" "}
                                            {formatClockHMS(
                                              Math.ceil(qs.retryAt / 1000),
                                            )}
                                          </span>
                                        )}
                                      </span>
                                      <span className="overview-prov-right">
                                        {isDeepSeek && dsBal ? (
                                          dsRefreshFailed ? (
                                            <>
                                              <small>上次金额</small>
                                              <b className="tone-text-warn">
                                                {dsBal.compactJoined}
                                              </b>
                                            </>
                                          ) : dsBal.hasBalance ? (
                                            <>
                                              <small>剩余金额</small>
                                              <b
                                                className={`tone-text-${dsBal.tone}`}
                                              >
                                                {dsBal.compactJoined}
                                              </b>
                                            </>
                                          ) : (
                                            <b className="tone-text-muted">
                                              余额待读取
                                            </b>
                                          )
                                        ) : win && desc ? (
                                          <>
                                            <b
                                              className={`tone-text-${desc.tone}`}
                                            >
                                              {desc.compactValue}
                                            </b>
                                            <small>
                                              {win.reset != null
                                                ? formatResetShort(
                                                    win.reset - now,
                                                  )
                                                : windowPillTitle(win)}
                                            </small>
                                          </>
                                        ) : (
                                          <small>
                                            今日{" "}
                                            {
                                              describeActivity(
                                                u?.today ?? null,
                                                u?.today_complete_steps ?? 0,
                                                u?.today_incomplete_steps ?? 0,
                                                u?.today_legacy_steps ?? 0,
                                              ).compact
                                            }
                                          </small>
                                        )}
                                      </span>
                                    </div>
                                    {dsRefreshFailed && q && (
                                      <div className="overview-prov-meta">
                                        上次成功时间 {formatDateTime(q.checked_at)}
                                      </div>
                                    )}
                                    {!isDeepSeek && desc && desc.hasProgressBar && (
                                      <div
                                        className="mini-progress-track"
                                        role="progressbar"
                                        aria-label={`${shortName(agent)} ${desc.progressLabel}`}
                                        aria-valuemin={0}
                                        aria-valuemax={100}
                                        aria-valuenow={desc.displayPct ?? 0}
                                      >
                                        <div
                                          className={`mini-progress-fill tone-${desc.tone}`}
                                          style={{ width: `${desc.displayPct ?? 0}%` }}
                                        />
                                      </div>
                                    )}
                                  </button>
                                );
                              })}
                            </div>
                          )}

                          <div className="token-kpi-row">
                            <button
                              type="button"
                              className="token-kpi token-kpi-btn"
                              onClick={() =>
                                setReconcileTarget({
                                  provider: null,
                                  rangeStart: activeStats?.today_date ?? null,
                                  rangeEnd: activeStats?.today_date ?? null,
                                })
                              }
                            >
                              <span className="section-label">
                                今日 Token
                                {activeStats?.today_date
                                  ? ` · ${formatShortDateRange(activeStats.today_date, activeStats.today_date)}`
                                  : ""}
                              </span>
                              <strong title={overviewTodaySummary.detail}>
                                {overviewTodaySummary.compact}
                              </strong>
                            </button>
                            <button
                              type="button"
                              className="token-kpi token-kpi-btn"
                              onClick={() =>
                                setReconcileTarget({
                                  provider: null,
                                  rangeStart: activeStats?.day30_start ?? null,
                                  rangeEnd: activeStats?.day30_end ?? null,
                                })
                              }
                            >
                              <span className="section-label">
                                近 30 天
                                {activeStats?.day30_start && activeStats?.day30_end
                                  ? ` · ${formatShortDateRange(activeStats.day30_start, activeStats.day30_end)}`
                                  : ""}
                              </span>
                              <strong title={ov30Info.detail}>
                                {ov30Info.compact}
                              </strong>
                            </button>
                            <button
                              type="button"
                              className="token-kpi token-kpi-btn"
                              onClick={() =>
                                setReconcileTarget({
                                  provider: null,
                                  rangeStart: null,
                                  rangeEnd: null,
                                })
                              }
                            >
                              <span className="section-label">
                                累计 Tokens
                                {activeStats?.month_start && activeStats?.month_end
                                  ? ` · 本月 ${formatCompactTokens(activeStats.tokens_month)}`
                                  : ""}
                              </span>
                              <strong title={ovTotalInfo.detail}>
                                {ovTotalInfo.compact}
                              </strong>
                            </button>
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
                                    : usageChosen.length > 0
                                      ? "等待新的对话记录"
                                      : "尚未启用监控平台"}
                            </div>
                          </div>
                          <div className="account-mid-row">
                            <span className="section-label">今日步数</span>
                            <strong>
                              {activeStats
                                ? activeStats.steps_1d.toLocaleString()
                                : "—"}
                            </strong>
                          </div>
                          <div className="account-bottom-row">
                            <span className="silver-chip">
                              <OverviewBarsIcon />
                            </span>
                            <div className="account-reset-col">
                              <span className="section-label">累计步数</span>
                              <strong>
                                {activeStats
                                  ? formatCompactTokens(activeStats.steps_total)
                                  : "—"}
                              </strong>
                            </div>
                          </div>
                        </aside>
                      </div>

                      <TrendBand
                        stats={activeStats}
                        todaySummary={overviewTodaySummary}
                      />
                      <ActivityHeatmap
                        stats={activeStats}
                        mode={activityMode}
                        onModeChange={setActivityMode}
                      />
                    </div>
                  );
                })()
              ) : (
                /* SINGLE ENABLED PROVIDER TAB */
                (() => {
                  const isDeepSeek = activeAgent.id === "deepseek";
                  const q = activeQuotaState?.quota ?? null;
                  const dsBal = isDeepSeek ? describeDeepSeekBalance(q) : null;
                  const isHistoryOnly =
                    !isDeepSeek &&
                    (activeAgent.status === "data" ||
                      activeAgent.status === "history");
                  const windows = isDeepSeek ? [] : q?.windows ?? [];
                  const activeWin = isDeepSeek
                    ? null
                    : resolveSelectedWindow(
                        windows,
                        selectedWindowKeyByProvider[activeAgent.id],
                      );
                  const activeWinKey = activeWin
                    ? windowStableKey(activeWin)
                    : "";
                  const winDesc = activeWin
                    ? describeWindowValue(activeWin, desktop.options.alerts, quotaDisplayMode)
                    : null;

                  const isLocalSnapshot =
                    q != null &&
                    !isDeepSeek &&
                    (q.source_kind === "local_snapshot" ||
                      (activeAgent.id === "antigravity" &&
                        q.source_kind !== "live_query"));

                  const synced = isDeepSeek && dshActive && dsSources.some((s) => s.source === "dsh");
                  const dsHasVerifiedUsage =
                    (activeStats?.steps_total ?? 0) > 0 ||
                    (activeUsage?.today_complete_steps ?? 0) > 0 ||
                    activeUsage?.latest != null ||
                    dsSources.length > 0;

                  const todaySummary = activeUsage
                    ? describeActivity(
                        activeUsage.today,
                        activeUsage.today_complete_steps,
                        activeUsage.today_incomplete_steps,
                        activeUsage.today_legacy_steps,
                        synced,
                      )
                    : describeActivity(
                        activeStats?.tokens_1d ?? null,
                        activeStats?.steps_1d ?? 0,
                        activeStats?.incomplete_steps_1d ?? 0,
                        activeStats?.legacy_steps_1d ?? 0,
                      );

                  const prov30Inc = (activeStats?.daily_30d ?? []).reduce(
                    (s, p) => s + p.incomplete_steps,
                    0,
                  );
                  const prov30Leg = (activeStats?.daily_30d ?? []).reduce(
                    (s, p) => s + p.legacy_steps,
                    0,
                  );
                  const summary30 = describeActivity(
                    activeStats?.tokens_30d ?? null,
                    activeStats?.steps_30d ?? 0,
                    prov30Inc,
                    prov30Leg,
                    synced && !!activeStats,
                  );
                  const summaryTotal = describeActivity(
                    activeStats?.tokens_total ?? null,
                    activeStats?.steps_total ?? 0,
                    activeStats?.incomplete_steps_total ?? 0,
                    activeStats?.legacy_steps_total ?? 0,
                  );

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
                          {isHistoryOnly && (
                            <span className="tag-pill">
                              {statusText(activeAgent, deepseekStatus)}
                            </span>
                          )}
                          {isDeepSeek && (
                            <span
                              className={
                                deepseekStatus?.configured
                                  ? "tag-pill tag-ok"
                                  : "tag-pill"
                              }
                            >
                              {statusText(activeAgent, deepseekStatus)}
                            </span>
                          )}
                        </div>
                      </div>

                      {/* Hero Grid: Left Quota/Balance + 3 Token KPIs, Right Account Card */}
                      {scanProg && (scanProg.active || scanProg.paused) && (
                        <div className="unsaved-banner" role="status">
                          <span>
                            DSH 扫描{scanProg.paused ? "已暂停" : "进行中"}：已完成{" "}
                            {scanProg.completed_files}/{scanProg.total_files} 个会话
                            {scanProg.error_files > 0 ? ` · 异常 ${scanProg.error_files}` : ""}
                          </span>
                          <div className="bridge-btn-row">
                            {scanProg.paused ? (
                              <button
                                type="button"
                                className="primary-pill-btn btn-compact"
                                onClick={async () => {
                                  await invoke("resume_scan");
                                  void pollUsageAll(true);
                                }}
                              >
                                继续扫描
                              </button>
                            ) : (
                              <button
                                type="button"
                                className="mini-action-btn"
                                onClick={async () => {
                                  await invoke("pause_scan");
                                }}
                              >
                                暂停扫描
                              </button>
                            )}
                          </div>
                        </div>
                      )}

                      <div className="hero-grid">
                        <div className="hero-left">
                          {/* Quota / DeepSeek API Balance Header */}
                          <div className="quota-head-row">
                            <div className="quota-title-inline">
                              <span className="quota-win-title">
                                {isDeepSeek
                                  ? "API 余额"
                                  : activeWin
                                    ? windowTitle(activeWin)
                                    : supportsQuota(activeAgent.id)
                                      ? "账号额度"
                                      : "本地 Token 用量"}
                              </span>
                              {!isDeepSeek && winDesc?.isDisabled && (
                                <span className="tag-pill tag-disabled">
                                  已停用
                                </span>
                              )}
                            </div>
                            <span
                              className="quota-reset-text"
                              title={
                                !isDeepSeek && activeWin?.reset != null
                                  ? `预计重置：${formatDateTime(activeWin.reset)}`
                                  : undefined
                              }
                            >
                              {isDeepSeek
                                ? activeQuotaState?.busy
                                  ? "查询中…"
                                  : dsBal?.apiAvailable === false
                                    ? "API 不可调用"
                                    : dsBal?.apiAvailable === true
                                      ? "API 可调用"
                                      : dsBal?.hasBalance
                                        ? "余额已读取"
                                        : deepseekStatus && !deepseekStatus.configured
                                          ? "未配置 API Key"
                                          : "余额待读取"
                                : activeWin?.reset != null
                                  ? formatResetShort(activeWin.reset - now)
                                  : activeQuotaState?.busy
                                    ? "查询中…"
                                    : activeWin
                                      ? winDesc?.isDisabled
                                        ? "额度池已停用"
                                        : winDesc?.remPct === 100
                                          ? "满额 · 未开始计时"
                                          : "重置时间未知"
                                      : ""}
                            </span>
                          </div>

                          {/* DeepSeek Balance Display OR Standard Quota Progress Bar */}
                          {isDeepSeek ? (
                            dsBal?.hasBalance ? (
                              <div
                                className="ds-balance-stack"
                                data-deepseek-balance-card="true"
                              >
                                {dsBal.balances.map((b) => {
                                  const isZero =
                                    Number(b.total_balance) === 0;
                                  const mainLabel = activeQuotaState?.err
                                    ? "上次金额"
                                    : "剩余金额";
                                  return (
                                    <div
                                      className="ds-balance-item"
                                      key={b.currency}
                                      data-currency={b.currency}
                                    >
                                      <div className="ds-balance-main">
                                        <span className="ds-balance-label">
                                          {mainLabel}
                                        </span>
                                        <strong
                                          className={
                                            isZero
                                              ? "ds-balance-amount is-zero"
                                              : "ds-balance-amount"
                                          }
                                        >
                                          {formatCurrencyAmount(
                                            b.currency,
                                            b.total_balance,
                                          )}
                                        </strong>
                                        {dsBal.balances.length > 1 && (
                                          <span className="tag-pill">
                                            {b.currency}
                                          </span>
                                        )}
                                      </div>
                                      <div className="ds-balance-sub">
                                        <span>
                                          充值余额{" "}
                                          {formatCurrencyAmount(
                                            b.currency,
                                            b.topped_up_balance,
                                          )}
                                        </span>
                                        <span>
                                          赠金余额{" "}
                                          {formatCurrencyAmount(
                                            b.currency,
                                            b.granted_balance,
                                          )}
                                        </span>
                                      </div>
                                    </div>
                                  );
                                })}
                                <span className="ds-balance-caption">
                                  总可用余额已包含充值余额与赠金余额
                                  {dsBal.apiAvailable === false
                                    ? " · 当前接口返回不可调用（is_available = false）"
                                    : ""}
                                </span>
                              </div>
                            ) : (
                              <div
                                className="quota-placeholder-box"
                                data-deepseek-balance-empty="true"
                              >
                                <strong>余额待读取</strong>
                                <p className="quota-placeholder-copy">
                                  {activeQuotaState?.err
                                    ? activeQuotaState.err
                                    : activeQuotaState?.note
                                      ? activeQuotaState.note
                                      : deepseekStatus &&
                                          !deepseekStatus.configured
                                        ? "尚未配置 DeepSeek API Key，请在「平台与设置」中连接 DeepSeek API。"
                                        : activeQuotaState?.busy
                                          ? "正在向 DeepSeek 官方接口查询余额…"
                                          : "尚未成功查询余额，点击右下角刷新按钮立即查询。"}
                                </p>
                                {(!deepseekStatus?.configured ||
                                  activeQuotaState?.err?.includes("密钥") ||
                                  activeQuotaState?.err?.includes("Key")) && (
                                  <button
                                    type="button"
                                    className="mini-action-btn"
                                    onClick={() => {
                                      setSettingsOrigin({
                                        tab: activeAgent.id,
                                      });
                                      setDraft(settings?.enabled ?? []);
                                      setPageView("settings");
                                      setError("");
                                    }}
                                  >
                                    {deepseekStatus?.configured
                                      ? "更换 API Key"
                                      : "连接 DeepSeek API"}
                                  </button>
                                )}
                              </div>
                            )
                          ) : activeWin && winDesc ? (
                            <>
                              <div className="quota-percent-row">
                                <div className="quota-big-left">
                                  <strong
                                    className={
                                      winDesc.isDisabled
                                        ? "quota-big-num is-muted"
                                        : "quota-big-num"
                                    }
                                  >
                                    {winDesc.heroPrimary}
                                  </strong>
                                  {winDesc.heroUnit && (
                                    <span className="quota-big-unit">
                                      {winDesc.heroUnit}
                                    </span>
                                  )}
                                </div>
                                {winDesc.secondaryText && (
                                  <span className="quota-used-text">
                                    {winDesc.secondaryText}
                                  </span>
                                )}
                              </div>

                              {/* ONLY render percentage progress bar when source actually provides a percentage! */}
                              {winDesc.hasProgressBar && (
                                <div
                                  className="neon-track"
                                  role="progressbar"
                                  aria-label={`${windowTitle(activeWin)}${winDesc.progressLabel}`}
                                  aria-valuemin={0}
                                  aria-valuemax={100}
                                  aria-valuenow={winDesc.displayPct ?? 0}
                                >
                                  <div
                                    className={`neon-fill tone-${winDesc.tone}`}
                                    style={{ width: `${winDesc.displayPct ?? 0}%` }}
                                  />
                                  {winDesc.displayPct != null &&
                                    winDesc.displayPct > 0 &&
                                    winDesc.displayPct < 99 && (
                                      <span
                                        className="neon-end-dot"
                                        aria-hidden="true"
                                      />
                                    )}
                                </div>
                              )}

                              {windows.length > 1 && (
                                <div
                                  className="win-dots-row"
                                  role="tablist"
                                  aria-label="额度池切换"
                                >
                                  <button
                                    type="button"
                                    role="tab"
                                    aria-selected={selectedWindowKeyByProvider[activeAgent.id] === "tightest"}
                                    className={
                                      selectedWindowKeyByProvider[activeAgent.id] === "tightest"
                                        ? "win-chip active"
                                        : "win-chip"
                                    }
                                    title="自动显示当前最紧张的额度窗口"
                                    onClick={() =>
                                      setSelectedWindowKeyByProvider((prev) => ({
                                        ...prev,
                                        [activeAgent.id]: "tightest",
                                      }))
                                    }
                                  >
                                    最紧张
                                  </button>
                                  {windows
                                    .map((w) => ({
                                      w,
                                      key: windowStableKey(w),
                                    }))
                                    .sort(
                                      (a, b) =>
                                        windowPriorityScore(b.w) -
                                        windowPriorityScore(a.w),
                                    )
                                    .map(({ w, key }) => {
                                      const d = describeWindowValue(w, desktop.options.alerts, quotaDisplayMode);
                                      const selected = key === activeWinKey;
                                      return (
                                        <button
                                          key={key}
                                          type="button"
                                          role="tab"
                                          aria-selected={selected}
                                          className={
                                            selected
                                              ? d.isDisabled
                                                ? "win-chip active is-disabled"
                                                : "win-chip active"
                                              : d.isDisabled
                                                ? "win-chip is-disabled"
                                                : "win-chip"
                                          }
                                          title={`${windowTitle(w)} (${w.pool}) · ${d.isDisabled ? "已停用" : d.compactValue}`}
                                          onClick={() =>
                                            setSelectedWindowKeyByProvider(
                                              (prev) => ({
                                                ...prev,
                                                [activeAgent.id]: key,
                                              }),
                                            )
                                          }
                                        >
                                          <span>{windowPillTitle(w)}</span>
                                          <span className="win-chip-pct">
                                            {d.isDisabled
                                              ? "已停用"
                                              : d.compactValue}
                                          </span>
                                        </button>
                                      );
                                    })}
                                </div>
                              )}

                              {activeWin.models &&
                                activeWin.models.length > 0 && (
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
                                    onClick={() => {
                                      setSettingsOrigin({
                                        tab: activeAgent.id,
                                      });
                                      setDraft(settings?.enabled ?? []);
                                      setPageView("settings");
                                      setError("");
                                    }}
                                  >
                                    配置 CLI 桥接
                                  </button>
                                )}
                            </div>
                          )}

                          {/* Explicit Quota Source & Timestamp Line (live vs fallback clearly separated!) */}
                          {q && (
                            <div
                              className="quota-provenance"
                              data-quota-checked-at={q.checked_at}
                              data-quota-source={q.source || ""}
                              data-quota-fresh={
                                !isLocalSnapshot && activeQuotaState?.fresh
                                  ? "true"
                                  : "false"
                              }
                            >
                              <span
                                className={
                                  !isLocalSnapshot && activeQuotaState?.fresh
                                    ? "status-dot dot-live"
                                    : "status-dot dot-warn"
                                }
                                aria-hidden="true"
                              />
                              <span>
                                {!isLocalSnapshot && activeQuotaState?.fresh
                                  ? `${q.source || "官方 CLI"} · 最近成功查询时间 ${formatDateTime(q.checked_at)}`
                                  : activeQuotaState?.err
                                    ? isDeepSeek
                                      ? `上次金额 · ${q.source || "DeepSeek API"} · 上次成功时间 ${formatDateTime(q.checked_at)}`
                                      : `上次额度 · ${q.source ? `${q.source} · ` : ""}原采集时间 ${formatDateTime(q.checked_at)}`
                                    : isLocalSnapshot
                                      ? `上次额度 · ${q.source ? `${q.source} · ` : ""}快照采集时间 ${formatDateTime(q.checked_at)}`
                                      : isDeepSeek
                                        ? `上次金额 · ${q.source || "DeepSeek API"} · 最近成功查询时间 ${formatDateTime(q.checked_at)}`
                                        : `上次额度 · ${q.source ? `${q.source} · ` : ""}原查询时间 ${formatDateTime(q.checked_at)}`}
                              </span>
                            </div>
                          )}

                          {activeQuotaState?.note &&
                            !activeQuotaState?.err &&
                            (activeWin || dsBal?.hasBalance) && (
                              <p className="quota-note-line">
                                {activeQuotaState.note}
                              </p>
                            )}

                          {activeCooldownActive && activeQuotaState && (
                            <p className="inline-warn" role="status">
                              {isDeepSeek ? "余额查询" : "额度查询"}
                              受限流保护，可于{" "}
                              {formatClockHMS(
                                Math.ceil(activeQuotaState.retryAt / 1000),
                              )}{" "}
                              后重试（剩余{" "}
                              {formatCooldownRemaining(activeCooldownSec)}
                              ），本地 Token 统计不受影响
                            </p>
                          )}

                          {activeQuotaState?.err &&
                            !activeCooldownActive &&
                            (activeWin || dsBal?.hasBalance) && (
                              <p className="inline-warn" role="status">
                                {activeQuotaState.err}
                              </p>
                            )}

                          {/* 3-Column Token KPIs (Today / 30d / All-Time) */}
                          <div className="token-kpi-row metrics">
                            <div className="token-kpi">
                              <span className="section-label">今日 Token</span>
                              <strong
                                className={
                                  todaySummary.kind === "incomplete" ||
                                  todaySummary.kind === "legacy"
                                    ? "val-warn"
                                    : undefined
                                }
                                title={todaySummary.detail}
                              >
                                {todaySummary.compact}
                              </strong>
                            </div>
                            <div className="token-kpi">
                              <span className="section-label">
                                30 天 Tokens
                              </span>
                              <strong
                                className={
                                  summary30.kind === "incomplete" ||
                                  summary30.kind === "legacy"
                                    ? "val-warn"
                                    : undefined
                                }
                                title={summary30.detail}
                              >
                                {summary30.compact}
                              </strong>
                            </div>
                            <div className="token-kpi">
                              <span className="section-label">累计 Tokens</span>
                              <strong
                                className={
                                  summaryTotal.kind === "incomplete" ||
                                  summaryTotal.kind === "legacy"
                                    ? "val-warn"
                                    : undefined
                                }
                                title={summaryTotal.detail}
                              >
                                {summaryTotal.compact}
                              </strong>
                            </div>
                          </div>

                          {isDeepSeek && !dsHasVerifiedUsage && (
                            <div
                              className="ds-usage-notice"
                              data-deepseek-usage-empty="true"
                            >
                              <div className="ds-usage-notice-text">
                                <strong>尚无可核验的用量记录</strong>
                                <span>
                                  {dshActive ? "DSH 暂无 DeepSeek 用量，可手动导入 API 响应。" : "自动读取本机 DSH 会话，也可手动导入 API 响应。"}
                                </span>
                              </div>
                              <button
                                type="button"
                                className="mini-action-btn"
                                onClick={() => {
                                  setSettingsOrigin({ tab: activeAgent.id });
                                  setDraft(settings?.enabled ?? []);
                                  setPageView("settings");
                                  setError("");
                                }}
                              >
                                导入记录
                              </button>
                            </div>
                          )}

                          {isDeepSeek &&
                            dsHasVerifiedUsage &&
                            dsSources.length > 0 && (
                              <div className="ds-source-chips">
                                <span className="section-sub">来源：</span>
                                {dsSources.map((s) => (
                                  <span
                                    className="tag-pill"
                                    key={s.source}
                                    title={s.source === "dsh" ? "本机 DSH 会话汇总，含缓存读写，覆盖各账号" : s.label}
                                  >
                                    {s.label} · {s.records.toLocaleString()} 次 · {s.tokens.toLocaleString()} Token
                                  </span>
                                ))}
                              </div>
                            )}
                        </div>

                        {/* Right Side: Account Glass Card */}
                        <aside className="account-card">
                          <div className="account-top">
                            <span className="section-label">账户</span>
                            <div className="account-plan">
                              {isDeepSeek
                                ? deepseekStatus?.configured
                                  ? "DeepSeek API"
                                  : deepseekStatus?.desktop_installed
                                    ? "仅桌面端"
                                    : "待连接 API"
                                : q?.plan
                                  ? formatPlanLabel(q.plan)
                                  : q?.account && q.account !== "未提供账号"
                                    ? privacyMode
                                      ? "账号已隐藏"
                                      : q.account
                                    : q?.source === "官方 CLI"
                                      ? "官方 CLI"
                                      : activeAgent.id === "claude"
                                        ? "离线统计"
                                        : activeAgent.id === "antigravity"
                                          ? "本机桌面"
                                          : "—"}
                            </div>
                            {isDeepSeek ? (
                              <div className="account-email">
                                {deepseekStatus?.configured
                                  ? deepseekStatus.source === "keychain"
                                    ? "已配置 · 系统钥匙串"
                                    : "已配置 · 环境变量"
                                  : "未配置 API Key"}
                              </div>
                            ) : q?.plan &&
                              q?.account &&
                              q.account !== "未提供账号" ? (
                              <div
                                className="account-email"
                                title={privacyMode ? "账号已隐藏" : q.account}
                                aria-label={privacyMode ? "账号已隐藏" : q.account}
                              >
                                {privacyMode ? "账号已隐藏" : q.account}
                              </div>
                            ) : q?.account === "未提供账号" &&
                              q.source === "官方 CLI" ? (
                              <div className="account-email">
                                实时额度 · 未返回账号归属
                              </div>
                            ) : null}
                          </div>

                          <div className="account-mid-row">
                            <span className="section-label">
                              {isDeepSeek ? "币种" : "积分"}
                            </span>
                            <strong>
                              {isDeepSeek
                                ? q?.balances && q.balances.length > 0
                                  ? q.balances.map((b) => b.currency).join(" / ")
                                  : "—"
                                : q?.ai_credits
                                  ? `${q.ai_credits.amount.toLocaleString()}${
                                      q.ai_credits.unit &&
                                      q.ai_credits.unit !== "Credits"
                                        ? ` ${q.ai_credits.unit}`
                                        : ""
                                    }`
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
                                {activeUsage?.latest_incomplete
                                  ? "不完整"
                                  : activeUsage?.latest_legacy
                                    ? "仅旧版"
                                    : activeUsage?.latest != null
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
                      {activeStatsEntry?.error && (
                        <div role="alert" className="obs-alert">
                          <span>统计读取失败：{activeStatsEntry.error}</span>
                        </div>
                      )}

                      {/* Middle Band: 30-day Token Trend Bar Chart */}
                      <TrendBand
                        stats={activeStats}
                        todaySummary={todaySummary}
                        emptyIsZero={synced && !!activeStats}
                      />

                      {/* Bottom Band: Token Activity Heatmap */}
                      <ActivityHeatmap
                        stats={activeStats}
                        mode={activityMode}
                        onModeChange={setActivityMode}
                      />
                    </div>
                  );
                })()
              )}
            </>
          )}
        </div>

        {/* Bottom Footer Bar (Local Usage Status only — independent of Quota Snapshot time!) */}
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
            <span>{footerLocalText}</span>
          </div>

          <div className="footer-actions">
            <button
              type="button"
              className="circle-btn"
              disabled={!settings?.confirmed || anyQuotaBusy}
              onClick={() => void handleManualRefresh()}
              title={refreshBtnTitle}
              aria-label={refreshBtnTitle}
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
                  if (settings?.confirmed) {
                    setActiveTab(settingsReturnTab);
                    setPageView("dashboard");
                  }
                } else {
                  if (pageView === "dashboard") {
                    setSettingsOrigin({ tab: activeTab });
                    setDraft(settings?.enabled ?? []);
                  } else if (
                    pageView === "history" &&
                    historyOrigin.view !== "settings"
                  ) {
                    setSettingsOrigin({ tab: historyOrigin.tab });
                    setDraft(settings?.enabled ?? []);
                  }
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
      <ReconcileModal
        open={reconcileTarget != null}
        provider={reconcileTarget?.provider ?? null}
        includeDisabled={reconcileTarget?.provider != null}
        rangeStart={reconcileTarget?.rangeStart ?? null}
        rangeEnd={reconcileTarget?.rangeEnd ?? null}
        onClose={() => setReconcileTarget(null)}
      />
    </div>
  );
}

createRoot(document.getElementById("root")!).render(<App />);
