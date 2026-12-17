# zdx share Worker

Public links for HTML artifacts. A Cloudflare Worker in your own Cloudflare account serves a snapshot of an HTML file from a private R2 bucket to anyone with its link, without login, while the Mac is off. The Mini App's Share sheet creates, updates (Update shared version, same address and expiry), re-times, and revokes links through the ZDX gateway. Contract: `docs/SPEC.md` §23.

```
Mini App (Share sheet) ──initData──▶ gateway ──Bearer ADMIN_TOKEN──▶ Worker /api/v1/... ──▶ R2 (private)
anyone with the link ───────────────────────────────────────────────▶ Worker /s/<token> ──▶ R2
```

## Set up

Run this on the machine that runs the bot:

```sh
zdx share setup
```

It logs in to Cloudflare in your browser when needed (the login can happen before the plan), asks which account and address to use, and shows the plan. Provisioning in Cloudflare and the ZDX config write wait for your confirmation; `--yes` confirms automatically. Then it:

1. creates a private R2 bucket (`zdx-shares`) for page snapshots,
2. deploys this Worker (the copy built into zdx) as `zdx-share`, with a daily cleanup of expired links and request logs off,
3. makes a random admin token and stores it as the Worker's `ADMIN_TOKEN` secret,
4. checks that the live Worker answers and takes the token,
5. writes `[telegram.share]` to `$ZDX_HOME/config.toml`. Other settings stay as they are.

Then turn it on: restart the bot so it reads the settings (`zdx service restart bot --queue`, or stop and start `zdx bot`). The bot log says `Artifact sharing is enabled`. Open an HTML artifact in the Mini App and tap Share.

You need:

- The ZDX bot with its Mini App on (`[telegram.server]`): the Share button is in the Mini App's HTML preview.
- Node.js 22.19 or newer with `npx`: setup runs wrangler 4.174.0 through npx. With another wrangler, set `ZDX_WRANGLER` to its absolute path.
- A Cloudflare account with R2 turned on (dashboard → R2). Its free tier covers light use, but Cloudflare asks for a payment method. Setup never turns on a paid service; without R2 it stops and says where to turn it on.
- The address: by default `https://zdx-share.<your-subdomain>.workers.dev`, which needs no domain (on its first deploy, wrangler asks you to pick the account's workers.dev subdomain if it has none). For your own address, pass `--domain share.example.com` and run setup in a terminal: the domain's DNS must be on Cloudflare in the same account, and the hostname must have no DNS records yet. Cloudflare adds the record and certificate. If wrangler asks to take over an existing DNS record or another Worker's domain, answer no unless you mean it.

Useful flags (`zdx share setup --help` lists all):

- `--dry-run`: checks the tools and builds the Worker locally. It contacts no Cloudflare API and changes nothing.
- `--account ID`, `--workers-dev`, `--domain HOSTNAME`, `--worker NAME`, `--bucket NAME`: answer the questions up front. `--yes` skips the questions and confirms the plan automatically.
- `--replace-config`: replace a `[telegram.share]` that setup did not write. The config file is backed up first.
- `--rotate-token`: give the Worker a new admin token. The old token stops working; links stay.

Run it again to finish an interrupted setup, or after a zdx upgrade to update the Worker. It reuses the bucket, Worker, address, and admin token it made, which it records in `$ZDX_HOME/state/share-setup.json` (it knows its Worker by a tag on the versions it deploys, and its bucket by the bucket's creation time). It refuses a Worker, bucket, or hostname it did not make, and it does not change a `[telegram.share]` it did not write, unless you pass `--replace-config` (the config file is backed up first). It never replaces the Worker's token on its own.

Update shared version needs a Worker from the same zdx build or later. Until you rerun setup, the Share sheet says the service cannot update links yet and changes nothing; existing links keep working. Links made by an earlier Worker keep their address and can be updated in place after the rerun.

To remove it: revoke the links in the Mini App, set `enabled = false` under `[telegram.share]` and restart the bot, delete the Worker and empty and delete the bucket in the Cloudflare dashboard, then delete `$ZDX_HOME/state/share-setup.json`.

## Manual setup (share.zdx.dev)

The maintainer's service at `share.zdx.dev` is deployed by hand from this folder (`wrangler.jsonc`). `zdx share setup` does not use or change it. Normal users do not use this section: use `zdx share setup` above for your own account.

This manual deploy has been run: `share.zdx.dev` is live from this folder. It needs access to the Cloudflare account that holds the `zdx.dev` zone.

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

When a change to `src/index.ts` adds an admin route (Update shared version is `PUT`), deploy the Worker (`bunx wrangler deploy`) before or with the ZDX build that calls it. A gateway that is newer than the Worker gets `405` for the new route and tells the user the service cannot do it yet; nothing changes. Do not roll the Worker back below Update shared version once a link was updated: the earlier Worker answers `404` for it (never the replaced version) but also shows it as not shared, so a revoke there ends nothing and a new link there replaces it. Roll forward first, then revoke.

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
- Each page runs sandboxed (`Content-Security-Policy: sandbox …`, no `allow-same-origin`): its scripts run, but it has an opaque origin, so it gets no cookies or storage on the share host, cannot read other shares, and sends no referrer. Responses are never cached or indexed.
- Only the file the engine resolves inside the thread's artifact dir (no symlink out of it) or a file the agent sent is shared, read with `O_NOFOLLOW`. A local process that swaps a directory inside the artifact dir in the moment between the check and the read is not stopped; such a process could send the file out directly anyway.
- The admin token can publish anything. Any process that can read the bot's config or environment can read it, and that includes an agent with a shell. Rotate it with `zdx share setup --rotate-token` (or, for a manual setup, `wrangler secret put ADMIN_TOKEN` and the config change); links stay as they are.
- R2 holds each active link's token with its state, so someone with access to the Cloudflare account can open active links. Request logs are off (`observability.enabled = false`) because URLs hold tokens.
- Cost: one Worker request and two R2 reads per page view (three or four for a link that was updated); storage is the snapshots (at most 25 MiB each; a replaced one stays about an hour to a day). Check Cloudflare's current Workers and R2 pricing for your volume.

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
- `bunx wrangler deploy --dry-run` bundles without contacting Cloudflare. `zdx share setup --dry-run` does the same with the copy built into zdx and the config setup generates.
- `zdx share setup` is tested against a fake wrangler and a fake Worker (`just test share_setup`). Its live check runs against this Worker locally when `ZDX_SHARE_WORKER_TEST_URL` and `ZDX_SHARE_WORKER_TEST_TOKEN` name the `wrangler dev` above (`share_setup::verify`).
