import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { defaultAlerts, evaluateAlerts, type AlertInput, type AlertState } from "./alerts";

export const desktopAvailable = navigator.platform.startsWith("Mac") && "__TAURI_INTERNALS__" in window;

const defaults = {
  hideDock: false,
  order: [] as string[],
  hidden: [] as string[],
  title: "value",
  today: false,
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

export function useDesktop() {
  const [options, setOptions] = useState(readOptions);
  const [notice, setNotice] = useState("");
  const current = useRef(options);
  useEffect(() => {
    current.current = options;
    if (desktopAvailable) localStorage.setItem(storageKey, JSON.stringify(options));
  }, [options]);

  useEffect(() => {
    if (desktopAvailable && current.current.hideDock) {
      void invoke("dock_visibility", { visible: false }).catch(e => {
        setOptions(prev => ({ ...prev, hideDock: false }));
        setNotice(String(e));
      });
    }
  }, []);

  const checkAlerts = useCallback((id: string, input: AlertInput) => {
    if (!desktopAvailable || !current.current.alerts.enabled) return;
    const key = "agent-use-alerts:" + id;
    try {
      const previous: AlertState = JSON.parse(localStorage.getItem(key) || "{}");
      const { next, messages } = evaluateAlerts(current.current.alerts, previous, input, new Date());
      const saved = JSON.stringify(next);
      localStorage.setItem(key, saved);
      if (!messages.length) return;
      void invoke("desktop_notification", { body: messages.join("\n") }).catch(error => {
        if (localStorage.getItem(key) === saved) localStorage.setItem(key, JSON.stringify(previous));
        setNotice(String(error));
      });
    } catch (error) {
      setNotice(String(error));
    }
  }, []);
  return { options, setOptions, notice, setNotice, checkAlerts };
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

  function threshold(key: "warning" | "critical" | "cny" | "failures", label: string, max: number) {
    return <label className="desktop-line">{label}
      <input type="number" min={0} max={max} step={key === "cny" ? 0.01 : 1}
        key={key + alerts[key]} defaultValue={alerts[key]}
        onKeyDown={e => { if (e.key === "Enter") e.currentTarget.blur(); }}
        onBlur={e => {
          const amount = Math.min(max, Math.max(0, e.currentTarget.valueAsNumber));
          if (!Number.isFinite(amount)) {
            e.currentTarget.value = String(alerts[key]);
            return;
          }
          const value = key === "cny" ? Math.round(amount * 100) / 100 : Math.floor(amount);
          e.currentTarget.value = String(value);
          const patch = { [key]: value };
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
      <label className="desktop-line">菜单栏显示
        <select value={options.title} onChange={e => save({ title: e.target.value })}>
          <option value="value">剩余额度或余额</option>
          <option value="reset">剩余值与重置倒计时</option>
          <option value="icon">仅图标</option>
        </select>
      </label>
      {options.title !== "icon" && <Switch label="附加今日 Token" checked={options.today}
        change={today => save({ today })} />}
      <p>勾选菜单栏和小窗中的平台，用箭头调整顺序。Token 合计与总览一致。</p>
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
