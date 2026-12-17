# zdx justfile — run `just` to see all recipes

# Code-signing identity for `install`. Set ZDX_CODESIGN_ID in your shell env
# (e.g. "Apple Development: Name (TEAMID)") so macOS TCC grants survive
# rebuilds. Unset means the binary stays ad-hoc signed.
codesign_id := env_var_or_default("ZDX_CODESIGN_ID", "")

# Default: list available recipes
default:
    @just --list

# ─── Run ──────────────────────────────────────────

# zdx-go built from this checkout; `zdx` runs it when ZDX_GO names it.
go_bin := justfile_directory() + "/apps/bin/zdx-go"

# Run zdx from this checkout; bare `just run` starts the Go chat TUI (builds zdx-go without the Mini App; pass extra args: just run --help)
run *ARGS: go-build-dev
    ZDX_GO="{{go_bin}}" cargo run -p zdx -- {{ARGS}}

# Run the Go chat TUI directly, without zdx (turns run in the engine service)
tui *ARGS: go-build-dev
    "{{go_bin}}" tui {{ARGS}}

# Run the monitor from this checkout (`zdx monitor` execs zdx-go monitor). Monitor args go after `--`.
monitor *ARGS: go-build-dev
    ZDX_GO="{{go_bin}}" cargo run -p zdx -- monitor {{ARGS}}

# Start the private, foreground Eval app (Bun required)
eval *ARGS: go-build-dev
    ZDX_GO="{{go_bin}}" cargo run -p zdx -- eval {{ARGS}}

# Run Eval's synthetic suite, then the embedded app and service controls against a loopback provider
eval-check: build-release go-build-dev
    @home=$(mktemp -d) && trap 'rm -rf "$home"' EXIT && env -i PATH="$PATH" HOME="$home" ZDX_HOME="$home/.zdx" TMPDIR="$home" bun test apps/eval/tests
    bun apps/eval/tests/installed.ts target/release/zdx "{{go_bin}}"

# Run `zdx quota` from this checkout (`zdx quota` execs zdx-go quota)
quota *ARGS: go-build-dev
    ZDX_GO="{{go_bin}}" cargo run -p zdx -- quota {{ARGS}}

# Run `zdx git` from this checkout (`zdx git` execs zdx-go git; e.g. just git status)
git *ARGS: go-build-dev
    ZDX_GO="{{go_bin}}" cargo run -p zdx -- git {{ARGS}}

# The gateway's bot.pid refuses a second bot on one ZDX_HOME: stop the bot
# service first (`zdx service stop bot`). Gateway args go after `--`.

# Run the Telegram bot from this checkout (builds zdx-go with the Mini App; `zdx bot` execs zdx-go gateway)
bot *ARGS: go-build
    ZDX_GO="{{go_bin}}" cargo run -p zdx -- bot {{ARGS}}

# Run the engine service from this checkout: the Go coordinator with this checkout's zdx as its runner (orchestrator topics in the bot need it)
engine: go-build-dev
    cargo build -p zdx --bin zdx
    "{{go_bin}}" coordinator serve --runner "{{justfile_directory()}}/target/debug/zdx"

# Run jobs commands from this checkout (`zdx jobs` execs zdx-go jobs; pass extra args: just jobs list)
jobs *ARGS: go-build-dev
    ZDX_GO="{{go_bin}}" cargo run -p zdx -- jobs {{ARGS}}

# ─── Quality ──────────────────────────────────────

# Full local CI (lint + test-go) — use before pushing; needs Go
ci: lint test-go

# Fast inner-loop check — single cargo mode (clippy), default features, lib+bins only
ci-fast: fmt
    cargo clippy --workspace -- -D warnings

# Format + clippy
lint: fmt clippy

# Format (nightly rustfmt)
fmt:
    cargo +nightly fmt

# Install git hooks (pre-commit formats Rust; pre-push lints Rust-related changes)
install-hooks:
    git config core.hooksPath .githooks
    @echo "Installed: pre-commit formatting and change-aware pre-push Clippy"

# Lint
clippy:
    cargo clippy --workspace --all-targets --all-features -- -D warnings

# Run tests (skips doctests: there are none, and building them costs ~15s). FILTER selects tests by name in the same build (`just test thread_lease`); `cargo test -p` resolves other features and builds a second copy. The tests that run a Go program (the engine service included) skip without ZDX_GO_TEST_BIN; `test-go` runs them
test *FILTER:
    cargo test --workspace --lib --bins --tests -- {{FILTER}}

