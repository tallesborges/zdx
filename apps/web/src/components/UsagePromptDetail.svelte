<script lang="ts">
  import { api, ApiError } from "$lib/api";
  import { router } from "$lib/router.svelte";
  import type { PromptPeak, UsageRequestDetail } from "$lib/types";
  import {
    byteSize,
    contextText,
    detailError,
    detailMatches,
    isStaleRequest,
    partRows,
    previousText,
    signed,
    totalBytes,
  } from "$lib/usageRuns";
  import CacheBar from "./CacheBar.svelte";
  import Icon from "./Icon.svelte";

  /** One run kind's largest prompt, read on demand from `/api/usage/request`. */
  interface Props {
    peak: PromptPeak;
    /** Bumped by the Monitor refresh button: read the request again. */
    refresh: number;
    /** Reloads the usage report; offered when the peak no longer matches. */
    onreload?: () => void;
  }

  let { peak, refresh, onreload }: Props = $props();

  let answer = $state<UsageRequestDetail | null>(null);
  let error = $state("");
  let stale = $state(false);
  let loading = $state(true);
  let attempt = $state(0);

  $effect(() => {
    const locator: PromptPeak = {
      thread_id: peak.thread_id,
      line: peak.line,
      day: peak.day,
      prompt_tokens: peak.prompt_tokens,
    };
    void refresh;
    void attempt;
    let live = true;
    loading = true;
    error = "";
    stale = false;
    api
      .usageRequest(locator)
      .then((next) => {
        if (live) answer = next;
      })
      .catch((e) => {
        if (!live) return;
        answer = null;
        stale = e instanceof ApiError && isStaleRequest(e.status, e.message);
        error = e instanceof ApiError ? detailError(e.status, e.message) : String(e);
      })
      .finally(() => {
        if (live) loading = false;
      });
    return () => {
      live = false;
    };
  });

  // Only the answer for this peak is shown or opened, never one for an
  // earlier peak that is still on screen while the next one loads.
  let detail = $derived(answer && detailMatches(answer, peak) ? answer : null);

  let known = $derived(detail ? detail.cache_data !== "not_reported" : false);
  let parts = $derived(detail?.prompt_bytes ? partRows(detail.prompt_bytes, detail.previous?.prompt_bytes) : []);
  let partsTotal = $derived(detail?.prompt_bytes ? totalBytes(detail.prompt_bytes) : 0);
  let largestPart = $derived(parts.length ? parts[0].bytes : 0);
  let images = $derived(detail?.prompt_bytes?.images ?? 0);

  function when(ts: string | null): string {
    if (!ts) return "";
    const d = new Date(ts);
    if (Number.isNaN(d.getTime())) return "";
    const day = d.toLocaleDateString("en-GB", { day: "numeric", month: "short", timeZone: "UTC" });
    const time = d.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit", timeZone: "UTC" });
    return `${day} ${time} UTC`;
  }
</script>

