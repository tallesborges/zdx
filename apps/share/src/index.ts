/**
 * zdx share Worker.
 *
 * Public: `GET /s/<token>` serves an immutable HTML snapshot of a ZDX
 * artifact from a private R2 bucket while its link is active. Nothing on the
 * Mac is contacted.
 *
 * Admin: `/api/v1/artifacts/<ref>/share` (Bearer `ADMIN_TOKEN`) is what the
 * ZDX gateway calls to read, create, update, re-time, and revoke the one link
 * of an artifact. `GET /api/v1/shares` lists the active links, to find and revoke
 * one whose file is gone. `<ref>` is an opaque 64-hex id the gateway derives; no local
 * path reaches this Worker.
 *
 * Storage (bucket `SHARES`, never public):
 * - `slots/<ref>`: one object per artifact whose custom metadata is the link
 *   state (`active` or `ended`). Every write to it is conditional
 *   (`If-None-Match: *` or the read etag), so concurrent writers cannot both
 *   win and an artifact never has two active links. R2's etag is the MD5 of
 *   the body only, so each write stores a fresh random revision as the body:
 *   with an empty body every state would have the same etag and the
 *   conditions would always pass. A link that was never updated keeps the
 *   `v: "1"` metadata older Workers read; an updated one is `v: "2"` and
 *   names its current snapshot, which an older Worker does not read (it
 *   answers 404 rather than serve an earlier version).
 * - `content/<id>`: the link's first snapshot, `id` = SHA-256 of the link
 *   token, custom metadata `ref`.
 * - `versions/<id>/<snapshot>`: a later snapshot of the same link (an
 *   update), custom metadata `ref`.
 * - `links/<id>`: the `ref` of an updated link, so its address still resolves
 *   after its first snapshot is deleted.
 * A snapshot is served only while its slot is active and names it, so
 * expiry, revocation, and updates hold on every request. Snapshots are never
 * changed: an update writes a new one and switches the slot to it with one
 * conditional write, so a reader gets the old or the new one, whole.
 */

export interface Env {
  SHARES: R2Bucket;
  /** Admin API bearer token (Worker secret, at least 32 characters). */
  ADMIN_TOKEN?: string;
  /** Origin of public links, for example `https://share.zdx.dev`. Defaults to the request's origin. */
  PUBLIC_ORIGIN?: string;
}

const HOUR = 60 * 60 * 1000;
const DAY = 24 * HOUR;

/** Link lifetimes, counted from the moment the link is created or changed. */
const EXPIRIES = { "24h": DAY, "7d": 7 * DAY, "30d": 30 * DAY, never: null } as const;
export type Expiry = keyof typeof EXPIRIES;

/** Largest snapshot accepted. The gateway refuses larger files before upload. */
const MAX_BYTES = 25 * 1024 * 1024;
const MIN_ADMIN_TOKEN = 32;

const TOKEN_BYTES = 32;
const TOKEN_RE = /^[A-Za-z0-9_-]{43}$/;
const HEX64_RE = /^[0-9a-f]{64}$/;
const SNAPSHOT_RE = /^[0-9a-f]{32}$/;
/** Orphan snapshots (an upload whose slot write lost or never ran) are swept after this. */
const ORPHAN_AGE = HOUR;
/** A snapshot an update replaced stays this long, so a read that began
 *  before the switch can finish; the daily sweep deletes it after that. */
const REPLACED_KEEP = HOUR;

/**
 * The snapshot runs in an opaque origin: no cookies, storage, or service
 * workers on share.zdx.dev, and no access to other shares. Scripts, forms,
 * dialogs, downloads, and links that open new tabs keep working.
 */
const SHARE_CSP =
  "sandbox allow-scripts allow-forms allow-popups allow-popups-to-escape-sandbox allow-modals allow-downloads; frame-ancestors 'none'";
const PAGE_CSP =
  "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'; sandbox";
const PERMISSIONS_POLICY =
  "camera=(), microphone=(), geolocation=(), payment=(), usb=(), serial=(), hid=(), bluetooth=(), display-capture=(), publickey-credentials-get=(), publickey-credentials-create=()";

type ActiveSlot = {
  state: "active";
  id: string;
  token: string;
  created_at: number;
  expires_at: number | null;
  sha256: string;
  size: number;
  /** Both set once the link was updated: its snapshot is
   *  `versions/<id>/<snapshot>`. Both null: `content/<id>`. */
  snapshot: string | null;
  updated_at: number | null;
};
type EndedSlot = { state: "ended"; reason: "revoked" | "expired"; ended_at: number; last_id: string };
type Slot = ActiveSlot | EndedSlot;

