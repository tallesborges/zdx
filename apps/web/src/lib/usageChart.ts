import type { MonitorDailyUsage, PeriodCounts } from "./types";

/** What the daily chart measures; mirrors the monitor's `m` switch. */
export type UsageMetric = "tokens" | "fresh" | "requests";

export const METRICS: { id: UsageMetric; label: string }[] = [
  { id: "tokens", label: "Tokens" },
  { id: "fresh", label: "Fresh input" },
  { id: "requests", label: "Requests" },
];

export function metricOf(c: PeriodCounts, metric: UsageMetric): number {
  if (metric === "requests") return c.requests;
  if (metric === "fresh") return c.fresh_input_tokens;
  return c.tokens;
}

/** `6.4B`, `13.6M`, `12.9k`, `412`. */
export function shortCount(n: number): string {
  if (n >= 1_000_000_000) return `${(n / 1_000_000_000).toFixed(1)}B`;
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}k`;
  return String(Math.round(n));
}

/** Percent change against `prev`, or null when there is nothing to compare. */
export function changePercent(current: number, prev: number | null | undefined): number | null {
  if (prev == null || prev <= 0) return null;
  return (current / prev - 1) * 100;
}

const PROVIDER_COLORS: Record<string, string> = {
  "claude-cli": "var(--color-provider-anthropic)",
  anthropic: "var(--color-provider-anthropic)",
  "openai-codex": "var(--color-provider-openai)",
  openai: "var(--color-provider-openai)",
  "github-copilot": "var(--color-provider-copilot)",
  "google-antigravity": "var(--color-provider-gemini)",
  gemini: "var(--color-provider-gemini)",
  "grok-build": "var(--color-provider-grok)",
  xai: "var(--color-provider-grok)",
  "muse-code": "var(--color-provider-muse)",
};
const SPARE_COLORS = [1, 2, 3, 4, 5].map((i) => `var(--color-provider-spare-${i})`);
const OTHER_COLOR = "var(--color-provider-other)";

/** A provider's chart colour, or null when it has no fixed one. */
export function providerColor(provider: string): string | null {
  return PROVIDER_COLORS[provider] ?? null;
}

/** Providers past this many share one "other" part, as in the monitor. */
const MAX_GROUPS = 5;

/** One coloured part of the bars: a provider, or the rest (`providers` null). */
export interface ChartGroup {
  name: string;
  color: string;
  providers: Set<string> | null;
  total: number;
}

/** The window's providers by total, largest first. */
export function chartGroups(days: MonitorDailyUsage[], metric: UsageMetric): ChartGroup[] {
  const totals = new Map<string, number>();
  for (const d of days) {
    for (const p of d.by_provider) {
      totals.set(p.provider, (totals.get(p.provider) ?? 0) + metricOf(p, metric));
    }
  }
  const ids = [...totals.entries()]
    .filter(([, v]) => v > 0)
    .sort((a, b) => b[1] - a[1] || (a[0] < b[0] ? -1 : 1))
    .map(([id]) => id);
  const groups: ChartGroup[] = [];
  let spare = 0;
  for (const [i, id] of ids.entries()) {
    if (i === MAX_GROUPS && ids.length > MAX_GROUPS + 1) {
      const rest = ids.slice(i);
      groups.push({
        name: "other",
        color: OTHER_COLOR,
        providers: null,
        total: rest.reduce((sum, r) => sum + (totals.get(r) ?? 0), 0),
      });
      break;
    }
    let color = PROVIDER_COLORS[id];
    if (!color) color = SPARE_COLORS[spare++ % SPARE_COLORS.length];
    groups.push({ name: id, color, providers: new Set([id]), total: totals.get(id) ?? 0 });
  }
  return groups;
}

/** Index of the first day with the highest value, or -1 when every day is zero. */
export function peakIndex(days: MonitorDailyUsage[], metric: UsageMetric): number {
  let peak = -1;
  let top = 0;
  for (const [i, d] of days.entries()) {
    const value = metricOf(d, metric);
    if (value > top) {
      top = value;
      peak = i;
    }
  }
  return peak;
}

/** A day's value per group, in group order. */
export function dayParts(day: MonitorDailyUsage, groups: ChartGroup[], metric: UsageMetric): number[] {
  return dayGroupCounts(day, groups).map((c) => metricOf(c, metric));
}

function emptyCounts(): PeriodCounts {
  return { requests: 0, tokens: 0, uncached_tokens: 0, fresh_input_tokens: 0, output_tokens: 0 };
}

function addCounts(total: PeriodCounts, part: PeriodCounts) {
  total.requests += part.requests;
  total.tokens += part.tokens;
  total.uncached_tokens += part.uncached_tokens;
  total.fresh_input_tokens += part.fresh_input_tokens;
  total.output_tokens += part.output_tokens;
}

/** A day's counts per group, in group order. */
export function dayGroupCounts(day: MonitorDailyUsage, groups: ChartGroup[]): PeriodCounts[] {
  const counts = groups.map(emptyCounts);
  for (const p of day.by_provider) {
    const i = groups.findIndex((g) => g.providers === null || g.providers.has(p.provider));
    if (i < 0) continue;
    addCounts(counts[i], p);
  }
  return counts;
}

/** Counts of several days summed, overall and per group in group order. */
export function spanCounts(
  days: MonitorDailyUsage[],
  groups: ChartGroup[],
): { all: PeriodCounts; byGroup: PeriodCounts[] } {
  const all = emptyCounts();
  const byGroup = groups.map(emptyCounts);
  for (const d of days) {
    addCounts(all, d);
    for (const [i, c] of dayGroupCounts(d, groups).entries()) {
      addCounts(byGroup[i], c);
    }
  }
  return { all, byGroup };
}

const WEEKDAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

function utc(day: number): Date {
  return new Date(day * 86_400_000);
}

/** `S`, `M`, `T`… for a UTC day number. */
export function dayLetter(day: number): string {
  return WEEKDAYS[utc(day).getUTCDay()][0];
}

/** Day of the month for a UTC day number. */
export function dayOfMonth(day: number): number {
  return utc(day).getUTCDate();
}

/** `Wed 18 Nov` for a UTC day number. */
export function dayTitle(day: number): string {
  const d = utc(day);
  return `${WEEKDAYS[d.getUTCDay()]} ${d.getUTCDate()} ${MONTHS[d.getUTCMonth()]}`;
}

/** Today's UTC day number, the day the usage window ends on. */
export function todayUtc(now: number): number {
  return Math.floor(now / 86_400_000);
}
