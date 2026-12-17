<script lang="ts">
  import type { RunUsage, UsageResponse } from "$lib/types";
  import { dayTitle, shortCount } from "$lib/usageChart";
  import { inputRows, KIND_LABELS, peakKey, runKey, runsFor, runTitle } from "$lib/usageRuns";
  import Icon from "./Icon.svelte";
  import UsagePromptDetail from "./UsagePromptDetail.svelte";

  /**
   * Where prompt input went, by run kind: each kind's total prompt input next
   * to its single largest prompt, for the window or the selected UTC day. A
   * row opens that prompt's request inline.
   */
  interface Props {
    data: UsageResponse;
    /** Selected UTC day; null for the whole window. */
    day: number | null;
    refresh: number;
    /** Reloads the usage report (a peak that no longer matches offers it). */
    onreload?: () => void;
  }

  let { data, day, refresh, onreload }: Props = $props();

  let showNote = $state(false);
  /** The open row, by run identity, so it survives a window or day change. */
  let open = $state<string | null>(null);

  let rows = $derived(inputRows(runsFor(data, day)));
  let total = $derived(rows.reduce((sum, row) => sum + row.prompt_tokens, 0));
  let largest = $derived(rows.reduce((max, row) => Math.max(max, row.peak?.prompt_tokens ?? 0), 0));
  let scope = $derived(day === null ? `Last ${data.days} days` : `${dayTitle(day)} · UTC`);
  // A row that left the scope closes, and stays closed when it comes back.
  $effect(() => {
    if (open !== null && !rows.some((row) => runKey(row) === open)) open = null;
  });

  function toggle(row: RunUsage) {
    const key = runKey(row);
    open = open === key ? null : key;
  }

  function threads(row: RunUsage): string {
    return `${row.threads.toLocaleString("en-US")} ${row.threads === 1 ? "thread" : "threads"} · ${row.requests.toLocaleString("en-US")} req`;
  }

  function spoken(row: RunUsage): string {
    const peak = row.peak ? `largest prompt ${row.peak.prompt_tokens.toLocaleString("en-US")} tokens` : "no single prompt recorded";
    return `${runTitle(row)}, ${KIND_LABELS[row.kind]}: input ${row.prompt_tokens.toLocaleString("en-US")} tokens, ${peak}`;
  }
</script>