export interface StatusBody {
  share: {
    url: string;
    created_at: string;
    expires_at: string | null;
    sha256: string;
    size_bytes: number;
    updated_at: string | null;
  } | null;
  ended: { reason: "revoked" | "expired"; at: string } | null;
}

export default {
  async fetch(request: Request, env: Env, ctx: ExecutionContext): Promise<Response> {
    const url = new URL(request.url);
    const path = url.pathname;
    if (path.startsWith("/s/")) return servePublic(request, env, ctx, path.slice(3));
    if (path === "/robots.txt") return robots(request);
    if (path === "/api" || path.startsWith("/api/")) return serveAdmin(request, env, ctx, url);
    return unavailable(request);
  },

  async scheduled(controller: ScheduledController, env: Env, _ctx: ExecutionContext): Promise<void> {
    await sweep(env, controller.scheduledTime);
  },
} satisfies ExportedHandler<Env>;

// ---------------------------------------------------------------- public

async function servePublic(request: Request, env: Env, ctx: ExecutionContext, token: string): Promise<Response> {
  if (request.method !== "GET" && request.method !== "HEAD") return methodNotAllowed("GET, HEAD");
  if (!TOKEN_RE.test(token)) return unavailable(request);
  const id = await sha256Hex(token);
  // The first snapshot names the ref; an updated link may have lost it and
  // is found through its index.
  const first = await env.SHARES.get(contentKey(id));
  const ref = first?.customMetadata?.ref ?? (await env.SHARES.head(linkKey(id)))?.customMetadata?.ref ?? "";
  const slot = HEX64_RE.test(ref) ? parseSlot((await env.SHARES.head(slotKey(ref)))?.customMetadata) : null;
  const now = Date.now();
  if (!slot || slot.state !== "active" || slot.id !== id || isExpired(slot, now)) {
    await first?.body.cancel();
    // A link its slot no longer names can never be served again: ids are
    // random and a slot only moves to new ones. An expired but still active
    // slot is left to the sweep, which ends it by a conditional write first,
    // so a change of expiry made at that moment cannot lose its snapshot.
    if (slot && (slot.state === "ended" || slot.id !== id)) ctx.waitUntil(purgeLink(env, id));
    return unavailable(request);
  }
  let content = first;
  if (slot.snapshot !== null) {
    await first?.body.cancel();
    content = await env.SHARES.get(versionKey(id, slot.snapshot));
  }
  if (!content) return unavailable(request);
  const headers = new Headers();
  privateHeaders(headers);
  headers.set("Content-Type", content.httpMetadata?.contentType ?? "text/html");
  headers.set("Content-Length", String(content.size));
  headers.set("Content-Security-Policy", SHARE_CSP);
  headers.set("Permissions-Policy", PERMISSIONS_POLICY);
  headers.set("Cross-Origin-Resource-Policy", "same-origin");
  if (request.method === "HEAD") {
    await content.body.cancel();
    return new Response(null, { status: 200, headers });
  }
  return new Response(content.body, { status: 200, headers });
}

const UNAVAILABLE_HTML = `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex, nofollow"><title>Link not available</title>
<style>body{margin:0;min-height:100vh;display:grid;place-items:center;font:16px/1.5 system-ui,-apple-system,sans-serif;color:#1f2328;background:#f6f8fa}main{max-width:26rem;padding:2rem}h1{font-size:1.25rem;margin:0 0 .5rem}p{margin:0;color:#59636e}@media (prefers-color-scheme:dark){body{color:#e6edf3;background:#0d1117}p{color:#9198a1}}</style>
</head><body><main><h1>This link is not available</h1><p>It may have expired or been revoked, or the address is wrong.</p></main></body></html>
`;

/** One answer for unknown, expired, and revoked links: it says nothing about which. */
function unavailable(request: Request): Response {
  const headers = new Headers();
  privateHeaders(headers);
  headers.set("Content-Type", "text/html; charset=utf-8");
  headers.set("Content-Security-Policy", PAGE_CSP);
  return new Response(request.method === "HEAD" ? null : UNAVAILABLE_HTML, { status: 404, headers });
}

