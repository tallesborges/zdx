import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { convertV4MiniflareOptions, Miniflare } from "miniflare";
import { createHash } from "node:crypto";
import { fileURLToPath } from "node:url";

const ADMIN_TOKEN = "test-admin-token-0123456789abcdefghijkl";
const ORIGIN = "https://share.example.test";
const SANDBOX =
  "sandbox allow-scripts allow-forms allow-popups allow-popups-to-escape-sandbox allow-modals allow-downloads; frame-ancestors 'none'";

let mf: Miniflare;
let unconfigured: Miniflare;
let base: URL;
let unconfiguredBase: URL;

async function workerScript(): Promise<string> {
  const built = await Bun.build({
    entrypoints: [fileURLToPath(new URL("../src/index.ts", import.meta.url))],
    format: "esm",
    target: "browser",
  });
  if (!built.success) throw new Error(built.logs.join("\n"));
  return built.outputs[0].text();
}

function miniflare(script: string, adminToken: string): Miniflare {
  return new Miniflare(
    convertV4MiniflareOptions({
      modules: true,
      script,
      compatibilityDate: "2026-12-01",
      r2Buckets: ["SHARES"],
      bindings: { ADMIN_TOKEN: adminToken, PUBLIC_ORIGIN: ORIGIN },
    }),
  );
}

beforeAll(async () => {
  const script = await workerScript();
  mf = miniflare(script, ADMIN_TOKEN);
  unconfigured = miniflare(script, "short");
  [base, unconfiguredBase] = await Promise.all([mf.ready, unconfigured.ready]);
});

/**
 * Requests go to the local workerd address (Bun's fetch ignores Miniflare's
 * dispatcher). Links carry PUBLIC_ORIGIN, so `https://share.example.test/...`
 * is mapped to that address.
 */
function call(url: string, init?: RequestInit, to: URL = base): Promise<Response> {
  const path = url.startsWith(ORIGIN) ? url.slice(ORIGIN.length) : url;
  return fetch(new URL(path, to), { ...init, redirect: "manual" });
}

afterAll(async () => {
  await Promise.all([mf?.dispose(), unconfigured?.dispose()]);
});

let refSeq = 0;
/** A fresh artifact ref per test: tests share one bucket. */
function newRef(): string {
  return createHash("sha256").update(`artifact-${++refSeq}-${crypto.randomUUID()}`).digest("hex");
}

function sha(body: string | Uint8Array): string {
  return createHash("sha256").update(body).digest("hex");
}

const admin = { Authorization: `Bearer ${ADMIN_TOKEN}` };

function api(ref: string, init: { method?: string; headers?: Record<string, string>; body?: string | Uint8Array; query?: string } = {}) {
  return call(`${ORIGIN}/api/v1/artifacts/${ref}/share${init.query ?? ""}`, {
    method: init.method ?? "GET",
    headers: { ...admin, ...init.headers },
    body: init.body,
  });
}

function create(ref: string, html: string | Uint8Array, expires = "7d") {
  return api(ref, {
    method: "POST",
    query: `?expires=${expires}`,
    headers: { "Content-Type": "text/html", "X-Zdx-Sha256": sha(html) },
    body: html,
  });
}

/** The id a change names: the SHA-256 of the link's token (any id when none is known). */
function linkIdOf(link?: string): string {
  return link ? sha(link.split("/s/")[1]) : "0".repeat(64);
}

function setExpiry(ref: string, expires: string, link?: string) {
  return api(ref, {
    method: "PATCH",
    headers: { "Content-Type": "application/json", "X-Zdx-Link-Id": linkIdOf(link) },
    body: JSON.stringify({ expires }),
  });
}

function revoke(ref: string, link?: string) {
  return api(ref, { method: "DELETE", headers: { "X-Zdx-Link-Id": linkIdOf(link) } });
}

/** Replaces the snapshot of `link`, which the caller saw show `replaces`. */
function update(ref: string, html: string | Uint8Array, link: string | undefined, replaces: string, headers: Record<string, string> = {}) {
  return api(ref, {
    method: "PUT",
    headers: {
      "Content-Type": "text/html",
      "X-Zdx-Sha256": sha(html),
      "X-Zdx-Link-Id": linkIdOf(link),
      "X-Zdx-Replaces": replaces,
      ...headers,
    },
    body: html,
  });
}

type Status = {
  share: {
    url: string;
    created_at: string;
    expires_at: string | null;
    sha256: string;
    size_bytes: number;
    updated_at: string | null;
  } | null;
  ended: { reason: string; at: string } | null;
};

async function status(ref: string): Promise<Status> {
  const res = await api(ref);
  expect(res.status).toBe(200);
  return (await res.json()) as Status;
}