<div class="detail" aria-busy={loading}>
  {#if loading && !detail}
    <p class="note" role="status">Loading this request…</p>
  {:else if error}
    <div class="problem" role="alert">
      <p>{error}</p>
      {#if stale && onreload}
        <button
          type="button"
          class="link"
          onclick={() => {
            onreload();
            attempt++;
          }}>Refresh report</button
        >
      {:else}
        <button type="button" class="link" onclick={() => attempt++}>Try again</button>
      {/if}
    </div>
  {:else if detail}
    <div class="head" class:opacity-60={loading}>
      <p class="where">
        <span class="font-medium text-foreground">{detail.label}</span>
        · turn {detail.turn}
        {#if detail.model}· <span class="font-mono">{detail.model}</span>{/if}
        {#if when(detail.started_at)}· {when(detail.started_at)}{/if}
      </p>
    </div>

    <dl class="facts">
      <div>
        <dt>Prompt</dt>
        <dd>{detail.prompt_tokens.toLocaleString("en-US")}</dd>
        <small>tokens incl. cache</small>
      </div>
      <div>
        <dt>Context used</dt>
        <dd class:muted={detail.context_fill === undefined}>{contextText(detail.context_fill)}</dd>
        {#if detail.context_fill === undefined}<small>limit unknown</small>{/if}
      </div>
      <div>
        <dt>vs previous</dt>
        {#if detail.previous}
          <dd>{previousText(detail)}</dd>
          <small>{detail.previous.prompt_tokens.toLocaleString("en-US")} before</small>
        {:else}
          <dd class="muted">—</dd>
          <small>first request</small>
        {/if}
      </div>
    </dl>

    <div class="split">
      <CacheBar
        uncached={detail.input_tokens}
        read={detail.cache_read_tokens}
        write={detail.cache_write_tokens}
        {known}
        total={detail.prompt_tokens}
        label={known
          ? `Cache split: ${detail.cache_read_tokens} read, ${detail.cache_write_tokens} written, ${detail.input_tokens} uncached`
          : "Cache split unknown"}
      />
      <p class="legend">
        {#if known}
          <span><i class="dot read"></i>read {detail.cache_read_tokens.toLocaleString("en-US")}</span>
          <span><i class="dot write"></i>write {detail.cache_write_tokens.toLocaleString("en-US")}</span>
          <span><i class="dot uncached"></i>uncached {detail.input_tokens.toLocaleString("en-US")}</span>
        {:else}
          <span
            ><i class="dot unknown"></i>{detail.read_unknown === "omitted"
              ? "cache read not reported"
              : detail.read_unknown === "not_recorded"
                ? "cache read not recorded (older data)"
                : "split not reported by this route"}</span
          >
        {/if}
        <span>out {detail.output_tokens.toLocaleString("en-US")}</span>
      </p>
    </div>

    <section class="parts" aria-label="Sizes of what ZDX assembled for this request">
      <div class="parts-head">
        <span class="label">Assembled by ZDX</span>
        <span class="unit">bytes, not tokens</span>
      </div>
      {#if parts.length}
        <ul>
          {#each parts as part, pi (pi)}
            <li class:top={pi === 0}>
              <span class="name">{part.label}</span>
              <span class="track" aria-hidden="true">
                <span style="width: {largestPart > 0 ? Math.max(1.5, (part.bytes / largestPart) * 100) : 0}%"></span>
              </span>
              <span class="size">{byteSize(part.bytes)}</span>
              {#if part.change !== null}
                <span class="change" class:up={part.change > 0}>
                  {part.change === 0 ? "" : signed(part.change, byteSize)}
                </span>
              {/if}
            </li>
          {/each}
        </ul>
        <p class="note">
          {byteSize(partsTotal)} in all{#if images > 0}, plus {images} {images === 1 ? "image" : "images"} (counted, not sized){/if}.
          {#if detail.previous?.prompt_bytes}Changes are against the previous request.{/if}
          Measured before the provider adapts the request, so this is not the size it sent: the wire format
          differs, and some routes also resend earlier turns' reasoning. Use it to see what grew, not how tokens
          split.
        </p>
      {:else}
        <p class="note">Parts not recorded: this request is older than part sizes.</p>
      {/if}
    </section>

    {#if detail.previous?.model_switch || detail.previous?.prefix_changed}
      <ul class="flags">
        {#if detail.previous?.model_switch}<li>The previous request used another model.</li>{/if}
        {#if detail.previous?.prefix_changed}
          <li>The system prompt, tools, or thinking level changed since the previous request.</li>
        {/if}
      </ul>
    {/if}

    <button
      type="button"
      class="open"
      disabled={loading}
      onclick={() => detail && router.openRequest(detail.thread_id, detail.sequence)}
    >
      Open in Trajectory
      <Icon name="chevron-right" size="0.8125rem" />
    </button>
  {/if}
</div>

<style>
  .detail {
    padding: 0.625rem 0.625rem 0.75rem;
    border-top: 1px dashed var(--color-border);
    background: var(--color-surface);
  }

  .note {
    margin: 0.375rem 0 0;
    font-size: 0.6875rem;
    line-height: 1.45;
    color: var(--color-muted-foreground);
  }

  .problem {
    display: flex;
    align-items: baseline;
    gap: 0.5rem;
    flex-wrap: wrap;
    font-size: 0.75rem;
  }

  .problem p {
    flex: 1 1 12rem;
    margin: 0;
    color: var(--color-muted-foreground);
  }

  .link {
    border: 0;
    background: none;
    padding: 0;
    font-size: 0.75rem;
    color: var(--color-link);
  }

  .where {
    margin: 0;
    font-size: 0.6875rem;
    color: var(--color-muted-foreground);
    overflow-wrap: anywhere;
  }

  .facts {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: 0.375rem;
    margin: 0.5rem 0 0;
  }

  .facts > div {
    min-width: 0;
    padding: 0.375rem 0.5rem;
    border-radius: 0.5rem;
    background: var(--color-muted);
  }

  .facts dt {
    font-size: 0.5625rem;
    letter-spacing: 0.04em;
    text-transform: uppercase;
    color: var(--color-muted-foreground);
  }

  .facts dd {
    overflow: hidden;
    margin: 0.125rem 0 0;
    font-family: var(--font-mono);
    font-size: 0.8125rem;
    font-weight: 600;
    font-variant-numeric: tabular-nums;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .facts dd.muted {
    font-weight: 500;
    color: var(--color-muted-foreground);
  }

  .facts small {
    display: block;
    overflow: hidden;
    font-size: 0.5625rem;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--color-muted-foreground);
  }

  .split {
    margin-top: 0.625rem;
  }

  .legend {
    display: flex;
    flex-wrap: wrap;
    gap: 0.125rem 0.625rem;
    margin: 0.3rem 0 0;
    font-family: var(--font-mono);
    font-size: 0.5625rem;
    color: var(--color-muted-foreground);
  }

  .dot {
    display: inline-block;
    width: 0.5rem;
    height: 0.5rem;
    margin-right: 0.25rem;
    border-radius: 2px;
    vertical-align: -0.05rem;
  }

  .dot.read { background: var(--color-cache-read); }
  .dot.write { background: var(--color-cache-write); }
  .dot.uncached { background: var(--color-cache-uncached); }
  .dot.unknown {
    outline: 1px solid var(--color-cache-uncached);
    background: repeating-linear-gradient(135deg, var(--color-cache-uncached) 0 2px, transparent 2px 4px);
  }

  .parts {
    margin-top: 0.75rem;
  }

  .parts-head {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 0.5rem;
  }

  .label {
    font-family: var(--font-mono);
    font-size: 0.625rem;
    font-weight: 500;
    letter-spacing: 0.06em;
    text-transform: uppercase;
    color: var(--color-muted-foreground);
  }

  .unit {
    font-size: 0.625rem;
    color: var(--color-muted-foreground);
  }

  .parts ul {
    margin: 0.25rem 0 0;
    padding: 0;
    list-style: none;
  }

  .parts li {
    display: grid;
    grid-template-columns: minmax(0, 7.5rem) minmax(0, 1fr) 3.5rem 3.75rem;
    column-gap: 0.5rem;
    align-items: center;
    min-height: 1.375rem;
    font-size: 0.6875rem;
  }

  .name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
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
    background: color-mix(in srgb, var(--color-foreground) 38%, transparent);
  }

  li.top .track > span {
    background: var(--color-warning);
  }

  li.top .name {
    font-weight: 600;
  }

  .size,
  .change {
    font-family: var(--font-mono);
    font-size: 0.625rem;
    font-variant-numeric: tabular-nums;
    text-align: right;
    white-space: nowrap;
  }

  .change {
    color: var(--color-muted-foreground);
  }

  .change.up {
    color: var(--color-warning);
  }

  .flags {
    margin: 0.5rem 0 0;
    padding: 0 0 0 1rem;
    font-size: 0.6875rem;
    line-height: 1.45;
    color: var(--color-muted-foreground);
  }

  .open {
    display: inline-flex;
    align-items: center;
    gap: 0.125rem;
    min-height: 2rem;
    margin-top: 0.5rem;
    padding: 0 0.625rem;
    border: 1px solid var(--color-border);
    border-radius: 999px;
    background: var(--color-background);
    font-size: 0.75rem;
    font-weight: 500;
    color: var(--color-link);
  }

  .open:disabled {
    opacity: 0.5;
  }

  @media (max-width: 22rem) {
    .parts li {
      grid-template-columns: minmax(0, 6.25rem) minmax(0, 1fr) 3.25rem 3.5rem;
      column-gap: 0.375rem;
    }
  }
</style>