function robots(request: Request): Response {
  const headers = new Headers();
  privateHeaders(headers);
  headers.set("Content-Type", "text/plain; charset=utf-8");
  return new Response(request.method === "HEAD" ? null : "User-agent: *\nDisallow: /\n", { status: 200, headers });
}

/** Every response: never cached, never indexed, no referrer sent onward. */
function privateHeaders(headers: Headers): void {
  headers.set("Cache-Control", "no-store, max-age=0");
  headers.set("Pragma", "no-cache");
  headers.set("Expires", "0");
  headers.set("X-Robots-Tag", "noindex, nofollow, noarchive, nosnippet, noimageindex");
  headers.set("Referrer-Policy", "no-referrer");
  headers.set("X-Content-Type-Options", "nosniff");
  headers.set("Strict-Transport-Security", "max-age=31536000");
}

// ---------------------------------------------------------------- admin

const ADMIN_PATH = /^\/api\/v1\/artifacts\/([^/]+)\/share$/;
/** The link a change is meant for (SHA-256 of its token): a change never
 *  lands on a link that replaced the one the user saw. */
const LINK_HEADER = "X-Zdx-Link-Id";
/** The snapshot an update replaces (its SHA-256, as the user saw the link
 *  show it): an update never overwrites a version it did not see. */
const REPLACES_HEADER = "X-Zdx-Replaces";

async function serveAdmin(request: Request, env: Env, ctx: ExecutionContext, url: URL): Promise<Response> {
  const auth = await authorize(request, env);
  if (auth === "unconfigured") {
    return apiError(503, "not_configured", "The share Worker has no ADMIN_TOKEN of at least 32 characters.");
  }
  if (auth === "denied") return apiError(401, "unauthorized", "Missing or wrong admin token.");
  if (url.pathname === "/api/v1/shares") {
    if (request.method !== "GET") return methodNotAllowed("GET");
    return json(200, { shares: await listActive(env, Date.now(), publicOrigin(env, url)) });
  }
  const match = ADMIN_PATH.exec(url.pathname);
  if (!match) return apiError(404, "not_found", "No such admin route.");
  const ref = match[1];
  if (!HEX64_RE.test(ref)) return apiError(400, "invalid", "The artifact ref must be 64 lowercase hex characters.");
  const origin = publicOrigin(env, url);
  switch (request.method) {
    case "GET":
      return json(200, statusOf((await readSlot(env, ref)).slot, Date.now(), origin));
    case "POST":
      return createShare(request, env, ctx, ref, url, origin);
    case "PUT":
      return updateShare(request, env, ref, origin);
    case "PATCH":
      return changeExpiry(request, env, ref, origin);
    case "DELETE":
      return revokeShare(request, env, ref, origin);
    default:
      return methodNotAllowed("GET, POST, PUT, PATCH, DELETE");
  }
}

async function authorize(request: Request, env: Env): Promise<"ok" | "denied" | "unconfigured"> {
  const expected = env.ADMIN_TOKEN ?? "";
  if (expected.length < MIN_ADMIN_TOKEN) return "unconfigured";
  const header = request.headers.get("Authorization") ?? "";
  if (!header.startsWith("Bearer ")) return "denied";
  // Equal-length digests, so the comparison takes the same time whatever the input.
  const [given, wanted] = await Promise.all([sha256(header.slice(7)), sha256(expected)]);
  return crypto.subtle.timingSafeEqual(given, wanted) ? "ok" : "denied";
}

async function createShare(
  request: Request,
  env: Env,
  ctx: ExecutionContext,
  ref: string,
  url: URL,
  origin: string,
): Promise<Response> {
  const expires = url.searchParams.get("expires") ?? "";
  if (!isExpiry(expires)) return apiError(400, "invalid", "expires must be one of 24h, 7d, 30d, never.");
  const upload = uploadHeaders(request);
  if (upload instanceof Response) return upload;

  const { slot: current, etag } = await readSlot(env, ref);
  const now = Date.now();
  if (current?.state === "active" && !isExpired(current, now)) {
    return apiError(409, "already_shared", "This artifact already has an active link.", statusOf(current, now, origin));
  }

  const body = await readUpload(request, upload);
  if (body instanceof Response) return body;

  const token = newToken();
  const id = await sha256Hex(token);
  await env.SHARES.put(contentKey(id), body, snapshotOptions(body, ref));
  const duration = EXPIRIES[expires];
  const created = Date.now();
  const next: ActiveSlot = {
    state: "active",
    id,
    token,
    created_at: created,
    expires_at: duration === null ? null : created + duration,
    sha256: upload.sha256,
    size: body.byteLength,
    snapshot: null,
    updated_at: null,
  };
  const written = await writeSlot(env, ref, next, etag);
  if (!written) {
    // Another writer changed the slot first: this snapshot is never linked.
    await env.SHARES.delete(contentKey(id));
    const latest = (await readSlot(env, ref)).slot;
    const status = statusOf(latest, Date.now(), origin);
    return status.share
      ? apiError(409, "already_shared", "This artifact already has an active link.", status)
      : apiError(409, "conflict", "The link changed at the same time. Try again.", status);
  }
  if (current) ctx.waitUntil(purgeLink(env, current.state === "active" ? current.id : current.last_id));
  return json(201, statusOf(next, Date.now(), origin));
}