function publicPath(url: string): string {
  expect(url.startsWith(`${ORIGIN}/s/`)).toBe(true);
  return url;
}

async function contentKeys(): Promise<string[]> {
  const bucket = await mf.getR2Bucket("SHARES");
  const listed = await bucket.list({ prefix: "content/" });
  return listed.objects.map((object) => object.key);
}

/** The link id of a public link: the SHA-256 of its token. */
function idOf(link: string): string {
  return sha(link.split("/s/")[1]);
}

/** Every object the bucket holds for one link: snapshots and index. */
async function objectsOf(id: string): Promise<string[]> {
  const bucket = await mf.getR2Bucket("SHARES");
  const keys: string[] = [];
  for (const prefix of [`content/${id}`, `versions/${id}/`, `links/${id}`]) {
    keys.push(...(await bucket.list({ prefix })).objects.map((object) => object.key));
  }
  return keys.sort();
}

/** Runs the daily sweep as if it ran `laterMs` from now. */
async function sweepAt(laterMs: number): Promise<void> {
  const worker = await mf.getWorker();
  await worker.scheduled({ cron: "17 3 * * *", scheduledTime: new Date(Date.now() + laterMs) });
}

async function body(link: string): Promise<{ status: number; text: string }> {
  const res = await call(link);
  return { status: res.status, text: await res.text() };
}

const PAGE = `<!doctype html><html><head><meta charset="utf-8"><title>Report</title></head><body><h1>Résumé</h1><script>document.title = "ran"</script></body></html>`;

describe("admin API", () => {
  test("refuses requests without the admin token", async () => {
    const ref = newRef();
    const none = await call(`${ORIGIN}/api/v1/artifacts/${ref}/share`);
    expect(none.status).toBe(401);
    const wrong = await call(`${ORIGIN}/api/v1/artifacts/${ref}/share`, {
      headers: { Authorization: `Bearer ${ADMIN_TOKEN}x` },
    });
    expect(wrong.status).toBe(401);
    expect(((await wrong.json()) as { error: string }).error).toBe("unauthorized");
    const created = await call(`${ORIGIN}/api/v1/artifacts/${ref}/share?expires=7d`, {
      method: "POST",
      headers: { "Content-Type": "text/html", "X-Zdx-Sha256": sha(PAGE) },
      body: PAGE,
    });
    expect(created.status).toBe(401);
    expect((await status(ref)).share).toBeNull();
  });

  test("answers 503 while ADMIN_TOKEN is missing or short", async () => {
    const res = await call(
      `${ORIGIN}/api/v1/artifacts/${newRef()}/share`,
      { headers: { Authorization: "Bearer short" } },
      unconfiguredBase,
    );
    expect(res.status).toBe(503);
    expect(((await res.json()) as { error: string }).error).toBe("not_configured");
  });

  test("validates the ref, expiry, digest, type, and size", async () => {
    expect((await api("not-a-ref")).status).toBe(400);
    expect((await api(newRef().toUpperCase())).status).toBe(400);
    const ref = newRef();
    expect((await create(ref, PAGE, "1y")).status).toBe(400);
    const badDigest = await api(ref, {
      method: "POST",
      query: "?expires=7d",
      headers: { "Content-Type": "text/html", "X-Zdx-Sha256": sha("other") },
      body: PAGE,
    });
    expect(badDigest.status).toBe(400);
    const notHtml = await api(ref, {
      method: "POST",
      query: "?expires=7d",
      headers: { "Content-Type": "image/svg+xml", "X-Zdx-Sha256": sha(PAGE) },
      body: PAGE,
    });
    expect(notHtml.status).toBe(415);
    const big = "a".repeat(25 * 1024 * 1024 + 1);
    const huge = await api(ref, {
      method: "POST",
      query: "?expires=7d",
      headers: { "Content-Type": "text/html", "X-Zdx-Sha256": sha(big) },
      body: big,
    });
    expect(huge.status).toBe(413);
    expect((await status(ref)).share).toBeNull();
    expect((await setExpiry(ref, "forever")).status).toBe(400);
  });
});

