import { useCallback, useEffect, useRef, useState, type SetStateAction } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  defaultAlerts,
  evaluateAlerts,
  shouldDeliverBudgetAlert,
  type AlertInput,
  type AlertState,
} from "./alerts";

export const desktopAvailable = navigator.platform.startsWith("Mac") && "__TAURI_INTERNALS__" in window;

const defaults = {
  hideDock: false,
  order: [] as string[],
  hidden: [] as string[],
  alerts: defaultAlerts,
};
type Options = typeof defaults;
const storageKey = "agent-use-desktop-v1";

function readOptions(): Options {
  try {
    const saved = JSON.parse(localStorage.getItem(storageKey) || "{}");
    return { ...defaults, ...saved, alerts: { ...defaultAlerts, ...saved.alerts } };
  } catch {
    return defaults;
  }
}

type BudgetEvaluationLite = {
  rule: { id: string; name: string; scope_kind: string; scope_value: string; enabled: boolean };
  period_label: string;
  current_formatted: string;
  target_formatted: string;
  ratio_pct: number;
  status: string;
  alert_dedup_key: string;
  alert_account_key?: string;
  alert_already_delivered?: boolean;
};

function shortNotifyFailure(err: unknown): string {
  const raw = err instanceof Error ? err.message : String(err ?? "");
  const clean = raw.replace(/\s+/g, " ").trim();
  if (!clean) return "桌面通知投递失败";
  return clean.length > 160 ? `${clean.slice(0, 157)}…` : clean;
}

