import { expect, test } from "bun:test";
import {
  changePercent,
  chartGroups,
  dayParts,
  dayTitle,
  peakIndex,
  spanCounts,
  todayUtc,
} from "./src/lib/usageChart.ts";

const counts = (requests, tokens, fresh_input_tokens, output_tokens = 0) => ({
  requests, tokens, fresh_input_tokens, output_tokens, uncached_tokens: fresh_input_tokens + output_tokens,
});
const prov = (provider, ...values) => ({ provider, ...counts(...values) });
const sum = (parts) =>
  parts.reduce(
    (a, p) => counts(a.requests + p.requests, a.tokens + p.tokens, a.fresh_input_tokens + p.fresh_input_tokens, a.output_tokens + p.output_tokens),
    counts(0, 0, 0),
  );
const day = (n, by_provider) => ({ day: n, ...sum(by_provider), by_provider });

const days = [
  day(20_000, [prov("claude-cli", 10, 900, 90), prov("openai-codex", 30, 300, 200)]),
  day(20_001, []),
  day(20_002, [prov("openai-codex", 5, 400, 100), prov("vendor-x", 1, 50, 50)]),
];

test("groups are providers by total of the metric, largest first, with fixed or spare colours", () => {
  const byTokens = chartGroups(days, "tokens");
  expect(byTokens.map((g) => [g.name, g.total])).toEqual([
    ["claude-cli", 900],
    ["openai-codex", 700],
    ["vendor-x", 50],
  ]);
  expect(byTokens[0].color).toBe("var(--color-provider-anthropic)");
  expect(byTokens[2].color).toBe("var(--color-provider-spare-1)");

  expect(chartGroups(days, "requests").map((g) => g.name)).toEqual(["openai-codex", "claude-cli", "vendor-x"]);
});

test("ties sort by provider id and zero totals are left out", () => {
  const tied = [day(1, [prov("b", 1, 10, 0), prov("a", 1, 10, 0), prov("zero", 0, 0, 0)])];
  expect(chartGroups(tied, "tokens").map((g) => g.name)).toEqual(["a", "b"]);
  expect(chartGroups(tied, "fresh")).toEqual([]);
});

test("fresh input ranks providers and days without counting output", () => {
  const sample = [day(1, [prov("a", 1, 120, 10, 100)]), day(2, [prov("b", 1, 50, 20, 5)])];
  const groups = chartGroups(sample, "fresh");
  expect(groups.map((g) => [g.name, g.total])).toEqual([["b", 20], ["a", 10]]);
  expect(peakIndex(sample, "fresh")).toBe(1);
  expect(spanCounts(sample, groups)).toEqual({
    all: counts(2, 170, 30, 105),
    byGroup: [counts(1, 50, 20, 5), counts(1, 120, 10, 100)],
  });
});

test("past five providers the rest share one other group, but six still fit", () => {
  const six = [day(1, ["p1", "p2", "p3", "p4", "p5", "p6"].map((p, i) => prov(p, 1, 100 - i, 0)))];
  expect(chartGroups(six, "tokens").map((g) => g.name)).toEqual(["p1", "p2", "p3", "p4", "p5", "p6"]);

  const seven = [day(1, ["p1", "p2", "p3", "p4", "p5", "p6", "p7"].map((p, i) => prov(p, 1, 100 - i, 0)))];
  const groups = chartGroups(seven, "tokens");
  expect(groups.map((g) => g.name)).toEqual(["p1", "p2", "p3", "p4", "p5", "other"]);
  expect(groups[5]).toMatchObject({ providers: null, total: 95 + 94, color: "var(--color-provider-other)" });
  expect(dayParts(seven[0], groups, "tokens")).toEqual([100, 99, 98, 97, 96, 189]);
});

test("day parts follow group order and are zero on an idle day", () => {
  const groups = chartGroups(days, "tokens");
  expect(dayParts(days[0], groups, "tokens")).toEqual([900, 300, 0]);
  expect(dayParts(days[1], groups, "tokens")).toEqual([0, 0, 0]);
  expect(dayParts(days[2], groups, "fresh")).toEqual([0, 100, 50]);
});

test("span counts sum the window overall and per group", () => {
  const groups = chartGroups(days, "tokens");
  const span = spanCounts(days, groups);
  expect(span.all).toEqual(counts(46, 1650, 440));
  expect(span.byGroup).toEqual([counts(10, 900, 90), counts(35, 700, 300), counts(1, 50, 50)]);
  expect(spanCounts([], []).all).toEqual(counts(0, 0, 0));
});

test("change is null without a previous span to compare", () => {
  expect(changePercent(150, 100)).toBe(50);
  expect(changePercent(50, 100)).toBe(-50);
  expect(changePercent(100, 0)).toBeNull();
  expect(changePercent(100, null)).toBeNull();
  expect(changePercent(100, undefined)).toBeNull();
});

test("peak is the first highest day, or -1 when every day is zero", () => {
  expect(peakIndex(days, "tokens")).toBe(0);
  expect(peakIndex(days, "requests")).toBe(0);
  expect(peakIndex([day(1, []), day(2, [])], "tokens")).toBe(-1);
  expect(peakIndex([], "tokens")).toBe(-1);
});

test("day numbers are UTC days", () => {
  expect(dayTitle(20_000)).toBe("Fri 4 Oct");
  expect(todayUtc(Date.UTC(2024, 9, 4, 23, 59))).toBe(20_000);
  expect(todayUtc(Date.UTC(2024, 9, 5, 0, 0))).toBe(20_001);
});