/**
 * Replaces the snapshot of the link the caller saw with the body. The
 * address, creation time, and expiry stay. `X-Zdx-Replaces` names the
 * snapshot the caller saw that link show: when the link shows another one
 * (another device updated it), nothing changes (409 `version_changed`), so a
 * stale tab never overwrites a newer version. When the link already shows
 * the body (a retry after a lost answer), the answer is its state.
 *
 * The new snapshot is uploaded to its own key first, then one conditional
 * write switches the slot to it: until then readers get the old snapshot,
 * after it the new one, and a failed or refused update leaves the link as it
 * was. The slot is checked again right before each switch (expiry is a time,
 * not a write, so the etag alone does not catch it), and a slot changed in
 * between (a change of expiry) is read again, checked again, and its expiry
 * kept. The replaced snapshot stays for `REPLACED_KEEP`, so a read that
 * began before the switch can finish.
 */
async function updateShare(request: Request, env: Env, ref: string, origin: string): Promise<Response> {
  const link = linkId(request);
  if (!link) return apiError(400, "invalid", `${LINK_HEADER} must name the link to update.`);
  const replaces = (request.headers.get(REPLACES_HEADER) ?? "").toLowerCase();
  if (!HEX64_RE.test(replaces)) {
    return apiError(400, "invalid", `${REPLACES_HEADER} must be the SHA-256 of the snapshot the link showed.`);
  }
  const upload = uploadHeaders(request);
  if (upload instanceof Response) return upload;

  let read = await readSlot(env, ref);
  const first = checkUpdate(read.slot, read.etag, link, replaces, upload.sha256, Date.now(), origin);
  if (first instanceof Response) return first;
  const body = await readUpload(request, upload);
  if (body instanceof Response) return body;

  const snapshot = newSnapshotId();
  const key = versionKey(link, snapshot);
  await env.SHARES.put(key, body, snapshotOptions(body, ref));
  await env.SHARES.put(linkKey(link), "", { customMetadata: { ref } });
  for (let attempt = 0; attempt < 3; attempt++) {
    // Read after the upload: a change of expiry may have landed meanwhile.
    read = await readSlot(env, ref);
    const checked = checkUpdate(read.slot, read.etag, link, replaces, upload.sha256, Date.now(), origin);
    if (checked instanceof Response) {
      // Refused after the upload: this snapshot is never linked. The index
      // goes too only when the link can never be live again (ended, or
      // replaced by a new link): an expired but active slot can still be
      // given a new expiry by a change that read it before it expired.
      const over = read.slot !== null && (read.slot.state === "ended" || read.slot.id !== link);
      await env.SHARES.delete(over ? [key, linkKey(link)] : [key]);
      return checked;
    }
    const next: ActiveSlot = { ...checked.slot, sha256: upload.sha256, size: body.byteLength, snapshot, updated_at: Date.now() };
    if (await writeSlot(env, ref, next, checked.etag)) {
      const status = statusOf(next, Date.now(), origin);
      if (status.share) return json(200, status);
      // Past the expiry it carried by now. A change of expiry may have given
      // it a new one since: answer what the link is, not what was written.
      const latest = statusOf((await readSlot(env, ref)).slot, Date.now(), origin);
      return latest.share ? json(200, latest) : apiError(409, "not_shared", "This artifact has no active link.", latest);
    }
  }
  await env.SHARES.delete(key);
  return apiError(409, "conflict", "The link kept changing. Try again.", statusOf((await readSlot(env, ref)).slot, Date.now(), origin));
}