export function useDesktop() {
  const [options, setOptionsState] = useState(readOptions);
  const [notice, setNotice] = useState("");
  const current = useRef(options);
  const deliveredBudgetKeysRef = useRef<Set<string>>(new Set());
  const failedBudgetAtRef = useRef<Map<string, number>>(new Map());
  const budgetCheckInFlightRef = useRef(false);
  const budgetCheckPendingRef = useRef(false);

  const setOptions = useCallback((updater: SetStateAction<Options>) => {
    setOptionsState((prev) => {
      const next = typeof updater === "function" ? updater(prev) : updater;
      if (
        prev.alerts.enabled !== next.alerts.enabled ||
        prev.alerts.quiet !== next.alerts.quiet ||
        prev.alerts.start !== next.alerts.start ||
        prev.alerts.end !== next.alerts.end
      ) {
        failedBudgetAtRef.current.clear();
      }
      current.current = next;
      if (desktopAvailable) {
        try {
          localStorage.setItem(storageKey, JSON.stringify(next));
        } catch {
          // ignore storage quota errors
        }
      }
      return next;
    });
  }, []);

  useEffect(() => {
    current.current = options;
    if (desktopAvailable) {
      try {
        localStorage.setItem(storageKey, JSON.stringify(options));
      } catch {
        // ignore
      }
    }
  }, [options]);

  useEffect(() => {
    if (desktopAvailable && current.current.hideDock) {
      void invoke("dock_visibility", { visible: false }).catch(e => {
        setOptions(prev => ({ ...prev, hideDock: false }));
        setNotice(String(e));
      });
    }
  }, [setOptions]);

  const resetBudgetAlertCache = useCallback(() => {
    deliveredBudgetKeysRef.current.clear();
    failedBudgetAtRef.current.clear();
  }, []);

  const checkBudgetAlerts = useCallback(async () => {
    if (!("__TAURI_INTERNALS__" in window)) return;
    if (budgetCheckInFlightRef.current) {
      budgetCheckPendingRef.current = true;
      return;
    }
    budgetCheckInFlightRef.current = true;
    try {
      do {
        budgetCheckPendingRef.current = false;
        const alertOpts = readOptions().alerts;
        const gate = shouldDeliverBudgetAlert(alertOpts, new Date());
        if (!gate.allowed) {
          // Global notifications disabled OR inside quiet hours: NEVER invoke desktop_notification
          // and NEVER mark delivered=true!
          return;
        }
        // Fail closed on DB / backend query failure: NEVER assume unsent when evaluate_budgets errors!
        let evals: BudgetEvaluationLite[] = [];
        try {
          evals = await invoke<BudgetEvaluationLite[]>("evaluate_budgets");
        } catch {
          return;
        }

        type Candidate = {
          ev: BudgetEvaluationLite;
          dedupKey: string;
          provider: string;
          accountKey: string;
          memKey: string;
        };
        const candidates: Candidate[] = [];
        const unresolvedKeys: [string, string][] = [];
        for (const ev of evals || []) {
          if (!ev.rule?.enabled || (ev.status !== "warning" && ev.status !== "exceeded")) {
            continue;
          }
          const dedupKey = ev.alert_dedup_key || `budget:${ev.rule.id}:${ev.status}`;
          const provider = ev.rule.scope_kind === "provider" && ev.rule.scope_value ? ev.rule.scope_value : "budget";
          const accountKey = ev.alert_account_key || ev.rule.scope_value || "all";
          const memKey = `${dedupKey}::${accountKey}`;
          if (ev.alert_already_delivered === true) {
            deliveredBudgetKeysRef.current.add(memKey);
            continue;
          }
          if (deliveredBudgetKeysRef.current.has(memKey)) {
            continue;
          }
          if (ev.alert_already_delivered == null) {
            unresolvedKeys.push([dedupKey, accountKey]);
          }
          candidates.push({ ev, dedupKey, provider, accountKey, memKey });
        }

        if (candidates.length === 0) {
          continue;
        }

        // If any evaluation omitted `alert_already_delivered`, batch-verify directly against full
        // backend `notification_log` (independent of UI pagination). Fail closed on DB error!
        if (unresolvedKeys.length > 0) {
          try {
            const deliveredPairs = await invoke<[string, string][]>("check_delivered_notifications", {
              keys: unresolvedKeys,
            });
            for (const [dk, ak] of deliveredPairs || []) {
              deliveredBudgetKeysRef.current.add(`${dk}::${ak || "all"}`);
            }
          } catch {
            return;
          }
        }

        for (const { ev, dedupKey, provider, accountKey, memKey } of candidates) {
          if (deliveredBudgetKeysRef.current.has(memKey)) {
            continue;
          }
          const lastFailedAt = failedBudgetAtRef.current.get(memKey);
          if (lastFailedAt != null && Date.now() - lastFailedAt < 1800) {
            continue;
          }
          // Re-check live alert gate right before sending in case user toggled off mid-flight.
          if (!shouldDeliverBudgetAlert(readOptions().alerts, new Date()).allowed) {
            return;
          }
          const title = ev.status === "exceeded" ? `预算已超出：${ev.rule.name}` : `预算接近上限：${ev.rule.name}`;
          const body = `${ev.period_label} 当前 ${ev.current_formatted} / 目标 ${ev.target_formatted}（${ev.ratio_pct.toFixed(1)}%）`;

          // Attempt real OS notification delivery FIRST; only record delivered=true after success!
          let delivered = false;
          let failureReason: string | null = null;
          try {
            await invoke("desktop_notification", { body: `${title}\n${body}` });
            delivered = true;
          } catch (err) {
            delivered = false;
            failureReason = shortNotifyFailure(err);
            setNotice(failureReason);
          }

          try {
            await invoke<boolean>("record_notification_log", {
              dedupKey,
              provider,
              accountKey,
              ruleKind: "budget_alert",
              title,
              body,
              delivered,
              suppressedReason: delivered ? null : failureReason,
            });
          } catch {
            // ignore log write failure
          }

          if (delivered) {
            // Consume in-memory dedup key ONLY when real delivery actually succeeded.
            failedBudgetAtRef.current.delete(memKey);
            deliveredBudgetKeysRef.current.add(memKey);
          } else {
            // Avoid spamming duplicate failure logs across rapid startup hydration ticks,
            // while NEVER consuming the delivered=true dedup key!
            failedBudgetAtRef.current.set(memKey, Date.now());
          }
        }
      } while (budgetCheckPendingRef.current);
    } finally {
      budgetCheckInFlightRef.current = false;
    }
  }, []);

  const checkAlerts = useCallback((id: string, input: AlertInput) => {
    const liveAlerts = readOptions().alerts;
    if (!desktopAvailable || !liveAlerts.enabled) return;
    const key = "agent-use-alerts:" + id;
    try {
      const previous: AlertState = JSON.parse(localStorage.getItem(key) || "{}");
      const { next, messages } = evaluateAlerts(liveAlerts, previous, input, new Date());
      const saved = JSON.stringify(next);
      localStorage.setItem(key, saved);
      if (!messages.length) return;
      const body = messages.join("\n");
      const dedupKey = `${id}:${input.account}:${messages[0]}`;
      void invoke("desktop_notification", { body })
        .then(() => {
          void invoke("record_notification_log", {
            dedupKey,
            provider: id,
            accountKey: input.account,
            ruleKind: "quota_alert",
            title: `${input.provider} 额度提醒`,
            body,
            delivered: true,
            suppressedReason: null,
          }).catch(() => {});
        })
        .catch(error => {
          if (localStorage.getItem(key) === saved) localStorage.setItem(key, JSON.stringify(previous));
          const reason = shortNotifyFailure(error);
          setNotice(reason);
          void invoke("record_notification_log", {
            dedupKey,
            provider: id,
            accountKey: input.account,
            ruleKind: "quota_alert",
            title: `${input.provider} 额度提醒`,
            body,
            delivered: false,
            suppressedReason: reason,
          }).catch(() => {});
        });
    } catch (error) {
      setNotice(String(error));
    }
  }, []);
  return { options, setOptions, notice, setNotice, checkAlerts, checkBudgetAlerts, resetBudgetAlertCache };
}