describe("link lifecycle", () => {
  test("create, read, serve, change expiry, revoke, create again", async () => {
    const ref = newRef();
    expect(await status(ref)).toEqual({ share: null, ended: null });

    const before = Date.now();
    const created = await create(ref, PAGE);
    expect(created.status).toBe(201);
    const first = (await created.json()) as Status;
    expect(first.ended).toBeNull();
    const link = first.share!;
    expect(link.url).toMatch(/^https:\/\/share\.example\.test\/s\/[A-Za-z0-9_-]{43}$/);
    expect(link.sha256).toBe(sha(PAGE));
    expect(link.size_bytes).toBe(new TextEncoder().encode(PAGE).length);
    const lifetime = Date.parse(link.expires_at!) - Date.parse(link.created_at);
    expect(lifetime).toBe(7 * 24 * 3600 * 1000);
    expect(Date.parse(link.created_at)).toBeGreaterThanOrEqual(before - 1000);

    // Reopening reads the same link.
    expect((await status(ref)).share).toEqual(link);

    const page = await call(publicPath(link.url));
    expect(page.status).toBe(200);
    expect(await page.text()).toBe(PAGE);
    expect(page.headers.get("Content-Type")).toBe("text/html; charset=utf-8");
    expect(page.headers.get("Content-Security-Policy")).toBe(SANDBOX);
    expect(page.headers.get("Cache-Control")).toBe("no-store, max-age=0");
    expect(page.headers.get("X-Robots-Tag")).toContain("noindex");
    expect(page.headers.get("Referrer-Policy")).toBe("no-referrer");
    expect(page.headers.get("X-Content-Type-Options")).toBe("nosniff");
    expect(page.headers.get("Set-Cookie")).toBeNull();
    expect(page.headers.get("Access-Control-Allow-Origin")).toBeNull();
    const head = await call(link.url, { method: "HEAD" });
    expect(head.status).toBe(200);
    expect(await head.text()).toBe("");

    // One active link per artifact: a second create answers the current one.
    const again = await create(ref, "<p>other</p>");
    expect(again.status).toBe(409);
    const conflict = (await again.json()) as { error: string; status: Status };
    expect(conflict.error).toBe("already_shared");
    expect(conflict.status.share?.url).toBe(link.url);

    const never = await setExpiry(ref, "never", link.url);
    expect(never.status).toBe(200);
    expect(((await never.json()) as Status).share).toEqual({ ...link, expires_at: null });
    const day = (await (await setExpiry(ref, "24h", link.url)).json()) as Status;
    const left = Date.parse(day.share!.expires_at!) - Date.now();
    expect(left).toBeGreaterThan(23 * 3600 * 1000);
    expect(left).toBeLessThanOrEqual(24 * 3600 * 1000);
    expect(day.share!.url).toBe(link.url);

    const revoked = await revoke(ref, link.url);
    expect(revoked.status).toBe(200);
    const ended = (await revoked.json()) as Status;
    expect(ended.share).toBeNull();
    expect(ended.ended?.reason).toBe("revoked");
    const gone = await call(link.url);
    expect(gone.status).toBe(404);
    expect(await gone.text()).toContain("This link is not available");
    expect(gone.headers.get("Cache-Control")).toBe("no-store, max-age=0");
    expect(await contentKeys()).not.toContain(`content/${sha(link.url.split("/s/")[1])}`);

    // Retrying a revoke and changing a revoked link are answered with the state;
    // the retry deletes the snapshot again in case the first delete failed.
    const bucket = await mf.getR2Bucket("SHARES");
    await bucket.put(`content/${sha(link.url.split("/s/")[1])}`, "left over", { customMetadata: { ref } });
    expect(((await (await revoke(ref, link.url)).json()) as Status).ended?.reason).toBe("revoked");
    expect(await contentKeys()).not.toContain(`content/${sha(link.url.split("/s/")[1])}`);
    const late = await setExpiry(ref, "7d", link.url);
    expect(late.status).toBe(409);
    expect(((await late.json()) as { error: string }).error).toBe("not_shared");

    const fresh = (await (await create(ref, PAGE, "30d")).json()) as Status;
    expect(fresh.share!.url).not.toBe(link.url);
    expect(Date.parse(fresh.share!.expires_at!) - Date.parse(fresh.share!.created_at)).toBe(30 * 24 * 3600 * 1000);
    expect((await call(link.url)).status).toBe(404);
    expect((await call(fresh.share!.url)).status).toBe(200);
  });

  test("concurrent creates leave exactly one active link and one snapshot", async () => {
    const ref = newRef();
    const pages = Array.from({ length: 6 }, (_, i) => `<p>version ${i}</p>`);
    const answers = await Promise.all(pages.map((page) => create(ref, page)));
    const codes = answers.map((res) => res.status).sort();
    expect(codes.filter((code) => code === 201)).toHaveLength(1);
    expect(codes.filter((code) => code === 409)).toHaveLength(pages.length - 1);
    const winner = (await answers.find((res) => res.status === 201)!.json()) as Status;
    for (const res of answers.filter((r) => r.status === 409)) {
      const body = (await res.json()) as { error: string; status: Status };
      expect(["already_shared", "conflict"]).toContain(body.error);
    }
    expect((await status(ref)).share?.url).toBe(winner.share!.url);
    const id = sha(winner.share!.url.split("/s/")[1]);
    const bucket = await mf.getR2Bucket("SHARES");
    const mine = (await bucket.list({ prefix: "content/", include: ["customMetadata"] })).objects.filter(
      (object) => object.customMetadata?.ref === ref,
    );
    expect(mine.map((object) => object.key)).toEqual([`content/${id}`]);
  });

  test("concurrent creates over an ended link still leave exactly one", async () => {
    const ref = newRef();
    for (let round = 0; round < 3; round++) {
      const answers = await Promise.all(Array.from({ length: 6 }, (_, i) => create(ref, `<p>round ${round} ${i}</p>`)));
      const winners = answers.filter((res) => res.status === 201);
      expect(winners).toHaveLength(1);
      const link = ((await winners[0].json()) as Status).share!;
      expect((await status(ref)).share?.url).toBe(link.url);
      expect((await call(link.url)).status).toBe(200);
      expect((await revoke(ref, link.url)).status).toBe(200);
    }
  });

  test("a change aimed at a replaced link changes nothing", async () => {
    const ref = newRef();
    const first = ((await (await create(ref, PAGE)).json()) as Status).share!;
    expect((await revoke(ref, first.url)).status).toBe(200);
    // Seen from a device that still shows the first link, before a new one exists.
    const gone = await setExpiry(ref, "never", first.url);
    expect(gone.status).toBe(409);
    expect(((await gone.json()) as { error: string }).error).toBe("not_shared");
    const second = ((await (await create(ref, PAGE)).json()) as Status).share!;
    for (const res of [await setExpiry(ref, "never", first.url), await revoke(ref, first.url)]) {
      expect(res.status).toBe(409);
      const body = (await res.json()) as { error: string; status: Status };
      expect(body.error).toBe("replaced");
      expect(body.status.share?.url).toBe(second.url);
    }
    const still = await status(ref);
    expect(still.share).toEqual(second);
    expect((await call(second.url)).status).toBe(200);
    // A change without the link it is meant for is refused.
    expect((await api(ref, { method: "DELETE" })).status).toBe(400);
    expect((await revoke(ref, second.url)).status).toBe(200);
  });

  test("the admin list shows active links only", async () => {
    const live = newRef();
    const ended = newRef();
    const liveLink = ((await (await create(live, PAGE)).json()) as Status).share!;
    const endedLink = ((await (await create(ended, PAGE)).json()) as Status).share!;
    await revoke(ended, endedLink.url);
    const res = await call(`${ORIGIN}/api/v1/shares`, { headers: admin });
    expect(res.status).toBe(200);
    const { shares } = (await res.json()) as { shares: { ref: string; url: string }[] };
    expect(shares).toContainEqual({ ref: live, ...liveLink });
    expect(shares.map((s) => s.ref)).not.toContain(ended);
    expect((await call(`${ORIGIN}/api/v1/shares`)).status).toBe(401);
    await revoke(live, liveLink.url);
  });

  test("an expired link is refused on every request and can be replaced", async () => {
    const ref = newRef();
    const link = ((await (await create(ref, PAGE, "24h")).json()) as Status).share!;
    const bucket = await mf.getR2Bucket("SHARES");
    const slot = await bucket.head(`slots/${ref}`);
    const past = Date.now() - 1000;
    await bucket.put(`slots/${ref}`, "", { customMetadata: { ...slot!.customMetadata, expires_at: String(past) } });
    // What a change of expiry that read the slot just before it expired holds.
    const seenByLateChange = (await bucket.head(`slots/${ref}`))!;

    expect((await call(link.url)).status).toBe(404);
    const expired = await status(ref);
    expect(expired.share).toBeNull();
    expect(expired.ended).toEqual({ reason: "expired", at: new Date(past).toISOString() });
    // The snapshot stays until the sweep ends the link by a conditional write.
    expect(await contentKeys()).toContain(`content/${sha(link.url.split("/s/")[1])}`);
    expect((await setExpiry(ref, "never", link.url)).status).toBe(409);
    // Revoking an expired link ends it for good (a late change of expiry
    // cannot bring it back) and deletes its snapshot.
    expect(((await (await revoke(ref, link.url)).json()) as Status).ended?.reason).toBe("expired");
    expect((await bucket.head(`slots/${ref}`))!.customMetadata!.state).toBe("ended");
    expect(await contentKeys()).not.toContain(`content/${sha(link.url.split("/s/")[1])}`);
    // A change of expiry read before the revoke and written after it loses.
    expect(
      await bucket.put(`slots/${ref}`, "late", {
        customMetadata: { ...seenByLateChange.customMetadata, expires_at: "never" },
        onlyIf: { etagMatches: seenByLateChange.etag },
      }),
    ).toBeNull();

    const next = (await (await create(ref, PAGE)).json()) as Status;
    expect(next.share!.url).not.toBe(link.url);
    expect((await call(next.share!.url)).status).toBe(200);
    expect((await call(link.url)).status).toBe(404);
  });

  test("the daily sweep ends expired links and deletes their snapshots", async () => {
    const ref = newRef();
    const link = ((await (await create(ref, PAGE)).json()) as Status).share!;
    const id = sha(link.url.split("/s/")[1]);
    const bucket = await mf.getR2Bucket("SHARES");
    const slot = await bucket.head(`slots/${ref}`);
    await bucket.put(`slots/${ref}`, "", { customMetadata: { ...slot!.customMetadata, expires_at: String(Date.now() - 5000) } });
    // A snapshot uploaded moments ago with no slot may be a create in progress: kept.
    const pending = createHash("sha256").update(crypto.randomUUID()).digest("hex");
    await bucket.put(`content/${pending}`, "<p>pending</p>", { customMetadata: { ref: newRef() } });

    const worker = await mf.getWorker();
    await worker.scheduled({ cron: "17 3 * * *" });

    const meta = (await bucket.head(`slots/${ref}`))!.customMetadata!;
    expect(meta.state).toBe("ended");
    expect(meta.reason).toBe("expired");
    const keys = await contentKeys();
    expect(keys).not.toContain(`content/${id}`);
    expect(keys).toContain(`content/${pending}`);
    expect((await status(ref)).ended?.reason).toBe("expired");
  });

  test("bytes that are not UTF-8 are served without a charset", async () => {
    const ref = newRef();
    const latin1 = new Uint8Array([0x3c, 0x70, 0x3e, 0xe9, 0x3c, 0x2f, 0x70, 0x3e]);
    const link = ((await (await create(ref, latin1)).json()) as Status).share!;
    const page = await call(link.url);
    expect(page.headers.get("Content-Type")).toBe("text/html");
    expect(new Uint8Array(await page.arrayBuffer())).toEqual(latin1);
  });
});

