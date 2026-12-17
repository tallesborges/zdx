<script lang="ts">
  import { selectionChanged } from "$lib/telegram";
  import type { MonitorDailyUsage } from "$lib/types";
  import {
    dayLetter,
    dayOfMonth,
    dayParts,
    dayTitle,
    metricOf,
    peakIndex,
    shortCount,
    type ChartGroup,
    type UsageMetric,
  } from "$lib/usageChart";

  interface Props {
    daily: MonitorDailyUsage[];
    metric: UsageMetric;
    groups: ChartGroup[];
    /** UTC day number of the selected day; null shows the whole window. */
    selected: number | null;
    /** Tapping the selected day again clears the selection (null). */
    onselect: (day: number | null) => void;
    /** Plot height in px. */
    height?: number;
  }

  let { daily, metric, groups, selected, onselect, height = 140 }: Props = $props();

  // Height of the x-axis label row, in px; the average line sits above it.
  const AXIS = 18;
  const NEUTRAL = "color-mix(in srgb, var(--color-foreground) 30%, transparent)";

  let values = $derived(daily.map((d) => metricOf(d, metric)));
  let max = $derived(Math.max(...values, 1));
  let avg = $derived(values.length ? values.reduce((a, b) => a + b, 0) / values.length : 0);
  let peak = $derived(peakIndex(daily, metric));
  // The average label sits on the side away from the peak label.
  let avgLeft = $derived(peak >= daily.length / 2);
  let dense = $derived(daily.length > 7);

  let bars = $derived(
    daily.map((d, i) => {
      const value = values[i];
      const parts = dayParts(d, groups, metric);
      const known = parts.reduce((a, b) => a + b, 0);
      const segments =
        known > 0
          ? parts.flatMap((p, gi) => (p > 0 ? [{ share: (p / known) * 100, color: groups[gi].color }] : []))
          : [{ share: 100, color: NEUTRAL }];
      const last = daily.length - 1;
      const label = dense ? ((last - i) % 7 === 0 ? String(dayOfMonth(d.day)) : "") : dayLetter(d.day);
      return {
        day: d.day,
        value,
        height: Math.max(1.5, (value / max) * 100),
        segments,
        label,
        title: dayTitle(d.day),
      };
    }),
  );
</script>

<div class="chart" class:dense>
  <div class="cols">
    {#each bars as b, i (b.day)}
      <button
        type="button"
        class="col"
        class:sel={selected === b.day}
        class:dim={selected !== null && selected !== b.day}
        aria-pressed={selected === b.day}
        aria-label="{b.title}: {daily[i].tokens > 0 ? shortCount(b.value) : 'idle'}"
        onclick={() => {
          selectionChanged();
          onselect(selected === b.day ? null : b.day);
        }}
      >
        <span class="plot" style="height: {height}px">
          {#if b.value > 0}
            <span class="bar" style="height: {b.height}%">
              {#each b.segments as s, si (si)}
                <i style="height: {s.share}%; background: {s.color}"></i>
              {/each}
            </span>
          {:else}
            <span class="idle">·</span>
          {/if}
          {#if i === peak}
            <span
              class="peak"
              class:edge-left={i < 2}
              class:edge-right={i > bars.length - 3}
              style="bottom: calc({b.height}% + 3px)">◆ {shortCount(b.value)}</span
            >
          {/if}
        </span>
        <span class="x">{b.label}</span>
      </button>
    {/each}
  </div>
  {#if avg > 0}
    <div class="avg" class:left={avgLeft} style="bottom: {AXIS + (avg / max) * height}px" aria-hidden="true">
      <span>avg {shortCount(avg)}</span>
    </div>
  {/if}
</div>

<style>
  .chart {
    position: relative;
    padding-top: 1rem;
  }

  .cols {
    display: flex;
    gap: 4px;
    align-items: stretch;
  }

  .dense .cols {
    gap: 2px;
  }

  .col {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    padding: 0;
    border: 0;
    background: none;
  }

  .plot {
    position: relative;
    display: flex;
    align-items: flex-end;
    width: 100%;
  }

  .bar {
    display: flex;
    flex-direction: column-reverse;
    width: 100%;
    overflow: hidden;
    border-radius: 4px 4px 1px 1px;
    transition: opacity 0.15s;
  }

  .dense .bar {
    border-radius: 2px 2px 0 0;
  }

  .bar i {
    display: block;
    flex: none;
    width: 100%;
  }

  .dim .bar {
    opacity: 0.38;
  }

  .sel .plot::after {
    content: "";
    position: absolute;
    inset: -3px -2px;
    border: 1.5px solid var(--color-foreground);
    border-radius: 6px;
    pointer-events: none;
  }

  .dense .sel .plot::after {
    inset: -3px -1px;
    border-radius: 3px;
  }

  .idle {
    position: absolute;
    right: 0;
    bottom: 0;
    left: 0;
    line-height: 1;
    text-align: center;
    color: var(--color-muted-foreground);
  }

  .peak {
    position: absolute;
    left: 50%;
    transform: translateX(-50%);
    font-family: var(--font-mono);
    font-size: 0.65625rem;
    white-space: nowrap;
    color: var(--color-foreground);
    pointer-events: none;
  }

  .peak.edge-left {
    left: 0;
    transform: none;
  }

  .peak.edge-right {
    right: 0;
    left: auto;
    transform: none;
  }

  .x {
    height: 18px;
    font-size: 0.6875rem;
    line-height: 18px;
    text-align: center;
    white-space: nowrap;
    color: var(--color-muted-foreground);
  }

  .sel .x {
    font-weight: 600;
    color: var(--color-foreground);
  }

  .avg {
    position: absolute;
    right: 0;
    left: 0;
    border-top: 1px dashed color-mix(in srgb, var(--color-foreground) 60%, transparent);
    pointer-events: none;
  }

  .avg span {
    position: absolute;
    top: -15px;
    right: 0;
    padding: 0 3px;
    border-radius: 3px;
    background: var(--color-surface);
    font-family: var(--font-mono);
    font-size: 0.625rem;
    color: var(--color-muted-foreground);
  }

  .avg.left span {
    right: auto;
    left: 0;
  }
</style>