export function menuOrder<T extends { id: string }>(agents: T[], order: string[]) {
  const rank = (id: string) => order.includes(id) ? order.indexOf(id) : order.length;
  return [...agents].sort((a, b) => rank(a.id) - rank(b.id));
}

function Switch({ label, checked, disabled, change }: {
  label: string; checked: boolean; disabled?: boolean; change: (v: boolean) => void;
}) {
  return <label className="desktop-line">
    {label}
    <span className="obs-switch">
      <input type="checkbox" checked={checked} disabled={disabled}
        onChange={e => change(e.target.checked)} />
      <span className="obs-switch-track" aria-hidden="true" />
    </span>
  </label>;
}

export function DesktopSettings({ desktop, agents }: {
  desktop: ReturnType<typeof useDesktop>;
  agents: { id: string; name: string }[];
}) {
  const { options, setOptions, notice, setNotice } = desktop;
  const [login, setLogin] = useState<number | null>(null);
  const [pending, setPending] = useState(false);
  const [loginError, setLoginError] = useState("");
  const rows = menuOrder(agents, options.order);
  const alerts = options.alerts;
  const save = (patch: Partial<Options>) => setOptions(prev => ({ ...prev, ...patch }));
  const updateAlerts = (patch: Partial<typeof alerts>) =>
    setOptions(prev => ({ ...prev, alerts: { ...prev.alerts, ...patch } }));

  useEffect(() => {
    const read = () => void invoke<number>("login_item", { enabled: null })
      .then(value => { setLogin(value); setLoginError(""); })
      .catch(e => setLoginError(String(e)));
    read();
    window.addEventListener("focus", read);
    return () => window.removeEventListener("focus", read);
  }, []);

  async function systemChange(change: () => Promise<void>) {
    setPending(true);
    setNotice("");
    try { await change(); }
    catch (e) { setNotice(String(e)); }
    finally { setPending(false); }
  }

  function move(index: number, delta: number) {
    const ids = rows.map(a => a.id);
    const [id] = ids.splice(index, 1);
    ids.splice(index + delta, 0, id);
    save({ order: ids });
  }

  function threshold(key: "warning" | "critical" | "cny" | "usd" | "resetLeadMinutes" | "failures", label: string, max: number) {
    const isMoney = key === "cny" || key === "usd";
    return <label className="desktop-line">{label}
      <input type="number" min={0} max={max} step={isMoney ? 0.01 : 1}
        key={key + alerts[key]} defaultValue={alerts[key]}
        onKeyDown={e => { if (e.key === "Enter") e.currentTarget.blur(); }}
        onBlur={e => {
          const amount = Math.min(max, Math.max(0, e.currentTarget.valueAsNumber));
          if (!Number.isFinite(amount)) {
            e.currentTarget.value = String(alerts[key]);
            return;
          }
          const value = isMoney ? Math.round(amount * 100) / 100 : Math.floor(amount);
          e.currentTarget.value = String(value);
          const patch: Partial<typeof alerts> = { [key]: value };
          if (key === "warning" && value && value < alerts.critical) patch.critical = value;
          if (key === "critical" && alerts.warning && value > alerts.warning) patch.warning = value;
          updateAlerts(patch);
        }} />
    </label>;
  }

  return <>
    <details className="obs-details desktop-options">
      <summary>菜单栏与后台运行</summary>
      <p>关闭窗口后继续监控。按 ⌘Q 或从菜单栏退出应用。这里的设置即时生效。</p>
      <Switch label="登录时启动" checked={login === 1 || login === 2}
        disabled={pending || login == null} change={enabled => void systemChange(async () => {
          setLogin(await invoke<number>("login_item", { enabled }));
        })} />
      {login === 2 && <p>请在「系统设置 → 通用 → 登录项与扩展」中允许 Agent Use。</p>}
      {loginError && <p>{loginError}</p>}
      <Switch label="隐藏 Dock 图标" checked={options.hideDock} disabled={pending}
        change={hidden => void systemChange(async () => {
          await invoke("dock_visibility", { visible: !hidden });
          save({ hideDock: hidden });
        })} />
      <p>点击菜单栏图标查看用量。勾选要在小窗中显示的平台，用箭头调整顺序。Token 合计与总览一致。</p>
      {rows.map(({ id, name }, index) => <div key={id} className="desktop-line">
        <label><input type="checkbox" checked={!options.hidden.includes(id)}
          onChange={e => save({ hidden: e.target.checked ? options.hidden.filter(v => v !== id)
            : [...options.hidden, id] })} /> {name}</label>
        <span>
          <button type="button" className="mini-action-btn" aria-label={"上移 " + name}
            disabled={!index} onClick={() => move(index, -1)}>↑</button>
          <button type="button" className="mini-action-btn" aria-label={"下移 " + name}
            disabled={index === rows.length - 1} onClick={() => move(index, 1)}>↓</button>
        </span>
      </div>)}
    </details>
    <details className="obs-details desktop-options">
      <summary>桌面通知与免打扰</summary>
      <Switch label="允许桌面通知" checked={alerts.enabled} disabled={pending}
        change={enabled => void systemChange(async () => {
          if (enabled) await invoke("desktop_notification", { body: null });
          updateAlerts({ enabled });
        })} />
      {alerts.enabled && <>
        <p>数值设为 0 可关闭对应提醒。仅在实时查询确认额度变化后推送。</p>
        {threshold("warning", "剩余额度预警（%）", 100)}
        {threshold("critical", "剩余额度严重不足（%）", 100)}
        <Switch label="额度耗尽" checked={alerts.exhausted} change={exhausted => updateAlerts({ exhausted })} />
        <Switch label="额度重置后恢复" checked={alerts.recovery} change={recovery => updateAlerts({ recovery })} />
        {threshold("cny", "DeepSeek 人民币余额低于（¥）", 999999)}
        {threshold("usd", "DeepSeek 美元余额低于（$）", 999999)}
        {threshold("resetLeadMinutes", "额度重置前提醒（分钟，0 关闭）", 1440)}
        {threshold("failures", "连续查询失败（次）", 100)}
        <Switch label="免打扰" checked={alerts.quiet} change={quiet => updateAlerts({ quiet })} />
        {alerts.quiet && <div className="desktop-line">
          <label>从 <input type="time" value={alerts.start}
            onChange={e => e.target.value && updateAlerts({ start: e.target.value })} /></label>
          <label>至 <input type="time" value={alerts.end}
            onChange={e => e.target.value && updateAlerts({ end: e.target.value })} /></label>
        </div>}
      </>}
    </details>
    {notice && <div role="alert" className="obs-alert">{notice}</div>}
  </>;
}