describe("update in place", () => {
  const V2 = `<!doctype html><html><body><h1>Second version</h1><p>${"revised ".repeat(200)}</p></body></html>`;
  const V3 = "<!doctype html><html><body><h1>Third version</h1></body></html>";

  test("keeps the address, creation time, and expiry, and serves only the new version", async () => {
    const ref = newRef();
    const link = ((await (await create(ref, PAGE)).json()) as Status).share!;
    expect(link.updated_at).toBeNull();

    const before = Date.now();
    const res = await update(ref, V2, link.url, sha(PAGE));
    expect(res.status).toBe(200);
    const updated = ((await res.json()) as Status).share!;
    expect(updated).toEqual({
      ...link,
      sha256: sha(V2),
      size_bytes: new TextEncoder().encode(V2).length,
      updated_at: updated.updated_at,
    });
    expect(Date.parse(updated.updated_at!)).toBeGreaterThanOrEqual(before - 1000);
    expect((await status(ref)).share).toEqual(updated);
    const page = await call(link.url);
    expect(page.status).toBe(200);
    expect(await page.text()).toBe(V2);
    expect(page.headers.get("Content-Security-Policy")).toBe(SANDBOX);
    expect(page.headers.get("Cache-Control")).toBe("no-store, max-age=0");
    expect((await call(link.url, { method: "HEAD" })).status).toBe(200);

    // Never stays never through an update.
    expect((await setExpiry(ref, "never", link.url)).status).toBe(200);
    const third = ((await (await update(ref, V3, link.url, sha(V2))).json()) as Status).share!;
    expect(third.url).toBe(link.url);
    expect(third.expires_at).toBeNull();
    expect(third.created_at).toBe(link.created_at);
    expect((await body(link.url)).text).toBe(V3);

    // A retry after a lost answer, and an update to what the link already
    // shows, answer the state and write nothing.
    const versions = await objectsOf(idOf(link.url));
    for (const replaces of [sha(V2), sha(V3)]) {
      const again = await update(ref, V3, link.url, replaces);
      expect(again.status).toBe(200);
      expect(((await again.json()) as Status).share).toEqual(third);
    }
    expect(await objectsOf(idOf(link.url))).toEqual(versions);

    // The admin list shows the update too.
    const { shares } = (await (await call(`${ORIGIN}/api/v1/shares`, { headers: admin })).json()) as { shares: Status["share"][] };
    expect(shares).toContainEqual({ ref, ...third });

    expect((await revoke(ref, link.url)).status).toBe(200);
    expect((await call(link.url)).status).toBe(404);
    // Revoke deletes every version and the index before it answers.
    expect(await objectsOf(idOf(link.url))).toEqual([]);
  });

  test("a stale tab cannot overwrite a version it did not see", async () => {
    const ref = newRef();
    const link = ((await (await create(ref, PAGE)).json()) as Status).share!;
    // Another device published V2 first.
    expect((await update(ref, V2, link.url, sha(PAGE))).status).toBe(200);
    const kept = await objectsOf(idOf(link.url));
    // This tab still thinks the link shows PAGE.
    const stale = await update(ref, V3, link.url, sha(PAGE));
    expect(stale.status).toBe(409);
    const refused = (await stale.json()) as { error: string; status: Status };
    expect(refused.error).toBe("version_changed");
    expect(refused.status.share?.sha256).toBe(sha(V2));
    expect((await body(link.url)).text).toBe(V2);
    expect(await objectsOf(idOf(link.url))).toEqual(kept);
    expect((await revoke(ref, link.url)).status).toBe(200);
  });

  test("an update aimed at a revoked, replaced, or expired link changes nothing", async () => {
    const ref = newRef();
    const first = ((await (await create(ref, PAGE)).json()) as Status).share!;
    expect((await revoke(ref, first.url)).status).toBe(200);
    const gone = await update(ref, V2, first.url, sha(PAGE));
    expect(gone.status).toBe(409);
    expect(((await gone.json()) as { error: string }).error).toBe("not_shared");
    expect((await call(first.url)).status).toBe(404);
    expect(await objectsOf(idOf(first.url))).toEqual([]);

    const second = ((await (await create(ref, PAGE)).json()) as Status).share!;
    const replaced = await update(ref, V2, first.url, sha(PAGE));
    expect(replaced.status).toBe(409);
    const body409 = (await replaced.json()) as { error: string; status: Status };
    expect(body409.error).toBe("replaced");
    expect(body409.status.share).toEqual(second);
    expect((await body(second.url)).text).toBe(PAGE);
    expect(await objectsOf(idOf(first.url))).toEqual([]);

    // Requests that do not say what they replace, or whose body is wrong,
    // are refused before anything is written.
    const bad: Response[] = [
      await update(ref, V2, second.url, "nope"),
      await update(ref, V2, second.url, sha(PAGE), { "X-Zdx-Sha256": sha("other") }),
      await update(ref, V2, second.url, sha(PAGE), { "Content-Type": "image/svg+xml" }),
      await api(ref, { method: "PUT", headers: { "Content-Type": "text/html", "X-Zdx-Sha256": sha(V2), "X-Zdx-Replaces": sha(PAGE) }, body: V2 }),
    ];
    expect(bad.map((res) => res.status)).toEqual([400, 400, 415, 400]);
    const big = "a".repeat(25 * 1024 * 1024 + 1);
    expect((await update(ref, big, second.url, sha(PAGE))).status).toBe(413);
    expect(await objectsOf(idOf(second.url))).toEqual([`content/${idOf(second.url)}`]);
    expect((await body(second.url)).text).toBe(PAGE);

    // Expired: refused, and the snapshot stays for the sweep to end.
    const bucket = await mf.getR2Bucket("SHARES");
    const slot = (await bucket.head(`slots/${ref}`))!;
    await bucket.put(`slots/${ref}`, "x", { customMetadata: { ...slot.customMetadata, expires_at: String(Date.now() - 1000) } });
    const expired = await update(ref, V2, second.url, sha(PAGE));
    expect(expired.status).toBe(409);
    expect(((await expired.json()) as { error: string }).error).toBe("not_shared");
    expect((await call(second.url)).status).toBe(404);
    expect(await objectsOf(idOf(second.url))).toEqual([`content/${idOf(second.url)}`]);
  });

  test("concurrent updates: one version wins, the rest leave nothing, readers get whole snapshots", async () => {
    const ref = newRef();
    const link = ((await (await create(ref, PAGE)).json()) as Status).share!;
    const pages = Array.from({ length: 6 }, (_, i) => `<p>${`version ${i} `.repeat(4000)}</p>`);
    const known = new Set([PAGE, ...pages]);
    let reading = true;
    const seen: string[] = [];
    const readers = Array.from({ length: 3 }, async () => {
      while (reading) {
        const res = await call(link.url);
        expect(res.status).toBe(200);
        const text = await res.text();
        expect(known.has(text)).toBe(true);
        seen.push(text);
      }
    });
    const answers = await Promise.all(pages.map((page) => update(ref, page, link.url, sha(PAGE))));
    reading = false;
    await Promise.all(readers);

    const codes = answers.map((res) => res.status);
    expect(codes.filter((code) => code === 200)).toHaveLength(1);
    expect(codes.filter((code) => code === 409)).toHaveLength(pages.length - 1);
    for (const res of answers.filter((r) => r.status === 409)) {
      expect(["version_changed", "conflict"]).toContain(((await res.json()) as { error: string }).error);
    }
    const winner = pages[codes.indexOf(200)];
    expect((await status(ref)).share?.sha256).toBe(sha(winner));
    expect((await body(link.url)).text).toBe(winner);
    expect(seen.every((text) => text === PAGE || text === winner)).toBe(true);
    // The first snapshot (kept for readers), the winner, and the index.
    const objects = await objectsOf(idOf(link.url));
    expect(objects.filter((key) => key.startsWith("versions/"))).toHaveLength(1);
    expect(objects).toContain(`content/${idOf(link.url)}`);
    expect(objects).toContain(`links/${idOf(link.url)}`);
    expect((await revoke(ref, link.url)).status).toBe(200);
  });

  test("an update racing a change of expiry keeps both, or the expiry change asks to retry", async () => {
    for (let round = 0; round < 6; round++) {
      const ref = newRef();
      const link = ((await (await create(ref, PAGE, "24h")).json()) as Status).share!;
      const [updated, expiry] = await Promise.all([update(ref, V2, link.url, sha(PAGE)), setExpiry(ref, "never", link.url)]);
      expect(updated.status).toBe(200);
      const now = (await status(ref)).share!;
      expect(now.url).toBe(link.url);
      expect(now.sha256).toBe(sha(V2));
      expect((await body(link.url)).text).toBe(V2);
      if (expiry.status === 200) expect(now.expires_at).toBeNull();
      else {
        expect(expiry.status).toBe(409);
        expect(now.expires_at).toBe(link.expires_at);
      }
      await revoke(ref, link.url);
    }
  });

  test("an update racing a revoke leaves the link ended and no bytes behind", async () => {
    for (let round = 0; round < 6; round++) {
      const ref = newRef();
      const link = ((await (await create(ref, PAGE)).json()) as Status).share!;
      const [updated, revoked] = await Promise.all([update(ref, V2, link.url, sha(PAGE)), revoke(ref, link.url)]);
      expect(revoked.status).toBe(200);
      expect([200, 409]).toContain(updated.status);
      expect((await status(ref)).ended?.reason).toBe("revoked");
      expect((await call(link.url)).status).toBe(404);
      expect(await objectsOf(idOf(link.url))).toEqual([]);
    }
  });

  test("links made before updates existed keep working and update in place", async () => {
    // Exactly what the Worker wrote before it could update a link.
    const ref = newRef();
    const token = "legacyToken0123456789_legacyToken0123456789".slice(0, 43);
    const id = sha(token);
    const url = `${ORIGIN}/s/${token}`;
    const created = Date.now() - 3 * 24 * 3600 * 1000;
    const bucket = await mf.getR2Bucket("SHARES");
    await bucket.put(`content/${id}`, PAGE, { httpMetadata: { contentType: "text/html; charset=utf-8" }, customMetadata: { ref } });
    await bucket.put(`slots/${ref}`, "0123456789abcdef0123456789abcdef", {
      customMetadata: {
        v: "1",
        state: "active",
        id,
        token,
        created_at: String(created),
        expires_at: "never",
        sha256: sha(PAGE),
        size: String(new TextEncoder().encode(PAGE).length),
      },
    });
    const legacy = (await status(ref)).share!;
    expect(legacy).toEqual({
      url,
      created_at: new Date(created).toISOString(),
      expires_at: null,
      sha256: sha(PAGE),
      size_bytes: new TextEncoder().encode(PAGE).length,
      updated_at: null,
    });
    expect((await body(url)).text).toBe(PAGE);

    expect((await update(ref, V2, url, sha(PAGE))).status).toBe(200);
    expect((await body(url)).text).toBe(V2);
    const meta = (await bucket.head(`slots/${ref}`))!.customMetadata!;
    expect(meta.v).toBe("2");
    expect(meta.expires_at).toBe("never");
    expect(meta.created_at).toBe(String(created));

    // The first snapshot stays an hour for reads that started before; after
    // that the link resolves through its index.
    await sweepAt(0);
    expect(await objectsOf(id)).toContain(`content/${id}`);
    await sweepAt(2 * 3600 * 1000);
    expect(await objectsOf(id)).not.toContain(`content/${id}`);
    expect(await objectsOf(id)).toContain(`links/${id}`);
    expect((await body(url)).text).toBe(V2);
    expect((await status(ref)).share?.url).toBe(url);
    expect((await revoke(ref, url)).status).toBe(200);
    expect(await objectsOf(id)).toEqual([]);
  });

  test("a new link keeps the format older Workers read until it is updated", async () => {
    const ref = newRef();
    const link = ((await (await create(ref, PAGE)).json()) as Status).share!;
    const bucket = await mf.getR2Bucket("SHARES");
    const meta = (await bucket.head(`slots/${ref}`))!.customMetadata!;
    expect(Object.keys(meta).sort()).toEqual(["created_at", "expires_at", "id", "sha256", "size", "state", "token", "v"]);
    expect(meta.v).toBe("1");
    expect(await objectsOf(idOf(link.url))).toEqual([`content/${idOf(link.url)}`]);
    // A change of expiry keeps it so.
    await setExpiry(ref, "30d", link.url);
    expect((await bucket.head(`slots/${ref}`))!.customMetadata!.v).toBe("1");
    // Updated, it names its snapshot, which an older Worker does not read.
    await update(ref, V2, link.url, sha(PAGE));
    const updated = (await bucket.head(`slots/${ref}`))!.customMetadata!;
    expect(updated.v).toBe("2");
    expect(updated.snapshot).toMatch(/^[0-9a-f]{32}$/);
    await setExpiry(ref, "7d", link.url);
    expect((await bucket.head(`slots/${ref}`))!.customMetadata!.snapshot).toBe(updated.snapshot);
    expect((await body(link.url)).text).toBe(V2);
    await revoke(ref, link.url);
  });

  test("the sweep keeps replaced versions for an hour, then deletes them and orphans", async () => {
    const ref = newRef();
    const link = ((await (await create(ref, PAGE)).json()) as Status).share!;
    const id = idOf(link.url);
    await update(ref, V2, link.url, sha(PAGE));
    await update(ref, V3, link.url, sha(V2));
    const bucket = await mf.getR2Bucket("SHARES");
    const current = (await bucket.head(`slots/${ref}`))!.customMetadata!.snapshot;
    // An upload whose update never switched the slot (it failed after the upload).
    const orphan = `versions/${id}/${"f".repeat(32)}`;
    await bucket.put(orphan, "<p>never linked</p>", { customMetadata: { ref } });

    await sweepAt(30 * 60 * 1000);
    expect((await objectsOf(id)).length).toBe(5);
    await sweepAt(2 * 3600 * 1000);
    expect(await objectsOf(id)).toEqual([`links/${id}`, `versions/${id}/${current}`].sort());
    expect((await body(link.url)).text).toBe(V3);

    // Expired: the sweep ends it and deletes every object of the link.
    const slot = (await bucket.head(`slots/${ref}`))!;
    await bucket.put(`slots/${ref}`, "y", { customMetadata: { ...slot.customMetadata, expires_at: String(Date.now() - 1000) } });
    await sweepAt(0);
    expect((await bucket.head(`slots/${ref}`))!.customMetadata!.state).toBe("ended");
    expect(await objectsOf(id)).toEqual([]);
    expect((await call(link.url)).status).toBe(404);
  });
});

