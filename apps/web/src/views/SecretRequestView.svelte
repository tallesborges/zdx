<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import { api, ApiError } from "$lib/api";
  import {
    numericKind,
    originParts,
    sealSecret,
    secondsLeft,
    SECRET_KIND_NAMES,
    type SecretDescriptor,
  } from "$lib/secretSeal";
  import { haptic, notify, tg } from "$lib/telegram";

  // A secret request's form (`zdx secret fill`). The values live only in
  // these inputs until they are sealed to the waiting helper's key; nothing
  // is saved, drafted, or logged, and the inputs are emptied after the send.

  let { id }: { id: string } = $props();

  let desc = $state<SecretDescriptor | null>(null);
  let error = $state("");
  let phase = $state<"loading" | "ready" | "sending" | "sent" | "denied">("loading");
  let values = $state<string[]>([]);
  let shown = $state<boolean[]>([]);
  let now = $state(Date.now());
  let timer: ReturnType<typeof setInterval> | undefined;

  let left = $derived(desc ? secondsLeft(desc.expires_at, now) : 0);
  let site = $derived(desc ? originParts(desc.origin) : { scheme: "", host: "", port: "" });
  let path = $derived(desc ? desc.url.slice(desc.origin.length) || "/" : "");
  let otherFrames = $derived(
    desc ? [...new Set(desc.fields.map((f) => f.frame_origin).filter((o) => o !== desc!.origin))] : [],
  );
  let ready = $derived(phase === "ready" && left > 0 && values.some((v) => v !== ""));

  onMount(async () => {
    timer = setInterval(() => (now = Date.now()), 1000);
    try {
      const d = await api.secretRequest(id);
      desc = d;
      values = d.fields.map(() => "");
      shown = d.fields.map(() => false);
      phase = "ready";
    } catch (e) {
      error = e instanceof ApiError ? e.message : String(e);
    }
  });

  onDestroy(() => {
    clearInterval(timer);
    values = values.map(() => "");
  });

  function clock(secs: number): string {
    const m = Math.floor(secs / 60);
    const s = secs % 60;
    return `${m}:${String(s).padStart(2, "0")}`;
  }

  function finish(): void {
    setTimeout(() => tg?.close(), 1500);
  }

  async function send(): Promise<void> {
    if (!desc || !ready) return;
    phase = "sending";
    error = "";
    haptic("medium");
    let sealed;
    try {
      sealed = await sealSecret(desc, values);
    } catch (e) {
      phase = "ready";
      error = e instanceof Error ? e.message : String(e);
      return;
    }
    values = values.map(() => "");
    try {
      await api.answerSecret(desc.id, { sealed });
      phase = "sent";
      notify("success");
      finish();
    } catch (e) {
      phase = "ready";
      error = e instanceof ApiError ? e.message : String(e);
      notify("error");
    }
  }

  async function deny(): Promise<void> {
    if (!desc) return;
    values = values.map(() => "");
    try {
      await api.answerSecret(desc.id, { deny: true });
      phase = "denied";
      finish();
    } catch (e) {
      error = e instanceof ApiError ? e.message : String(e);
    }
  }
</script>

