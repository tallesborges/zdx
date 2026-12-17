<script lang="ts">
  import { onDestroy, onMount, tick as afterRender } from "svelte";
  import { api, ApiError, formatBytes } from "$lib/api";
  import {
    DEFAULT_EXPIRY,
    SHARE_EXPIRIES,
    endedLine,
    expiryLine,
    historyLine,
    pastExpiryHere,
    type ShareExpiry,
    type ShareStatus,
  } from "$lib/share";
  import { confirmAction, haptic, notify, openExternalLink } from "$lib/telegram";
  import Icon from "./Icon.svelte";

  interface Props {
    /** The concrete thread id (never `active`): writes go to it. */
    threadId: string;
    path: string;
    /** SHA-256 of the bytes on screen: the version a new link, or Update
     *  shared version, publishes. `null` while the artifact's page is not
     *  what the preview shows (still loading, or the page moved away). */
    sha: string | null;
    /** The file is no longer on the bot host: its link can still be read and
     *  revoked, nothing else. */
    gone?: boolean;
    onclose: () => void;
    /** Every state read or written, so the toolbar can mark an active link. */
    onstatus?: (status: ShareStatus) => void;
    /** A publish was refused because the file is no longer the version on
     *  screen (412): the preview checks for the new version now. */
    onfilechanged?: () => void;
  }

  let { threadId, path, sha, gone = false, onclose, onstatus, onfilechanged }: Props = $props();

  /** The Worker's answer; `null` until the first read. */
  let status = $state<ShareStatus | null>(null);
  let loadError = $state("");
  /** Sharing is not set up on this server (503): nothing to retry here. */
  let unavailable = $state(false);
  let busy = $state<null | "load" | "create" | "update" | "expiry" | "revoke">("load");
  let error = $state("");
  let notice = $state("");
  let choice = $state<ShareExpiry>(DEFAULT_EXPIRY);
  let newExpiry = $state<ShareExpiry | null>(null);
  let copied = $state(false);
  let now = $state(Date.now());
  let linkInput = $state<HTMLInputElement | null>(null);
  let sheet = $state<HTMLElement | null>(null);
  let destroyed = false;
  let copiedTimer: ReturnType<typeof setTimeout> | null = null;
  let tick: ReturnType<typeof setInterval> | null = null;
  /** Only the newest read or write may set the state: an older answer that
   *  arrives later never replaces a newer one. */
  let seq = 0;
  /** When the device clock last passed the expiry and asked the Worker. */
  let expiryCheckedAt = 0;

  /** Always the Worker's answer: the device clock never hides a link. */
  const link = $derived(status?.share ?? null);
  /** The file on screen is not the version the link shows. */
  const changed = $derived(Boolean(link && sha && !gone && link.sha256 !== sha));

  // The device clock passed the expiry: ask the Worker, which decides. At
  // most once per tick, so a wrong clock does not loop.
  $effect(() => {
    const current = link;
    if (!current || !pastExpiryHere(current, now) || busy) return;
    if (now - expiryCheckedAt < 25_000) return;
    expiryCheckedAt = now;
    void load(true);
  });

  function setStatus(next: ShareStatus) {
    // A change picked for another link, and a message about another state,
    // do not carry over: "no longer public" must not sit next to a new link.
    if (status && (next.share?.url !== status.share?.url || (next.ended?.at ?? "") !== (status.ended?.at ?? ""))) {
      newExpiry = null;
      notice = "";
    }
    status = next;
    now = Date.now();
    onstatus?.(next);
  }

  /** Reads the state. `quiet` keeps what is on screen when the read fails
   *  (after a failed write, or when the app comes back to the front). */
  async function load(quiet = false) {
    const mine = ++seq;
    if (!quiet) {
      busy = "load";
      loadError = "";
    }
    try {
      const next = await api.artifactShare(threadId, path);
      if (mine !== seq) return;
      setStatus(next);
      if (destroyed) return;
      loadError = "";
      unavailable = false;
    } catch (e) {
      if (destroyed || quiet || mine !== seq) return;
      loadError = e instanceof ApiError ? e.message : String(e);
      unavailable = e instanceof ApiError && e.status === 503;
    } finally {
      if (!quiet && !destroyed && busy === "load") busy = null;
    }
  }

  /** One write at a time. After a failure the state is read again: the
   *  write may have happened, or another device may have changed the link. */
  async function write(
    kind: "create" | "update" | "expiry" | "revoke",
    action: () => Promise<ShareStatus>,
    done: string,
  ): Promise<boolean> {
    if (busy) return false;
    busy = kind;
    error = "";
    notice = "";
    // A read already on its way must not land after this write.
    seq++;
    try {
      const next = await action();
      // The toolbar mark follows even when the sheet closed meanwhile.
      setStatus(next);
      if (destroyed) return true;
      notice = done;
      notify("success");
      return true;
    } catch (e) {
      if (destroyed) return false;
      error = e instanceof ApiError ? e.message : String(e);
      notify("error");
      if (e instanceof ApiError && e.status === 412) onfilechanged?.();
      await load(true);
      return false;
    } finally {
      if (!destroyed) {
        busy = null;
        void revealMessage();
      }
    }
  }

  /** The outcome line is at the end of the sheet, which scrolls on a phone:
   *  scroll the sheet itself to it (never `scrollIntoView`, which also
   *  scrolls the app around the frame). */
  async function revealMessage() {
    await afterRender();
    if (sheet && (error || notice)) sheet.scrollTop = sheet.scrollHeight;
  }

  function create() {
    const version = sha;
    if (!version) return;
    void write(
      "create",
      () => api.createArtifactShare(threadId, path, { expires: choice, sha256: version }),
      "Link created. Copy it to share the page.",
    );
  }

  async function applyExpiry() {
    const next = newExpiry;
    const url = link?.url;
    if (!next || !url) return;
    if (await write("expiry", () => api.setArtifactShareExpiry(threadId, path, url, next), "Expiration updated.")) {
      newExpiry = null;
    }
  }

  /** Publishes the version on screen at the same link, only after the user
   *  confirms. It names what they saw when they tapped (the link, the version
   *  it showed, the version on screen): a change that arrives while the
   *  question is open is refused rather than overwritten. */
  async function updateShared() {
    const url = link?.url;
    const replaces = link?.sha256;
    const version = sha;
    if (busy || !url || !replaces || !version) return;
    const ok = await confirmAction(
      "Update the shared page? Everyone with this link will see the version on screen. The link and its expiration stay the same. Notes are not included.",
    );
    if (!ok) return;
    await write(
      "update",
      () => api.updateArtifactShare(threadId, path, { url, sha256: version, replaces }),
      "Shared version updated. Everyone with the link now sees the version on screen.",
    );
  }

  async function revoke() {
    // The link on screen when the user taps: a newer link that appears while
    // the question is open is not the one they chose to revoke.
    const url = link?.url;
    if (busy || !url) return;
    if (!(await confirmAction("Revoke this link? Anyone who has it can no longer open the page."))) return;
    await write("revoke", () => api.revokeArtifactShare(threadId, path, url), "Link revoked. The page is no longer public.");
  }

  async function copy() {
    const url = link?.url;
    if (!url) return;
    let ok = false;
    try {
      await navigator.clipboard.writeText(url);
      ok = true;
    } catch {
      // Older WebViews: select the field and use the legacy command.
      if (linkInput) {
        linkInput.focus();
        linkInput.select();
        try {
          ok = document.execCommand("copy");
        } catch {
          ok = false;
        }
      }
    }
    if (ok) {
      error = "";
      copied = true;
      haptic("light");
      if (copiedTimer) clearTimeout(copiedTimer);
      copiedTimer = setTimeout(() => (copied = false), 2000);
    } else {
      error = "Copy did not work here. The link is selected: copy it from the field.";
      linkInput?.select();
    }
  }

  function onVisible() {
    if (document.visibilityState !== "visible") return;
    now = Date.now();
    if (!busy) void load(true);
  }

  onMount(() => {
    void load();
    tick = setInterval(() => (now = Date.now()), 30_000);
    document.addEventListener("visibilitychange", onVisible);
  });

  onDestroy(() => {
    destroyed = true;
    if (tick) clearInterval(tick);
    if (copiedTimer) clearTimeout(copiedTimer);
    document.removeEventListener("visibilitychange", onVisible);
  });
