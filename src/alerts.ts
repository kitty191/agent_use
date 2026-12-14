export const defaultAlerts = {
  enabled: false,
  warning: 20,
  critical: 10,
  exhausted: true,
  recovery: true,
  cny: 10,
  usd: 2,
  resetLeadMinutes: 0,
  failures: 3,
  quiet: false,
  start: "22:00",
  end: "08:00",
  windowThresholds: {} as Record<string, { warning?: number; critical?: number }>,
};
export type AlertOptions = typeof defaultAlerts;
export type AlertInput = {
  provider: string;
  account: string;
  failures: number;
  live: boolean;
  windows: { key: string; title: string; percent: number; reset: number | null }[];
  yuan?: number;
  usd?: number;
};
type Reading = { percent: number; reset: number | null; severity: number; resetRemindedFor?: number | null };
export type AlertState = {
  account?: string;
  failed?: boolean;
  lowBalance?: boolean;
  lowUsd?: boolean;
  windows?: Record<string, Reading>;
};

export function formatResetCountdown(resetSec: number | null | undefined, nowSec = Math.floor(Date.now() / 1000)): string {
  if (resetSec == null || !Number.isFinite(resetSec)) return "—";
  const diff = Math.floor(resetSec - nowSec);
  if (diff <= 0) return "待确认";
  const d = Math.floor(diff / 86400);
  const h = Math.floor((diff % 86400) / 3600);
  const m = Math.floor((diff % 3600) / 60);
  if (d > 0) return `${d}天 ${h}小时`;
  if (h > 0) return `${h}小时 ${m}分`;
  return `${Math.max(1, m)}分钟`;
}

export type QuotaDisplayMode = "remaining" | "used";

export function formatQuotaPercent(remainingPct: number | null | undefined, mode: QuotaDisplayMode): string {
  if (remainingPct == null || !Number.isFinite(remainingPct)) return "未提供";
  const clamped = Math.max(0, Math.min(100, remainingPct));
  const val = mode === "used" ? 100 - clamped : clamped;
  const rounded = Number(val.toFixed(1));
  return `${mode === "used" ? "已用 " : "剩余 "}${rounded}%`;
}

export function selectFocusWindow<T extends { pool: string; label?: string | null; remaining_percent?: number | null; disabled?: boolean }>(
  windows: T[],
  pinnedPool?: string | null,
): T | null {
  const usable = windows.filter((w) => !w.disabled && w.remaining_percent != null && Number.isFinite(w.remaining_percent));
  if (usable.length === 0) return windows[0] ?? null;
  if (pinnedPool && pinnedPool !== "tightest") {
    const pinned = usable.find((w) => w.pool === pinnedPool || w.label === pinnedPool);
    if (pinned) return pinned;
  }
  return [...usable].sort((a, b) => (a.remaining_percent ?? 100) - (b.remaining_percent ?? 100))[0] ?? null;
}

export function quotaTone(percent: number, options: Pick<AlertOptions, "warning" | "critical">) {
  if (percent <= 0 || (options.critical > 0 && percent <= options.critical)) return "danger";
  if (options.warning > 0 && percent <= options.warning) return "warn";
  return "healthy";
}

export function isQuietHours(
  options: Pick<AlertOptions, "quiet" | "start" | "end">,
  now: Date = new Date(),
): boolean {
  if (!options.quiet) return false;
  const clock = [now.getHours(), now.getMinutes()]
    .map((n) => String(n).padStart(2, "0"))
    .join(":");
  const { start, end } = options;
  return start <= end ? clock >= start && clock < end : clock >= start || clock < end;
}

export function shouldDeliverBudgetAlert(
  options: Pick<AlertOptions, "enabled" | "quiet" | "start" | "end">,
  now: Date = new Date(),
): { allowed: boolean; reason: "disabled" | "quiet_hours" | null } {
  if (!options.enabled) return { allowed: false, reason: "disabled" };
  if (isQuietHours(options, now)) return { allowed: false, reason: "quiet_hours" };
  return { allowed: true, reason: null };
}

export function evaluateAlerts(
  options: AlertOptions,
  prev: AlertState,
  input: AlertInput,
  now: Date,
) {
  const messages: string[] = [];
  const muted = isQuietHours(options, now);
  const next = { ...prev };
  if (!options.enabled) return { next, messages };
  // Quiet hours suppress delivery only. Keep tracking recoveries and new crossings.
  const notify = (message: string) => {
    if (!muted) messages.push(message);
  };

  if (input.failures) {
    if (options.failures && input.failures >= options.failures && !prev.failed) {
      notify(input.provider + " 已连续 " + input.failures + " 次查询失败");
      next.failed = true;
    }
    return { next, messages };
  }
  next.failed = false;
  if (!input.live) return { next, messages };

  const sameAccount = input.account === prev.account;
  next.account = input.account;
  if (input.yuan != null) {
    next.lowBalance = options.cny > 0 && input.yuan < options.cny;
    if (next.lowBalance && !(sameAccount && prev.lowBalance)) {
      notify("DeepSeek 余额仅剩 ¥" + input.yuan.toFixed(2));
    }
  }
  if (input.usd != null) {
    const usdThresh = options.usd ?? 0;
    next.lowUsd = usdThresh > 0 && input.usd < usdThresh;
    if (next.lowUsd && !(sameAccount && prev.lowUsd)) {
      notify(input.provider + " USD 余额仅剩 $" + input.usd.toFixed(2));
    }
  }

  const nowSec = now.getTime() / 1000;
  const readings = sameAccount ? { ...prev.windows } : {};
  for (const w of input.windows) {
    const old = readings[w.key];
    const resetConfirmed = old?.reset != null && old.reset <= nowSec
      && (w.reset == null || w.reset > old.reset) && w.percent > old.percent;
    const winOverride = options.windowThresholds?.[w.key];
    const effOpts = {
      warning: winOverride?.warning ?? options.warning,
      critical: winOverride?.critical ?? options.critical,
    };
    const tone = quotaTone(w.percent, effOpts);
    const severity = w.percent === 0 ? (options.exhausted ? 3 : 0)
      : tone === "danger" ? 2
      : tone === "warn" ? 1 : 0;
    const label = input.provider + " · " + w.title;
    if (severity && (resetConfirmed || severity > (old?.severity ?? 0))) {
      notify(label + (severity === 3 ? "已耗尽" :
        (severity === 2 ? "严重不足，剩余 " : "剩余 ") + Number(w.percent.toFixed(1)) + "%"));
    } else if (options.recovery && resetConfirmed) {
      notify(label + "已恢复，剩余 " + Number(w.percent.toFixed(1)) + "%");
    }
    let resetRemindedFor = resetConfirmed ? null : (old?.resetRemindedFor ?? null);
    const leadMin = options.resetLeadMinutes ?? 0;
    if (leadMin > 0 && w.reset != null && w.reset > nowSec && (w.reset - nowSec) <= leadMin * 60 && resetRemindedFor !== w.reset) {
      notify(label + "将于 " + formatResetCountdown(w.reset, nowSec) + " 后重置（当前剩余 " + Number(w.percent.toFixed(1)) + "%）");
      resetRemindedFor = w.reset;
    }
    readings[w.key] = { percent: w.percent, reset: w.reset, severity, resetRemindedFor };
  }
  next.windows = readings;
  return { next, messages };
}