/** The slot an update may switch, or the answer that ends it. */
function checkUpdate(
  slot: Slot | null,
  etag: string | null,
  link: string,
  replaces: string,
  sha256: string,
  now: number,
  origin: string,
): { slot: ActiveSlot; etag: string } | Response {
  if (!slot || slot.state !== "active" || isExpired(slot, now) || etag === null) {
    return apiError(409, "not_shared", "This artifact has no active link.", statusOf(slot, now, origin));
  }
  if (slot.id !== link) return apiError(409, "replaced", "This link was replaced by a newer one.", statusOf(slot, now, origin));
  if (slot.sha256 === sha256) return json(200, statusOf(slot, now, origin));
  if (slot.sha256 !== replaces) {
    return apiError(409, "version_changed", "The link shows another version than the one this update replaces.", statusOf(slot, now, origin));
  }
  return { slot, etag };
}

async function changeExpiry(request: Request, env: Env, ref: string, origin: string): Promise<Response> {
  const expected = linkId(request);
  if (!expected) return apiError(400, "invalid", `${LINK_HEADER} must name the link to change.`);
  const body = await readJson(request);
  if (!body.ok) return body.response;
  const expires = (body.value as { expires?: unknown }).expires;
  if (typeof expires !== "string" || !isExpiry(expires)) {
    return apiError(400, "invalid", "expires must be one of 24h, 7d, 30d, never.");
  }
  const { slot, etag } = await readSlot(env, ref);
  const now = Date.now();
  if (!slot || slot.state !== "active" || isExpired(slot, now) || etag === null) {
    return apiError(409, "not_shared", "This artifact has no active link.", statusOf(slot, now, origin));
  }
  if (slot.id !== expected) {
    return apiError(409, "replaced", "This link was replaced by a newer one.", statusOf(slot, now, origin));
  }
  const duration = EXPIRIES[expires];
  const next: ActiveSlot = { ...slot, expires_at: duration === null ? null : now + duration };
  const written = await writeSlot(env, ref, next, etag);
  if (!written) {
    return apiError(409, "conflict", "The link changed at the same time. Try again.", statusOf((await readSlot(env, ref)).slot, Date.now(), origin));
  }
  return json(200, statusOf(next, Date.now(), origin));
}

/**
 * Revokes the link the caller saw. When that link is no longer active the
 * answer is the current state, so a retry after a lost answer is safe; when
 * a newer link replaced it, nothing changes (409 `replaced`). Every outcome
 * that leaves the link ended is written: an expired link is ended by the
 * same conditional write, so a change of expiry racing this revoke cannot
 * bring it back, and a retry deletes the snapshots again in case the first
 * delete failed.
 */
async function revokeShare(request: Request, env: Env, ref: string, origin: string): Promise<Response> {
  const expected = linkId(request);
  if (!expected) return apiError(400, "invalid", `${LINK_HEADER} must name the link to revoke.`);
  for (let attempt = 0; attempt < 3; attempt++) {
    const { slot, etag } = await readSlot(env, ref);
    const now = Date.now();
    if (!slot || etag === null) return json(200, statusOf(slot, now, origin));
    if (slot.state === "ended") {
      if (slot.last_id === expected) await purgeLink(env, expected);
      return json(200, statusOf(slot, now, origin));
    }
    if (slot.id !== expected) {
      return apiError(409, "replaced", "This link was replaced by a newer one.", statusOf(slot, now, origin));
    }
    const ended: EndedSlot = isExpired(slot, now)
      ? { state: "ended", reason: "expired", ended_at: slot.expires_at ?? now, last_id: slot.id }
      : { state: "ended", reason: "revoked", ended_at: now, last_id: slot.id };
    if (await writeSlot(env, ref, ended, etag)) {
      // Removed before answering: once the gateway hears "revoked", the bytes
      // of every version are gone.
      await purgeLink(env, slot.id);
      return json(200, statusOf(ended, now, origin));
    }
  }
  return apiError(409, "conflict", "The link kept changing. Try again.");
}

// ---------------------------------------------------------------- sweep

/**
 * Daily: an expired link's slot becomes `ended`/`expired` and its snapshots
 * are deleted; snapshots and indexes that no active slot names (older than an
 * hour) are deleted, and so is a snapshot an update replaced, once
 * `REPLACED_KEEP` has passed since the update. Serving never depends on
 * this; it only removes bytes no request can reach. `now` is the scheduled
 * time, so a test can run it later than the real clock.
 */
