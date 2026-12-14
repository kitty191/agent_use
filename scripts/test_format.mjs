import assert from "node:assert/strict";
import test from "node:test";
import {
  formatExactTokens,
  formatExactTokensLabel,
  formatShortDateRange,
  formatTokenCompact,
} from "../src/format.ts";

test("Case E user screenshot benchmark values and exact sum", () => {
  const antigravity = 257_343_257;
  const claude = 461_956;
  const codex = 191_233_669;
  const deepseek = 690_873_316;
  const allTotal = antigravity + claude + codex + deepseek;
  const withoutClaude = antigravity + codex + deepseek;

  assert.equal(allTotal, 1_139_912_198);
  assert.equal(withoutClaude, 1_139_450_242);

  assert.equal(formatTokenCompact(antigravity), "257.34M");
  assert.equal(formatTokenCompact(claude), "0.46M");
  assert.equal(formatTokenCompact(codex), "191.23M");
  assert.equal(formatTokenCompact(deepseek), "690.87M");
  assert.equal(formatTokenCompact(allTotal), "1.14B");
  assert.equal(formatTokenCompact(withoutClaude), "1.14B");

  // Exact integers remain distinct even when both abbreviate to 1.14B.
  assert.equal(formatExactTokens(allTotal), "1,139,912,198");
  assert.equal(formatExactTokens(withoutClaude), "1,139,450,242");
  assert.notEqual(formatExactTokens(allTotal), formatExactTokens(withoutClaude));
});

test("boundary values never render 1000M or negative numbers", () => {
  assert.equal(formatTokenCompact(0), "0");
  assert.equal(formatTokenCompact(9_999), "9,999");
  assert.equal(formatTokenCompact(10_000), "0.01M");
  assert.equal(formatTokenCompact(999_994_999), "999.99M");
  assert.equal(formatTokenCompact(999_995_000), "1B");
  assert.equal(formatTokenCompact(1_000_000_000), "1B");
  assert.equal(formatTokenCompact(null), "—");
  assert.equal(formatTokenCompact(undefined), "—");
  assert.equal(formatTokenCompact(-1), "—");
  assert.equal(formatTokenCompact(Number.NaN), "—");
  assert.equal(formatExactTokensLabel(1_139_912_198), "1,139,912,198 Token");
  assert.equal(formatExactTokensLabel(null), undefined);
});

test("short date ranges clarify same-year and cross-year boundaries", () => {
  assert.equal(formatShortDateRange("2026-12-13", "2026-12-13"), "12/13");
  assert.equal(formatShortDateRange("2026-12-01", "2026-12-13"), "12/1–12/13");
  assert.equal(formatShortDateRange("2025-12-20", "2026-01-18"), "25/12/20–26/01/18");
});
