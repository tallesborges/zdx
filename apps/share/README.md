# zdx share Worker

Public links for HTML artifacts. A Cloudflare Worker at `share.zdx.dev` serves a snapshot of an HTML file from a private R2 bucket to anyone with its link, without login, while the Mac is off. The Mini App's Share sheet creates, re-times, and revokes links through the ZDX gateway. Contract: `docs/SPEC.md` §23.

```
Mini App (Share sheet) ──initData──▶ gateway ──Bearer ADMIN_TOKEN──▶ Worker /api/v1/... ──▶ R2 (private)
anyone with the link ───────────────────────────────────────────────▶ Worker /s/<token> ──▶ R2
```

## Activate

Nothing below has been run. It needs access to the Cloudflare account that holds the `zdx.dev` zone.

1. Install the tools: `cd apps/share && bun install`.
2. Sign in: `bunx wrangler login`, then `bunx wrangler whoami`. The account needs Workers, R2, and the `zdx.dev` zone. With an API token instead, it needs Workers Scripts Edit, Workers R2 Storage Edit, and, on `zdx.dev`, Workers Routes Edit and DNS Edit (the custom domain adds a DNS record).
3. Create the bucket: `bunx wrangler r2 bucket create zdx-shares`. Enable R2 in the dashboard first if the account has not used it. Keep the bucket private: do not turn on its `r2.dev` URL or add a custom domain to it. Only the Worker may serve snapshots, because only the Worker checks expiry and revocation.
4. Deploy: `bunx wrangler deploy`. This attaches `share.zdx.dev` as a custom domain (no DNS record may exist for that name yet) and turns off the `workers.dev` URL.
5. Set the admin token. Make one with `openssl rand -base64 48`, then `bunx wrangler secret put ADMIN_TOKEN` and paste it. Until this is set, the admin API answers `503` and no link can be made.
6. Check it:
   ```sh
   curl -sI https://share.zdx.dev/s/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA   # 404, no-store, noindex
   curl -s -H "Authorization: Bearer $TOKEN" \
     https://share.zdx.dev/api/v1/artifacts/$(printf '0%.0s' {1..64})/share       # {"share":null,"ended":null}
   ```
7. Give the token to ZDX, in the global config (`$ZDX_HOME/config.toml`, next to `bot_token`; a workspace `.zdx/config.toml` cannot set `[telegram.share]`):
   ```toml
   [telegram.share]
   enabled = true
   # base_url = "https://share.zdx.dev"  # default
   admin_token = "<the same token>"       # or ZDX_SHARE_ADMIN_TOKEN in the bot's environment
   ```
8. Install the ZDX build that has sharing and restart the bot (`just safe-deploy`, or `just deploy`). The gateway log says `Artifact sharing is enabled`. Open an HTML artifact in the Mini App and tap Share.

To turn sharing off, set `enabled = false` and restart the bot; existing links keep working until they expire or you revoke them. A link whose file was deleted can still be revoked from its row in the Artifacts tab (Public link). If the thread is gone too, list the active links and revoke one by its `ref`:

```sh
curl -s -H "Authorization: Bearer $TOKEN" https://share.zdx.dev/api/v1/shares
# id = SHA-256 of the token in the link's URL
curl -s -X DELETE -H "Authorization: Bearer $TOKEN" -H "X-Zdx-Link-Id: $(printf %s "$LINK_TOKEN" | shasum -a 256 | cut -d' ' -f1)" \
  https://share.zdx.dev/api/v1/artifacts/$REF/share
```

To remove everything: revoke links in the Mini App, empty the bucket, and `bunx wrangler delete`.

## Security

- A link is a 256-bit random token. Anyone who has it can open the page until it expires or is revoked; there is no other check.
- Each page runs sandboxed (`Content-Security-Policy: sandbox …`, no `allow-same-origin`): its scripts run, but it has an opaque origin, so it gets no cookies or storage on `share.zdx.dev`, cannot read other shares, and sends no referrer. Responses are never cached or indexed.
- Only the file the engine resolves inside the thread's artifact dir (no symlink out of it) or a file the agent sent is shared, read with `O_NOFOLLOW`. A local process that swaps a directory inside the artifact dir in the moment between the check and the read is not stopped; such a process could send the file out directly anyway.
- The admin token can publish anything. Any process that can read the bot's config or environment can read it, and that includes an agent with a shell. Rotate it with `wrangler secret put ADMIN_TOKEN` and the config change; links stay as they are.
- R2 holds each active link's token with its state, so someone with access to the Cloudflare account can open active links. Request logs are off (`observability.enabled = false`) because URLs hold tokens.
- Cost: one Worker request and two R2 reads per page view; storage is the snapshots (at most 25 MiB each). Check Cloudflare's current Workers and R2 pricing for your volume.

## Develop

- `bun test`: the Worker under Miniflare with a local R2 bucket (`test/worker.test.ts`).
- `bunx tsc --noEmit`: type check.
- Local Worker with local R2 (no Cloudflare account needed):
  ```sh
  bunx wrangler dev --local --ip 127.0.0.1 --port 8789 --persist-to "$TMPDIR/zdx-share" \
    --var PUBLIC_ORIGIN:http://127.0.0.1:8789 --var ADMIN_TOKEN:<32+ chars>
  ```
  Then the gateway routes against it (loopback only):
  `cd apps && SHARE_WORKER_TEST_URL=http://127.0.0.1:8789 SHARE_WORKER_TEST_TOKEN=<token> go test -run TestRealShareWorker ./gateway/internal/miniapp`.
  A local bot uses it with `base_url = "http://127.0.0.1:8789"` under `[telegram.share]`.
- `bunx wrangler deploy --dry-run` bundles without contacting Cloudflare.