</script>

<section
  bind:this={sheet}
  class="share-sheet"
  aria-label="Share"
  data-share-sheet
  data-share-state={link ? "active" : status ? "none" : "unknown"}
>
  <div class="head">
    <span class="head-icon" class:live={link !== null}><Icon name="globe" /></span>
    <p class="title">{link || gone ? "Public link" : "Share a public link"}</p>
    {#if link}<span class="pill">Active</span>{/if}
    <button type="button" class="icon-btn" aria-label="Close share" onclick={onclose}><Icon name="x" /></button>
  </div>

  {#if status === null}
    {#if loadError}
      <p class="callout error" role="alert">{loadError}</p>
      {#if !unavailable}
        <button type="button" class="act-btn self-start" onclick={() => load()} disabled={busy !== null}>Try again</button>
      {/if}
    {:else}
      <p class="meta" role="status">Checking for a link…</p>
    {/if}
  {:else if link}
    <div class="link-row">
      <input
        bind:this={linkInput}
        class="link-field"
        readonly
        value={link.url}
        aria-label="Public link"
        onfocus={(e) => e.currentTarget.select()}
        data-share-url
      />
      <button type="button" class="act-btn primary" onclick={copy} data-share-copy>
        <Icon name={copied ? "check" : "copy"} /><span>{copied ? "Copied" : "Copy"}</span>
      </button>
      <button type="button" class="icon-btn boxed" aria-label="Open the link" title="Open the link" onclick={() => openExternalLink(link.url)}>
        <Icon name="external-link" />
      </button>
    </div>
    <p class="meta" data-share-expiry>
      <Icon name="clock" size="0.75rem" />
      <span>{expiryLine(link, now)}</span>
    </p>
    <p class="meta" data-share-history>{historyLine(link, now)} · {formatBytes(link.size_bytes)} snapshot</p>
    {#if gone}
      <p class="callout warn" role="note" data-share-gone>
        The file is gone from the bot host, but this link still shows its copy. Revoke it to take the page down.
      </p>
    {:else if changed}
      <div class="callout warn" role="note" data-share-changed>
        <Icon name="triangle-alert" />
        <div class="callout-body">
          <p>
            <b>This link shows another version.</b> The file on screen changed after the link's copy was made. Update
            the shared version to show the version on screen at the same link, with the same expiration.
          </p>
          <button
            type="button"
            class="act-btn primary self-start"
            onclick={updateShared}
            disabled={busy !== null || !sha}
            data-share-update
          >
            <Icon name="cloud-upload" /><span>{busy === "update" ? "Updating…" : "Update shared version"}</span>
          </button>
        </div>
      </div>
    {/if}
    {#if !gone}
    <div class="group" role="radiogroup" aria-label="Change expiration">
      <span class="label">Change expiration, from now</span>
      <div class="chips">
        {#each SHARE_EXPIRIES as option (option.value)}
          <button
            type="button"
            role="radio"
            aria-checked={newExpiry === option.value}
            class="chip"
            disabled={busy !== null}
            onclick={() => (newExpiry = newExpiry === option.value ? null : option.value)}
          >
            {option.label}
          </button>
        {/each}
      </div>
    </div>
    {/if}
    <div class="actions">
      <button type="button" class="act-btn danger" onclick={revoke} disabled={busy !== null} data-share-revoke>
        <Icon name="trash" /><span>{busy === "revoke" ? "Revoking…" : "Revoke link"}</span>
      </button>
      <span class="flex-1"></span>
      {#if !gone}
        <button
          type="button"
          class="act-btn primary"
          onclick={applyExpiry}
          disabled={newExpiry === null || busy !== null}
          data-share-apply
        >
          {busy === "expiry" ? "Saving…" : "Update expiration"}
        </button>
      {/if}
    </div>
  {:else if gone}
    <p class="meta" data-share-none>No public link for this file.</p>
    {#if status.ended}<p class="meta" data-share-ended>{endedLine(status.ended, now, false)}</p>{/if}
  {:else}
    <div class="callout warn" role="note">
      <Icon name="triangle-alert" />
      <p>
        <b>Anyone with the link can open this page</b>, without logging in. The link shows a copy of the version on
        screen. Your notes are not included, and later changes only when you update the shared version.
      </p>
    </div>
    {#if status.ended}<p class="meta" data-share-ended>{endedLine(status.ended, now)}</p>{/if}
    <div class="group" role="radiogroup" aria-label="Link expires after">
      <span class="label">Link expires after</span>
      <div class="chips">
        {#each SHARE_EXPIRIES as option (option.value)}
          <button
            type="button"
            role="radio"
            aria-checked={choice === option.value}
            class="chip"
            disabled={busy !== null}
            onclick={() => (choice = option.value)}
          >
            {option.label}
          </button>
        {/each}
      </div>
      {#if choice === "never"}<p class="meta warn-text">The link works until you revoke it.</p>{/if}
    </div>
    <div class="actions">
      <span class="flex-1"></span>
      <button type="button" class="act-btn primary" onclick={create} disabled={busy !== null || !sha} data-share-create>
        <Icon name="link" /><span>{busy === "create" ? "Creating…" : "Create link"}</span>
      </button>
    </div>
  {/if}

  {#if status !== null && !gone && !sha}
    <p class="meta" data-share-waiting>
      Sharing works only while the artifact's page is on screen. Wait for it to load; a page that moves away from it
      cannot be shared.
    </p>
  {/if}

  {#if error}
    <p class="callout error" role="alert" data-share-error>{error}</p>
  {:else if notice}
    <p class="meta notice" role="status" data-share-notice>{notice}</p>
  {/if}
</section>

<style>
  .share-sheet {
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
    max-height: 60%;
    overflow-y: auto;
    border-top: 1px solid var(--color-border);
    padding: 0.625rem 0.75rem calc(0.625rem + var(--tg-safe-bottom, 0px));
  }

  .head {
    display: flex;
    align-items: center;
    gap: 0.5rem;
  }

  .head-icon {
    display: inline-flex;
    color: var(--color-muted-foreground);
  }

  .head-icon.live {
    color: var(--color-success);
  }

  .title {
    margin: 0;
    min-width: 0;
    flex: 1;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 0.75rem;
    font-weight: 600;
  }

  .pill {
    border-radius: 999px;
    background: color-mix(in srgb, var(--color-success) 14%, transparent);
    padding: 0.05rem 0.5rem;
    font-size: var(--text-xxs);
    font-weight: 600;
    color: var(--color-success);
  }

  .link-row {
    display: flex;
    align-items: center;
    gap: 0.375rem;
  }

  .link-field {
    min-width: 0;
    flex: 1;
    border-radius: 6px;
    border: 1px solid var(--color-input-border);
    background: var(--color-input-background);
    padding: 0.4rem 0.5rem;
    font-family: var(--font-mono);
    font-size: 0.75rem;
    color: var(--color-foreground);
    text-overflow: ellipsis;
  }

  .meta {
    display: flex;
    align-items: center;
    gap: 0.3rem;
    margin: 0;
    font-size: var(--text-xxs);
    color: var(--color-muted-foreground);
  }

  .notice {
    color: var(--color-success);
  }

  .warn-text {
    color: var(--color-warning);
  }

  .callout {
    display: flex;
    align-items: flex-start;
    gap: 0.5rem;
    margin: 0;
    border-radius: 8px;
    border: 1px solid var(--color-border);
    padding: 0.5rem 0.625rem;
    font-size: 0.75rem;
    line-height: 1.4;
  }

  .callout p {
    margin: 0;
  }

  .callout-body {
    display: flex;
    min-width: 0;
    flex-direction: column;
    gap: 0.5rem;
  }

  .callout.warn {
    border-color: var(--color-warning-border);
    background: color-mix(in srgb, var(--color-warning) 8%, transparent);
  }

  .callout.warn > :global(svg) {
    margin-top: 0.1rem;
    color: var(--color-warning);
  }

  .callout.error {
    border-color: var(--color-destructive);
    color: var(--color-destructive);
  }

  .group {
    display: flex;
    flex-direction: column;
    gap: 0.3rem;
  }

  .label {
    font-size: var(--text-xxs);
    font-weight: 600;
    color: var(--color-muted-foreground);
  }

  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: 0.375rem;
  }

  .chip {
    border-radius: 999px;
    border: 1px solid var(--color-border);
    padding: 0.25rem 0.75rem;
    font-size: 0.75rem;
    color: var(--color-muted-foreground);
  }

  .chip[aria-checked="true"] {
    border-color: var(--color-foreground);
    background: var(--color-primary);
    color: var(--color-primary-foreground);
  }

  .chip:disabled {
    opacity: 0.5;
  }

  .actions {
    display: flex;
    align-items: center;
    gap: 0.375rem;
  }

  .act-btn {
    display: inline-flex;
    align-items: center;
    gap: 0.375rem;
    border-radius: 6px;
    border: 1px solid var(--color-border);
    background: var(--color-card);
    padding: 0.4rem 0.7rem;
    font-size: 0.75rem;
    color: var(--color-foreground);
    white-space: nowrap;
  }

  .act-btn.primary {
    border-color: var(--color-primary);
    background: var(--color-primary);
    color: var(--color-primary-foreground);
  }

  .act-btn.danger {
    border-color: color-mix(in srgb, var(--color-destructive) 45%, transparent);
    color: var(--color-destructive);
  }

  .act-btn:disabled {
    opacity: 0.5;
  }

  .act-btn:hover:not(:disabled),
  .icon-btn:hover {
    background: var(--color-accent);
  }

  .act-btn.primary:hover:not(:disabled) {
    background: var(--color-primary-hover);
  }

  .icon-btn {
    display: inline-flex;
    border-radius: 6px;
    padding: 0.375rem;
    color: var(--color-muted-foreground);
  }

  .icon-btn.boxed {
    border: 1px solid var(--color-border);
    padding: 0.45rem;
  }
</style>