async function sweep(env: Env, now: number): Promise<void> {
  let cursor: string | undefined;
  do {
    const page = await env.SHARES.list({ prefix: "slots/", cursor, include: ["customMetadata"] });
    for (const object of page.objects) {
      const slot = parseSlot(object.customMetadata);
      if (!slot || slot.state !== "active" || !isExpired(slot, now)) continue;
      const ended: EndedSlot = { state: "ended", reason: "expired", ended_at: slot.expires_at ?? now, last_id: slot.id };
      const written = await writeSlot(env, object.key.slice("slots/".length), ended, object.etag);
      if (written) await purgeLink(env, slot.id);
    }
    cursor = page.truncated ? page.cursor : undefined;
  } while (cursor);

  // Each object is kept while its slot names its link as active, expired or
  // not: only the conditional write above ends a link, and only then are
  // its snapshots deleted.
  const replacedLately = (slot: ActiveSlot) => slot.updated_at !== null && now - slot.updated_at < REPLACED_KEEP;
  await sweepObjects(env, "content/", now, (rest, slot) => slot.id === rest && (slot.snapshot === null || replacedLately(slot)));
  await sweepObjects(env, "versions/", now, (rest, slot) => {
    const [id, snapshot] = rest.split("/");
    return slot.id === id && (slot.snapshot === snapshot || replacedLately(slot));
  });
  await sweepObjects(env, "links/", now, (rest, slot) => slot.id === rest);
}

/** Deletes each object under `prefix` uploaded more than `ORPHAN_AGE` ago
 *  unless its slot is active and `keep` says the slot still needs it. */
async function sweepObjects(
  env: Env,
  prefix: string,
  now: number,
  keep: (rest: string, slot: ActiveSlot) => boolean,
): Promise<void> {
  let cursor: string | undefined;
  do {
    const page = await env.SHARES.list({ prefix, cursor, include: ["customMetadata"] });
    for (const object of page.objects) {
      if (now - object.uploaded.getTime() < ORPHAN_AGE) continue;
      const ref = object.customMetadata?.ref ?? "";
      const slot = HEX64_RE.test(ref) ? parseSlot((await env.SHARES.head(slotKey(ref)))?.customMetadata) : null;
      if (slot?.state === "active" && keep(object.key.slice(prefix.length), slot)) continue;
      await env.SHARES.delete(object.key);
    }
    cursor = page.truncated ? page.cursor : undefined;
  } while (cursor);
}

// ---------------------------------------------------------------- state

function slotKey(ref: string): string {
  return `slots/${ref}`;
}

function contentKey(id: string): string {
  return `content/${id}`;
}

function versionKey(id: string, snapshot: string): string {
  return `versions/${id}/${snapshot}`;
}

function linkKey(id: string): string {
  return `links/${id}`;
}

/**
 * Deletes every object of a link that ended or was replaced by a new link:
 * its first snapshot, its later ones, and its index. Link ids are random and
 * never reused, so none of them can be served again.
 */
async function purgeLink(env: Env, id: string): Promise<void> {
  await env.SHARES.delete([contentKey(id), linkKey(id)]);
  let cursor: string | undefined;
  do {
    const page = await env.SHARES.list({ prefix: `versions/${id}/`, cursor });
    if (page.objects.length > 0) await env.SHARES.delete(page.objects.map((object) => object.key));
    cursor = page.truncated ? page.cursor : undefined;
  } while (cursor);
}

/**
 * Writes the slot only if it is still what was read: absent (`etag` null) or
 * the same object. The body is a fresh random revision, so every write gets a
 * new etag. Returns false when another write came first.
 */
async function writeSlot(env: Env, ref: string, slot: Slot, etag: string | null): Promise<boolean> {
  const revision = hex(crypto.getRandomValues(new Uint8Array(16)).buffer);
  const written = await env.SHARES.put(slotKey(ref), revision, {
    customMetadata: slotMetadata(slot),
    onlyIf: etag === null ? new Headers({ "If-None-Match": "*" }) : { etagMatches: etag },
  });
  return written !== null;
}

