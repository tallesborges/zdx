/**
 * zdx share Worker.
 *
 * Public: `GET /s/<token>` serves an immutable HTML snapshot of a ZDX
 * artifact from a private R2 bucket while its link is active. Nothing on the
 * Mac is contacted.
 *
 * Admin: `/api/v1/artifacts/<ref>/share` (Bearer `ADMIN_TOKEN`) is what the
 * ZDX gateway calls to read, create, re-time, and revoke the one link of an
 * artifact. `GET /api/v1/shares` lists the active links, to find and revoke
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
 *   conditions would always pass.
 * - `content/<id>`: the snapshot, `id` = SHA-256 of the link token, custom
 *   metadata `ref`. A snapshot is served only while its slot is active and
 *   names the same id, so expiry and revocation hold on every request.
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
/** Orphan snapshots (an upload whose slot write lost or never ran) are swept after this. */
const ORPHAN_AGE = HOUR;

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
};
type EndedSlot = { state: "ended"; reason: "revoked" | "expired"; ended_at: number; last_id: string };
type Slot = ActiveSlot | EndedSlot;

export interface StatusBody {
  share: { url: string; created_at: string; expires_at: string | null; sha256: string; size_bytes: number } | null;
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

  async scheduled(_controller: ScheduledController, env: Env, _ctx: ExecutionContext): Promise<void> {
    await sweep(env, Date.now());
  },
} satisfies ExportedHandler<Env>;

// ---------------------------------------------------------------- public

async function servePublic(request: Request, env: Env, ctx: ExecutionContext, token: string): Promise<Response> {
  if (request.method !== "GET" && request.method !== "HEAD") return methodNotAllowed("GET, HEAD");
  if (!TOKEN_RE.test(token)) return unavailable(request);
  const id = await sha256Hex(token);
  const content = await env.SHARES.get(contentKey(id));
  if (!content) return unavailable(request);
  const ref = content.customMetadata?.ref ?? "";
  const slot = HEX64_RE.test(ref) ? parseSlot((await env.SHARES.head(slotKey(ref)))?.customMetadata) : null;
  const now = Date.now();
  if (!slot || slot.state !== "active" || slot.id !== id || isExpired(slot, now)) {
    await content.body.cancel();
    // A snapshot its slot no longer names can never be served again: ids are
    // random and a slot only moves to new ones. An expired but still active
    // slot is left to the sweep, which ends it by a conditional write first,
    // so a change of expiry made at that moment cannot lose its snapshot.
    if (slot && (slot.state === "ended" || slot.id !== id)) ctx.waitUntil(env.SHARES.delete(contentKey(id)));
    return unavailable(request);
  }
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
    case "PATCH":
      return changeExpiry(request, env, ref, origin);
    case "DELETE":
      return revokeShare(request, env, ref, origin);
    default:
      return methodNotAllowed("GET, POST, PATCH, DELETE");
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
  const declared = (request.headers.get("X-Zdx-Sha256") ?? "").toLowerCase();
  if (!HEX64_RE.test(declared)) return apiError(400, "invalid", "X-Zdx-Sha256 must be the body's SHA-256 in hex.");
  if (!(request.headers.get("Content-Type") ?? "").toLowerCase().startsWith("text/html")) {
    return apiError(415, "unsupported", "Only text/html snapshots are accepted.");
  }
  const lengthHeader = request.headers.get("Content-Length");
  if (lengthHeader === null || !/^\d+$/.test(lengthHeader)) return apiError(411, "length_required", "Content-Length is required.");
  if (Number(lengthHeader) > MAX_BYTES) return tooLarge();

  const { slot: current, etag } = await readSlot(env, ref);
  const now = Date.now();
  if (current?.state === "active" && !isExpired(current, now)) {
    return apiError(409, "already_shared", "This artifact already has an active link.", statusOf(current, now, origin));
  }

  const body = await request.arrayBuffer();
  if (body.byteLength > MAX_BYTES) return tooLarge();
  if (body.byteLength !== Number(lengthHeader)) return apiError(400, "invalid", "The body does not match Content-Length.");
  const digest = hex(await crypto.subtle.digest("SHA-256", body));
  if (digest !== declared) return apiError(400, "invalid", "The body does not match X-Zdx-Sha256.");

  const token = newToken();
  const id = await sha256Hex(token);
  await env.SHARES.put(contentKey(id), body, {
    httpMetadata: { contentType: isUtf8(body) ? "text/html; charset=utf-8" : "text/html" },
    customMetadata: { ref },
  });
  const duration = EXPIRIES[expires];
  const created = Date.now();
  const next: ActiveSlot = {
    state: "active",
    id,
    token,
    created_at: created,
    expires_at: duration === null ? null : created + duration,
    sha256: digest,
    size: body.byteLength,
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
  if (current) {
    const old = current.state === "active" ? current.id : current.last_id;
    ctx.waitUntil(env.SHARES.delete(contentKey(old)));
  }
  return json(201, statusOf(next, Date.now(), origin));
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
 * bring it back, and a retry deletes the snapshot again in case the first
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
      if (slot.last_id === expected) await env.SHARES.delete(contentKey(expected));
      return json(200, statusOf(slot, now, origin));
    }
    if (slot.id !== expected) {
      return apiError(409, "replaced", "This link was replaced by a newer one.", statusOf(slot, now, origin));
    }
    const ended: EndedSlot = isExpired(slot, now)
      ? { state: "ended", reason: "expired", ended_at: slot.expires_at ?? now, last_id: slot.id }
      : { state: "ended", reason: "revoked", ended_at: now, last_id: slot.id };
    if (await writeSlot(env, ref, ended, etag)) {
      // Removed before answering: once the gateway hears "revoked", the bytes are gone.
      await env.SHARES.delete(contentKey(slot.id));
      return json(200, statusOf(ended, now, origin));
    }
  }
  return apiError(409, "conflict", "The link kept changing. Try again.");
}

