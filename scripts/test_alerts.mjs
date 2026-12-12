import test from "node:test";
import assert from "node:assert/strict";
import { defaultAlerts, evaluateAlerts, quotaTone } from "../src/alerts.ts";

const options = { ...defaultAlerts, enabled: true };
const noon = new Date(2026, 11, 10, 12, 0);
const reset = noon.getTime() / 1000 + 60;
const input = {
  provider: "Codex", account: "A", live: true, failures: 0,
  windows: [{ key: "weekly", title: "周额度", reset, percent: 18 }],
};
const run = (previous, patch = {}, date = noon, prefs = options) =>
  evaluateAlerts(prefs, previous, { ...input, ...patch }, date);

test("only new warning levels trigger, with account isolation", () => {
  const warning = run({});
  assert.equal(warning.messages.length, 1);
  assert.deepEqual(run(warning.next).messages, []);
  assert.equal(run(warning.next, { account: "B" }).messages.length, 1);
  const critical = run(warning.next, { windows: [{ ...input.windows[0], percent: 8 }] });
  assert.match(critical.messages[0], /严重不足/);
  const empty = run(critical.next, { windows: [{ ...input.windows[0], percent: 0 }] });
  assert.match(empty.messages[0], /耗尽/);
});

test("only live evidence after reset confirms recovery", () => {
  const { next } = run({});
  const after = new Date((reset + 1) * 1000);
  const updated = { windows: [{ ...input.windows[0], percent: 100, reset: reset + 3600 }] };
  assert.deepEqual(run(next, {}, after).messages, []);
  assert.deepEqual(run(next, updated).messages, []);
  assert.deepEqual(run(next, { ...updated, live: false }, after).messages, []);
  const recovered = run(next, updated, after);
  assert.match(recovered.messages[0], /已恢复/);
  assert.deepEqual(run(recovered.next, updated, after).messages, []);
});

test("failure streaks and balance warnings rearm only after recovery", () => {
  const failure = run({}, { failures: 3 });
  assert.equal(failure.messages.length, 1);
  assert.deepEqual(run(failure.next, { failures: 4 }).messages, []);
  const low = run(failure.next, { windows: [], yuan: 9 });
  assert.match(low.messages[0], /¥9.00/);
  assert.deepEqual(run(low.next, { windows: [], yuan: 8 }).messages, []);
  assert.equal(run(low.next, { failures: 3 }).messages.length, 1);
  const full = run(low.next, { windows: [], yuan: 10 });
  assert.equal(run(full.next, { windows: [], yuan: 9 }).messages.length, 1);
});

test("opt-out and quiet hours spanning midnight", () => {
  assert.deepEqual(run({}, {}, noon, defaultAlerts).messages, []);
  const quiet = { ...options, quiet: true };
  for (const hour of [22, 0, 7]) {
    assert.deepEqual(run({}, {}, new Date(2026, 11, 10, hour), quiet).messages, []);
  }
  assert.equal(run({}, {}, new Date(2026, 11, 10, 8), quiet).messages.length, 1);
});

test("quiet hours track recoveries and don't replay muted warnings", () => {
  const prefs = { ...options, quiet: true };
  const night = new Date(2026, 11, 10, 23);
  const morning = new Date(2026, 11, 11, 8);
  for (const [low, recovered] of [
    [{ failures: 3 }, { windows: [] }],
    [{ windows: [], yuan: 3 }, { windows: [], yuan: 25 }],
    [{}, { windows: [{ ...input.windows[0], percent: 95, reset: reset + 86400 }] }],
  ]) {
    const first = run({}, low, noon, prefs);
    assert.equal(first.messages.length, 1);
    const clear = run(first.next, recovered, night, prefs);
    assert.deepEqual(clear.messages, []);
    assert.equal(run(clear.next, low, morning, prefs).messages.length, 1);
    const muted = run({}, low, night, prefs);
    assert.deepEqual(muted.messages, []);
    assert.deepEqual(run(muted.next, low, morning, prefs).messages, []);
  }
});

test("menu and dashboard tones follow configured notification thresholds", () => {
  for (const [warning, critical, percent, tone] of [
    [20, 10, 25, "healthy"], [20, 10, 13, "warn"], [20, 10, 5, "danger"],
    [30, 15, 30, "warn"], [30, 15, 15, "danger"], [0, 0, 3, "healthy"],
    [0, 0, 0, "danger"],
  ]) {
    const prefs = { ...options, warning, critical };
    assert.equal(quotaTone(percent, prefs), tone);
    const reading = run({}, { windows: [{ ...input.windows[0], percent }] }, noon, prefs);
    assert.equal(reading.next.windows.weekly.severity,
      percent === 0 ? 3 : tone === "danger" ? 2 : tone === "warn" ? 1 : 0);
  }
});