/** Every active link, for finding one whose file is gone. */
async function listActive(env: Env, now: number, origin: string): Promise<(StatusBody["share"] & { ref: string })[]> {
  const out: (StatusBody["share"] & { ref: string })[] = [];
  let cursor: string | undefined;
  do {
    const page = await env.SHARES.list({ prefix: "slots/", cursor, include: ["customMetadata"] });
    for (const object of page.objects) {
      const share = statusOf(parseSlot(object.customMetadata), now, origin).share;
      if (share) out.push({ ref: object.key.slice("slots/".length), ...share });
    }
    cursor = page.truncated ? page.cursor : undefined;
  } while (cursor);
  return out;
}

function linkId(request: Request): string | null {
  const value = (request.headers.get(LINK_HEADER) ?? "").toLowerCase();
  return HEX64_RE.test(value) ? value : null;
}

async function readSlot(env: Env, ref: string): Promise<{ slot: Slot | null; etag: string | null }> {
  const object = await env.SHARES.head(slotKey(ref));
  if (!object) return { slot: null, etag: null };
  return { slot: parseSlot(object.customMetadata), etag: object.etag };
}

function isExpired(slot: ActiveSlot, now: number): boolean {
  return slot.expires_at !== null && now >= slot.expires_at;
}

function slotMetadata(slot: Slot): Record<string, string> {
  if (slot.state === "active") {
    const meta: Record<string, string> = {
      v: "1",
      state: "active",
      id: slot.id,
      token: slot.token,
      created_at: String(slot.created_at),
      expires_at: slot.expires_at === null ? "never" : String(slot.expires_at),
      sha256: slot.sha256,
      size: String(slot.size),
    };
    if (slot.snapshot === null || slot.updated_at === null) return meta;
    return { ...meta, v: "2", snapshot: slot.snapshot, updated_at: String(slot.updated_at) };
  }
  return { v: "1", state: "ended", reason: slot.reason, ended_at: String(slot.ended_at), last_id: slot.last_id };
}

/** A slot that does not parse counts as no link; the next write replaces it (by etag). */
function parseSlot(meta: Record<string, string> | undefined): Slot | null {
  if (!meta) return null;
  const time = (value: string | undefined) => (value !== undefined && /^\d+$/.test(value) ? Number(value) : NaN);
  if (meta.state === "active" && (meta.v === "1" || meta.v === "2")) {
    const created = time(meta.created_at);
    const expires = meta.expires_at === "never" ? null : time(meta.expires_at);
    const size = time(meta.size);
    const snapshot = meta.v === "2" ? (meta.snapshot ?? "") : null;
    const updated = meta.v === "2" ? time(meta.updated_at) : null;
    if (
      !HEX64_RE.test(meta.id ?? "") ||
      !TOKEN_RE.test(meta.token ?? "") ||
      !HEX64_RE.test(meta.sha256 ?? "") ||
      Number.isNaN(created) ||
      Number.isNaN(size) ||
      (expires !== null && Number.isNaN(expires)) ||
      (snapshot !== null && !SNAPSHOT_RE.test(snapshot)) ||
      (updated !== null && Number.isNaN(updated))
    ) {
      return null;
    }
    return {
      state: "active",
      id: meta.id,
      token: meta.token,
      created_at: created,
      expires_at: expires,
      sha256: meta.sha256,
      size,
      snapshot,
      updated_at: updated,
    };
  }
  if (meta.state === "ended" && meta.v === "1") {
    const at = time(meta.ended_at);
    if ((meta.reason !== "revoked" && meta.reason !== "expired") || Number.isNaN(at) || !HEX64_RE.test(meta.last_id ?? "")) {
      return null;
    }
    return { state: "ended", reason: meta.reason, ended_at: at, last_id: meta.last_id };
  }
  return null;
}

function statusOf(slot: Slot | null, now: number, origin: string): StatusBody {
  if (!slot) return { share: null, ended: null };
  if (slot.state === "ended") return { share: null, ended: { reason: slot.reason, at: iso(slot.ended_at) } };
  if (isExpired(slot, now)) return { share: null, ended: { reason: "expired", at: iso(slot.expires_at ?? now) } };
  return {
    share: {
      url: `${origin}/s/${slot.token}`,
      created_at: iso(slot.created_at),
      expires_at: slot.expires_at === null ? null : iso(slot.expires_at),
      sha256: slot.sha256,
      size_bytes: slot.size,
      updated_at: slot.updated_at === null ? null : iso(slot.updated_at),
    },
    ended: null,
  };
}

// ---------------------------------------------------------------- uploads

