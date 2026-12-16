# apps/share

Cloudflare Worker that serves public share links of HTML artifacts (`share.zdx.dev`). TypeScript, bun, wrangler. Contract: `docs/SPEC.md` §23. Setup and activation: `README.md`.

## Where things are

- `src/index.ts`: the whole Worker. Public `GET /s/<token>`, `/robots.txt`, the admin API `/api/v1/artifacts/<ref>/share` (Bearer `ADMIN_TOKEN`), and the daily `scheduled` sweep.
- `wrangler.jsonc`: bucket binding `SHARES` (`zdx-shares`), custom domain, cron, `workers_dev`/`preview_urls`/`observability` off.
- `test/worker.test.ts`: Miniflare with a local R2 bucket (`bun test`).

## Rules

- The entry module exports only the default handler. workerd refuses other named value exports (`Incorrect type for map entry`); types are fine.
- Every write to `slots/<ref>` goes through `writeSlot`: conditional (`If-None-Match: *` when absent, `etagMatches` otherwise) with a fresh random body. R2's etag is the MD5 of the body only; with an empty or fixed body every state has the same etag and the condition always passes (verified: 5 of 6 concurrent creates won over an ended slot). R2 deletes are unconditional, so never delete a slot; end it with an `ended` tombstone. Delete `content/<id>` only once its slot is `ended` or names another id (ids are random and never reused); an expired but still active slot is ended by the sweep's conditional write first.
- `PATCH` and `DELETE` must name the link they mean (`X-Zdx-Link-Id`, SHA-256 of its token) and change nothing when a newer link replaced it (`replaced`).
- Serving checks the slot on every request (active, not expired, same id). Never serve a snapshot from `content/` alone, never add a public bucket URL, and never cache a share response.
- Unknown, expired, and revoked links get the same 404. Do not add answers that tell them apart.
- Keep the share CSP without `allow-same-origin`: the opaque origin is what keeps shares apart from each other and from the host.
- Never log URLs or tokens. Request logs stay off.
- The gateway client (`apps/gateway/internal/share`) and `MAX_BYTES`/`EXPIRIES` here change together.

## Checks

From `apps/share`: `bun install`, `bun test`, `bunx tsc --noEmit`, `bunx wrangler deploy --dry-run` (local bundle only). `just share-check` runs them. Never run `wrangler deploy`, `wrangler secret`, or `wrangler r2` against the real account without the owner's go-ahead. Bun's `fetch` ignores Miniflare's `dispatchFetch` routing, so tests call the `mf.ready` address and map `PUBLIC_ORIGIN` links onto it; build `Miniflare` options with `convertV4MiniflareOptions` (Miniflare 5 refuses the flat options).
