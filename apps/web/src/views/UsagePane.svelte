<script lang="ts">
  import { untrack } from "svelte";
  import { api, ApiError } from "$lib/api";
  import type { PeriodCounts, UsageCounts, UsageResponse } from "$lib/types";
  import {
    changePercent,
    chartGroups,
    dayGroupCounts,
    dayTitle,
    metricOf,
    METRICS,
    peakIndex,
    shortCount,
    spanCounts,
    todayUtc,
    type UsageMetric,
  } from "$lib/usageChart";
  import { KIND_LABELS, runsFor, runTitle } from "$lib/usageRuns";
  import Icon from "../components/Icon.svelte";
  import UsageDayChart from "../components/UsageDayChart.svelte";
  import UsageRunPeaks from "../components/UsageRunPeaks.svelte";

  interface Props {
    /** Bumped by the Monitor refresh button. */
    refresh: number;
  }

  let { refresh }: Props = $props();

  const WINDOWS = [7, 30] as const;
  const TOP_PROJECTS = 4;

  let days = $state<number>(WINDOWS[0]);
  let metric = $state<UsageMetric>("tokens");
  let data = $state<UsageResponse | null>(null);
  let error = $state("");
  let loading = $state(true);
  let showNote = $state(false);
  let showAll = $state(false);
  // UTC day number of the selected day, not its position: a refresh after UTC
  // midnight shifts the window by a day. Null shows the whole window.
  let picked = $state<number | null>(null);

  $effect(() => {
    const window = days;
    void refresh;
    untrack(() => load(window));
  });

  async function load(window: number) {
    loading = data === null || data.days !== window;
    error = "";
    try {
      const next = await api.usage(window);
      // A slower answer for the previous window must not replace this one.
      if (window === days) data = next;
    } catch (e) {
      if (window === days) error = e instanceof ApiError ? e.message : String(e);
    } finally {
      if (window === days) loading = false;
    }
  }

  function share(part: number, total: number): string {
    if (total <= 0) return "—";
    const pct = (part / total) * 100;
    if (pct > 0 && pct < 1) return "<1%";
    return `${Math.round(pct)}%`;
  }

  function width(part: number, total: number): string {
    return `${total > 0 ? Math.max(0.75, (part / total) * 100) : 0}%`;
  }

  // Display only: the home directory reads as `~`.
  function homeless(path: string): string {
    return path.replace(/^\/(Users|home)\/[^/]+(?=\/|$)/, "~");
  }

  function baseName(path: string): string {
    const parts = homeless(path).split("/").filter(Boolean);
    return parts.at(-1) ?? path;
  }

  function parentPath(path: string): string {
    const short = homeless(path);
    const cut = short.lastIndexOf("/");
    return cut > 0 ? short.slice(0, cut) : "";
  }

  function detail(row: UsageCounts): string {
    const threads = `${row.threads.toLocaleString()} ${row.threads === 1 ? "thread" : "threads"}`;
    return `${threads} · ${row.requests.toLocaleString()} req · ${shortCount(row.output)} out`;
  }

  let daily = $derived(data?.daily ?? []);
  let total = $derived(daily.reduce((sum, d) => sum + metricOf(d, metric), 0));
  let previous = $derived(data?.previous ? metricOf(data.previous, metric) : null);
  let change = $derived(changePercent(total, previous));
  let groups = $derived(chartGroups(daily, metric));
  // A day that left the window on refresh falls back to the whole window.
  let day = $derived(picked !== null ? daily.find((d) => d.day === picked) : undefined);
  let selected = $derived(day ? day.day : null);
  let span = $derived(spanCounts(daily, groups));
  // What the card under the chart shows: the selected day, or the whole window.
  let focus = $derived(day ?? span.all);
  let focusValue = $derived(metricOf(focus, metric));
  let focusRows = $derived(
    (day ? dayGroupCounts(day, groups) : span.byGroup).flatMap((c, i) =>
      metricOf(c, metric) > 0 ? [{ group: groups[i], counts: c, value: metricOf(c, metric) }] : [],
    ),
  );
  let average = $derived(daily.length ? total / daily.length : 0);
  let peak = $derived(peakIndex(daily, metric));
  let peakDay = $derived(peak >= 0 ? daily[peak] : undefined);
  // How the day compares with its window, or the window's daily figures.
  let focusCompare = $derived.by(() => {
    if (total <= 0) return "";
    if (!day) {
      const parts = [`${shortCount(average)} a day on average`];
      if (peakDay) parts.push(`peak ${dayTitle(peakDay.day)}, ${shortCount(metricOf(peakDay, metric))}`);
      return parts.join(" · ");
    }
    if (focusValue === 0) return "";
    const parts = [];
    if (average > 0) parts.push(`${(focusValue / average).toFixed(1)}× the daily average`);
    parts.push(`${share(focusValue, total)} of the last ${daily.length} days`);
    return parts.join(" · ");
  });
  let projects = $derived(
    data ? (showAll ? data.by_project : data.by_project.slice(0, TOP_PROJECTS)) : [],
  );
  // Run rows follow the selected day; projects have no per-day split.
  let runRows = $derived(data ? runsFor(data, selected) : []);
  let runTotal = $derived(runRows.reduce((sum, row) => sum + row.tokens, 0));

  // A provider row's secondary line: the two measures the row is not ranked by.
  function otherMeasures(c: PeriodCounts): string {
    const parts: string[] = [];
    if (metric !== "requests") parts.push(`${shortCount(c.requests)} req`);
    if (metric !== "tokens") parts.push(`${shortCount(c.tokens)} tokens`);
    if (metric !== "fresh") parts.push(`${shortCount(c.fresh_input_tokens)} fresh input`);
    return parts.join(" · ");
  }

  let unit = $derived(metric === "requests" ? "requests" : metric === "fresh" ? "fresh input tokens" : "tokens");

  // The change pill: no arrow when it rounds to zero, and words for screen readers.
  let delta = $derived.by(() => {
    if (change === null) return null;
    const pct = Math.abs(Math.round(change));
    const before = `the ${data?.days ?? 0} days before`;
    if (pct === 0) return { text: "0%", spoken: `About the same as ${before}` };
    const up = change > 0;
    return { text: `${up ? "▲" : "▼"} ${pct}%`, spoken: `${up ? "Up" : "Down"} ${pct}% from ${before}` };
  });