# `test` with the tests that run a Go program, on this checkout's zdx-go (built once, without the Mini App); a missing binary fails them instead of skipping
test-go *FILTER: go-build-dev
    ZDX_GO="{{go_bin}}" ZDX_GO_TEST_BIN="{{go_bin}}" ZDX_GO_TEST_REQUIRED=1 cargo test --workspace --lib --bins --tests -- {{FILTER}}

# ─── Xtask ────────────────────────────────────────

# Update default models
update-models:
    cargo xtask update-default-models

# Update default config
update-config:
    cargo xtask update-default-config

# Update both defaults
update-defaults:
    cargo xtask update-defaults

# Generate codebase snapshot (optional: just codebase crates/zdx-engine)
codebase *CRATES:
    cargo xtask codebase {{CRATES}}

# ─── Mini App (apps/web) ──────────────────────────

# Svelte Mini App dev server (proxies /api to a running bot's Mini App server on :4141)
web-dev *ARGS:
    cd apps/web && bun run dev {{ARGS}}

# Preview the Mini App with fixture data, no bot required
web-demo:
    @echo "http://localhost:5173/app/?view=threads&demo=1"
    cd apps/web && bun run dev

# Type-check the Mini App
web-check:
    cd apps/web && bun install --frozen-lockfile && bun run check

# Build the Mini App only when inputs or dist contents change
web-build:
    cd apps/web && bun run build-cached.mjs

# ─── Share Worker (apps/share) ────────────────────

# Share Worker: install, tests (Miniflare, local R2), type check, local bundle (never contacts Cloudflare)
share-check:
    cd apps/share && bun install --frozen-lockfile && bun test && bunx tsc --noEmit && bunx wrangler deploy --dry-run --outdir "$(mktemp -d)"

# Share Worker on 127.0.0.1:8789 with local R2 (TOKEN: its admin token, 32+ characters)
share-dev TOKEN:
    cd apps/share && bunx wrangler dev --local --ip 127.0.0.1 --port 8789 --persist-to .wrangler/state --var PUBLIC_ORIGIN:http://127.0.0.1:8789 --var ADMIN_TOKEN:{{TOKEN}}

# ─── Go (apps: one module, one binary zdx-go) ────

# Go module (apps/go.mod): format, vet, race tests of every package (Go toolchain pinned in go.mod)
go-check:
    cd apps && test -z "$(gofmt -l .)" && go vet ./... && go test -race ./...

# go-check for the gateway packages only (apps/gateway)
gateway-check:
    cd apps && test -z "$(gofmt -l gateway)" && go vet ./gateway/... && go test -race ./gateway/...

# go-check for the monitor packages only (apps/monitor)
monitor-check:
    cd apps && test -z "$(gofmt -l monitor)" && go vet ./monitor/... && go test -race ./monitor/...

# go-check for the chat TUI packages only (apps/tui)
tui-check:
    cd apps && test -z "$(gofmt -l tui)" && go vet ./tui/... && go test -race ./tui/...

# go-check for the shared packages and the zdx-go entry point only (apps/shared, apps/cmd)
shared-check:
    cd apps && test -z "$(gofmt -l shared cmd)" && go vet ./shared/... ./cmd/... && go test -race ./shared/... ./cmd/...

# Build zdx-go with the Mini App embedded (needs bun; default output apps/bin/zdx-go)
go-build OUT=go_bin:
    apps/build.sh "{{OUT}}"

# Build zdx-go without the Mini App (no bun; the gateway then needs --web-dist to serve one)
go-build-dev OUT=go_bin:
    apps/build.sh --no-web "{{OUT}}"

# ─── Build ────────────────────────────────────────

# Build the release zdx binary (Rust only; the Mini App ships in the gateway).
# Not incremental: .cargo/config.toml turns it on for every profile, and it gave release builds no speedup.
build-release:
    CARGO_INCREMENTAL=0 cargo --config "target.'cfg(all())'.rustflags=['--remap-path-prefix=$HOME=/build','--remap-path-prefix=$PWD=/src']" build -p zdx --release --locked
    bash apps/eval/tests/check-release.sh target/release/zdx

