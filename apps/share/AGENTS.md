# apps/share

Cloudflare Worker that serves public share links of HTML artifacts. TypeScript, bun, wrangler. Contract: `docs/SPEC.md` §23. Setup and activation: `README.md`. Users deploy it to their own Cloudflare account with `zdx share setup` (`crates/zdx-engine/src/share_setup/`); the maintainer's `share.zdx.dev` is deployed by hand from `wrangler.jsonc`.

## Where things are

- `src/index.ts`: the whole Worker. Public `GET /s/<token>`, `/robots.txt`, the admin API `/api/v1/artifacts/<ref>/share` (Bearer `ADMIN_TOKEN`), and the daily `scheduled` sweep. zdx embeds this file (`zdx-assets` `SHARE_WORKER_SOURCE`) and `zdx share setup` deploys it unchanged, so a change here ships with the next zdx build and reaches users' Workers when they rerun setup.
- `wrangler.jsonc`: the maintainer's config: bucket binding `SHARES` (`zdx-shares`), custom domain, cron, `workers_dev`/`preview_urls`/`observability` off. Setup generates its own config (`share_setup/project.rs`); its compatibility date, cron, binding, and privacy settings must match this file (a Rust test compares them).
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
- The setup's live check (`share_setup/verify.rs`) recognizes this Worker by `/robots.txt`, the private 404 of an unknown link, and the admin status route's `401 unauthorized`/`503 not_configured`, then reads that route (an all-zero ref) with the token. Change those answers together with it.
- Bumping wrangler in `bun.lock` means bumping `WRANGLER_VERSION` in `share_setup/wrangler.rs` (a test checks) and checking the wrangler behavior that file relies on (output-file entries and deploy targets, error codes, `whoami --json`, `versions list --json` annotations, custom-domain overrides when stdout is not a terminal).

## Checks

From `apps/share`: `bun install`, `bun test`, `bunx tsc --noEmit`, `bunx wrangler deploy --dry-run` (local bundle only). `just share-check` runs them. Never run `wrangler deploy`, `wrangler secret`, or `wrangler r2` against the real account without the owner's go-ahead; `zdx share setup` without `--dry-run` runs them too (its tests use a fake wrangler). Bun's `fetch` ignores Miniflare's `dispatchFetch` routing, so tests call the `mf.ready` address and map `PUBLIC_ORIGIN` links onto it; build `Miniflare` options with `convertV4MiniflareOptions` (Miniflare 5 refuses the flat options).
