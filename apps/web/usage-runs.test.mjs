import { expect, test } from "bun:test";
import {
  byteSize,
  contextText,
  detailError,
  detailMatches,
  inputRows,
  isStaleRequest,
  partRows,
  peakKey,
  previousText,
  runKey,
  runsFor,
  runTitle,
  signed,
  totalBytes,
} from "./src/lib/usageRuns.ts";

const run = (kind, name, prompt_tokens, peak = null) => ({
  kind, name, prompt_tokens, peak, threads: 1, tokens: prompt_tokens, requests: 1,
  input: prompt_tokens, output: 0, cache_read: 0, cache_write: 0,
});

test("a selected day scopes the rows; an idle or unknown day has none", () => {
  const window = [run("worker", null, 50)];
  const day = [run("helper", "read_thread", 9)];
  const data = { by_run: window, by_run_daily: [{ day: 20_000, by_run: day }] };
  expect(runsFor(data, null)).toBe(window);
  expect(runsFor(data, 20_000)).toBe(day);
  expect(runsFor(data, 20_001)).toEqual([]);
});

test("rows rank by prompt input, keep server order on ties, and drop output-only kinds", () => {
  const rows = [run("agent", null, 10), run("worker", null, 30), run("helper", "title", 0), run("profile", "orchestrator", 30)];
  expect(inputRows(rows).map(runKey)).toEqual(["worker:", "profile:orchestrator", "agent:"]);
});

test("run titles name helpers and subagents, and keep unknown labelled", () => {
  expect(runTitle({ kind: "helper", name: "read_thread" })).toBe("read_thread");
  expect(runTitle({ kind: "worker", name: null })).toBe("Workers");
  expect(runTitle({ kind: "agent", name: null })).toBe("Direct threads");
  expect(runTitle({ kind: "unknown", name: null })).toBe("Not in thread index");
});

test("parts list non-zero sizes largest first, with changes against the previous request", () => {
  const now = { system: 60_000, tools: 45_000, tool_results: 262_000, messages: 218_000, images: 2 };
  const before = { system: 60_000, tools: 45_000, tool_results: 114_000, messages: 214_000, runtime: 9_000 };
  const rows = partRows(now, before);
  expect(rows.map((r) => [r.key, r.bytes, r.change])).toEqual([
    ["tool_results", 262_000, 148_000],
    ["messages", 218_000, 4_000],
    ["system", 60_000, 0],
    ["tools", 45_000, 0],
    // A part that went away still shows what it lost.
    ["runtime", 0, -9_000],
  ]);
  // Images are counted apart and never added to bytes.
  expect(totalBytes(now)).toBe(585_000);
  expect(partRows({ helper_goal: 900, helper_transcript: 268_000 }).map((r) => [r.label, r.change])).toEqual([
    ["Target transcript", null],
    ["Caller goal", null],
  ]);
});

test("formats keep unknowns unknown and use a real minus", () => {
  expect(contextText(undefined)).toBe("unknown");
  expect(contextText(0.004)).toBe("<1%");
  expect(contextText(0.812)).toBe("81%");
  expect(previousText({})).toBe("first request");
  expect(previousText({ previous: { change_tokens: 38_200 } })).toBe("+38,200");
  expect(previousText({ previous: { change_tokens: -3_100 } })).toBe("−3,100");
  expect(previousText({ previous: { change_tokens: 0 } })).toBe("no change");
  expect(signed(-148_000, byteSize)).toBe("−148 kB");
  expect([byteSize(912), byteSize(7_240), byteSize(262_800), byteSize(1_250_000)]).toEqual([
    "912 B", "7.2 kB", "263 kB", "1.3 MB",
  ]);
});

test("a missing thread and a stale locator read differently", () => {
  expect(detailError(404, "Request not found")).toMatch(/no longer matches the report/);
  expect(isStaleRequest(404, "Request not found")).toBe(true);
  expect(isStaleRequest(404, "Thread not found")).toBe(false);
  expect(detailError(404, "Thread not found")).toBe("This thread is no longer available.");
  expect(detailError(503, "Usage request is not available on this server yet")).toMatch(/cannot open single requests/);
});

test("a peak's key and its detail match on the whole locator, not the size alone", () => {
  const peak = { thread_id: "t1", line: 12, day: 20_000, prompt_tokens: 250 };
  const detail = { ...peak, sequence: 10 };
  expect(detailMatches(detail, peak)).toBe(true);
  // Same size, another request: another line, day, or thread.
  for (const other of [
    { ...peak, line: 40 },
    { ...peak, day: 20_001 },
    { ...peak, day: null },
    { ...peak, thread_id: "t2" },
    { ...peak, prompt_tokens: 251 },
  ]) {
    expect(peakKey(other)).not.toBe(peakKey(peak));
    expect(detailMatches(detail, other)).toBe(false);
  }
  expect(peakKey({ ...peak })).toBe(peakKey(peak));
});