// ---------------------------------------------------------------- sweep

/**
 * Daily: an expired link's slot becomes `ended`/`expired` and its snapshot is
 * deleted; snapshots that no slot points to (older than an hour) are deleted.
 * Serving never depends on this; it only removes bytes no request can reach.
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
      if (written) await env.SHARES.delete(contentKey(slot.id));
    }
    cursor = page.truncated ? page.cursor : undefined;
  } while (cursor);

  do {
    const page = await env.SHARES.list({ prefix: "content/", cursor, include: ["customMetadata"] });
    for (const object of page.objects) {
      if (now - object.uploaded.getTime() < ORPHAN_AGE) continue;
      const id = object.key.slice("content/".length);
      const ref = object.customMetadata?.ref ?? "";
      const slot = HEX64_RE.test(ref) ? parseSlot((await env.SHARES.head(slotKey(ref)))?.customMetadata) : null;
      // Kept while its slot names it as active, expired or not: only the
      // conditional write above ends a link, and only then is it deleted.
      if (slot?.state === "active" && slot.id === id) continue;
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
    return {
      v: "1",
      state: "active",
      id: slot.id,
      token: slot.token,
      created_at: String(slot.created_at),
      expires_at: slot.expires_at === null ? "never" : String(slot.expires_at),
      sha256: slot.sha256,
      size: String(slot.size),
    };
  }
  return { v: "1", state: "ended", reason: slot.reason, ended_at: String(slot.ended_at), last_id: slot.last_id };
}

/** A slot that does not parse counts as no link; the next write replaces it (by etag). */
function parseSlot(meta: Record<string, string> | undefined): Slot | null {
  if (!meta || meta.v !== "1") return null;
  const time = (value: string | undefined) => (value !== undefined && /^\d+$/.test(value) ? Number(value) : NaN);
  if (meta.state === "active") {
    const created = time(meta.created_at);
    const expires = meta.expires_at === "never" ? null : time(meta.expires_at);
    const size = time(meta.size);
    if (
      !HEX64_RE.test(meta.id ?? "") ||
      !TOKEN_RE.test(meta.token ?? "") ||
      !HEX64_RE.test(meta.sha256 ?? "") ||
      Number.isNaN(created) ||
      Number.isNaN(size) ||
      (expires !== null && Number.isNaN(expires))
    ) {
      return null;
    }
    return { state: "active", id: meta.id, token: meta.token, created_at: created, expires_at: expires, sha256: meta.sha256, size };
  }
  if (meta.state === "ended") {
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
    },
    ended: null,
  };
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