<section aria-labelledby="usage-runs-heading" class="flex flex-col gap-1.5">
  <div class="flex items-center gap-1">
    <h3 id="usage-runs-heading" class="sec m-0">Prompt input by run kind</h3>
    <button
      type="button"
      class="info"
      aria-label="About prompt input and largest prompts"
      aria-expanded={showNote}
      aria-controls="usage-runs-note"
      onclick={() => (showNote = !showNote)}
    >
      <Icon name="info" size="0.8125rem" />
    </button>
    <span class="ml-auto text-xs text-muted-foreground" aria-live="polite">{scope}</span>
  </div>

  {#if showNote}
    <p id="usage-runs-note" class="m-0 rounded-md bg-muted px-2.5 py-1.5 text-xs leading-snug text-muted-foreground">
      Input is every prompt's uncached input, cache reads, and cache writes, without output. Largest
      prompt is the one request with the most prompt tokens, as the provider counted it; tap a row to
      see what that request was made of. Part sizes are bytes ZDX assembled before the provider
      adapted the request, not the size it sent; they show what grew, not how its tokens split.
      Recorded usage, not quota.
    </p>
  {/if}

  {#if rows.length === 0}
    <p class="m-0 rounded-md border border-border bg-card px-2.5 py-2 text-xs text-muted-foreground">
      {day === null ? "No prompt input in this window." : "No prompt input on this day."}
    </p>
  {:else}
    <div class="cols" aria-hidden="true">
      <span>Run kind</span>
      <span>Input</span>
      <span>Largest prompt</span>
    </div>
    <ol class="m-0 flex list-none flex-col divide-y divide-border rounded-md border border-border bg-card p-0">
      {#each rows as row, ri (ri)}
        {@const key = runKey(row)}
        {@const expanded = open === key}
        <li>
          <button
            type="button"
            class="row"
            class:open={expanded}
            disabled={!row.peak}
            aria-expanded={row.peak ? expanded : undefined}
            aria-controls={row.peak ? `usage-run-${ri}` : undefined}
            aria-label={spoken(row)}
            onclick={() => toggle(row)}
          >
            <span class="who">
              <span class="flex min-w-0 items-baseline gap-1.5">
                <span class="min-w-0 truncate text-[0.8125rem] font-medium" class:text-muted-foreground={row.kind === "unknown"}>
                  {runTitle(row)}
                </span>
                <span class="kind shrink-0">{KIND_LABELS[row.kind]}</span>
              </span>
              <span class="bar" aria-hidden="true">
                <span style="width: {total > 0 ? Math.max(0.75, (row.prompt_tokens / total) * 100) : 0}%"></span>
              </span>
              <span class="sub">{threads(row)}</span>
            </span>
            <span class="num">{shortCount(row.prompt_tokens)}</span>
            <span class="num peak" class:max={row.peak !== null && row.peak.prompt_tokens === largest}>
              {row.peak ? shortCount(row.peak.prompt_tokens) : "—"}
              {#if row.peak}
                <span class="chev" class:turned={expanded}><Icon name="chevron-right" size="0.75rem" /></span>
              {/if}
            </span>
          </button>
          {#if expanded && row.peak}
            <div id="usage-run-{ri}" role="region" aria-label="Largest prompt of {runTitle(row)}">
              <!-- A new locator is a new request: start from an empty detail. -->
              {#key peakKey(row.peak)}
                <UsagePromptDetail peak={row.peak} {refresh} {onreload} />
              {/key}
            </div>
          {/if}
        </li>
      {/each}
    </ol>
    <p class="m-0 text-xxs leading-snug text-muted-foreground">
      A kind with little input can still hold the largest single prompt. Subagents and helpers have
      their own rows; their requests are not part of the run that called them.
    </p>
  {/if}
</section>

<style>
  .sec {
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

  .cols,
  .row {
    display: grid;
    grid-template-columns: minmax(0, 1fr) 3.5rem 5.25rem;
    column-gap: 0.5rem;
  }

  .cols {
    padding: 0 0.625rem;
    font-family: var(--font-mono);
    font-size: 0.5625rem;
    letter-spacing: 0.04em;
    text-transform: uppercase;
    color: var(--color-muted-foreground);
  }

  .cols span:not(:first-child) {
    text-align: right;
  }

  .row {
    width: 100%;
    align-items: center;
    min-height: 2.75rem;
    padding: 0.4rem 0.625rem;
    border: 0;
    background: none;
    color: inherit;
    text-align: left;
  }

  .row:disabled {
    cursor: default;
  }

  .row:not(:disabled):active,
  .row.open {
    background: var(--color-accent);
  }

  .who {
    display: flex;
    min-width: 0;
    flex-direction: column;
    gap: 0.2rem;
  }

  .bar {
    display: flex;
    height: 3px;
    overflow: hidden;
    border-radius: 999px;
    background: var(--color-muted);
  }

  .bar > span {
    display: block;
    height: 100%;
    border-radius: 999px;
    background: color-mix(in srgb, var(--color-foreground) 30%, transparent);
  }

  .sub {
    overflow: hidden;
    font-size: 0.625rem;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--color-muted-foreground);
  }

  .num {
    font-family: var(--font-mono);
    font-size: 0.75rem;
    font-variant-numeric: tabular-nums;
    text-align: right;
    white-space: nowrap;
  }

  .peak {
    display: inline-flex;
    align-items: center;
    justify-content: flex-end;
    gap: 0.125rem;
    font-weight: 600;
  }

  .peak.max {
    color: var(--color-warning);
  }

  .chev {
    display: inline-flex;
    color: var(--color-muted-foreground);
    transition: transform 0.15s ease;
  }

  .chev.turned {
    transform: rotate(90deg);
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

  @media (prefers-reduced-motion: reduce) {
    .chev {
      transition: none;
    }
  }
</style>
