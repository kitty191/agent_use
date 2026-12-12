export const defaultAlerts = {
  enabled: false,
  warning: 20,
  critical: 10,
  exhausted: true,
  recovery: true,
  cny: 10,
  failures: 3,
  quiet: false,
  start: "22:00",
  end: "08:00",
};
export type AlertOptions = typeof defaultAlerts;
export type AlertInput = {
  provider: string;
  account: string;
  failures: number;
  live: boolean;
  windows: { key: string; title: string; percent: number; reset: number | null }[];
  yuan?: number;
};
type Reading = { percent: number; reset: number | null; severity: number };
export type AlertState = {
  account?: string;
  failed?: boolean;
  lowBalance?: boolean;
  windows?: Record<string, Reading>;
};

export function quotaTone(percent: number, options: Pick<AlertOptions, "warning" | "critical">) {
  if (percent <= 0 || (options.critical > 0 && percent <= options.critical)) return "danger";
  if (options.warning > 0 && percent <= options.warning) return "warn";
  return "healthy";
}

export function evaluateAlerts(
  options: AlertOptions,
  prev: AlertState,
  input: AlertInput,
  now: Date,
) {
  const messages: string[] = [];
  const clock = [now.getHours(), now.getMinutes()].map(n => String(n).padStart(2, "0")).join(":");
  const { start, end } = options;
  const muted = options.quiet && (start <= end
    ? clock >= start && clock < end
    : clock >= start || clock < end);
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

  const readings = sameAccount ? { ...prev.windows } : {};
  for (const w of input.windows) {
    const old = readings[w.key];
    const resetConfirmed = old?.reset != null && old.reset <= now.getTime() / 1000
      && (w.reset == null || w.reset > old.reset) && w.percent > old.percent;
    const tone = quotaTone(w.percent, options);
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
    readings[w.key] = { percent: w.percent, reset: w.reset, severity };
  }
  next.windows = readings;
  return { next, messages };
}