describe("public surface", () => {
  test("unknown links, paths, and methods reveal nothing", async () => {
    for (const path of [
      "/s/",
      "/s/short",
      `/s/${"A".repeat(43)}`,
      `/s/${"A".repeat(43)}/x`,
      "/",
      "/content/x",
      "/slots/x",
      "/versions/x",
      "/links/x",
    ]) {
      const res = await call(`${ORIGIN}${path}`);
      expect(res.status).toBe(404);
      expect(res.headers.get("Content-Security-Policy")).toContain("sandbox");
      expect(res.headers.get("X-Robots-Tag")).toContain("noindex");
    }
    const post = await call(`${ORIGIN}/s/${"A".repeat(43)}`, { method: "POST" });
    expect(post.status).toBe(405);
    const robots = await call(`${ORIGIN}/robots.txt`);
    expect(await robots.text()).toBe("User-agent: *\nDisallow: /\n");
  });

  test("a revoked token and a valid token for another artifact stay separate", async () => {
    const a = newRef();
    const b = newRef();
    const linkA = ((await (await create(a, "<p>A</p>")).json()) as Status).share!;
    const linkB = ((await (await create(b, "<p>B</p>")).json()) as Status).share!;
    await revoke(a, linkA.url);
    expect((await call(linkA.url)).status).toBe(404);
    const pageB = await call(linkB.url);
    expect(await pageB.text()).toBe("<p>B</p>");
  });
});