/** The headers of a snapshot upload (create or update): its SHA-256,
 *  `text/html`, and a length within the limit. Checked before the body is read. */
function uploadHeaders(request: Request): { sha256: string; length: number } | Response {
  const sha256 = (request.headers.get("X-Zdx-Sha256") ?? "").toLowerCase();
  if (!HEX64_RE.test(sha256)) return apiError(400, "invalid", "X-Zdx-Sha256 must be the body's SHA-256 in hex.");
  if (!(request.headers.get("Content-Type") ?? "").toLowerCase().startsWith("text/html")) {
    return apiError(415, "unsupported", "Only text/html snapshots are accepted.");
  }
  const length = request.headers.get("Content-Length");
  if (length === null || !/^\d+$/.test(length)) return apiError(411, "length_required", "Content-Length is required.");
  if (Number(length) > MAX_BYTES) return tooLarge();
  return { sha256, length: Number(length) };
}

/** Reads the snapshot and checks it against its headers. */
async function readUpload(request: Request, upload: { sha256: string; length: number }): Promise<ArrayBuffer | Response> {
  const body = await request.arrayBuffer();
  if (body.byteLength > MAX_BYTES) return tooLarge();
  if (body.byteLength !== upload.length) return apiError(400, "invalid", "The body does not match Content-Length.");
  const digest = hex(await crypto.subtle.digest("SHA-256", body));
  if (digest !== upload.sha256) return apiError(400, "invalid", "The body does not match X-Zdx-Sha256.");
  return body;
}

function snapshotOptions(body: ArrayBuffer, ref: string): R2PutOptions {
  return {
    httpMetadata: { contentType: isUtf8(body) ? "text/html; charset=utf-8" : "text/html" },
    customMetadata: { ref },
  };
}

function newSnapshotId(): string {
  return hex(crypto.getRandomValues(new Uint8Array(16)).buffer);
}

// ---------------------------------------------------------------- helpers

function isExpiry(value: string): value is Expiry {
  return Object.hasOwn(EXPIRIES, value);
}

function publicOrigin(env: Env, url: URL): string {
  return (env.PUBLIC_ORIGIN ?? "").replace(/\/+$/, "") || url.origin;
}

function iso(ms: number): string {
  return new Date(ms).toISOString();
}

function newToken(): string {
  const bytes = new Uint8Array(TOKEN_BYTES);
  crypto.getRandomValues(bytes);
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "");
}

async function sha256(text: string): Promise<ArrayBuffer> {
  return crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
}

async function sha256Hex(text: string): Promise<string> {
  return hex(await sha256(text));
}

function hex(buffer: ArrayBuffer): string {
  return [...new Uint8Array(buffer)].map((byte) => byte.toString(16).padStart(2, "0")).join("");
}

function isUtf8(body: ArrayBuffer): boolean {
  try {
    new TextDecoder("utf-8", { fatal: true, ignoreBOM: false }).decode(body);
    return true;
  } catch {
    return false;
  }
}

async function readJson(request: Request): Promise<{ ok: true; value: object } | { ok: false; response: Response }> {
  if (!(request.headers.get("Content-Type") ?? "").toLowerCase().startsWith("application/json")) {
    return { ok: false, response: apiError(415, "unsupported", "Expected application/json.") };
  }
  const text = await request.text();
  if (text.length > 4096) return { ok: false, response: apiError(413, "too_large", "The request body is too large.") };
  try {
    const value: unknown = JSON.parse(text);
    if (value === null || typeof value !== "object" || Array.isArray(value)) throw new Error("not an object");
    return { ok: true, value };
  } catch {
    return { ok: false, response: apiError(400, "invalid", "The body must be a JSON object.") };
  }
}

function tooLarge(): Response {
  return apiError(413, "too_large", `Snapshots are limited to ${MAX_BYTES / 1024 / 1024} MiB.`);
}

function json(status: number, body: unknown): Response {
  const headers = new Headers({ "Content-Type": "application/json" });
  privateHeaders(headers);
  return new Response(JSON.stringify(body), { status, headers });
}

function apiError(status: number, error: string, message: string, current?: StatusBody): Response {
  return json(status, current ? { error, message, status: current } : { error, message });
}

function methodNotAllowed(allow: string): Response {
  const headers = new Headers({ Allow: allow, "Content-Type": "text/plain; charset=utf-8" });
  privateHeaders(headers);
  return new Response("Method not allowed\n", { status: 405, headers });
}