# Install current workspace as the released `zdx` binary at ~/.local/bin/zdx.
# Signed under a temp name, then renamed: a process that starts `zdx` meanwhile gets the old or the new binary, never a partial one
install: build-release
    @mkdir -p ~/.local/bin
    install -m 0755 target/release/zdx ~/.local/bin/.zdx.new
    @if [ -n "{{ codesign_id }}" ]; then \
        codesign --force --sign "{{ codesign_id }}" --identifier dev.zdx.cli ~/.local/bin/.zdx.new; \
    else \
        echo "ZDX_CODESIGN_ID unset — skipping codesign; macOS will re-prompt for permissions after each rebuild"; \
    fi
    mv -f ~/.local/bin/.zdx.new ~/.local/bin/zdx
    @echo "Installed $(~/.local/bin/zdx --version 2>/dev/null || echo zdx) to ~/.local/bin/zdx"
    @# Pay any thread-index schema rebuild here rather than inside the first
    @# request after a restart, which would otherwise block the bot. Thread
    @# index only: no exports, no memory index.
    ~/.local/bin/zdx threads reindex

# `zdx` is installed last: the new `zdx` execs zdx-go (a scheduled job runs `zdx jobs run`), so it must be in place first, and a failed build leaves the old `zdx`
# Build and install zdx-go, then zdx, stage and select them as the engine's generation, then restart the launchd services
deploy: build-release go-install install generation-install
    ~/.local/bin/zdx service restart all

# Same install order as `deploy`, and queue the restart until agent runs, workers, and orchestrator updates are done
safe-deploy: build-release go-install install generation-install
    ~/.local/bin/zdx service restart all --queue

# Stage the installed, signed pair (~/.local/bin) as an engine generation of the Go coordinator in ~/.local/lib/zdx and make it current; the running engine keeps its own until it restarts. No new signature: the bytes are the installed ones.
generation-install ID=`echo "$(git rev-parse --short=12 HEAD)-$(date +%Y%m%d%H%M%S)"`:
    ~/.local/bin/zdx-go service generations stage --id "{{ ID }}" --zdx ~/.local/bin/zdx --zdx-go ~/.local/bin/zdx-go
    ~/.local/bin/zdx-go service generations use "{{ ID }}"

# Opt-in, changes no service: stage this checkout's release pair (zdx-go without the Mini App) as an engine generation in ~/.local/lib/zdx; `zdx service generations use ID`, then `zdx service restart engine`, switches
generation-stage ID=`echo "$(git rev-parse --short=12 HEAD)-$(date +%Y%m%d%H%M%S)"`: build-release
    apps/build.sh --no-web "{{ justfile_directory() }}/target/release/zdx-go"
    "{{ justfile_directory() }}/target/release/zdx-go" service generations stage --id "{{ ID }}" --zdx "{{ justfile_directory() }}/target/release/zdx" --zdx-go "{{ justfile_directory() }}/target/release/zdx-go" {{ if codesign_id != "" { "--sign '" + codesign_id + "'" } else { "" } }}

# Signed like `zdx` (the scheduler's jobs run in it) so macOS TCC grants survive rebuilds; signed under a temp name, then renamed
# Build zdx-go (Mini App embedded) into ~/.local/bin/zdx-go, the path the bot service runs and `zdx` execs
go-install:
    @mkdir -p ~/.local/bin
    apps/build.sh ~/.local/bin/.zdx-go.new
    @if [ -n "{{ codesign_id }}" ]; then \
        codesign --force --sign "{{ codesign_id }}" --identifier dev.zdx.go ~/.local/bin/.zdx-go.new; \
    else \
        echo "ZDX_CODESIGN_ID unset — skipping codesign; macOS will re-prompt for permissions after each rebuild"; \
    fi
    mv -f ~/.local/bin/.zdx-go.new ~/.local/bin/zdx-go
    @echo "Installed $(~/.local/bin/zdx-go version) to ~/.local/bin/zdx-go"

# (Re)create ~/.local/bin/zdxd as a symlink to the debug build
install-debug:
    cargo build -p zdx
    @mkdir -p ~/.local/bin
    ln -sfn "$(cd target/debug && pwd)/zdx" ~/.local/bin/zdxd
    @echo "Linked ~/.local/bin/zdxd -> $(cd target/debug && pwd)/zdx"