</script>

<section aria-labelledby="usage-heading" class="flex flex-col gap-2.5">
  <div class="flex items-center gap-2">
    <div class="flex flex-1 items-center gap-1">
      <h2 id="usage-heading" class="sec m-0">Recorded by zdx</h2>
      <button
        type="button"
        class="info"
        aria-label="About recorded usage"
        aria-expanded={showNote}
        aria-controls="usage-note"
        onclick={() => (showNote = !showNote)}
      >
        <Icon name="info" size="0.8125rem" />
      </button>
    </div>
    <div class="seg" role="group" aria-label="Usage window">
      {#each WINDOWS as w (w)}
        <button
          type="button"
          class:on={days === w}
          aria-pressed={days === w}
          onclick={() => {
            days = w;
            picked = null;
            showAll = false;
          }}
        >
          {w}D
        </button>
      {/each}
    </div>
  </div>

  {#if showNote}
    <p id="usage-note" class="m-0 rounded-md bg-muted px-2.5 py-1.5 text-xs leading-snug text-muted-foreground">
      What zdx recorded from provider responses, not your provider quota. Quota windows are metered
      by the provider and include use outside zdx. Days are UTC.
      {#if data && data.unknown_pricing_rows > 0}
        {data.unknown_pricing_rows}
        {data.unknown_pricing_rows === 1 ? "row has" : "rows have"} no known price, so the billed cost is a lower
        bound.
      {/if}
    </p>
  {/if}

  {#if loading && !data}
    <p class="rounded-md border border-border bg-card px-2.5 py-2 text-xs text-muted-foreground">
      Loading usage…
    </p>
  {:else if error}
    <p class="rounded-md border border-destructive px-2.5 py-2 text-xs text-destructive">{error}</p>
  {:else if data}
    <div class="flex flex-col gap-2.5" class:opacity-60={loading}>
      <div>
        <div class="text-xs text-muted-foreground">Last {data.days} days</div>
        <div class="flex items-baseline gap-2.5">
          <span class="hero tabular-nums">{shortCount(total)}</span>
          <span class="text-[0.8125rem] text-muted-foreground">{unit}</span>
          {#if delta}
            <span class="pill ml-auto tabular-nums">
              <span aria-hidden="true">{delta.text}</span>
              <span class="sr-only">{delta.spoken}</span>
            </span>
          {/if}
        </div>
        <div class="text-xs text-muted-foreground tabular-nums">
          {#if previous !== null}
            vs {shortCount(previous)} the {data.days} days before
          {/if}
          {#if data.billed_usd > 0}
            {previous !== null ? " · " : ""}${data.billed_usd.toFixed(2)} billed
          {/if}
        </div>
      </div>

      <div class="seg seg-full" role="group" aria-label="Chart metric">
        {#each METRICS as m (m.id)}
          <button type="button" class:on={metric === m.id} aria-pressed={metric === m.id} onclick={() => (metric = m.id)}>
            {m.label}
          </button>
        {/each}
      </div>

      {#if metric === "fresh"}
        <p class="m-0 text-xs text-muted-foreground">Includes cache writes. Excludes cache reads and generated output.</p>
      {/if}
      {#if span.all.tokens > 0}
        <UsageDayChart {daily} {metric} {groups} {selected} onselect={(d) => (picked = d)} />

        {#if groups.length}
          <ul class="m-0 flex list-none flex-wrap gap-x-3 gap-y-1 p-0 text-xs">
            {#each groups as g, gi (gi)}
              <li class="flex items-center gap-1.5">
                <span class="swatch" style="background: {g.color}"></span>
                <span class="font-mono">{g.name}</span>
                <span class="font-mono text-muted-foreground tabular-nums">{shortCount(g.total)}</span>
              </li>
            {/each}
          </ul>
        {/if}

        <div class="rounded-md border border-border bg-card px-3 py-2.5">
          <div class="flex min-h-7 items-center justify-between gap-2">
            <!-- Only the title is live: it names what the card now shows. -->
            <span class="min-w-0 text-sm font-semibold" aria-live="polite">
              {#if day}
                {dayTitle(day.day)}
                {#if day.day === todayUtc(Date.now())}
                  <span class="text-xs font-normal text-muted-foreground">· today so far</span>
                {/if}
                {#if day.day === peakDay?.day}
                  <span class="text-xs font-medium">· ◆ peak</span>
                {/if}
              {:else}
                Last {data.days} days
              {/if}
            </span>
            {#if day}
              <button
                type="button"
                class="back"
                aria-label="Clear the day and show all {data.days} days"
                onclick={() => (picked = null)}
              >
                All {data.days} days
                <Icon name="x" size="0.75rem" />
              </button>
            {:else}
              <span class="text-xs text-muted-foreground">Tap a bar for one day</span>
            {/if}
          </div>
          {#if day && day.requests === 0 && day.tokens === 0}
            <p class="m-0 mt-1 text-xs text-muted-foreground">No recorded usage this day.</p>
          {:else}
            <div class="stats" role="group" aria-label={day ? "Day totals" : "Window totals"}>
              {#each METRICS as m (m.id)}
                <button
                  type="button"
                  class="stat"
                  class:on={metric === m.id}
                  aria-pressed={metric === m.id}
                  onclick={() => (metric = m.id)}
                >
                  <span class="font-mono text-[0.9375rem] font-semibold tabular-nums">
                    {shortCount(metricOf(focus, m.id))}
                  </span>
                  <span class="text-xxs text-muted-foreground">{m.label}</span>
                </button>
              {/each}
            </div>
            {#if metric === "fresh"}
              <div class="mt-1.5 text-xs tabular-nums">Generated output: {shortCount(focus.output_tokens)} tokens</div>
            {/if}
            {#if focusCompare}
              <div class="mt-1.5 text-xs text-muted-foreground tabular-nums">{focusCompare}</div>
            {/if}
            {#if focusRows.length}
              <div class="mt-2.5 text-xxs font-medium tracking-wide text-muted-foreground uppercase">
                By provider · {METRICS.find((m) => m.id === metric)?.label.toLowerCase()}
              </div>
              {#each focusRows as r, ri (ri)}
                <div class="day-row">
                  <span class="flex min-w-0 items-center gap-1.5 text-xs">
                    <span class="inline-block size-[7px] shrink-0 rounded-full" style="background: {r.group.color}"></span>
                    <span class="truncate font-mono">{r.group.name}</span>
                  </span>
                  <span class="track">
                    <span style="width: {(r.value / focusValue) * 100}%; background: {r.group.color}"></span>
                  </span>
                  <span class="text-right font-mono text-xs tabular-nums">{shortCount(r.value)}</span>
                  <span class="text-right font-mono text-xxs text-muted-foreground tabular-nums">
                    {share(r.value, focusValue)}
                  </span>
                  <span class="day-sub truncate text-xxs text-muted-foreground tabular-nums">
                    {otherMeasures(r.counts)}
                  </span>
                </div>
              {/each}
            {/if}
          {/if}
        </div>
      {:else}
        <p class="rounded-md border border-border bg-card px-2.5 py-2 text-xs text-muted-foreground">
          No usage in this window.
        </p>
      {/if}

      {#if data.by_run.length}
        <UsageRunPeaks {data} day={selected} {refresh} onreload={() => load(days)} />
      {/if}

      {#if data.by_project.length}
        <div class="mt-1">
          <div class="mb-1.5 flex items-baseline gap-2">
            <h3 class="sec m-0 flex-1">
              {showAll ? "By project" : "Top projects"} · tokens{day ? ` · ${data.days} days` : ""}
            </h3>
            {#if data.by_project.length > TOP_PROJECTS || data.by_run.length}
              <button type="button" class="more" aria-expanded={showAll} onclick={() => (showAll = !showAll)}>
                {showAll ? "Show fewer" : "All projects & runs ›"}
              </button>
            {/if}
          </div>
          <ol class="m-0 flex list-none flex-col divide-y divide-border rounded-md border border-border bg-card p-0">
            {#each projects as row, pi (pi)}
              <li class="px-2.5 py-1.5">
                <div class="flex items-baseline gap-2">
                  {#if row.project}
                    <span class="flex min-w-0 flex-1 items-baseline gap-1.5" title={row.project}>
                      <span class="min-w-0 truncate text-[0.8125rem] font-medium">{baseName(row.project)}</span>
                      <span class="min-w-0 shrink-[4] truncate font-mono text-xxs text-muted-foreground">
                        {parentPath(row.project)}
                      </span>
                    </span>
                  {:else}
                    <span class="flex-1 text-[0.8125rem] text-muted-foreground italic">Unknown project</span>
                  {/if}
                  <span class="ml-auto shrink-0 font-mono text-xs tabular-nums">{shortCount(row.tokens)}</span>
                  <span class="w-9 shrink-0 text-right font-mono text-xs tabular-nums text-muted-foreground">
                    {share(row.tokens, data.tokens)}
                  </span>
                </div>
                <div class="mt-1 h-1 overflow-hidden rounded-full bg-muted">
                  <div class="h-full rounded-full bg-foreground-30" style="width: {width(row.tokens, data.tokens)}"></div>
                </div>
                <p class="m-0 mt-0.5 truncate text-xxs text-muted-foreground">{detail(row)}</p>
              </li>
            {/each}
          </ol>
          {#if showAll}
            <p class="m-0 mt-1 text-xxs leading-snug text-muted-foreground">
              A project is the thread's working folder. Subagent and helper runs count toward the thread
              that started them.
            </p>
          {/if}
        </div>
      {/if}

      {#if showAll && data.by_run.length}
        <div>
          <h3 class="sec">By profile, subagent, and helper · tokens{day ? ` · ${dayTitle(day.day)}` : ""}</h3>
          <ol class="m-0 flex list-none flex-col divide-y divide-border rounded-md border border-border bg-card p-0">
            {#each runRows as row, ri (ri)}
              <li class="px-2.5 py-1.5">
                <div class="flex items-baseline gap-2">
                  <span
                    class="min-w-0 truncate text-[0.8125rem] font-medium"
                    class:text-muted-foreground={row.kind === "unknown"}
                  >
                    {runTitle(row)}
                  </span>
                  <span class="kind shrink-0">{KIND_LABELS[row.kind]}</span>
                  <span class="ml-auto shrink-0 font-mono text-xs tabular-nums">{shortCount(row.tokens)}</span>
                  <span class="w-9 shrink-0 text-right font-mono text-xs tabular-nums text-muted-foreground">
                    {share(row.tokens, runTotal)}
                  </span>
                </div>
                <div class="mt-1 h-1 overflow-hidden rounded-full bg-muted">
                  <div class="h-full rounded-full bg-foreground-30" style="width: {width(row.tokens, runTotal)}"></div>
                </div>
                <p class="m-0 mt-0.5 truncate text-xxs text-muted-foreground">{detail(row)}</p>
              </li>
            {:else}
              <li class="px-2.5 py-2 text-xs text-muted-foreground">No runs on this day.</li>
            {/each}
          </ol>
          <p class="m-0 mt-1 text-xxs leading-snug text-muted-foreground">
            Each run is counted once, in its own row. A subagent's tokens are not part of the thread
            that called it.
            {#if data.unindexed_threads > 0}
              {data.unindexed_threads} threads are not in the thread index, so their project and kind
              are unknown.
            {/if}
            {#if data.config_error}
              Older usage with no recorded model is unattributed: {data.config_error}
            {/if}
          </p>
        </div>
      {/if}
    </div>
  {/if}
</section>

<style>
  .sec {
    margin: 0 0 0.4rem;
    font-family: var(--font-mono);
    font-size: 0.625rem;
    font-weight: 500;
    letter-spacing: 0.06em;
    text-transform: uppercase;
    color: var(--color-muted-foreground);
  }

  .info {
    display: inline-flex;
    padding: 0.125rem;
    border: 0;
    background: none;
    color: var(--color-muted-foreground);
  }

  .seg {
    display: inline-flex;
    gap: 2px;
    padding: 2px;
    border-radius: 9px;
    background: var(--color-muted);
  }

  .seg button {
    min-height: 1.75rem;
    padding: 0.125rem 0.625rem;
    border: 0;
    border-radius: 7px;
    background: none;
    font-size: 0.75rem;
    white-space: nowrap;
    color: var(--color-muted-foreground);
  }

  .seg button.on {
    background: var(--color-surface);
    box-shadow: 0 1px 2px light-dark(#0000001f, #00000066);
    font-weight: 600;
    color: var(--color-foreground);
  }

  .seg-full {
    display: flex;
  }

  .seg-full button {
    flex: 1;
  }

  .hero {
    font-size: 2.125rem;
    font-weight: 700;
    line-height: 1.1;
    letter-spacing: -0.02em;
  }

  .pill {
    padding: 0.0625rem 0.5rem;
    border-radius: 999px;
    background: var(--color-muted);
    font-size: 0.75rem;
    font-weight: 600;
    white-space: nowrap;
  }

  .swatch {
    display: inline-block;
    flex: none;
    width: 9px;
    height: 9px;
    border-radius: 2px;
  }

  .stats {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: 0.375rem;
    margin-top: 0.5rem;
  }

  .stat {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    min-width: 0;
    padding: 0.375rem 0.5rem;
    border: 1px solid transparent;
    border-radius: 0.5rem;
    background: var(--color-muted);
    text-align: left;
  }

  .stat.on {
    border-color: var(--color-foreground);
    background: var(--color-surface);
  }

  .day-row {
    display: grid;
    grid-template-columns: minmax(0, 7rem) minmax(0, 1fr) 3rem 2.25rem;
    column-gap: 0.5rem;
    align-items: center;
    margin-top: 0.375rem;
  }

  .day-sub {
    grid-column: 2 / -1;
  }

  .track {
    display: flex;
    height: 6px;
    overflow: hidden;
    border-radius: 999px;
    background: var(--color-muted);
  }

  .track > span {
    display: block;
    height: 100%;
    border-radius: 999px;
  }

  .kind {
    padding: 0 0.3rem;
    border: 1px solid var(--color-border);
    border-radius: 0.25rem;
    font-family: var(--font-mono);
    font-size: 0.5625rem;
    letter-spacing: 0.04em;
    text-transform: uppercase;
    color: var(--color-muted-foreground);
  }

  .bg-foreground-30 {
    background: color-mix(in srgb, var(--color-foreground) 30%, transparent);
  }

  .more {
    border: 0;
    background: none;
    padding: 0;
    font-size: 0.75rem;
    color: var(--color-link);
  }

  .back {
    display: inline-flex;
    flex: none;
    align-items: center;
    gap: 0.25rem;
    min-height: 1.75rem;
    padding: 0 0.5rem 0 0.625rem;
    border: 0;
    border-radius: 999px;
    background: var(--color-muted);
    font-size: 0.75rem;
    font-weight: 500;
    white-space: nowrap;
    color: var(--color-foreground);
  }
</style>
