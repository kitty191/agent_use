import test from "node:test";
import assert from "node:assert/strict";
import { defaultAlerts, evaluateAlerts } from "../src/alerts.ts";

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