<header class="flex shrink-0 items-center gap-1.5 border-b border-border px-3 py-2">
  <svg viewBox="0 0 24 24" class="size-4 text-muted-foreground" aria-hidden="true">
    <rect x="5" y="10" width="14" height="10" rx="2" fill="none" stroke="currentColor" stroke-width="2" />
    <path d="M8 10V7a4 4 0 0 1 8 0v3" fill="none" stroke="currentColor" stroke-width="2" />
  </svg>
  <h1 class="m-0 min-w-0 flex-1 truncate text-[0.9375rem] leading-tight font-semibold tracking-tight">
    Secret request
  </h1>
  {#if desc && (phase === "ready" || phase === "sending")}
    <span class="font-mono text-xxs {left < 60 ? 'text-destructive' : 'text-muted-foreground'}">
      {left > 0 ? `expires in ${clock(left)}` : "expired"}
    </span>
  {/if}
</header>

<div class="scroll-area flex-1 px-3 py-3">
  <div class="mx-auto flex max-w-md flex-col gap-3 pb-6">
    {#if phase === "loading" && !error}
      <p class="py-8 text-center text-xs text-muted-foreground">Loading…</p>
    {:else if phase === "sent"}
      <p class="rounded-md border border-border bg-card px-3 py-3 text-sm">
        Sent. The agent's helper fills it on <b>{site.host}</b> now. This form has forgotten the values.
      </p>
    {:else if phase === "denied"}
      <p class="rounded-md border border-border bg-card px-3 py-3 text-sm">Denied. Nothing was sent.</p>
    {:else if desc}
      <section class="site rounded-md border px-3 py-3" aria-label="Site">
        <p class="m-0 text-xxs tracking-wide text-muted-foreground uppercase">The values go to this site</p>
        <p class="m-0 mt-1 font-mono text-lg leading-tight font-semibold break-all">{site.host}</p>
        <p class="m-0 mt-1 font-mono text-xxs break-all text-muted-foreground">
          {site.scheme}://{site.host}{site.port ? `:${site.port}` : ""}{path}
        </p>
        {#if site.scheme === "http"}
          <p class="m-0 mt-1 text-xxs text-warning">Plain http on this machine (localhost).</p>
        {/if}
        <p class="m-0 mt-2 text-xs text-muted-foreground">
          Type only if this is the site you expect. Pages and agents can be tricked; the site name above comes from the
          browser itself.
        </p>
      </section>

      {#each otherFrames as frame (frame)}
        <p class="m-0 rounded-md border border-warning-border px-3 py-2 text-xs">
          A field is inside a frame from <b class="font-mono break-all">{frame}</b> (for example a payment form).
        </p>
      {/each}

      {#if desc.note}
        <section class="rounded-md border border-border bg-card px-3 py-2">
          <p class="m-0 text-xxs tracking-wide text-muted-foreground uppercase">The agent says (not verified)</p>
          <p class="m-0 mt-1 text-xs break-words">{desc.note}</p>
        </section>
      {/if}

      <form
        class="flex flex-col gap-3"
        autocomplete="off"
        onsubmit={(e) => {
          e.preventDefault();
          void send();
        }}
      >
        {#each desc.fields as field, i (field.id)}
          <div class="flex flex-col gap-1">
            <label for="secret-{field.id}" class="text-xs font-medium">{SECRET_KIND_NAMES[field.kind] ?? field.kind}</label>
            {#if field.label}
              <span class="text-xxs text-muted-foreground">The page calls it “{field.label}”</span>
            {/if}
            <div class="flex items-stretch gap-1.5">
              <input
                id="secret-{field.id}"
                class="min-w-0 flex-1 rounded-md border border-input-border bg-input-background px-2.5 py-2 font-mono text-sm"
                type={shown[i] ? "text" : "password"}
                inputmode={numericKind(field.kind) ? "numeric" : "text"}
                autocomplete="off"
                autocapitalize="off"
                spellcheck="false"
                data-1p-ignore
                data-lpignore="true"
                disabled={phase === "sending" || left === 0}
                bind:value={values[i]}
              />
              <button
                type="button"
                class="rounded-md border border-border px-2 text-xxs text-muted-foreground hover:bg-accent"
                aria-pressed={shown[i]}
                onclick={() => (shown[i] = !shown[i])}
              >
                {shown[i] ? "Hide" : "Show"}
              </button>
            </div>
            {#if field.input_type !== "password"}
              <span class="text-xxs text-warning">
                On the page this is a {field.input_type || "text"} field, not a password field: the value may be
                visible there.
              </span>
            {/if}
          </div>
        {/each}

        {#if desc.title}
          <p class="m-0 text-xxs break-words text-muted-foreground">Page title (from the page): {desc.title}</p>
        {/if}

        {#if error}
          <p class="m-0 rounded-md border border-destructive px-3 py-2 text-xs text-destructive">{error}</p>
        {/if}

        <div class="flex gap-2">
          <button
            type="submit"
            class="flex-1 rounded-md bg-primary px-3 py-2 text-sm font-semibold text-primary-foreground hover:bg-primary-hover disabled:opacity-50"
            disabled={!ready}
          >
            {phase === "sending" ? "Sending…" : `Fill on ${site.host}`}
          </button>
          <button
            type="button"
            class="rounded-md border border-border px-3 py-2 text-sm hover:bg-accent disabled:opacity-50"
            disabled={phase === "sending"}
            onclick={() => void deny()}
          >
            Deny
          </button>
        </div>
      </form>
    {/if}

    {#if error && phase === "loading"}
      <p class="rounded-md border border-destructive px-3 py-2 text-xs text-destructive">{error}</p>
    {/if}
  </div>
</div>

<style>
  .site {
    border-color: var(--color-warning-border);
    background: var(--color-card);
  }
</style>
